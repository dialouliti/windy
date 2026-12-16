use thiserror::Error;

use crate::core::context::History;
use crate::core::gateway::{ChatRequest, GatewayError, Provider};
use crate::tools::ToolRegistry;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("gateway error: {0}")]
    Gateway(#[from] GatewayError),
    #[error("model returned an empty response")]
    EmptyResponse,
    #[error("agent did not finish within {max_iterations} iterations")]
    MaxIterations { max_iterations: usize },
}

pub struct Agent<P: Provider> {
    provider: P,
    model: String,
    history: History,
    tools: ToolRegistry,
    max_iterations: usize,
}

impl<P: Provider> Agent<P> {
    pub fn new(
        provider: P,
        model: String,
        system_prompt: String,
        tools: ToolRegistry,
        max_iterations: usize,
    ) -> Self {
        Self {
            provider,
            model,
            history: History::new(system_prompt),
            tools,
            max_iterations,
        }
    }

    pub async fn run(&mut self, prompt: &str) -> Result<String, AgentError> {
        self.history.push_user(prompt);

        for _ in 0..self.max_iterations {
            let request = ChatRequest {
                model: self.model.clone(),
                messages: self.history.messages(),
                temperature: None,
                tools: self.tools.definitions(),
            };
            let response = self.provider.chat(&request).await?;
            let message = response
                .choices
                .into_iter()
                .next()
                .ok_or(AgentError::EmptyResponse)?
                .message;

            if message.tool_calls.as_ref().is_none_or(Vec::is_empty) {
                let text = message.content.ok_or(AgentError::EmptyResponse)?;
                self.history.push_assistant(&text);
                return Ok(text);
            }

            let tool_calls = message.tool_calls.clone().unwrap_or_default();
            self.history.push_assistant_message(message);
            for call in tool_calls {
                let result = self
                    .tools
                    .execute(&call.function.name, &call.function.arguments)
                    .await;
                self.history.push_tool(call.id, result.into_model_content());
            }
        }

        Err(AgentError::MaxIterations {
            max_iterations: self.max_iterations,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    use serde_json::{Value, json};

    use super::*;
    use crate::core::gateway::{
        ChatResponse, Choice, FunctionCall, Message, Role, ToolCall, ToolCallKind,
    };
    use crate::tools::{Tool, ToolError, ToolFuture, ToolSpec};

    #[derive(Default)]
    struct ProviderState {
        responses: VecDeque<ChatResponse>,
        requests: Vec<ChatRequest>,
    }

    struct ScriptedProvider {
        state: Arc<Mutex<ProviderState>>,
    }

    impl ScriptedProvider {
        fn new(responses: Vec<ChatResponse>) -> (Self, Arc<Mutex<ProviderState>>) {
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
        async fn chat(&self, request: &ChatRequest) -> Result<ChatResponse, GatewayError> {
            let mut state = self.state.lock().unwrap();
            state.requests.push(request.clone());
            let response = state
                .responses
                .pop_front()
                .expect("unexpected chat request");
            Ok(response)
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

        fn execute(&self, arguments: Value) -> ToolFuture<'_> {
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

    fn response(message: Message) -> ChatResponse {
        ChatResponse {
            choices: vec![Choice {
                message,
                finish_reason: None,
            }],
            usage: None,
        }
    }

    fn text_response(text: &str) -> ChatResponse {
        response(Message::assistant(text))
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
        Agent::new(
            provider,
            "test-model".to_string(),
            "system".to_string(),
            tools,
            max_iterations,
        )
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

        let result = agent(provider, tools, 4).run("prompt").await.unwrap();

        assert_eq!(result, "done");
        assert_eq!(calls.lock().unwrap().len(), 1);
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
}
