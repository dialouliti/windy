use crate::core::gateway::error::GatewayError;
use crate::core::gateway::openai::{OpenAiConfig, OpenAiProvider};

const PROVIDER_ENV: &str = "WINDY_PROVIDER";

/// Провайдер выбирается переменной окружения `WINDY_PROVIDER` (`openai` | `apfel`),
/// по умолчанию — `openai`.
pub fn provider_from_env() -> Result<OpenAiProvider, GatewayError> {
    let config = match std::env::var(PROVIDER_ENV).as_deref() {
        Ok("apfel") => OpenAiConfig::apfel(),
        Ok("openai") | Err(_) => OpenAiConfig::from_env()?,
        Ok(other) => return Err(GatewayError::UnknownProvider(other.to_string())),
    };

    OpenAiProvider::new(config)
}
