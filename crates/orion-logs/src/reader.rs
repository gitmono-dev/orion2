//! Read committed log chunks for SSE resume. Does not read un-advanced objects.

use orion_contracts::LogObjectKey;
use orion_contracts::error::{ErrorEnvelope, Result};
use orion_contracts::ids::validate_id;
use orion_contracts::sse::{SseEvent, decode_sse_event};
use orion_db::{Clock, IdGenerator};

use crate::LogService;
use crate::constants::{LOG_READ_LIMIT_DEFAULT, LOG_READ_LIMIT_MAX, LOG_READ_LIMIT_MIN};
use crate::store::ObjectStore;

/// Query for a committed log page. `after_sequence` 0 means start at sequence 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogReadQuery {
    pub after_sequence: u64,
    pub limit: u32,
}

impl Default for LogReadQuery {
    fn default() -> Self {
        Self {
            after_sequence: 0,
            limit: LOG_READ_LIMIT_DEFAULT,
        }
    }
}

/// Page of already-committed `log.chunk` events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogPage {
    pub events: Vec<SseEvent>,
    pub next_cursor: Option<String>,
    pub committed: u64,
}

impl<C: Clock, G: IdGenerator, S: ObjectStore> LogService<C, G, S> {
    pub async fn read_logs(
        &self,
        environment_id: &str,
        attempt_id: &str,
        query: LogReadQuery,
    ) -> Result<LogPage> {
        validate_id("environment_id", environment_id)?;
        validate_id("attempt_id", attempt_id)?;
        if query.limit < LOG_READ_LIMIT_MIN || query.limit > LOG_READ_LIMIT_MAX {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "log read limit is out of range",
            ));
        }
        let cursor = self.db.get_log_cursor(environment_id, attempt_id).await?;
        let committed = u64::try_from(cursor.latest_committed_sequence).map_err(|_| {
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "committed sequence does not fit the log integer range",
            )
        })?;
        let start = query.after_sequence.saturating_add(1);
        let mut events = Vec::new();
        let mut sequence = start;
        let mut taken: u32 = 0;
        while sequence <= committed && taken < query.limit {
            let key = LogObjectKey {
                environment_id: environment_id.to_owned(),
                attempt_id: attempt_id.to_owned(),
                sequence,
            }
            .to_key();
            let body = match self.store.get(&key).await {
                Ok(body) => body,
                Err(err) if err.code() == ErrorEnvelope::NOT_FOUND => {
                    return Err(ErrorEnvelope::new(
                        ErrorEnvelope::UNAVAILABLE,
                        "committed log chunk is missing from object storage",
                    ));
                }
                Err(err) => return Err(err),
            };
            let value: serde_json::Value = serde_json::from_slice(&body)
                .map_err(|err| ErrorEnvelope::malformed(err.to_string()))?;
            let event = decode_sse_event(&value)?;
            if event_sequence(&event) != sequence {
                return Err(ErrorEnvelope::malformed(
                    "stored chunk sequence does not match object key",
                ));
            }
            events.push(event);
            taken += 1;
            sequence = sequence.saturating_add(1);
        }
        let next_cursor = events.last().and_then(|event| {
            let last = event_sequence(event);
            if last < committed {
                Some(last.to_string())
            } else {
                None
            }
        });
        Ok(LogPage {
            events,
            next_cursor,
            committed,
        })
    }
}

fn event_sequence(event: &SseEvent) -> u64 {
    match event {
        SseEvent::LogChunk { sequence, .. } | SseEvent::LogComplete { sequence, .. } => *sequence,
    }
}
