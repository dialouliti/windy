// Smoke-проверка gateway: включает весь core, но использует только gateway.
#![allow(dead_code)]

#[path = "../src/core/mod.rs"]
mod core;

use std::time::Duration;

use crate::core::gateway::{ChatRequest, Message, OpenAiConfig, OpenAiProvider, Provider};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let provider = OpenAiProvider::new(OpenAiConfig {
        api_key: None,
        base_url: "http://127.0.0.1:11434/v1".to_string(),
        model: "apple-foundationmodel".to_string(),
        request_timeout: Duration::from_secs(120),
    })
    .expect("provider");
    let request = ChatRequest {
        model: provider.model().to_string(),
        messages: vec![Message::user("Ответь одним словом: работает?")],
        temperature: None,
    };
    let response = provider.chat(&request).await.expect("chat");
    println!("model: {}", provider.model());
    println!("text: {}", response.text().unwrap_or("<empty>"));
    println!("usage: {:?}", response.usage);
}
