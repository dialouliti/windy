// TODO: снять allow, когда gateway будет подключён к агентскому циклу.
#![allow(dead_code, unused_imports)]

mod error;
mod openai;
mod provider;
mod select;
mod types;

pub use error::GatewayError;
pub use openai::{OpenAiConfig, OpenAiProvider};
pub use provider::Provider;
pub use select::provider_from_env;
pub use types::{ChatRequest, ChatResponse, Choice, Message, Role, Usage};
