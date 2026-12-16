mod error;
mod openai;
mod provider;
mod types;

pub use error::GatewayError;
#[allow(unused_imports)] // публичная поверхность gateway, задействуется при подключении tools
pub use openai::{OpenAiConfig, OpenAiProvider};
pub use provider::Provider;
#[allow(unused_imports)]
// часть типов используется извне crate только в примерах и будущих tools
pub use types::{
    ChatRequest, ChatResponse, Choice, FunctionCall, Message, Role, ToolCall, ToolCallKind, Usage,
};
