//! Lease-bound chunk append. Holds the cursor row lock across object PUT.

use chrono::{DateTime, Utc};
use orion_contracts::error::{ErrorEnvelope, Result};
use orion_contracts::ids::validate_id;
use orion_contracts::sse::SseEvent;
use orion_contracts::{LogObjectKey, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION};
use orion_db::{Clock, IdGenerator};

use crate::LogService;
use crate::constants::{MAX_CHUNK_BYTES, MAX_CHUNKS_PER_ATTEMPT};
use crate::store::{ObjectStore, PutOutcome};

/// Worker-facing append input. `lease_id` comes from `claim_next_pending_attempt`.
#[derive(Debug, Clone)]
pub struct AppendChunk {
    pub environment_id: String,
    pub attempt_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub sequence: u64,
    pub chunk: String,
    pub now: DateTime<Utc>,
}

/// Successful append (including idempotent replay).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Appended {
    pub sequence: u64,
    pub cursor: String,
    pub object_key: String,
}

impl<C: Clock, G: IdGenerator, S: ObjectStore> LogService<C, G, S> {
    pub async fn append_chunk(&self, req: AppendChunk) -> Result<Appended> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("attempt_id", &req.attempt_id)?;
        validate_id("worker_id", &req.worker_id)?;
        validate_id("lease_id", &req.lease_id)?;
        if req.sequence == 0 {
            return Err(invalid_request("sequence must be >= 1"));
        }
        if req.chunk.is_empty() || req.chunk.len() > MAX_CHUNK_BYTES {
            return Err(invalid_request("chunk is empty or exceeds MAX_CHUNK_BYTES"));
        }
        let sequence = i64::try_from(req.sequence)
            .map_err(|_| invalid_request("sequence does not fit the persistence integer range"))?;
        let object_key = LogObjectKey {
            environment_id: req.environment_id.clone(),
            attempt_id: req.attempt_id.clone(),
            sequence: req.sequence,
        };
        let key = object_key.to_key();
        let body = chunk_body(&req)?;
        let mut txn = self.db.begin().await?;
        self.db
            .require_active_lease_in_txn(
                &mut txn,
                &req.environment_id,
                &req.worker_id,
                &req.lease_id,
                &req.attempt_id,
                req.now,
            )
            .await?;
        let cursor = self
            .db
            .lock_log_cursor_in_txn(&mut txn, &req.environment_id, &req.attempt_id)
            .await?;
        if cursor.status == "complete" || cursor.status == "failed" {
            return Err(invalid_request("log cursor is not writable"));
        }
        let committed = cursor.latest_committed_sequence;
        if sequence == committed && committed >= 1 {
            let existing = self.store.get(&key).await?;
            if existing != body {
                return Err(conflict("replay body does not match the stored chunk"));
            }
            txn.commit().await.map_err(persist_txn)?;
            return Ok(Appended {
                sequence: req.sequence,
                cursor: req.sequence.to_string(),
                object_key: key,
            });
        }
        if sequence != committed + 1 {
            return Err(invalid_request(
                "sequence must be committed+1 or an exact replay of committed",
            ));
        }
        if sequence > i64::from(MAX_CHUNKS_PER_ATTEMPT) {
            return Err(invalid_request("sequence exceeds MAX_CHUNKS_PER_ATTEMPT"));
        }
        let outcome = self.store.put_if_absent(&key, &body).await?;
        match outcome {
            PutOutcome::Created => {}
            PutOutcome::Exists => {
                let existing = self.store.get(&key).await?;
                if existing != body {
                    return Err(conflict("existing chunk body does not match"));
                }
            }
        }
        self.db
            .mark_log_writing_in_txn(&mut txn, &req.environment_id, &req.attempt_id)
            .await?;
        self.db
            .advance_committed_sequence_in_txn(
                &mut txn,
                &req.environment_id,
                &req.attempt_id,
                sequence,
            )
            .await?;
        txn.commit().await.map_err(persist_txn)?;
        self.hub.publish(
            &req.environment_id,
            &req.attempt_id,
            SseEvent::LogChunk {
                namespace: ORION_V1_NAMESPACE.to_owned(),
                version: ORION_V1_SCHEMA_VERSION,
                environment_id: req.environment_id.clone(),
                attempt_id: req.attempt_id.clone(),
                sequence: req.sequence,
                cursor: req.sequence.to_string(),
                data: req.chunk.clone(),
            },
        );
        Ok(Appended {
            sequence: req.sequence,
            cursor: req.sequence.to_string(),
            object_key: key,
        })
    }
}

fn chunk_body(req: &AppendChunk) -> Result<Vec<u8>> {
    let event = SseEvent::LogChunk {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        environment_id: req.environment_id.clone(),
        attempt_id: req.attempt_id.clone(),
        sequence: req.sequence,
        cursor: req.sequence.to_string(),
        data: req.chunk.clone(),
    };
    event.validate()?;
    serde_json::to_vec(&event).map_err(|err| ErrorEnvelope::malformed(err.to_string()))
}

fn invalid_request(message: impl Into<String>) -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, message)
}

fn conflict(message: impl Into<String>) -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::CONFLICT, message)
}

fn persist_txn(_err: sqlx::Error) -> ErrorEnvelope {
    ErrorEnvelope::new(
        ErrorEnvelope::INVALID_REQUEST,
        "persistence operation failed",
    )
}
