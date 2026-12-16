mod error;
mod openai;
mod provider;
mod types;

pub use error::GatewayError;
#[allow(unused_imports)] // публичная поверхность gateway, задействуется при подключении tools
pub use openai::{OpenAiConfig, OpenAiProvider};
#[allow(unused_imports)]
pub use provider::{ChatStream, Provider};
pub(crate) use types::ChatResponseBuilder;
#[allow(unused_imports)]
// часть типов используется извне crate только в примерах и будущих tools
pub use types::{
    ChatChunk, ChatRequest, ChatResponse, Choice, FunctionCall, FunctionCallDelta, Message,
    MessageDelta, Role, StreamChoice, ToolCall, ToolCallDelta, ToolCallKind, Usage,
};
