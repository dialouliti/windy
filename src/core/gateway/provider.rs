use std::future::Future;

use crate::core::gateway::error::GatewayError;
use crate::core::gateway::types::{ChatRequest, ChatResponse};

pub trait Provider {
    fn chat(
        &self,
        request: &ChatRequest,
    ) -> impl Future<Output = Result<ChatResponse, GatewayError>> + Send;
}
