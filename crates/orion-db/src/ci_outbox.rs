use chrono::{DateTime, TimeDelta, Utc};
use orion_contracts::Result;
use orion_contracts::ids::{validate_commit_sha, validate_id};
use sqlx::Row;

use crate::Clock;
use crate::ids::IdGenerator;
use crate::store::{
    CiCallbackOutboxRecord, OrionDb, RedriveCiCallbacksResult, invalid_request, persist_error,
};
use crate::tasks::PgTxn;

pub const CI_OUTBOX_CLAIM_LIMIT_MAX: u32 = 16;
pub const CI_OUTBOX_REDRIVE_LIMIT_MAX: u32 = 100;
pub const CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MIN: i64 = 3_600;
pub const CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX: i64 = 604_800;
pub const CI_OUTBOX_LIST_LIMIT_DEFAULT: u32 = 50;
pub const CI_OUTBOX_LIST_LIMIT_MAX: u32 = 100;
const MAX_SUMMARY_BYTES: usize = 2048;
const MAX_ERROR_BYTES: usize = 2048;

pub(crate) struct EnqueueCiCallback<'a> {
    pub environment_id: &'a str,
    pub task_id: &'a str,
    pub attempt_id: &'a str,
    pub cl_link: &'a str,
    pub commit_sha: &'a str,
    pub head_revision: i64,
    pub ci_generation: i64,
    pub status: &'a str,
    pub summary: &'a str,
    pub now: DateTime<Utc>,
}

fn generate_outbox_nonce() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|_| invalid_request("OS random number generator is unavailable"))?;
    let mut value = 0u128;
    for byte in bytes {
        value = (value << 8) | u128::from(byte);
    }
    Ok(format!("cio-{value:032x}"))
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

fn decode_outbox_row(row: &sqlx::postgres::PgRow) -> Result<CiCallbackOutboxRecord> {
    Ok(CiCallbackOutboxRecord {
        id: row.try_get("id").map_err(persist_error)?,
        environment_id: row.try_get("environment_id").map_err(persist_error)?,
        task_id: row.try_get("task_id").map_err(persist_error)?,
        attempt_id: row.try_get("attempt_id").map_err(persist_error)?,
        cl_link: row.try_get("cl_link").map_err(persist_error)?,
        commit_sha: row.try_get("commit_sha").map_err(persist_error)?,
        head_revision: row.try_get("head_revision").map_err(persist_error)?,
        ci_generation: row.try_get("ci_generation").map_err(persist_error)?,
        status: row.try_get("status").map_err(persist_error)?,
        summary: row.try_get("summary").map_err(persist_error)?,
        payload_json: row.try_get("payload_json").map_err(persist_error)?,
        nonce: row.try_get("nonce").map_err(persist_error)?,
        state: row.try_get("state").map_err(persist_error)?,
        lease_owner: row.try_get("lease_owner").map_err(persist_error)?,
        lease_epoch: row.try_get("lease_epoch").map_err(persist_error)?,
        lease_expires_at: row.try_get("lease_expires_at").map_err(persist_error)?,
        attempt_count: row.try_get("attempt_count").map_err(persist_error)?,
        next_retry_at: row.try_get("next_retry_at").map_err(persist_error)?,
        last_error: row.try_get("last_error").map_err(persist_error)?,
        created_at: row.try_get("created_at").map_err(persist_error)?,
        updated_at: row.try_get("updated_at").map_err(persist_error)?,
    })
}

