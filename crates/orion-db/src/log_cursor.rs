use orion_contracts::Result;
use orion_contracts::ids::validate_id;
use sqlx::Row;

use crate::Clock;
use crate::ids::IdGenerator;
use crate::store::{OrionDb, invalid_request, not_found, persist_error, unique_violation_conflict};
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
}
