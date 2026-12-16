use thiserror::Error;

use crate::core::gateway::{Message, Role};
use crate::tools::{ToolResult, ToolSpec};

const MESSAGE_FRAMING_TOKENS: usize = 4;
const REPLY_PRIMING_TOKENS: usize = 3;
const TRUNCATION_MARKER: &str = "\n...[tool output truncated]...\n";

pub const DEFAULT_OPENAI_CONTEXT_BUDGET: ContextBudget = ContextBudget {
    max_tokens: 32_768,
    reserved_output_tokens: 4_096,
    max_tool_result_tokens: 4_096,
};
pub const DEFAULT_APFEL_CONTEXT_BUDGET: ContextBudget = ContextBudget {
    max_tokens: 4_096,
    reserved_output_tokens: 1_024,
    max_tool_result_tokens: 1_024,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    pub max_tokens: usize,
    pub reserved_output_tokens: usize,
    pub max_tool_result_tokens: usize,
}

impl ContextBudget {
    fn available_input_tokens(self) -> usize {
        self.max_tokens.saturating_sub(self.reserved_output_tokens)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenCounter {
    OpenAi { model: String },
    Heuristic,
}

impl TokenCounter {
    pub fn openai(model: impl Into<String>) -> Self {
        Self::OpenAi {
            model: model.into(),
        }
    }

    pub fn heuristic() -> Self {
        Self::Heuristic
    }

    fn count(&self, text: &str) -> usize {
        match self {
            Self::OpenAi { model } => tiktoken_rs::bpe_for_model(model)
                .map(|bpe| bpe.encode_ordinary(text).len())
                .unwrap_or_else(|_| heuristic_count(text)),
            Self::Heuristic => heuristic_count(text),
        }
    }

    fn message_tokens(&self, message: &Message) -> usize {
        MESSAGE_FRAMING_TOKENS
            + self
                .count(&serde_json::to_string(message).expect("serializing a message cannot fail"))
    }

    #[cfg(test)]
    pub(crate) fn request_tokens(&self, messages: &[Message], tools: &[ToolSpec]) -> usize {
        let mut tokens = messages
            .iter()
            .map(|message| self.message_tokens(message))
            .sum::<usize>()
            + REPLY_PRIMING_TOKENS;
        if !tools.is_empty() {
            tokens += self
                .count(&serde_json::to_string(tools).expect("serializing tool specs cannot fail"));
        }
        tokens
    }
}

fn heuristic_count(text: &str) -> usize {
    text.chars().count().div_ceil(3)
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ContextError {
    #[error(
        "context budget exceeded: mandatory messages and tools require {required} tokens, but only {available} are available"
    )]
    BudgetExceeded { required: usize, available: usize },
}

pub struct History {
    system_prompt: String,
    messages: Vec<Message>,
    budget: ContextBudget,
    counter: TokenCounter,
}

impl History {
    pub fn new(
        system_prompt: impl Into<String>,
        budget: ContextBudget,
        counter: TokenCounter,
    ) -> Self {
        Self {
            system_prompt: system_prompt.into(),
            messages: Vec::new(),
            budget,
            counter,
        }
    }

    pub fn push_user(&mut self, content: impl Into<String>) {
        self.messages.push(Message::user(content));
    }

    pub fn push_assistant(&mut self, content: impl Into<String>) {
        self.messages.push(Message::assistant(content));
    }

    pub fn push_assistant_message(&mut self, message: Message) {
        self.messages.push(message);
    }

    pub fn push_tool(&mut self, tool_call_id: impl Into<String>, content: impl Into<String>) {
        self.messages.push(Message::tool(tool_call_id, content));
    }

    pub fn request_messages(&self, tools: &[ToolSpec]) -> Result<Vec<Message>, ContextError> {
        let available = self.budget.available_input_tokens();
        let messages = self
            .messages
            .iter()
            .cloned()
            .map(|message| self.limit_tool_result(message))
            .collect::<Vec<_>>();
        let mut units = message_units(&messages);
        for unit in &mut units {
            unit.tokens = messages[unit.start..unit.end]
                .iter()
                .map(|message| self.message_tokens(message))
                .sum();
        }
        let mut selected = vec![false; units.len()];

        if let Some(index) = self
            .messages
            .iter()
            .rposition(|message| message.role == Role::User)
        {
            let unit = units
                .iter()
                .position(|unit| unit.start <= index && index < unit.end)
                .expect("every message belongs to a unit");
            selected[unit] = true;
        }
        if !units.is_empty() {
            selected[units.len() - 1] = true;
        }

        let required = self.view_tokens(&units, &selected, tools);
        if required > available {
            return Err(ContextError::BudgetExceeded {
                required,
                available,
            });
        }

        for index in (0..units.len()).rev() {
            if selected[index] {
                continue;
            }
            selected[index] = true;
            if self.view_tokens(&units, &selected, tools) > available {
                selected[index] = false;
            }
        }

        let mut result = Vec::with_capacity(self.messages.len() + 1);
        result.push(Message::system(self.system_prompt.clone()));
        for (unit, is_selected) in units.iter().zip(selected) {
            if is_selected {
                result.extend(messages[unit.start..unit.end].iter().cloned());
            }
        }
        Ok(result)
    }

