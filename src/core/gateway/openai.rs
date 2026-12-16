use std::{collections::VecDeque, time::Duration};

use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde::Serialize;

use crate::core::gateway::error::GatewayError;
use crate::core::gateway::provider::{ChatStream, Provider};
use crate::core::gateway::types::{ChatChunk, ChatRequest};

#[derive(Debug, Clone)]
pub struct OpenAiConfig {
    pub api_key: Option<String>,
    pub base_url: String,
    pub model: String,
    pub request_timeout: Duration,
}

pub struct OpenAiProvider {
    client: reqwest::Client,
    config: OpenAiConfig,
}

impl OpenAiProvider {
    pub fn new(config: OpenAiConfig) -> Result<Self, GatewayError> {
        let mut headers = HeaderMap::new();
        if let Some(api_key) = &config.api_key {
            let mut auth = HeaderValue::from_str(&format!("Bearer {api_key}"))
                .map_err(|_| GatewayError::MissingApiKey("OPENAI_API_KEY".to_string()))?;
            auth.set_sensitive(true);
            headers.insert(AUTHORIZATION, auth);
        }

        let client = reqwest::Client::builder()
            .default_headers(headers)
            .timeout(config.request_timeout)
            .build()?;

        Ok(Self { client, config })
    }

    pub fn model(&self) -> &str {
        &self.config.model
    }
}

#[derive(Serialize)]
struct StreamRequest<'a> {
    #[serde(flatten)]
    request: &'a ChatRequest,
    stream: bool,
}

impl Provider for OpenAiProvider {
    async fn chat_stream(&self, request: &ChatRequest) -> Result<ChatStream, GatewayError> {
        let url = format!("{}/chat/completions", self.config.base_url);
        let response = self
            .client
            .post(url)
            .json(&StreamRequest {
                request,
                stream: true,
            })
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(GatewayError::Api {
                status: status.as_u16(),
                body,
            });
        }

        let stream = futures_util::stream::try_unfold(
            SseState {
                response,
                decoder: SseDecoder::default(),
            },
            |mut state| async move {
                loop {
                    if let Some(chunk) = state.decoder.chunks.pop_front() {
                        return Ok(Some((chunk, state)));
                    }
                    if state.decoder.done {
                        return Ok(None);
                    }
                    match state.response.chunk().await? {
                        Some(bytes) => state.decoder.push(&bytes)?,
                        None => state.decoder.finish()?,
                    }
                }
            },
        );
        Ok(Box::pin(stream))
    }
}

struct SseState {
    response: reqwest::Response,
    decoder: SseDecoder,
}

#[derive(Default)]
struct SseDecoder {
    buffer: Vec<u8>,
    data: Vec<String>,
    chunks: VecDeque<ChatChunk>,
    done: bool,
}

impl SseDecoder {
    fn push(&mut self, bytes: &[u8]) -> Result<(), GatewayError> {
        if self.done {
            return Ok(());
        }
        self.buffer.extend_from_slice(bytes);
        while let Some(newline) = self.buffer.iter().position(|byte| *byte == b'\n') {
            let line = self.buffer.drain(..=newline).collect::<Vec<_>>();
            self.process_line(&line[..line.len() - 1])?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), GatewayError> {
        if self.done {
            return Ok(());
        }
        if !self.buffer.is_empty() {
            let line = std::mem::take(&mut self.buffer);
            self.process_line(&line)?;
        }
        self.dispatch_data()?;
        self.done = true;
        Ok(())
    }

    fn process_line(&mut self, line: &[u8]) -> Result<(), GatewayError> {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if self.done {
            return Ok(());
        }
        if line.is_empty() {
            return self.dispatch_data();
        }
        if line.starts_with(b":") {
            return Ok(());
        }
        let line = std::str::from_utf8(line)
            .map_err(|error| GatewayError::InvalidStream(error.to_string()))?;
        if line == "data" {
            self.data.push(String::new());
        } else if let Some(value) = line.strip_prefix("data:") {
            self.data
                .push(value.strip_prefix(' ').unwrap_or(value).to_string());
        }
        Ok(())
    }

    fn dispatch_data(&mut self) -> Result<(), GatewayError> {
        if self.data.is_empty() {
            return Ok(());
        }
        let data = self.data.join("\n");
        self.data.clear();
        if data == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        self.chunks.push_back(serde_json::from_str(&data)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn sse(chunk: Value) -> String {
        format!("data: {}\n\n", serde_json::to_string(&chunk).unwrap())
    }

    fn text_chunk(text: &str) -> Value {
        json!({
            "choices": [{
                "delta": {"content": text},
                "finish_reason": null
            }]
        })
    }

    #[test]
    fn stream_request_enables_streaming() {
        let request = ChatRequest {
            model: "test-model".to_string(),
            messages: vec![],
            temperature: None,
            tools: vec![],
        };

        assert_eq!(
            serde_json::to_value(StreamRequest {
                request: &request,
                stream: true,
            })
            .unwrap(),
            json!({"model": "test-model", "messages": [], "stream": true})
        );
    }

    #[test]
    fn decodes_events_across_every_possible_byte_boundary() {
        let body = format!(
            "{}{}data: [DONE]\n\n",
            sse(text_chunk("hel")),
            sse(text_chunk("lo"))
        );

        for split in 0..=body.len() {
            let mut decoder = SseDecoder::default();
            decoder.push(&body.as_bytes()[..split]).unwrap();
            decoder.push(&body.as_bytes()[split..]).unwrap();
            decoder.finish().unwrap();

            let chunks = decoder.chunks.into_iter().collect::<Vec<_>>();
            assert_eq!(chunks.len(), 2, "split at {split}");
            assert_eq!(chunks[0].text(), Some("hel"));
            assert_eq!(chunks[1].text(), Some("lo"));
        }
    }

    #[test]
    fn decodes_crlf_comments_and_event_without_trailing_blank_line() {
        let body = format!(
            ": keepalive\r\n\r\n{}data: [DONE]\r\n\r\n",
            sse(text_chunk("hello")).replace('\n', "\r\n")
        );
        let mut decoder = SseDecoder::default();
        decoder.push(body.as_bytes()).unwrap();
        decoder.finish().unwrap();
        assert_eq!(decoder.chunks[0].text(), Some("hello"));

        let mut decoder = SseDecoder::default();
        decoder
            .push(sse(text_chunk("eof")).trim_end().as_bytes())
            .unwrap();
        decoder.finish().unwrap();
        assert_eq!(decoder.chunks[0].text(), Some("eof"));
    }

    #[test]
    fn rejects_invalid_json_data() {
        let mut decoder = SseDecoder::default();
        let error = decoder.push(b"data: not-json\n\n").unwrap_err();
        assert!(matches!(error, GatewayError::Serde(_)));
    }
}
