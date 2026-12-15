use thiserror::Error;

use crate::core::context::History;
use crate::core::gateway::{ChatRequest, GatewayError, Provider};

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("gateway error: {0}")]
    Gateway(#[from] GatewayError),
    #[error("model returned an empty response")]
    EmptyResponse,
    #[error("agent did not finish within {max_iterations} iterations")]
    MaxIterations { max_iterations: usize },
}

pub struct Agent<P: Provider> {
    provider: P,
    model: String,
    history: History,
    max_iterations: usize,
}

impl<P: Provider> Agent<P> {
    pub fn new(provider: P, model: String, system_prompt: String, max_iterations: usize) -> Self {
        Self {
            provider,
            model,
            history: History::new(system_prompt),
            max_iterations,
        }
    }

    pub async fn run(&mut self, prompt: &str) -> Result<String, AgentError> {
        self.history.push_user(prompt);

        // Цикл пока всегда завершается на первой итерации; повторы появятся
        // с подключением tools (модель запросила вызов → продолжаем).
        #[allow(clippy::never_loop)]
        for _ in 0..self.max_iterations {
            let request = ChatRequest {
                model: self.model.clone(),
                messages: self.history.messages(),
                temperature: None,
            };
            let response = self.provider.chat(&request).await?;

            // Пока инструментов нет, любой ответ с текстом завершает цикл.
            // Ветвление по tool_calls появится здесь при подключении tools.
            let text = response.text().ok_or(AgentError::EmptyResponse)?;
            self.history.push_assistant(text);
            return Ok(text.to_string());
        }

        Err(AgentError::MaxIterations {
            max_iterations: self.max_iterations,
        })
    }
}
