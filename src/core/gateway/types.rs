use serde::{Deserialize, Serialize};

use crate::tools::ToolSpec;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self::text(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::text(Role::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::text(Role::Assistant, content)
    }

    pub fn tool(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
        }
    }

    fn text(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: ToolCallKind,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolCallKind {
    Function,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ChatChunk {
    #[serde(default)]
    pub choices: Vec<StreamChoice>,
    #[serde(default)]
    pub usage: Option<Usage>,
}

impl ChatChunk {
    pub fn text(&self) -> Option<&str> {
        self.choices
            .first()
            .and_then(|choice| choice.delta.content.as_deref())
            .filter(|text| !text.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StreamChoice {
    pub delta: MessageDelta,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MessageDelta {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ToolCallDelta {
    pub index: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: Option<ToolCallKind>,
    #[serde(default)]
    pub function: Option<FunctionCallDelta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FunctionCallDelta {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatResponse {
    pub choices: Vec<Choice>,
    #[allow(dead_code)] // понадобится для бюджета токенов в контекст-менеджере
    pub usage: Option<Usage>,
}

impl ChatResponse {
    #[allow(dead_code)] // используется smoke-примером
    pub fn text(&self) -> Option<&str> {
        self.choices
            .first()
            .and_then(|choice| choice.message.content.as_deref())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Choice {
    pub message: Message,
    #[allow(dead_code)]
    pub finish_reason: Option<String>,
}

#[derive(Default)]
pub(crate) struct ChatResponseBuilder {
    content: String,
    has_content: bool,
    has_choice: bool,
    tool_calls: std::collections::BTreeMap<usize, ToolCallBuilder>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
}

impl ChatResponseBuilder {
    pub(crate) fn push(&mut self, chunk: ChatChunk) {
        if chunk.usage.is_some() {
            self.usage = chunk.usage;
        }
        let Some(choice) = chunk.choices.into_iter().next() else {
            return;
        };
        self.has_choice = true;
        if let Some(content) = choice.delta.content {
            self.has_content = true;
            self.content.push_str(&content);
        }
        if let Some(tool_calls) = choice.delta.tool_calls {
            for call in tool_calls {
                self.tool_calls.entry(call.index).or_default().push(call);
            }
        }
        if choice.finish_reason.is_some() {
            self.finish_reason = choice.finish_reason;
        }
    }

    pub(crate) fn finish(self) -> ChatResponse {
        let choices = if self.has_choice {
            let message = Message {
                role: Role::Assistant,
                content: self.has_content.then_some(self.content),
                tool_calls: (!self.tool_calls.is_empty()).then(|| {
                    self.tool_calls
                        .into_values()
                        .map(ToolCallBuilder::finish)
                        .collect()
                }),
                tool_call_id: None,
            };
            vec![Choice {
                message,
                finish_reason: self.finish_reason,
            }]
        } else {
            vec![]
        };
        ChatResponse {
            choices,
            usage: self.usage,
        }
    }
}

#[derive(Default)]
struct ToolCallBuilder {
    id: Option<String>,
    kind: Option<ToolCallKind>,
    name: String,
    arguments: String,
}

impl ToolCallBuilder {
    fn push(&mut self, delta: ToolCallDelta) {
        if self.id.is_none() && delta.id.is_some() {
            self.id = delta.id;
        }
        if delta.kind.is_some() {
            self.kind = delta.kind;
        }
        if let Some(function) = delta.function {
            if let Some(name) = function.name {
                self.name.push_str(&name);
            }
            if let Some(arguments) = function.arguments {
                self.arguments.push_str(&arguments);
            }
        }
    }

    fn finish(self) -> ToolCall {
        ToolCall {
            id: self.id.unwrap_or_default(),
            kind: self.kind.unwrap_or(ToolCallKind::Function),
            function: FunctionCall {
                name: self.name,
                arguments: self.arguments,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn serializes_tool_specs_in_request() {
        let request = ChatRequest {
            model: "test-model".to_string(),
            messages: vec![Message::user("use the tool")],
            temperature: None,
            tools: vec![ToolSpec::function(
                "echo",
                "Echo text",
                json!({
                    "type": "object",
                    "properties": {"text": {"type": "string"}},
                    "required": ["text"]
                }),
            )],
        };

        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "model": "test-model",
                "messages": [{"role": "user", "content": "use the tool"}],
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "echo",
                        "description": "Echo text",
                        "parameters": {
                            "type": "object",
                            "properties": {"text": {"type": "string"}},
                            "required": ["text"]
                        }
                    }
                }]
            })
        );
    }

    #[test]
    fn text_request_omits_tool_fields() {
        let request = ChatRequest {
            model: "test-model".to_string(),
            messages: vec![Message::user("hello")],
            temperature: None,
            tools: vec![],
        };

        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "model": "test-model",
                "messages": [{"role": "user", "content": "hello"}]
            })
        );
    }

    #[test]
    fn deserializes_tool_call_response_with_null_content() {
        let response: ChatResponse = serde_json::from_value(json!({
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call-1",
                        "type": "function",
                        "function": {"name": "echo", "arguments": "{\"text\":\"hi\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }]
        }))
        .unwrap();

        let message = &response.choices[0].message;
        assert_eq!(message.content, None);
        let calls = message.tool_calls.as_ref().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call-1");
        assert_eq!(calls[0].kind, ToolCallKind::Function);
        assert_eq!(calls[0].function.name, "echo");
        assert_eq!(calls[0].function.arguments, "{\"text\":\"hi\"}");
    }

    #[test]
    fn serializes_tool_result_with_call_id() {
        assert_eq!(
            serde_json::to_value(Message::tool("call-1", "tool output")).unwrap(),
            json!({
                "role": "tool",
                "content": "tool output",
                "tool_call_id": "call-1"
            })
        );
    }

    #[test]
    fn builds_text_response_and_preserves_usage_only_chunk() {
        let mut response = ChatResponseBuilder::default();
        for chunk in [
            json!({"choices": [{"delta": {"content": "hel"}, "finish_reason": null}]}),
            json!({"choices": [{"delta": {"content": "lo"}, "finish_reason": "stop"}]}),
            json!({
                "choices": [],
                "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
            }),
        ] {
            response.push(serde_json::from_value(chunk).unwrap());
        }

        let response = response.finish();
        assert_eq!(response.text(), Some("hello"));
        assert_eq!(response.choices[0].finish_reason.as_deref(), Some("stop"));
        assert_eq!(response.usage.unwrap().total_tokens, 5);
    }

    #[test]
    fn builds_streamed_tool_calls_by_index() {
        let mut response = ChatResponseBuilder::default();
        for chunk in [
            json!({"choices": [{"delta": {"tool_calls": [
                {
                    "index": 1,
                    "id": "call-2",
                    "type": "function",
                    "function": {"name": "second", "arguments": "{\"value\":"}
                },
                {
                    "index": 0,
                    "id": "call-1",
                    "type": "function",
                    "function": {"name": "ec", "arguments": "{\"text\":"}
                }
            ]}, "finish_reason": null}]}),
            json!({"choices": [{"delta": {"tool_calls": [
                {"index": 0, "function": {"name": "ho", "arguments": "\"hi\"}"}},
                {"index": 1, "function": {"arguments": "2}"}}
            ]}, "finish_reason": "tool_calls"}]}),
        ] {
            response.push(serde_json::from_value(chunk).unwrap());
        }

        let response = response.finish();
        let calls = response.choices[0].message.tool_calls.as_ref().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id, "call-1");
        assert_eq!(calls[0].function.name, "echo");
        assert_eq!(calls[0].function.arguments, "{\"text\":\"hi\"}");
        assert_eq!(calls[1].id, "call-2");
        assert_eq!(calls[1].function.name, "second");
        assert_eq!(calls[1].function.arguments, "{\"value\":2}");
    }
}
