// Smoke-проверка текстового ответа и tool calls через OpenAI-совместимый gateway.
#![allow(dead_code)]

#[path = "../src/core/mod.rs"]
mod core;
#[path = "../src/tools/mod.rs"]
mod tools;

use std::time::Duration;

use serde_json::json;

use crate::core::gateway::{ChatRequest, Message, OpenAiConfig, OpenAiProvider, Provider};
use crate::tools::ToolSpec;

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
        tools: vec![],
    };
    let response = provider.chat(&request).await.expect("chat");
    println!("model: {}", provider.model());
    println!("text: {}", response.text().unwrap_or("<empty>"));
    println!("usage: {:?}", response.usage);

    let request = ChatRequest {
        model: provider.model().to_string(),
        messages: vec![Message::user(
            "Вызови функцию echo с аргументом text=привет. Не отвечай текстом.",
        )],
        temperature: None,
        tools: vec![ToolSpec::function(
            "echo",
            "Возвращает переданный текст",
            json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"],
                "additionalProperties": false
            }),
        )],
    };
    let response = provider.chat(&request).await.expect("tool chat");
    let tool_calls = response.choices[0]
        .message
        .tool_calls
        .as_ref()
        .expect("model did not request a tool call");
    println!("tool_calls: {tool_calls:?}");
    println!("usage: {:?}", response.usage);
}