pub(crate) async fn enqueue_ci_callback_in_txn(
    txn: &mut PgTxn<'_>,
    entry: EnqueueCiCallback<'_>,
) -> Result<()> {
    validate_id("environment_id", entry.environment_id)?;
    validate_id("task_id", entry.task_id)?;
    validate_id("attempt_id", entry.attempt_id)?;
    validate_id("cl_link", entry.cl_link)?;
    validate_commit_sha(entry.commit_sha)?;
    if entry.head_revision < 1 {
        return Err(invalid_request("head_revision must be >= 1"));
    }
    if entry.ci_generation <= 0 {
        return Err(invalid_request("ci_generation must be > 0"));
    }
    if !matches!(
        entry.status,
        "pending" | "running" | "passed" | "failed" | "cancelled"
    ) {
        return Err(invalid_request("ci callback status is illegal"));
    }
    let summary = truncate_utf8_bytes(entry.summary, MAX_SUMMARY_BYTES);
    let nonce = generate_outbox_nonce()?;
    sqlx::query(
        "INSERT INTO ci_callback_outbox (
            environment_id, task_id, attempt_id, cl_link, commit_sha,
            head_revision, ci_generation, status, summary, nonce,
            state, lease_epoch, attempt_count, next_retry_at, created_at, updated_at
         ) VALUES (
            $1, $2, $3, $4, $5,
            $6, $7, $8, $9, $10,
            'pending', 0, 0, $11, $11, $11
         )
         ON CONFLICT (attempt_id, status) DO NOTHING",
    )
    .bind(entry.environment_id)
    .bind(entry.task_id)
    .bind(entry.attempt_id)
    .bind(entry.cl_link)
    .bind(entry.commit_sha)
    .bind(entry.head_revision)
    .bind(entry.ci_generation)
    .bind(entry.status)
    .bind(summary)
    .bind(&nonce)
    .bind(entry.now)
    .execute(&mut **txn)
    .await
    .map_err(persist_error)?;
    Ok(())
}

