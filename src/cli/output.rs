use std::io::{self, Write};

use clap::ValueEnum;
use thiserror::Error;
use tokio::sync::broadcast::{Receiver, error::RecvError, error::TryRecvError};

use crate::core::{
    agent::AgentError,
    events::{AgentEvent, AgentEventKind, EventBus},
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Text,
    Jsonl,
}

#[derive(Debug, Error)]
pub enum OutputError {
    #[error("failed to write stdout: {0}")]
    Io(#[from] io::Error),
    #[error("failed to serialize agent event: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("event output lagged and lost {0} events; increase events.buffer_size")]
    Lagged(u64),
    #[error("event stream closed before the agent finished")]
    Closed,
}

pub struct Output<W: Write> {
    format: OutputFormat,
    stream: bool,
    writer: W,
    receiver: Option<Receiver<AgentEvent>>,
    text_open: bool,
}

impl<W: Write> Output<W> {
    pub fn new(format: OutputFormat, stream: bool, writer: W, events: &EventBus) -> Self {
        let receiver = (stream || format == OutputFormat::Jsonl).then(|| events.subscribe());
        Self {
            format,
            stream,
            writer,
            receiver,
            text_open: false,
        }
    }

    pub async fn run<F>(&mut self, agent: F) -> Result<Result<String, AgentError>, OutputError>
    where
        F: std::future::Future<Output = Result<String, AgentError>>,
    {
        let Some(mut receiver) = self.receiver.take() else {
            let result = agent.await;
            self.finish(&result)?;
            return Ok(result);
        };

        let mut agent = Box::pin(agent);
        let result = loop {
            tokio::select! {
                result = &mut agent => break result,
                received = receiver.recv() => {
                    match received {
                        Ok(event) => self.write_event(&event)?,
                        Err(RecvError::Lagged(skipped)) => {
                            return Err(OutputError::Lagged(skipped));
                        }
                        Err(RecvError::Closed) => return Err(OutputError::Closed),
                    }
                }
            }
        };

        loop {
            match receiver.try_recv() {
                Ok(event) => self.write_event(&event)?,
                Err(TryRecvError::Lagged(skipped)) => {
                    return Err(OutputError::Lagged(skipped));
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        self.finish(&result)?;
        Ok(result)
    }

    fn write_event(&mut self, event: &AgentEvent) -> Result<(), OutputError> {
        if self.format == OutputFormat::Jsonl {
            serde_json::to_writer(&mut self.writer, event)?;
            self.writer.write_all(b"\n")?;
            self.writer.flush()?;
            return Ok(());
        }

        match &event.kind {
            AgentEventKind::ResponseDelta { text } => {
                self.writer.write_all(text.as_bytes())?;
                self.writer.flush()?;
                self.text_open = true;
            }
            AgentEventKind::ModelResponseCompleted { .. } | AgentEventKind::AgentFailed { .. } => {
                self.close_text_line()?;
            }
            _ => {}
        }
        Ok(())
    }

    fn close_text_line(&mut self) -> Result<(), io::Error> {
        if self.text_open {
            self.writer.write_all(b"\n")?;
            self.writer.flush()?;
            self.text_open = false;
        }
        Ok(())
    }

    fn finish(&mut self, result: &Result<String, AgentError>) -> Result<(), OutputError> {
        if self.format == OutputFormat::Text
            && !self.stream
            && let Ok(text) = result
        {
            self.writer.write_all(text.as_bytes())?;
            self.writer.write_all(b"\n")?;
        }
        self.close_text_line()?;
        self.writer.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{
        events::{AgentId, SessionId},
        gateway::Message,
    };

    fn event(sequence: u64, kind: AgentEventKind) -> AgentEvent {
        AgentEvent::new(
            AgentId::from("agent-1"),
            SessionId::from("session-1"),
            sequence,
            kind,
        )
    }

    #[tokio::test]
    async fn final_text_is_written_once() {
        let events = EventBus::new();
        let mut output = Output::new(OutputFormat::Text, false, Vec::new(), &events);

        let result = output.run(async { Ok("answer".to_string()) }).await;

        assert_eq!(result.unwrap().unwrap(), "answer");
        assert_eq!(output.writer, b"answer\n");
    }

    #[tokio::test]
    async fn stream_separates_model_messages_without_repeating_response() {
        let events = EventBus::new();
        let mut output = Output::new(OutputFormat::Text, true, Vec::new(), &events);
        events.publish(event(
            1,
            AgentEventKind::ResponseDelta {
                text: "Working".to_string(),
            },
        ));
        events.publish(event(
            2,
            AgentEventKind::ModelResponseCompleted {
                message: Message::assistant("Working"),
                usage: None,
            },
        ));
        events.publish(event(
            3,
            AgentEventKind::ResponseDelta {
                text: "done".to_string(),
            },
        ));
        events.publish(event(
            4,
            AgentEventKind::ModelResponseCompleted {
                message: Message::assistant("done"),
                usage: None,
            },
        ));
        events.publish(event(
            5,
            AgentEventKind::AgentCompleted {
                response: "done".to_string(),
            },
        ));

        output
            .run(async { Ok("done".to_string()) })
            .await
            .unwrap()
            .unwrap();

        assert_eq!(output.writer, b"Working\ndone\n");
    }

    #[tokio::test]
    async fn jsonl_writes_each_event_as_a_complete_line() {
        let events = EventBus::new();
        let mut output = Output::new(OutputFormat::Jsonl, false, Vec::new(), &events);
        events.publish(event(1, AgentEventKind::AgentStarted));
        events.publish(event(
            2,
            AgentEventKind::AgentCompleted {
                response: "done".to_string(),
            },
        ));

        output
            .run(async { Ok("done".to_string()) })
            .await
            .unwrap()
            .unwrap();

        let text = String::from_utf8(output.writer).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        let second: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(first["type"], "agent_started");
        assert_eq!(first["sequence"], 1);
        assert_eq!(second["type"], "agent_completed");
        assert_eq!(second["data"]["response"], "done");
        assert!(text.ends_with('\n'));
    }

    #[tokio::test]
    async fn reports_lagged_event_output() {
        let events = EventBus::with_capacity(1).unwrap();
        let mut output = Output::new(OutputFormat::Jsonl, false, Vec::new(), &events);
        events.publish(event(1, AgentEventKind::AgentStarted));
        events.publish(event(2, AgentEventKind::AgentStarted));

        let error = output
            .run(async { Ok("done".to_string()) })
            .await
            .unwrap_err();

        assert!(matches!(error, OutputError::Lagged(1)));
    }
}
