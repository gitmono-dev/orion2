//! Finalize holds the cursor row lock across the manifest PUT.

use chrono::{DateTime, Utc};
use orion_contracts::error::{ErrorEnvelope, Result};
use orion_contracts::ids::validate_id;
use orion_contracts::sse::SseEvent;
use orion_contracts::{
    LogManifest, LogManifestObjectKey, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION,
};
use orion_db::{Clock, FinalizeLogCursor, IdGenerator};

use crate::LogService;
use crate::store::{ObjectStore, PutOutcome};

/// Worker-facing finalize input. Does not call `complete_attempt`.
#[derive(Debug, Clone)]
pub struct FinalizeLogs {
    pub environment_id: String,
    pub attempt_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub now: DateTime<Utc>,
}

/// Successful finalize: compact manifest object plus last committed sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalizeResult {
    pub manifest_object_key: String,
    pub last_sequence: u64,
}

impl<C: Clock, G: IdGenerator, S: ObjectStore> LogService<C, G, S> {
    pub async fn finalize_logs(&self, req: FinalizeLogs) -> Result<FinalizeResult> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("attempt_id", &req.attempt_id)?;
        validate_id("worker_id", &req.worker_id)?;
        validate_id("lease_id", &req.lease_id)?;
        let key = LogManifestObjectKey {
            environment_id: req.environment_id.clone(),
            attempt_id: req.attempt_id.clone(),
        }
        .to_key();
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
        if cursor.latest_committed_sequence < 1 {
            return Err(ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "cannot finalize an empty log",
            ));
        }
        let last_sequence = u64::try_from(cursor.latest_committed_sequence).map_err(|_| {
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "committed sequence does not fit the manifest integer range",
            )
        })?;
        let manifest = LogManifest {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            environment_id: req.environment_id.clone(),
            attempt_id: req.attempt_id.clone(),
            last_sequence,
        };
        manifest.validate()?;
        let body = serde_json::to_vec(&manifest)
            .map_err(|err| ErrorEnvelope::malformed(err.to_string()))?;
        let outcome = self.store.put_if_absent(&key, &body).await?;
        match outcome {
            PutOutcome::Created => {}
            PutOutcome::Exists => {
                let existing = self.store.get(&key).await?;
                if existing != body {
                    return Err(ErrorEnvelope::new(
                        ErrorEnvelope::CONFLICT,
                        "existing manifest body does not match",
                    ));
                }
            }
        }
        let environment_id = req.environment_id.clone();
        let attempt_id = req.attempt_id.clone();
        self.db
            .finalize_log_cursor_in_txn(
                &mut txn,
                FinalizeLogCursor {
                    environment_id: req.environment_id,
                    worker_id: req.worker_id,
                    lease_id: req.lease_id,
                    attempt_id: req.attempt_id,
                    manifest_object_key: key.clone(),
                    expected_last_sequence: cursor.latest_committed_sequence,
                    now: req.now,
                },
            )
            .await?;
        txn.commit().await.map_err(|_err| {
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "persistence operation failed",
            )
        })?;
        self.hub.publish(
            &environment_id,
            &attempt_id,
            SseEvent::LogComplete {
                namespace: ORION_V1_NAMESPACE.to_owned(),
                version: ORION_V1_SCHEMA_VERSION,
                environment_id: environment_id.clone(),
                attempt_id: attempt_id.clone(),
                sequence: last_sequence,
                cursor: last_sequence.to_string(),
            },
        );
        Ok(FinalizeResult {
            manifest_object_key: key,
            last_sequence,
        })
    }
}