impl<C: Clock, G: IdGenerator> OrionDb<C, G> {
    /// Claims up to `limit` (`1..=16`) due pending CI callbacks using `FOR UPDATE SKIP LOCKED`,
    /// atomically incrementing `lease_epoch = lease_epoch + 1` and setting `lease_expires_at`.
    pub async fn claim_due_ci_callbacks(
        &self,
        limit: u32,
        lease_owner: &str,
        lease_secs: i64,
        now: DateTime<Utc>,
    ) -> Result<Vec<CiCallbackOutboxRecord>> {
        if !(1..=CI_OUTBOX_CLAIM_LIMIT_MAX).contains(&limit) {
            return Err(invalid_request(
                "claim_due_ci_callbacks limit must be 1..=16",
            ));
        }
        validate_id("lease_owner", lease_owner)?;
        if lease_secs < 1 {
            return Err(invalid_request("lease_secs must be >= 1"));
        }
        let lease_expires_at = now + TimeDelta::seconds(lease_secs);
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let rows = sqlx::query(
            "WITH due AS (
                 SELECT id
                 FROM ci_callback_outbox
                 WHERE state = 'pending'
                   AND next_retry_at <= $1
                   AND (lease_expires_at IS NULL OR lease_expires_at <= $1)
                 ORDER BY next_retry_at ASC, id ASC
                 LIMIT $2
                 FOR UPDATE SKIP LOCKED
             )
             UPDATE ci_callback_outbox o
             SET lease_owner = $3,
                 lease_epoch = o.lease_epoch + 1,
                 lease_expires_at = $4,
                 updated_at = $1
             FROM due
             WHERE o.id = due.id
             RETURNING o.id, o.environment_id, o.task_id, o.attempt_id,
                       o.cl_link, o.commit_sha, o.head_revision, o.ci_generation,
                       o.status, o.summary, o.payload_json, o.nonce, o.state,
                       o.lease_owner, o.lease_epoch, o.lease_expires_at,
                       o.attempt_count, o.next_retry_at, o.last_error,
                       o.created_at, o.updated_at",
        )
        .bind(now)
        .bind(i64::from(limit))
        .bind(lease_owner)
        .bind(lease_expires_at)
        .fetch_all(&mut *txn)
        .await
        .map_err(persist_error)?;
        txn.commit().await.map_err(persist_error)?;

        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            items.push(decode_outbox_row(row)?);
        }
        items.sort_by_key(|item| (item.next_retry_at, item.id));
        Ok(items)
    }

    /// Atomically freezes the serialized JSON payload for a claimed CI callback row (`COALESCE`
    /// keeps any already-frozen bytes immutable), fenced by `(lease_owner, lease_epoch, lease_expires_at > now)`.
    /// Returns `Ok(Some(frozen_json))` if the caller owns the lease, or `Ok(None)` if the lease was lost.
    pub async fn freeze_ci_callback_payload(
        &self,
        id: i64,
        lease_owner: &str,
        lease_epoch: i64,
        candidate_payload_json: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<String>> {
        validate_id("lease_owner", lease_owner)?;
        if lease_epoch < 1 {
            return Err(invalid_request("lease_epoch must be >= 1"));
        }
        if candidate_payload_json.len() > 16_384 {
            return Err(invalid_request("payload_json exceeds 16384 bytes"));
        }
        let frozen: Option<String> = sqlx::query_scalar(
            "UPDATE ci_callback_outbox
             SET payload_json = COALESCE(payload_json, $4),
                 updated_at = $5
             WHERE id = $1
               AND state = 'pending'
               AND lease_owner = $2
               AND lease_epoch = $3
               AND lease_expires_at > $5
             RETURNING payload_json",
        )
        .bind(id)
        .bind(lease_owner)
        .bind(lease_epoch)
        .bind(candidate_payload_json)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(persist_error)?;
        Ok(frozen)
    }

    /// Marks a claimed CI callback row delivered, fenced by `(lease_owner, lease_epoch, lease_expires_at > now)`.
    /// Returns `Ok(true)` if the caller still owned the lease and transitioned the row; `Ok(false)` on stale lease.
    pub async fn mark_ci_callback_delivered(
        &self,
        id: i64,
        lease_owner: &str,
        lease_epoch: i64,
        note: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        validate_id("lease_owner", lease_owner)?;
        if lease_epoch < 1 {
            return Err(invalid_request("lease_epoch must be >= 1"));
        }
        let truncated_note = note.map(|msg| truncate_utf8_bytes(msg, MAX_ERROR_BYTES));
        let result = sqlx::query(
            "UPDATE ci_callback_outbox
             SET state = 'delivered',
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 last_error = $5,
                 updated_at = $4
             WHERE id = $1
               AND state = 'pending'
               AND lease_owner = $2
               AND lease_epoch = $3
               AND lease_expires_at > $4",
        )
        .bind(id)
        .bind(lease_owner)
        .bind(lease_epoch)
        .bind(now)
        .bind(truncated_note)
        .execute(&self.pool)
        .await
        .map_err(persist_error)?;
        Ok(result.rows_affected() == 1)
    }

    /// Reschedules a claimed CI callback row for retry, fenced by `(lease_owner, lease_epoch, lease_expires_at > now)`.
    /// Returns `Ok(true)` if updated; `Ok(false)` if lease was lost or expired (zero overwrite).
    pub async fn reschedule_ci_callback(
        &self,
        id: i64,
        lease_owner: &str,
        lease_epoch: i64,
        next_retry_at: DateTime<Utc>,
        last_error: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        validate_id("lease_owner", lease_owner)?;
        if lease_epoch < 1 {
            return Err(invalid_request("lease_epoch must be >= 1"));
        }
        let truncated_error = truncate_utf8_bytes(last_error, MAX_ERROR_BYTES);
        let result = sqlx::query(
            "UPDATE ci_callback_outbox
             SET attempt_count = attempt_count + 1,
                 next_retry_at = $4,
                 last_error = $5,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 updated_at = $6
             WHERE id = $1
               AND state = 'pending'
               AND lease_owner = $2
               AND lease_epoch = $3
               AND lease_expires_at > $6",
        )
        .bind(id)
        .bind(lease_owner)
        .bind(lease_epoch)
        .bind(next_retry_at)
        .bind(truncated_error)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(persist_error)?;
        Ok(result.rows_affected() == 1)
    }

    /// Transitions a claimed CI callback row to `dead_letter`, fenced by `(lease_owner, lease_epoch, lease_expires_at > now)`.
    /// Returns `Ok(true)` if updated; `Ok(false)` if lease was lost or expired (zero overwrite).
    pub async fn mark_ci_callback_dead_letter(
        &self,
        id: i64,
        lease_owner: &str,
        lease_epoch: i64,
        last_error: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        validate_id("lease_owner", lease_owner)?;
        if lease_epoch < 1 {
            return Err(invalid_request("lease_epoch must be >= 1"));
        }
        let truncated_error = truncate_utf8_bytes(last_error, MAX_ERROR_BYTES);
        let result = sqlx::query(
            "UPDATE ci_callback_outbox
             SET state = 'dead_letter',
                 attempt_count = attempt_count + 1,
                 last_error = $4,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 updated_at = $5
             WHERE id = $1
               AND state = 'pending'
               AND lease_owner = $2
               AND lease_epoch = $3
               AND lease_expires_at > $5",
        )
        .bind(id)
        .bind(lease_owner)
        .bind(lease_epoch)
        .bind(truncated_error)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(persist_error)?;
        Ok(result.rows_affected() == 1)
    }

    /// Re-queues up to `limit` (`1..=100`) `dead_letter` CI callback rows belonging to `environment_id`
    /// whose age does not exceed `max_age_secs` (`3600..=604800`, enforcing the shared 7-day safety boundary),
    /// preserving immutable `nonce` and payload while resetting `attempt_count = 0` and `next_retry_at = now`.
    /// Expired dead-letter rows are counted in a bounded scan (`<= limit`) and skipped.
    pub async fn redrive_dead_letter_ci_callbacks(
        &self,
        environment_id: &str,
        limit: u32,
        max_age_secs: i64,
        now: DateTime<Utc>,
    ) -> Result<RedriveCiCallbacksResult> {
        validate_id("environment_id", environment_id)?;
        if !(1..=CI_OUTBOX_REDRIVE_LIMIT_MAX).contains(&limit) {
            return Err(invalid_request(
                "redrive_dead_letter_ci_callbacks limit must be 1..=100",
            ));
        }
        if !(CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MIN..=CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX)
            .contains(&max_age_secs)
        {
            return Err(invalid_request(
                "max_age_secs must be within 3600..=604800 seconds",
            ));
        }
        let cutoff = now - TimeDelta::seconds(max_age_secs);
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let skipped_expired: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (
                 SELECT 1
                 FROM ci_callback_outbox
                 WHERE environment_id = $1
                   AND state = 'dead_letter'
                   AND created_at < $2
                 ORDER BY created_at ASC, id ASC
                 LIMIT $3
             ) expired_sample",
        )
        .bind(environment_id)
        .bind(cutoff)
        .bind(i64::from(limit))
        .fetch_one(&mut *txn)
        .await
        .map_err(persist_error)?;

        let updated = sqlx::query(
            "WITH eligible AS (
                 SELECT id
                 FROM ci_callback_outbox
                 WHERE environment_id = $1
                   AND state = 'dead_letter'
                   AND created_at >= $2
                 ORDER BY created_at ASC, id ASC
                 LIMIT $3
                 FOR UPDATE SKIP LOCKED
             )
             UPDATE ci_callback_outbox o
             SET state = 'pending',
                 attempt_count = 0,
                 next_retry_at = $4,
                 lease_owner = NULL,
                 lease_expires_at = NULL,
                 updated_at = $4
             FROM eligible
             WHERE o.id = eligible.id",
        )
        .bind(environment_id)
        .bind(cutoff)
        .bind(i64::from(limit))
        .bind(now)
        .execute(&mut *txn)
        .await
        .map_err(persist_error)?;

        txn.commit().await.map_err(persist_error)?;
        Ok(RedriveCiCallbacksResult {
            redriven_count: updated.rows_affected(),
            skipped_expired_count: u64::try_from(skipped_expired).unwrap_or(0),
        })
    }

    /// Purges up to `limit` (`1..=1000`) expired `webhook_replay_events` rows (`expires_at <= now`).
    pub async fn purge_expired_webhook_replay_events(
        &self,
        now: DateTime<Utc>,
        limit: u32,
    ) -> Result<u64> {
        if !(1..=1000).contains(&limit) {
            return Err(invalid_request(
                "purge_expired_webhook_replay_events limit must be 1..=1000",
            ));
        }
        let result = sqlx::query(
            "WITH expired AS (
                 SELECT environment_id, event_id
                 FROM webhook_replay_events
                 WHERE expires_at <= $1
                 ORDER BY expires_at ASC, environment_id ASC, event_id ASC
                 LIMIT $2
                 FOR UPDATE SKIP LOCKED
             )
             DELETE FROM webhook_replay_events w
             USING expired e
             WHERE w.environment_id = e.environment_id
               AND w.event_id = e.event_id",
        )
        .bind(now)
        .bind(i64::from(limit))
        .execute(&self.pool)
        .await
        .map_err(persist_error)?;
        Ok(result.rows_affected())
    }

    /// Lists up to `limit` (`1..=100`, default `50`) `ci_callback_outbox` rows for
    /// `(environment_id, task_id)` ordered by `id ASC`.
    pub async fn list_ci_callback_outbox_for_task(
        &self,
        environment_id: &str,
        task_id: &str,
        limit: Option<u32>,
    ) -> Result<Vec<CiCallbackOutboxRecord>> {
        validate_id("environment_id", environment_id)?;
        validate_id("task_id", task_id)?;
        let limit = limit.unwrap_or(CI_OUTBOX_LIST_LIMIT_DEFAULT);
        if !(1..=CI_OUTBOX_LIST_LIMIT_MAX).contains(&limit) {
            return Err(invalid_request(
                "list_ci_callback_outbox_for_task limit must be 1..=100",
            ));
        }
        let rows = sqlx::query(
            "SELECT id, environment_id, task_id, attempt_id,
                    cl_link, commit_sha, head_revision, ci_generation,
                    status, summary, payload_json, nonce, state,
                    lease_owner, lease_epoch, lease_expires_at,
                    attempt_count, next_retry_at, last_error,
                    created_at, updated_at
             FROM ci_callback_outbox
             WHERE environment_id = $1 AND task_id = $2
             ORDER BY id ASC
             LIMIT $3",
        )
        .bind(environment_id)
        .bind(task_id)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(persist_error)?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            items.push(decode_outbox_row(row)?);
        }
        Ok(items)
    }

    /// Returns `(accepted_head_revision, head_commit_sha)` for `(environment_id, cl_link)` if initialized.
    pub async fn get_cl_head_watermark(
        &self,
        environment_id: &str,
        cl_link: &str,
    ) -> Result<Option<(i64, String)>> {
        validate_id("environment_id", environment_id)?;
        validate_id("cl_link", cl_link)?;
        let row = sqlx::query(
            "SELECT accepted_head_revision, head_commit_sha
             FROM cl_head_watermarks
             WHERE environment_id = $1 AND cl_link = $2",
        )
        .bind(environment_id)
        .bind(cl_link)
        .fetch_optional(&self.pool)
        .await
        .map_err(persist_error)?;
        match row {
            Some(row) => {
                let rev: i64 = row
                    .try_get("accepted_head_revision")
                    .map_err(persist_error)?;
                let sha: String = row.try_get("head_commit_sha").map_err(persist_error)?;
                Ok(Some((rev, sha)))
            }
            None => Ok(None),
        }
    }
}
