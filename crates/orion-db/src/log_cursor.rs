use orion_contracts::Result;
use orion_contracts::ids::validate_id;
use sqlx::Row;

use crate::Clock;
use crate::ids::IdGenerator;
use crate::store::{
    OrionDb, conflict, invalid_request, not_found, persist_error, unique_violation_conflict,
};
use crate::tasks::PgTxn;

impl<C: Clock, G: IdGenerator> OrionDb<C, G> {
    pub async fn init_log_cursor(&self, environment_id: &str, attempt_id: &str) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.init_log_cursor_in_txn(&mut txn, environment_id, attempt_id)
            .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn init_log_cursor_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        attempt_id: &str,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("attempt_id", attempt_id)?;
        let attempt = sqlx::query(
            "SELECT attempt_id FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        if attempt.is_none() {
            return Err(not_found("attempt was not found for this environment"));
        }
        let now = self.now();
        sqlx::query(
            "INSERT INTO build_log_cursors (
                attempt_id, environment_id, latest_committed_sequence,
                manifest_object_key, status, updated_at
             ) VALUES ($1, $2, 0, NULL, 'pending', $3)",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(|err| unique_violation_conflict(err, "log cursor already exists"))?;
        Ok(())
    }

    pub async fn advance_committed_sequence(
        &self,
        environment_id: &str,
        attempt_id: &str,
        next_sequence: i64,
    ) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.advance_committed_sequence_in_txn(&mut txn, environment_id, attempt_id, next_sequence)
            .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn advance_committed_sequence_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        attempt_id: &str,
        next_sequence: i64,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("attempt_id", attempt_id)?;
        let row = sqlx::query(
            "SELECT latest_committed_sequence FROM build_log_cursors
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(row) = row else {
            return Err(not_found("log cursor was not found for this environment"));
        };
        let current: i64 = row
            .try_get("latest_committed_sequence")
            .map_err(persist_error)?;
        if next_sequence != current + 1 {
            return Err(invalid_request(
                "committed sequence must advance by exactly one",
            ));
        }
        let now = self.now();
        sqlx::query(
            "UPDATE build_log_cursors
             SET latest_committed_sequence = $3, updated_at = $4
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .bind(next_sequence)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        Ok(())
    }

    pub async fn get_log_cursor(
        &self,
        environment_id: &str,
        attempt_id: &str,
    ) -> Result<crate::store::LogCursorRecord> {
        validate_id("environment_id", environment_id)?;
        validate_id("attempt_id", attempt_id)?;
        let row = sqlx::query(
            "SELECT latest_committed_sequence, manifest_object_key, status
             FROM build_log_cursors
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(persist_error)?;
        cursor_record(row)
    }

    pub async fn lock_log_cursor_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        attempt_id: &str,
    ) -> Result<crate::store::LogCursorRecord> {
        validate_id("environment_id", environment_id)?;
        validate_id("attempt_id", attempt_id)?;
        let row = sqlx::query(
            "SELECT latest_committed_sequence, manifest_object_key, status
             FROM build_log_cursors
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        cursor_record(row)
    }

    pub async fn mark_log_writing_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        attempt_id: &str,
    ) -> Result<()> {
        let cursor = self
            .lock_log_cursor_in_txn(txn, environment_id, attempt_id)
            .await?;
        match cursor.status.as_str() {
            "writing" => Ok(()),
            "pending" => {
                let now = self.now();
                sqlx::query(
                    "UPDATE build_log_cursors
                     SET status = 'writing', updated_at = $3
                     WHERE attempt_id = $1 AND environment_id = $2",
                )
                .bind(attempt_id)
                .bind(environment_id)
                .bind(now)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;
                Ok(())
            }
            "complete" | "failed" => Err(invalid_request("log cursor is not writable")),
            other => Err(invalid_request(format!(
                "log cursor status '{other}' is not writable"
            ))),
        }
    }

    pub async fn finalize_log_cursor(&self, req: crate::store::FinalizeLogCursor) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.finalize_log_cursor_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn finalize_log_cursor_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: crate::store::FinalizeLogCursor,
    ) -> Result<()> {
        self.require_active_lease_in_txn(
            txn,
            &req.environment_id,
            &req.worker_id,
            &req.lease_id,
            &req.attempt_id,
            req.now,
        )
        .await?;
        let cursor = self
            .lock_log_cursor_in_txn(txn, &req.environment_id, &req.attempt_id)
            .await?;
        let parsed = match orion_contracts::LogManifestObjectKey::parse(&req.manifest_object_key) {
            Ok(parsed) => parsed,
            Err(_) => {
                return Err(invalid_request("manifest object key is illegal"));
            }
        };
        if parsed.environment_id != req.environment_id || parsed.attempt_id != req.attempt_id {
            return Err(invalid_request(
                "manifest object key does not match the cursor environment and attempt",
            ));
        }
        if cursor.status == "complete" {
            if cursor.manifest_object_key.as_deref() == Some(req.manifest_object_key.as_str())
                && cursor.latest_committed_sequence == req.expected_last_sequence
            {
                return Ok(());
            }
            return Err(conflict(
                "finalized log cursor does not match the expected manifest",
            ));
        }
        if cursor.status == "failed" {
            return Err(invalid_request("log cursor is not writable"));
        }
        if cursor.latest_committed_sequence < 1 {
            return Err(invalid_request("cannot finalize an empty log"));
        }
        if cursor.latest_committed_sequence != req.expected_last_sequence {
            return Err(conflict(
                "expected_last_sequence does not match the committed sequence",
            ));
        }
        sqlx::query(
            "UPDATE build_log_cursors
             SET manifest_object_key = $3, status = 'complete', updated_at = $4
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(&req.attempt_id)
        .bind(&req.environment_id)
        .bind(&req.manifest_object_key)
        .bind(req.now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        Ok(())
    }
}

fn cursor_record(row: Option<sqlx::postgres::PgRow>) -> Result<crate::store::LogCursorRecord> {
    let Some(row) = row else {
        return Err(not_found("log cursor was not found for this environment"));
    };
    Ok(crate::store::LogCursorRecord {
        latest_committed_sequence: row
            .try_get("latest_committed_sequence")
            .map_err(persist_error)?,
        manifest_object_key: row.try_get("manifest_object_key").map_err(persist_error)?,
        status: row.try_get("status").map_err(persist_error)?,
    })
}
