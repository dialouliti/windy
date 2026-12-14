// Smoke-проверка gateway: включает весь core, но использует только gateway.
#![allow(dead_code)]

#[path = "../src/core/mod.rs"]
mod core;

use crate::core::gateway::{ChatRequest, Message, Provider, provider_from_env};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let provider = provider_from_env().expect("provider");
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
