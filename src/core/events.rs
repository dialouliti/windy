use std::{
    fmt,
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::{
    core::gateway::{Message, ToolCall, Usage},
    tools::ToolResult,
};

pub const DEFAULT_EVENT_BUFFER_SIZE: usize = 256;

macro_rules! id_type {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn generate() -> Self {
                Self(Uuid::new_v4().to_string())
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_string())
            }
        }
    };
}

id_type!(AgentId);
id_type!(SessionId);

#[derive(Debug, Clone)]
pub struct AgentIdentity {
    pub agent_id: AgentId,
    pub session_id: SessionId,
}

impl AgentIdentity {
    pub fn new(agent_id: AgentId, session_id: SessionId) -> Self {
        Self {
            agent_id,
            session_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentEvent {
    pub agent_id: AgentId,
    pub session_id: SessionId,
    pub sequence: u64,
    pub timestamp_ms: u64,
    #[serde(flatten)]
    pub kind: AgentEventKind,
}

impl AgentEvent {
    pub(crate) fn new(
        agent_id: AgentId,
        session_id: SessionId,
        sequence: u64,
        kind: AgentEventKind,
    ) -> Self {
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX);
        Self {
            agent_id,
            session_id,
            sequence,
            timestamp_ms,
            kind,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AgentEventKind {
    AgentStarted,
    IterationStarted {
        iteration: usize,
    },
    ResponseDelta {
        text: String,
    },
    ModelResponseCompleted {
        message: Message,
        usage: Option<Usage>,
    },
    ToolCallStarted {
        call: ToolCall,
    },
    ToolCallFinished {
        call_id: String,
        result: ToolResult,
    },
    AgentCompleted {
        response: String,
    },
    AgentFailed {
        error: String,
    },
}

#[derive(Debug, Error)]
#[error("event buffer size must be greater than zero")]
pub struct EventBusError;

#[derive(Clone)]
pub struct EventBus {
    sender: broadcast::Sender<AgentEvent>,
}

impl EventBus {
    #[allow(dead_code)] // публичный API, используется вне бинарника
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(capacity: usize) -> Result<Self, EventBusError> {
        if capacity == 0 {
            return Err(EventBusError);
        }
        let (sender, _) = broadcast::channel(capacity);
        Ok(Self { sender })
    }

    #[allow(dead_code)] // публичный API подписки
    pub fn subscribe(&self) -> broadcast::Receiver<AgentEvent> {
        self.sender.subscribe()
    }

    pub(crate) fn publish(&self, event: AgentEvent) {
        let _ = self.sender.send(event);
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_EVENT_BUFFER_SIZE).expect("default event buffer is non-zero")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::broadcast::error::RecvError;

    use super::*;

    fn event(sequence: u64) -> AgentEvent {
        AgentEvent {
            agent_id: AgentId::from("agent-1"),
            session_id: SessionId::from("session-1"),
            sequence,
            timestamp_ms: 42,
            kind: AgentEventKind::AgentStarted,
        }
    }

    #[test]
    fn serializes_event_envelope_and_snake_case_kind() {
        let event = AgentEvent {
            kind: AgentEventKind::ResponseDelta {
                text: "hello".to_string(),
            },
            ..event(7)
        };

        assert_eq!(
            serde_json::to_value(event).unwrap(),
            json!({
                "agent_id": "agent-1",
                "session_id": "session-1",
                "sequence": 7,
                "timestamp_ms": 42,
                "type": "response_delta",
                "data": {"text": "hello"}
            })
        );
    }

    #[test]
    fn rejects_zero_capacity() {
        assert!(EventBus::with_capacity(0).is_err());
    }

    #[tokio::test]
    async fn delivers_events_in_order_to_all_subscribers() {
        let bus = EventBus::with_capacity(4).unwrap();
        let mut first = bus.subscribe();
        let mut second = bus.subscribe();

        bus.publish(event(1));
        bus.publish(event(2));

        for receiver in [&mut first, &mut second] {
            assert_eq!(receiver.recv().await.unwrap().sequence, 1);
            assert_eq!(receiver.recv().await.unwrap().sequence, 2);
        }
    }

    #[tokio::test]
    async fn reports_lagged_subscriber_without_blocking_publisher() {
        let bus = EventBus::with_capacity(2).unwrap();
        let mut receiver = bus.subscribe();

        bus.publish(event(1));
        bus.publish(event(2));
        bus.publish(event(3));

        assert!(matches!(receiver.recv().await, Err(RecvError::Lagged(1))));
        assert_eq!(receiver.recv().await.unwrap().sequence, 2);
    }

    #[test]
    fn publishing_without_subscribers_is_a_no_op() {
        EventBus::new().publish(event(1));
    }
}