    fn view_tokens(&self, units: &[MessageUnit], selected: &[bool], tools: &[ToolSpec]) -> usize {
        let mut tokens = self.message_tokens(&Message::system(self.system_prompt.clone()));
        tokens += REPLY_PRIMING_TOKENS;
        for (unit, is_selected) in units.iter().zip(selected) {
            if *is_selected {
                tokens += unit.tokens;
            }
        }
        if !tools.is_empty() {
            tokens += self
                .counter
                .count(&serde_json::to_string(tools).expect("serializing tool specs cannot fail"));
        }
        tokens
    }

    fn message_tokens(&self, message: &Message) -> usize {
        self.counter.message_tokens(message)
    }

    fn limit_tool_result(&self, mut message: Message) -> Message {
        if message.role != Role::Tool {
            return message;
        }
        let Some(content) = message.content.as_deref() else {
            return message;
        };
        let Ok(mut result) = serde_json::from_str::<ToolResult>(content) else {
            return message;
        };
        result.content = truncate_to_tokens(
            &result.content,
            self.budget.max_tool_result_tokens,
            &self.counter,
        );
        message.content =
            Some(serde_json::to_string(&result).expect("serializing a tool result cannot fail"));
        message
    }
}

#[derive(Debug)]
struct MessageUnit {
    start: usize,
    end: usize,
    tokens: usize,
}

fn message_units(messages: &[Message]) -> Vec<MessageUnit> {
    let mut units = Vec::new();
    let mut index = 0;
    while index < messages.len() {
        let mut end = index + 1;
        if messages[index].role == Role::Assistant
            && messages[index]
                .tool_calls
                .as_ref()
                .is_some_and(|calls| !calls.is_empty())
        {
            while end < messages.len() && messages[end].role == Role::Tool {
                end += 1;
            }
        }
        units.push(MessageUnit {
            start: index,
            end,
            tokens: 0,
        });
        index = end;
    }
    units
}

fn truncate_to_tokens(text: &str, max_tokens: usize, counter: &TokenCounter) -> String {
    if counter.count(text) <= max_tokens {
        return text.to_string();
    }
    if max_tokens == 0 {
        return String::new();
    }

    let marker_tokens = counter.count(TRUNCATION_MARKER);
    if marker_tokens >= max_tokens {
        return prefix_within_budget(text, max_tokens, counter);
    }

    let char_count = text.chars().count();
    let mut low = 0;
    let mut high = char_count;
    while low < high {
        let retained = (low + high).div_ceil(2);
        let candidate = join_head_and_tail(text, retained);
        if counter.count(&candidate) <= max_tokens {
            low = retained;
        } else {
            high = retained - 1;
        }
    }
    join_head_and_tail(text, low)
}

fn join_head_and_tail(text: &str, retained_chars: usize) -> String {
    let head_chars = retained_chars / 2;
    let tail_chars = retained_chars - head_chars;
    let head_end = char_boundary(text, head_chars, false);
    let tail_start = char_boundary(text, tail_chars, true);
    let mut result =
        String::with_capacity(head_end + text.len() - tail_start + TRUNCATION_MARKER.len());
    result.push_str(&text[..head_end]);
    result.push_str(TRUNCATION_MARKER);
    result.push_str(&text[tail_start..]);
    result
}

fn prefix_within_budget(text: &str, max_tokens: usize, counter: &TokenCounter) -> String {
    let mut low = 0;
    let mut high = text.chars().count();
    while low < high {
        let retained = (low + high).div_ceil(2);
        let end = char_boundary(text, retained, false);
        if counter.count(&text[..end]) <= max_tokens {
            low = retained;
        } else {
            high = retained - 1;
        }
    }
    text[..char_boundary(text, low, false)].to_string()
}

fn char_boundary(text: &str, count: usize, from_end: bool) -> usize {
    if from_end {
        if count == 0 {
            return text.len();
        }
        text.char_indices()
            .rev()
            .nth(count.saturating_sub(1))
            .map(|(index, _)| index)
            .unwrap_or(0)
    } else {
        text.char_indices()
            .nth(count)
            .map(|(index, _)| index)
            .unwrap_or(text.len())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::core::gateway::{FunctionCall, ToolCall, ToolCallKind};

    fn budget(
        max_tokens: usize,
        reserved_output_tokens: usize,
        tool_tokens: usize,
    ) -> ContextBudget {
        ContextBudget {
            max_tokens,
            reserved_output_tokens,
            max_tool_result_tokens: tool_tokens,
        }
    }

    fn history(max_tokens: usize, reserved_output_tokens: usize, tool_tokens: usize) -> History {
        History::new(
            "system",
            budget(max_tokens, reserved_output_tokens, tool_tokens),
            TokenCounter::heuristic(),
        )
    }

    fn call_message(id: &str, arguments: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: None,
            tool_calls: Some(vec![ToolCall {
                id: id.to_string(),
                kind: ToolCallKind::Function,
                function: FunctionCall {
                    name: "read".to_string(),
                    arguments: arguments.to_string(),
                },
            }]),
            tool_call_id: None,
        }
    }

    fn tool_message(id: &str, content: &str) -> Message {
        Message::tool(
            id,
            serde_json::to_string(&ToolResult::success(content)).unwrap(),
        )
    }

    #[test]
    fn openai_counter_uses_model_tokenizer_and_falls_back_for_unknown_models() {
        assert_eq!(TokenCounter::openai("gpt-4o-mini").count("hello"), 1);

        let text = "hello, мир";
        assert_eq!(
            TokenCounter::openai("custom-compatible-model").count(text),
            TokenCounter::heuristic().count(text)
        );
    }

    #[test]
    fn counts_tool_calls_and_tool_schemas() {
        let mut history = history(10_000, 1_000, 100);
        history.push_user("use a tool");
        let messages = [Message::user("use a tool")];
        let without_calls = history.message_tokens(&messages[0]);
        let with_calls = history.message_tokens(&call_message("call-1", "{\"path\":\"a.rs\"}"));
        assert!(with_calls > without_calls);

        let without_tools = history.request_messages(&[]).unwrap();
        let tools = vec![ToolSpec::function(
            "read",
            "Read a file",
            json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        )];
        assert!(history.view_tokens(&[], &[], &tools) > history.view_tokens(&[], &[], &[]));
        assert_eq!(without_tools[0].role, Role::System);
    }

    #[test]
    fn truncates_tool_result_content_without_losing_valid_json_or_history() {
        let original = format!("{}конец{}", "begin-".repeat(100), "-🙂".repeat(20));
        let mut history = history(10_000, 1_000, 30);
        history.push_user("read");
        history.push_assistant_message(call_message("call-1", "{}"));
        history.push_tool(
            "call-1",
            serde_json::to_string(&ToolResult::error(original.clone())).unwrap(),
        );

        let messages = history.request_messages(&[]).unwrap();
        let result: ToolResult =
            serde_json::from_str(messages[3].content.as_deref().unwrap()).unwrap();
        assert!(result.is_error);
        assert!(result.content.contains(TRUNCATION_MARKER));
        assert!(result.content.starts_with("begin-"));
        assert!(result.content.ends_with("🙂"));
        assert!(TokenCounter::heuristic().count(&result.content) <= 30);
        assert!(
            history.messages[2]
                .content
                .as_deref()
                .unwrap()
                .contains(&original)
        );
    }

    #[test]
    fn drops_oldest_messages_and_preserves_system_and_last_user() {
        let mut history = history(70, 10, 20);
        history.push_assistant(format!("old {}", "x".repeat(200)));
        history.push_user("keep this request");
        history.push_assistant("recent");

        let messages = history.request_messages(&[]).unwrap();
        assert_eq!(messages[0], Message::system("system"));
        assert!(messages.contains(&Message::user("keep this request")));
        assert!(messages.contains(&Message::assistant("recent")));
        assert!(!messages.iter().any(|message| {
            message
                .content
                .as_deref()
                .is_some_and(|content| content.starts_with("old "))
        }));
    }

    #[test]
    fn never_splits_assistant_tool_call_group() {
        let mut history = history(100, 10, 20);
        history.push_user("current request");
        history.push_assistant_message(call_message("old-call", &"x".repeat(600)));
        history.push_tool(
            "old-call",
            serde_json::to_string(&ToolResult::success("old result")).unwrap(),
        );
        history.push_assistant("recent");

        let messages = history.request_messages(&[]).unwrap();
        assert_eq!(messages[0].role, Role::System);
        assert!(messages.contains(&Message::user("current request")));
        assert!(messages.contains(&Message::assistant("recent")));
        assert!(!messages.iter().any(|message| message.role == Role::Tool));
        assert!(!messages.iter().any(|message| {
            message
                .tool_calls
                .as_ref()
                .is_some_and(|calls| calls[0].id == "old-call")
        }));
    }

    #[test]
    fn rejects_mandatory_messages_that_cannot_fit() {
        let mut history = history(30, 20, 5);
        history.push_user("a request that is much too large for the available input budget");

        let error = history.request_messages(&[]).unwrap_err();
        assert!(matches!(
            error,
            ContextError::BudgetExceeded { required, available: 10 } if required > 10
        ));
    }

    #[test]
    fn very_small_tool_budget_still_returns_bounded_unicode() {
        let mut history = history(10_000, 100, 1);
        history.push_user("read");
        history.push_tool("call-1", tool_message("call-1", "🙂🙂🙂").content.unwrap());

        let messages = history.request_messages(&[]).unwrap();
        let result: ToolResult =
            serde_json::from_str(messages[2].content.as_deref().unwrap()).unwrap();
        assert!(TokenCounter::heuristic().count(&result.content) <= 1);
    }
}
