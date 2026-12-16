use std::{future::Future, pin::Pin};

use futures_util::{Stream, StreamExt};

use crate::core::gateway::error::GatewayError;
use crate::core::gateway::types::{ChatChunk, ChatRequest, ChatResponse, ChatResponseBuilder};

pub type ChatStream = Pin<Box<dyn Stream<Item = Result<ChatChunk, GatewayError>> + Send>>;

pub trait Provider: Sync {
    fn chat_stream(
        &self,
        request: &ChatRequest,
    ) -> impl Future<Output = Result<ChatStream, GatewayError>> + Send;

    #[allow(dead_code)] // используется smoke-примером
    fn chat(
        &self,
        request: &ChatRequest,
    ) -> impl Future<Output = Result<ChatResponse, GatewayError>> + Send {
        async move {
            let mut stream = self.chat_stream(request).await?;
            let mut response = ChatResponseBuilder::default();
            while let Some(chunk) = stream.next().await {
                response.push(chunk?);
            }
            Ok(response.finish())
        }
    }
}
