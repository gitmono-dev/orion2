//! In-process broadcast hub. PT-04 attaches this to HTTP SSE; this crate does not listen.

use std::collections::HashMap;
use std::sync::Mutex;

use orion_contracts::error::ErrorEnvelope;
use orion_contracts::sse::SseEvent;
use tokio::sync::broadcast;

use crate::constants::HUB_CAPACITY;

/// Per-attempt live log events. Capacity is [`HUB_CAPACITY`].
pub struct LogHub {
    channels: Mutex<HashMap<(String, String), broadcast::Sender<SseEvent>>>,
}

impl LogHub {
    pub fn new() -> Self {
        Self {
            channels: Mutex::new(HashMap::new()),
        }
    }

    pub fn subscribe(
        &self,
        environment_id: &str,
        attempt_id: &str,
    ) -> broadcast::Receiver<SseEvent> {
        let key = (environment_id.to_owned(), attempt_id.to_owned());
        let mut channels = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        channels
            .entry(key)
            .or_insert_with(|| broadcast::channel(HUB_CAPACITY).0)
            .subscribe()
    }

    pub fn publish(&self, environment_id: &str, attempt_id: &str, event: SseEvent) {
        let key = (environment_id.to_owned(), attempt_id.to_owned());
        let channels = self
            .channels
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(tx) = channels.get(&key) {
            let _ = tx.send(event);
        }
    }

    pub fn lagged_is_unavailable(err: broadcast::error::RecvError) -> ErrorEnvelope {
        match err {
            broadcast::error::RecvError::Lagged(_) => ErrorEnvelope::new(
                ErrorEnvelope::UNAVAILABLE,
                "log hub subscriber lagged; resume with read_logs",
            ),
            broadcast::error::RecvError::Closed => {
                ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "log hub closed")
            }
        }
    }
}

impl Default for LogHub {
    fn default() -> Self {
        Self::new()
    }
}
