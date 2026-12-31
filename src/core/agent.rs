use std::{future::Future, time::Instant};

use futures_util::StreamExt;
use thiserror::Error;

use crate::core::analytics::AnalyticsReport;
use crate::core::context::{ContextBudget, ContextError, History, TokenCounter};
use crate::core::events::{AgentEvent, AgentEventKind, AgentIdentity, EventBus};
use crate::core::gateway::{ChatRequest, ChatResponseBuilder, GatewayError, Provider};
use crate::tools::ToolRegistry;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("gateway error: {0}")]
    Gateway(#[from] GatewayError),
    #[error("context error: {0}")]
    Context(#[from] ContextError),
    #[error("model returned an empty response")]
    EmptyResponse,
    #[error("agent did not finish within {max_iterations} iterations")]
    MaxIterations { max_iterations: usize },
    #[error("agent exceeded its deadline of {timeout_secs} seconds")]
    DeadlineExceeded { timeout_secs: u64 },
    #[error("agent interrupted by {signal}")]
    Interrupted { signal: &'static str },
    #[error("failed to monitor cancellation: {0}")]
    CancellationSetup(String),
}

pub struct AgentConfig {
    pub model: String,
    pub system_prompt: String,
    pub context_budget: ContextBudget,
    pub token_counter: TokenCounter,
    pub max_iterations: usize,
}

pub struct Agent<P: Provider> {
    provider: P,
    model: String,
    history: History,
    tools: ToolRegistry,
    max_iterations: usize,
    events: EventBus,
    identity: AgentIdentity,
    sequence: u64,
    analytics: AnalyticsReport,
}

impl<P: Provider> Agent<P> {
    pub fn new(
        provider: P,
        tools: ToolRegistry,
        config: AgentConfig,
        events: EventBus,
        identity: AgentIdentity,
    ) -> Self {
        Self {
            provider,
            model: config.model,
            history: History::new(
                config.system_prompt,
                config.context_budget,
                config.token_counter,
            ),
            tools,
            max_iterations: config.max_iterations,
            events,
            identity,
            sequence: 0,
            analytics: AnalyticsReport::default(),
        }
    }

    #[allow(dead_code)] // используется вызывающим кодом и тестами
    pub async fn run(&mut self, prompt: &str) -> Result<String, AgentError> {
        self.run_with_cancellation(prompt, std::future::pending())
            .await
    }

    pub async fn run_with_cancellation<F>(
        &mut self,
        prompt: &str,
        cancellation: F,
    ) -> Result<String, AgentError>
    where
        F: Future<Output = AgentError>,
    {
        self.analytics = AnalyticsReport::default();
        let started = Instant::now();
        self.history.push_user(prompt);
        self.emit(AgentEventKind::AgentStarted);

        let result = tokio::select! {
            result = self.run_inner() => result,
            error = cancellation => Err(error),
        };
        self.analytics.finish(started.elapsed(), result.is_err());
        match result {
            Ok(response) => {
                self.emit(AgentEventKind::AgentCompleted {
                    response: response.clone(),
                });
                Ok(response)
            }
            Err(error) => {
                self.emit(AgentEventKind::AgentFailed {
                    error: error.to_string(),
                });
                Err(error)
            }
        }
    }

    pub fn analytics(&self) -> &AnalyticsReport {
        &self.analytics
    }

    async fn run_inner(&mut self) -> Result<String, AgentError> {
        for iteration in 1..=self.max_iterations {
            self.emit(AgentEventKind::IterationStarted { iteration });
            let tools = self.tools.definitions();
            let request = ChatRequest {
                model: self.model.clone(),
                messages: self.history.request_messages(&tools)?,
                temperature: None,
                tools,
            };
            let model_started = Instant::now();
            let mut stream = match self.provider.chat_stream(&request).await {
                Ok(stream) => stream,
                Err(error) => {
                    self.analytics
                        .record_model(iteration, model_started.elapsed(), true);
                    return Err(error.into());
                }
            };
            let mut response = ChatResponseBuilder::default();
            while let Some(chunk) = stream.next().await {
                let chunk = match chunk {
                    Ok(chunk) => chunk,
                    Err(error) => {
                        self.analytics
                            .record_model(iteration, model_started.elapsed(), true);
                        return Err(error.into());
                    }
                };
                if let Some(text) = chunk.text() {
                    self.emit(AgentEventKind::ResponseDelta {
                        text: text.to_string(),
                    });
                }
                response.push(chunk);
            }
            self.analytics
                .record_model(iteration, model_started.elapsed(), false);

            let response = response.finish();
            self.analytics.record_usage(response.usage);
            let message = response
                .choices
                .into_iter()
                .next()
                .ok_or(AgentError::EmptyResponse)?
                .message;
            self.emit(AgentEventKind::ModelResponseCompleted {
                message: message.clone(),
                usage: response.usage,
            });

            if message.tool_calls.as_ref().is_none_or(Vec::is_empty) {
                let text = message.content.ok_or(AgentError::EmptyResponse)?;
                self.history.push_assistant(&text);
                return Ok(text);
            }

            let tool_calls = message.tool_calls.clone().unwrap_or_default();
            self.history.push_assistant_message(message);
            for call in tool_calls {
                self.emit(AgentEventKind::ToolCallStarted { call: call.clone() });
                let tool_started = Instant::now();
                let result = self
                    .tools
                    .execute(&call.function.name, &call.function.arguments)
                    .await;
                self.analytics.record_tool(
                    call.id.clone(),
                    call.function.name.clone(),
                    tool_started.elapsed(),
                    result.is_error,
                );
                self.emit(AgentEventKind::ToolCallFinished {
                    call_id: call.id.clone(),
                    result: result.clone(),
                });
                self.history.push_tool(call.id, result.into_model_content());
            }
        }

        Err(AgentError::MaxIterations {
            max_iterations: self.max_iterations,
        })
    }

    fn emit(&mut self, kind: AgentEventKind) {
        self.sequence += 1;
        self.events.publish(AgentEvent::new(
            self.identity.agent_id.clone(),
            self.identity.session_id.clone(),
            self.sequence,
            kind,
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use serde_json::{Value, json};

    use super::*;
    use crate::core::analytics::AnalyticsOperation;
    use crate::core::events::{AgentId, SessionId};
    use crate::core::gateway::{
        ChatChunk, ChatResponse, ChatStream, Choice, FunctionCall, FunctionCallDelta, Message,
        MessageDelta, Role, StreamChoice, ToolCall, ToolCallDelta, ToolCallKind,
    };
    use crate::tools::{Tool, ToolContext, ToolError, ToolFuture, ToolResult, ToolSpec};

    type ScriptedChunks = Vec<Result<ChatChunk, GatewayError>>;
    type ScriptedStream = Result<ScriptedChunks, GatewayError>;

    #[derive(Default)]
    struct ProviderState {
        responses: VecDeque<ScriptedStream>,
        requests: Vec<ChatRequest>,
    }

    struct ScriptedProvider {
        state: Arc<Mutex<ProviderState>>,
    }

    impl ScriptedProvider {
        fn new(responses: Vec<ChatResponse>) -> (Self, Arc<Mutex<ProviderState>>) {
            Self::from_streams(
                responses
                    .into_iter()
                    .map(|response| Ok(response_chunks(response)))
                    .collect(),
            )
        }

        fn from_streams(responses: Vec<ScriptedStream>) -> (Self, Arc<Mutex<ProviderState>>) {
            let state = Arc::new(Mutex::new(ProviderState {
                responses: responses.into(),
                requests: vec![],
            }));
            (
                Self {
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    impl Provider for ScriptedProvider {
        async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, GatewayError> {
            let mut state = self.state.lock().unwrap();
            state.requests.push(request.clone());
            let chunks = state
                .responses
                .pop_front()
                .expect("unexpected chat request")?;
            Ok(Box::pin(futures_util::stream::iter(chunks)))
        }
    }

    struct PendingProvider;

    impl Provider for PendingProvider {
        async fn chat_stream(&self, _request: &ChatRequest) -> Result<ChatStream, GatewayError> {
            Ok(Box::pin(futures_util::stream::pending()))
        }
    }

    struct RecordingTool {
        name: &'static str,
        calls: Arc<Mutex<Vec<String>>>,
        fails: bool,
    }

    impl RecordingTool {
        fn new(name: &'static str, calls: Arc<Mutex<Vec<String>>>) -> Self {
            Self {
                name,
                calls,
                fails: false,
            }
        }
    }

    impl Tool for RecordingTool {
        fn definition(&self) -> ToolSpec {
            ToolSpec::function(self.name, "Test tool", json!({"type": "object"}))
        }

        fn execute<'a>(&'a self, arguments: Value, _context: &'a ToolContext) -> ToolFuture<'a> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("{}:{arguments}", self.name));
                if self.fails {
                    Err(ToolError::execution("test failure"))
                } else {
                    Ok(format!("{} result", self.name))
                }
            })
        }
    }

    struct LargeTool;

    impl Tool for LargeTool {
        fn definition(&self) -> ToolSpec {
            ToolSpec::function("large", "Return large output", json!({"type": "object"}))
        }

        fn execute<'a>(&'a self, _arguments: Value, _context: &'a ToolContext) -> ToolFuture<'a> {
            Box::pin(async {
                let mut output = "begin-".repeat(200);
                output.push_str(&"🙂".repeat(200));
                output.push_str("-end");
                Ok(output)
            })
        }
    }

    struct TimeoutTool;

    impl Tool for TimeoutTool {
        fn definition(&self) -> ToolSpec {
            ToolSpec::function("slow", "Wait until timeout", json!({"type": "object"}))
        }

        fn timeout(&self) -> Option<Duration> {
            Some(Duration::from_millis(10))
        }

        fn execute<'a>(&'a self, _arguments: Value, _context: &'a ToolContext) -> ToolFuture<'a> {
            Box::pin(async { std::future::pending().await })
        }
    }

    fn response(message: Message) -> ChatResponse {
        ChatResponse {
            choices: vec![Choice {
                message,
                finish_reason: None,
            }],
            usage: None,
        }
    }

    fn response_chunks(response: ChatResponse) -> ScriptedChunks {
        let choices = response
            .choices
            .into_iter()
            .map(|choice| StreamChoice {
                delta: MessageDelta {
                    content: choice.message.content,
                    tool_calls: choice.message.tool_calls.map(|calls| {
                        calls
                            .into_iter()
                            .enumerate()
                            .map(|(index, call)| ToolCallDelta {
                                index,
                                id: Some(call.id),
                                kind: Some(call.kind),
                                function: Some(FunctionCallDelta {
                                    name: Some(call.function.name),
                                    arguments: Some(call.function.arguments),
                                }),
                            })
                            .collect()
                    }),
                },
                finish_reason: choice.finish_reason,
            })
            .collect();
        vec![Ok(ChatChunk {
            choices,
            usage: response.usage,
        })]
    }

    fn text_response(text: &str) -> ChatResponse {
        response(Message::assistant(text))
    }

    fn text_chunk(text: &str) -> ChatChunk {
        ChatChunk {
            choices: vec![StreamChoice {
                delta: MessageDelta {
                    content: Some(text.to_string()),
                    tool_calls: None,
                },
                finish_reason: None,
            }],
            usage: None,
        }
    }

    fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.to_string(),
            kind: ToolCallKind::Function,
            function: FunctionCall {
                name: name.to_string(),
                arguments: arguments.to_string(),
            },
        }
    }

    fn calls_response(calls: Vec<ToolCall>) -> ChatResponse {
        response(Message {
            role: Role::Assistant,
            content: None,
            tool_calls: Some(calls),
            tool_call_id: None,
        })
    }

    fn agent(
        provider: ScriptedProvider,
        tools: ToolRegistry,
        max_iterations: usize,
    ) -> Agent<ScriptedProvider> {
        agent_with_events(provider, tools, max_iterations).0
    }

    fn agent_with_events(
        provider: ScriptedProvider,
        tools: ToolRegistry,
        max_iterations: usize,
    ) -> (
        Agent<ScriptedProvider>,
        tokio::sync::broadcast::Receiver<AgentEvent>,
    ) {
        let events = EventBus::new();
        let receiver = events.subscribe();
        let agent = Agent::new(
            provider,
            tools,
            AgentConfig {
                model: "test-model".to_string(),
                system_prompt: "system".to_string(),
                context_budget: ContextBudget {
                    max_tokens: 100_000,
                    reserved_output_tokens: 1_000,
                    max_tool_result_tokens: 4_096,
                },
                token_counter: TokenCounter::heuristic(),
                max_iterations,
            },
            events,
            AgentIdentity::new(AgentId::from("agent-1"), SessionId::from("session-1")),
        );
        (agent, receiver)
    }

    async fn single_call_error(
        tools: ToolRegistry,
        name: &str,
        arguments: &str,
    ) -> serde_json::Value {
        let (provider, state) = ScriptedProvider::new(vec![
            calls_response(vec![call("call-1", name, arguments)]),
            text_response("done"),
        ]);
        let result = agent(provider, tools, 4).run("prompt").await.unwrap();
        assert_eq!(result, "done");
        let state = state.lock().unwrap();
        let message = &state.requests[1].messages[3];
        serde_json::from_str(message.content.as_deref().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn returns_direct_text_response() {
        let (provider, state) = ScriptedProvider::new(vec![text_response("answer")]);

        let result = agent(provider, ToolRegistry::new(), 8)
            .run("prompt")
            .await
            .unwrap();

        assert_eq!(result, "answer");
        let state = state.lock().unwrap();
        assert_eq!(state.requests.len(), 1);
        assert!(state.requests[0].tools.is_empty());
    }

    #[tokio::test]
    async fn executes_tool_and_sends_result_in_next_request() {
        let calls = Arc::new(Mutex::new(vec![]));
        let mut tools = ToolRegistry::new();
        tools
            .register(RecordingTool::new("echo", Arc::clone(&calls)))
            .unwrap();
        let (provider, state) = ScriptedProvider::new(vec![
            calls_response(vec![call("call-1", "echo", "{\"text\":\"hi\"}")]),
            text_response("done"),
        ]);

        let mut agent = agent(provider, tools, 4);
        let result = agent.run("prompt").await.unwrap();

        assert_eq!(result, "done");
        assert_eq!(calls.lock().unwrap().len(), 1);
        let analytics = agent.analytics();
        assert!(!analytics.is_error);
        assert_eq!(analytics.operations.len(), 3);
        assert!(matches!(
            analytics.operations[0].operation,
            AnalyticsOperation::Model { iteration: 1 }
        ));
        assert!(matches!(
            &analytics.operations[1].operation,
            AnalyticsOperation::Tool { call_id, name }
                if call_id == "call-1" && name == "echo"
        ));
        assert!(!analytics.operations[1].is_error);
        assert!(matches!(
            analytics.operations[2].operation,
            AnalyticsOperation::Model { iteration: 2 }
        ));
        assert_eq!(analytics.model_summary().calls, 2);
        assert_eq!(analytics.tool_summaries()["echo"].calls, 1);
        let state = state.lock().unwrap();
        assert_eq!(state.requests.len(), 2);
        assert_eq!(state.requests[1].tools.len(), 1);
        let messages = &state.requests[1].messages;
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0].role, Role::System);
        assert_eq!(messages[1].role, Role::User);
        assert_eq!(messages[2].role, Role::Assistant);
        assert_eq!(messages[2].content, None);
        assert_eq!(messages[2].tool_calls.as_ref().unwrap()[0].id, "call-1");
        assert_eq!(
            messages[3],
            Message::tool("call-1", "{\"is_error\":false,\"content\":\"echo result\"}")
        );
    }

    #[tokio::test]
    async fn executes_builtin_tools_end_to_end() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), "before\n").unwrap();
        let tools = ToolRegistry::with_builtins(crate::tools::ToolRegistryConfig {
            context: ToolContext::new(root.path()),
            bash: crate::tools::bash::BashToolConfig {
                allow: vec!["printf 'bash-ok'".to_string()],
                ..crate::tools::bash::BashToolConfig::default()
            },
            ..crate::tools::ToolRegistryConfig::default()
        })
        .unwrap();
        let (provider, state) = ScriptedProvider::new(vec![
            calls_response(vec![call(
                "edit-1",
                "edit",
                "{\"path\":\"note.txt\",\"old_string\":\"before\",\"new_string\":\"after\"}",
            )]),
            calls_response(vec![call("read-1", "read", "{\"path\":\"note.txt\"}")]),
            calls_response(vec![call(
                "grep-1",
                "grep",
                "{\"pattern\":\"after\",\"path\":\"note.txt\"}",
            )]),
            calls_response(vec![call(
                "bash-1",
                "bash",
                "{\"command\":\"printf 'bash-ok'\"}",
            )]),
            text_response("done"),
        ]);

        let mut agent = agent(provider, tools, 5);
        let result = agent.run("update and verify note").await;

        assert_eq!(result.unwrap(), "done");
        assert_eq!(
            std::fs::read_to_string(root.path().join("note.txt")).unwrap(),
            "after\n"
        );
        let state = state.lock().unwrap();
        assert_eq!(state.requests.len(), 5);
        let names: Vec<&str> = state.requests[0]
            .tools
            .iter()
            .map(|definition| definition.function.name.as_str())
            .collect();
        assert_eq!(names, ["read", "edit", "grep", "bash"]);
        let results: Vec<&str> = state.requests[4]
            .messages
            .iter()
            .filter(|message| message.role == Role::Tool)
            .map(|message| message.content.as_deref().unwrap())
            .collect();
        assert!(results.iter().any(|result| result.contains("+after")));
        assert!(results.iter().any(|result| result.contains("1 | after")));
        assert!(
            results
                .iter()
                .any(|result| result.contains("note.txt:1:after"))
        );
        assert!(results.iter().any(|result| result.contains("bash-ok")));
        assert_eq!(agent.analytics().tool_summaries()["bash"].calls, 1);
    }

    #[tokio::test]
    async fn executes_multiple_calls_sequentially_and_preserves_assistant_text() {
        let calls = Arc::new(Mutex::new(vec![]));
        let mut tools = ToolRegistry::new();
        tools
            .register(RecordingTool::new("first", Arc::clone(&calls)))
            .unwrap();
        tools
            .register(RecordingTool::new("second", Arc::clone(&calls)))
            .unwrap();
        let mut first_response = calls_response(vec![
            call("call-1", "first", "{\"value\":1}"),
            call("call-2", "second", "{\"value\":2}"),
        ]);
        first_response.choices[0].message.content = Some("Working".to_string());
        let (provider, state) = ScriptedProvider::new(vec![first_response, text_response("done")]);

        agent(provider, tools, 4).run("prompt").await.unwrap();

        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                "first:{\"value\":1}".to_string(),
                "second:{\"value\":2}".to_string()
            ]
        );
        let state = state.lock().unwrap();
        let messages = &state.requests[1].messages;
        assert_eq!(messages[2].content.as_deref(), Some("Working"));
        assert_eq!(messages[3].tool_call_id.as_deref(), Some("call-1"));
        assert_eq!(messages[4].tool_call_id.as_deref(), Some("call-2"));
        assert!(
            messages[3]
                .content
                .as_deref()
                .unwrap()
                .contains("first result")
        );
        assert!(
            messages[4]
                .content
                .as_deref()
                .unwrap()
                .contains("second result")
        );
    }

    #[tokio::test]
    async fn bounds_large_tool_output_in_the_next_request() {
        let mut tools = ToolRegistry::new();
        tools.register(LargeTool).unwrap();
        let (provider, state) = ScriptedProvider::new(vec![
            calls_response(vec![call("call-1", "large", "{}")]),
            text_response("done"),
        ]);
        let mut agent = Agent::new(
            provider,
            tools,
            AgentConfig {
                model: "test-model".to_string(),
                system_prompt: "system".to_string(),
                context_budget: ContextBudget {
                    max_tokens: 700,
                    reserved_output_tokens: 100,
                    max_tool_result_tokens: 40,
                },
                token_counter: TokenCounter::heuristic(),
                max_iterations: 4,
            },
            EventBus::new(),
            AgentIdentity::new(AgentId::from("agent-1"), SessionId::from("session-1")),
        );

        assert_eq!(agent.run("read a large file").await.unwrap(), "done");

        let state = state.lock().unwrap();
        assert_eq!(state.requests.len(), 2);
        for request in &state.requests {
            assert!(
                TokenCounter::heuristic().request_tokens(&request.messages, &request.tools) <= 600
            );
        }
        let tool_message = state.requests[1]
            .messages
            .iter()
            .find(|message| message.role == Role::Tool)
            .unwrap();
        assert_eq!(tool_message.tool_call_id.as_deref(), Some("call-1"));
        let result: ToolResult =
            serde_json::from_str(tool_message.content.as_deref().unwrap()).unwrap();
        assert!(!result.is_error);
        assert!(result.content.starts_with("begin-"));
        assert!(result.content.contains("[tool output truncated]"));
        assert!(result.content.ends_with("-end"));
    }

    #[tokio::test]
    async fn returns_unknown_tool_error_to_model() {
        let result = single_call_error(ToolRegistry::new(), "missing", "{}").await;

        assert_eq!(result["is_error"], true);
        assert!(result["content"].as_str().unwrap().contains("unknown tool"));
    }

    #[tokio::test]
    async fn returns_invalid_json_error_to_model() {
        let calls = Arc::new(Mutex::new(vec![]));
        let mut tools = ToolRegistry::new();
        tools.register(RecordingTool::new("echo", calls)).unwrap();

        let result = single_call_error(tools, "echo", "not-json").await;

        assert_eq!(result["is_error"], true);
        assert!(
            result["content"]
                .as_str()
                .unwrap()
                .contains("invalid arguments")
        );
    }

    #[tokio::test]
    async fn returns_execution_error_to_model() {
        let calls = Arc::new(Mutex::new(vec![]));
        let mut tools = ToolRegistry::new();
        tools
            .register(RecordingTool {
                name: "fails",
                calls,
                fails: true,
            })
            .unwrap();

        let result = single_call_error(tools, "fails", "{}").await;

        assert_eq!(result["is_error"], true);
        assert_eq!(result["content"], "test failure");
    }

    #[tokio::test]
    async fn returns_timeout_to_model_and_records_error() {
        let mut tools = ToolRegistry::new();
        tools.register(TimeoutTool).unwrap();
        let (provider, state) = ScriptedProvider::new(vec![
            calls_response(vec![call("call-1", "slow", "{}")]),
            text_response("done"),
        ]);
        let (mut agent, mut events) = agent_with_events(provider, tools, 4);

        assert_eq!(agent.run("prompt").await.unwrap(), "done");

        let result = {
            let state = state.lock().unwrap();
            let message = &state.requests[1].messages[3];
            serde_json::from_str::<ToolResult>(message.content.as_deref().unwrap()).unwrap()
        };
        assert!(result.is_error);
        assert!(result.content.contains("timed out after 10 ms"));
        let summary = agent.analytics().tool_summaries()["slow"];
        assert_eq!(summary.calls, 1);
        assert_eq!(summary.errors, 1);

        let mut timeout_event = None;
        for _ in 0..8 {
            let event = events.recv().await.unwrap();
            if let AgentEventKind::ToolCallFinished { call_id, result } = event.kind {
                timeout_event = Some((call_id, result));
            }
        }
        let (call_id, result) = timeout_event.expect("timeout completion event");
        assert_eq!(call_id, "call-1");
        assert!(result.is_error);
        assert!(result.content.contains("timed out"));
    }

    #[tokio::test]
    async fn cancellation_finishes_analytics_and_publishes_failure() {
        let events = EventBus::new();
        let mut receiver = events.subscribe();
        let mut agent = Agent::new(
            PendingProvider,
            ToolRegistry::new(),
            AgentConfig {
                model: "test-model".to_string(),
                system_prompt: "system".to_string(),
                context_budget: ContextBudget {
                    max_tokens: 100_000,
                    reserved_output_tokens: 1_000,
                    max_tool_result_tokens: 4_096,
                },
                token_counter: TokenCounter::heuristic(),
                max_iterations: 8,
            },
            events,
            AgentIdentity::new(AgentId::from("agent-1"), SessionId::from("session-1")),
        );

        let error = tokio::time::timeout(
            Duration::from_secs(1),
            agent.run_with_cancellation("prompt", async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                AgentError::DeadlineExceeded { timeout_secs: 1 }
            }),
        )
        .await
        .expect("cancellation should finish")
        .unwrap_err();

        assert!(matches!(
            error,
            AgentError::DeadlineExceeded { timeout_secs: 1 }
        ));
        assert!(agent.analytics().is_error);
        receiver.recv().await.unwrap();
        receiver.recv().await.unwrap();
        let failed = receiver.recv().await.unwrap();
        assert!(matches!(
            failed.kind,
            AgentEventKind::AgentFailed { error } if error.contains("deadline")
        ));
    }

    #[tokio::test]
    async fn stops_after_max_iterations() {
        let calls = Arc::new(Mutex::new(vec![]));
        let mut tools = ToolRegistry::new();
        tools.register(RecordingTool::new("echo", calls)).unwrap();
        let (provider, state) = ScriptedProvider::new(vec![
            calls_response(vec![call("call-1", "echo", "{}")]),
            calls_response(vec![call("call-2", "echo", "{}")]),
        ]);

        let error = agent(provider, tools, 2).run("prompt").await.unwrap_err();

        assert!(matches!(
            error,
            AgentError::MaxIterations { max_iterations: 2 }
        ));
        assert_eq!(state.lock().unwrap().requests.len(), 2);
    }

    #[tokio::test]
    async fn rejects_empty_provider_response() {
        let (provider, _) = ScriptedProvider::new(vec![ChatResponse {
            choices: vec![],
            usage: None,
        }]);

        let error = agent(provider, ToolRegistry::new(), 8)
            .run("prompt")
            .await
            .unwrap_err();

        assert!(matches!(error, AgentError::EmptyResponse));
    }

    #[tokio::test]
    async fn publishes_ordered_text_delta_and_completion_events() {
        let (provider, _) = ScriptedProvider::from_streams(vec![Ok(vec![
            Ok(text_chunk("hel")),
            Ok(text_chunk("lo")),
        ])]);
        let (mut agent, mut events) = agent_with_events(provider, ToolRegistry::new(), 8);

        assert_eq!(agent.run("prompt").await.unwrap(), "hello");

        let mut received = Vec::new();
        for _ in 0..6 {
            received.push(events.recv().await.unwrap());
        }
        assert!(matches!(received[0].kind, AgentEventKind::AgentStarted));
        assert!(matches!(
            received[1].kind,
            AgentEventKind::IterationStarted { iteration: 1 }
        ));
        assert!(matches!(
            &received[2].kind,
            AgentEventKind::ResponseDelta { text } if text == "hel"
        ));
        assert!(matches!(
            &received[3].kind,
            AgentEventKind::ResponseDelta { text } if text == "lo"
        ));
        assert!(matches!(
            &received[4].kind,
            AgentEventKind::ModelResponseCompleted { message, .. }
                if message.content.as_deref() == Some("hello")
        ));
        assert!(matches!(
            &received[5].kind,
            AgentEventKind::AgentCompleted { response } if response == "hello"
        ));
        for (index, event) in received.iter().enumerate() {
            assert_eq!(event.sequence, index as u64 + 1);
            assert_eq!(event.agent_id, AgentId::from("agent-1"));
            assert_eq!(event.session_id, SessionId::from("session-1"));
        }
    }

    #[tokio::test]
    async fn publishes_tool_result_errors_as_completion_events() {
        let (provider, _) = ScriptedProvider::new(vec![
            calls_response(vec![call("call-1", "missing", "{}")]),
            text_response("done"),
        ]);
        let (mut agent, mut events) = agent_with_events(provider, ToolRegistry::new(), 4);

        agent.run("prompt").await.unwrap();

        let mut tool_finished = None;
        for _ in 0..8 {
            let event = events.recv().await.unwrap();
            if let AgentEventKind::ToolCallFinished { call_id, result } = event.kind {
                tool_finished = Some((call_id, result));
            }
        }
        let (call_id, result) = tool_finished.expect("tool completion event");
        assert_eq!(call_id, "call-1");
        assert!(result.is_error);
        assert!(result.content.contains("unknown tool"));
        let tool_summary = agent.analytics().tool_summaries()["missing"];
        assert_eq!(tool_summary.calls, 1);
        assert_eq!(tool_summary.errors, 1);
    }

    #[tokio::test]
    async fn publishes_gateway_failure_once() {
        let (provider, _) = ScriptedProvider::from_streams(vec![Err(GatewayError::InvalidStream(
            "broken stream".to_string(),
        ))]);
        let (mut agent, mut events) = agent_with_events(provider, ToolRegistry::new(), 4);

        agent.run("prompt").await.unwrap_err();

        events.recv().await.unwrap();
        events.recv().await.unwrap();
        let failed = events.recv().await.unwrap();
        assert!(matches!(
            failed.kind,
            AgentEventKind::AgentFailed { error } if error.contains("broken stream")
        ));
        assert!(events.try_recv().is_err());
        let analytics = agent.analytics();
        assert!(analytics.is_error);
        assert_eq!(analytics.operations.len(), 1);
        assert!(analytics.operations[0].is_error);
        assert_eq!(analytics.model_summary().errors, 1);
    }

    #[tokio::test]
    async fn fails_after_partial_delta_without_model_completion() {
        let (provider, _) = ScriptedProvider::from_streams(vec![Ok(vec![
            Ok(text_chunk("partial")),
            Err(GatewayError::InvalidStream("connection lost".to_string())),
        ])]);
        let (mut agent, mut events) = agent_with_events(provider, ToolRegistry::new(), 4);

        agent.run("prompt").await.unwrap_err();

        let mut received = Vec::new();
        for _ in 0..4 {
            received.push(events.recv().await.unwrap().kind);
        }
        assert!(matches!(received[2], AgentEventKind::ResponseDelta { .. }));
        assert!(matches!(received[3], AgentEventKind::AgentFailed { .. }));
        assert!(!received.iter().any(|event| matches!(
            event,
            AgentEventKind::ModelResponseCompleted { .. } | AgentEventKind::AgentCompleted { .. }
        )));
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn publishes_max_iterations_failure() {
        let (provider, _) = ScriptedProvider::new(vec![
            calls_response(vec![call("call-1", "missing", "{}")]),
            calls_response(vec![call("call-2", "missing", "{}")]),
        ]);
        let (mut agent, mut events) = agent_with_events(provider, ToolRegistry::new(), 2);

        let error = agent.run("prompt").await.unwrap_err();

        assert!(matches!(error, AgentError::MaxIterations { .. }));
        let mut last = events.recv().await.unwrap();
        while let Ok(event) = events.try_recv() {
            last = event;
        }
        assert!(matches!(last.kind, AgentEventKind::AgentFailed { .. }));
    }
}
