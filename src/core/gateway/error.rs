use thiserror::Error;

#[derive(Debug, Error)]
pub enum GatewayError {
    #[error("missing API key: set {0}")]
    MissingApiKey(String),
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("provider returned status {status}: {body}")]
    Api { status: u16, body: String },
    #[error("failed to parse provider response: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("invalid provider stream: {0}")]
    InvalidStream(String),
}
