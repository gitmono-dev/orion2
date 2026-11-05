use chrono::{DateTime, TimeDelta, Utc};
use orion_contracts::Result;
use orion_contracts::ids::validate_id;
use serde_json::json;
use sqlx::Row;

use crate::Clock;
use crate::constants::{
    EXPIRE_LEASES_LIMIT_DEFAULT, EXPIRE_LEASES_LIMIT_MAX, EXPIRE_LEASES_LIMIT_MIN, LEASE_TTL_SECS,
    MAX_ACTIVE_LEASES_PER_WORKER,
};
use crate::ids::IdGenerator;
use crate::store::{
    ClaimResult, CompleteAttempt, ExpireLeasesQuery, ExpireLeasesResult, LeaseRecord, OrionDb,
    RegisterSession, conflict, invalid_request, not_found, persist_error, stale_lease,
    unique_violation_conflict,
};
use crate::tasks::{PgTxn, insert_audit, insert_lifecycle};

impl<C: Clock, G: IdGenerator> OrionDb<C, G> {
    pub async fn register_session(&self, req: RegisterSession) -> Result<String> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let session_id = self.register_session_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(session_id)
    }

    pub async fn register_session_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: RegisterSession,
    ) -> Result<String> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("worker_id", &req.worker_id)?;
        validate_id("hostname", &req.hostname)?;
        validate_id("credential_id", &req.credential_id)?;
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;
        if req.credential_id.starts_with("eyJ") {
            return Err(invalid_request("credential_id must not be a compact JWT"));
        }
        self.ensure_environment_in_txn(txn, &req.environment_id)
            .await?;
        let existing: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'",
        )
        .bind(&req.environment_id)
        .bind(&req.worker_id)
        .fetch_one(&mut **txn)
        .await
        .map_err(persist_error)?;
        if existing > 0 {
            return Err(conflict(
                "worker already has a connected session in this environment",
            ));
        }
        let now = self.now();
        let session_id = self.next_id("sess");
        sqlx::query(
            "INSERT INTO worker_sessions (
                session_id, environment_id, worker_id, hostname, credential_id,
                status, last_seen_at, connected_at
             ) VALUES ($1, $2, $3, $4, $5, 'connected', $6, $6)",
        )
        .bind(&session_id)
        .bind(&req.environment_id)
        .bind(&req.worker_id)
        .bind(&req.hostname)
        .bind(&req.credential_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(|err| {
            unique_violation_conflict(
                err,
                "worker already has a connected session in this environment",
            )
        })?;
        insert_audit(
            txn,
            &self.next_id("aud"),
            &req.environment_id,
            &req.request_id,
            &req.actor,
            "worker.register",
            "session",
            &session_id,
            now,
        )
        .await?;
        Ok(session_id)
    }

    pub async fn heartbeat(
        &self,
        environment_id: &str,
        worker_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.heartbeat_in_txn(&mut txn, environment_id, worker_id, now)
            .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn heartbeat_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        worker_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("worker_id", worker_id)?;
        let updated = sqlx::query(
            "UPDATE worker_sessions SET last_seen_at = $3
             WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'",
        )
        .bind(environment_id)
        .bind(worker_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        if updated.rows_affected() == 0 {
            return Err(not_found("connected worker session was not found"));
        }
        let expires_at = now + TimeDelta::seconds(LEASE_TTL_SECS);
        sqlx::query(
            "UPDATE dispatch_leases SET expires_at = $3
             WHERE environment_id = $1 AND worker_id = $2
               AND status IN ('claimed', 'acked') AND expires_at > $4",
        )
        .bind(environment_id)
        .bind(worker_id)
        .bind(expires_at)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        Ok(())
    }

    pub async fn mark_connected_sessions_disconnected(&self) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        sqlx::query(
            "UPDATE worker_sessions SET status = 'disconnected' WHERE status = 'connected'",
        )
        .execute(&mut *txn)
        .await
        .map_err(persist_error)?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn disconnect(
        &self,
        environment_id: &str,
        worker_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.disconnect_in_txn(&mut txn, environment_id, worker_id, now)
            .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn disconnect_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        worker_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("worker_id", worker_id)?;
        let updated = sqlx::query(
            "UPDATE worker_sessions
             SET status = 'disconnected', last_seen_at = $3
             WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'",
        )
        .bind(environment_id)
        .bind(worker_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        if updated.rows_affected() == 0 {
            return Err(not_found("connected worker session was not found"));
        }
        Ok(())
    }

    pub async fn revoke(
        &self,
        environment_id: &str,
        worker_id: &str,
        request_id: &str,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.revoke_in_txn(&mut txn, environment_id, worker_id, request_id, actor, now)
            .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn revoke_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        worker_id: &str,
        request_id: &str,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("worker_id", worker_id)?;
        validate_id("request_id", request_id)?;
        validate_id("actor", actor)?;
        let session = sqlx::query(
            "SELECT session_id FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'
             FOR UPDATE",
        )
        .bind(environment_id)
        .bind(worker_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(session) = session else {
            return Err(not_found("connected worker session was not found"));
        };
        let session_id: String = session.try_get("session_id").map_err(persist_error)?;
        sqlx::query(
            "UPDATE worker_sessions SET status = 'revoked'
             WHERE session_id = $1 AND environment_id = $2",
        )
        .bind(&session_id)
        .bind(environment_id)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;

        let leases = sqlx::query(
            "SELECT lease_id, attempt_id FROM dispatch_leases
             WHERE environment_id = $1 AND worker_id = $2 AND status IN ('claimed', 'acked')
             FOR UPDATE",
        )
        .bind(environment_id)
        .bind(worker_id)
        .fetch_all(&mut **txn)
        .await
        .map_err(persist_error)?;
        for lease in leases {
            let lease_id: String = lease.try_get("lease_id").map_err(persist_error)?;
            let attempt_id: String = lease.try_get("attempt_id").map_err(persist_error)?;
            sqlx::query(
                "UPDATE dispatch_leases SET status = 'superseded'
                 WHERE lease_id = $1 AND environment_id = $2",
            )
            .bind(&lease_id)
            .bind(environment_id)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
            requeue_attempt_if_current(txn, environment_id, &attempt_id, &lease_id, now).await?;
        }
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            environment_id,
            None,
            None,
            "worker.revoked",
            &json!({ "worker_id": worker_id, "session_id": session_id }),
            now,
        )
        .await?;
        insert_audit(
            txn,
            &self.next_id("aud"),
            environment_id,
            request_id,
            actor,
            "worker.revoke",
            "session",
            &session_id,
            now,
        )
        .await?;
        Ok(())
    }

    pub async fn claim_next_pending_attempt(
        &self,
        environment_id: &str,
        worker_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<ClaimResult>> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let result = self
            .claim_in_txn(&mut txn, environment_id, worker_id, now)
            .await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(result)
    }

    pub async fn claim_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        worker_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<ClaimResult>> {
        validate_id("environment_id", environment_id)?;
        validate_id("worker_id", worker_id)?;
        let session = sqlx::query(
            "SELECT session_id FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = $2 AND status = 'connected'
             FOR UPDATE",
        )
        .bind(environment_id)
        .bind(worker_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        if session.is_none() {
            return Err(conflict(
                "worker must have a connected session before claiming work",
            ));
        }
        let active: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM dispatch_leases
             WHERE environment_id = $1 AND worker_id = $2 AND status IN ('claimed', 'acked')",
        )
        .bind(environment_id)
        .bind(worker_id)
        .fetch_one(&mut **txn)
        .await
        .map_err(persist_error)?;
        if active >= i64::from(MAX_ACTIVE_LEASES_PER_WORKER) {
            return Ok(None);
        }
        let pending = sqlx::query(
            "SELECT attempt_id, task_id FROM build_attempts
             WHERE environment_id = $1 AND status = 'pending'
             ORDER BY created_at ASC, attempt_id ASC
             LIMIT 1
             FOR UPDATE SKIP LOCKED",
        )
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(pending) = pending else {
            return Ok(None);
        };
        let attempt_id: String = pending.try_get("attempt_id").map_err(persist_error)?;
        let task_id: String = pending.try_get("task_id").map_err(persist_error)?;
        let generation: i32 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(generation), 0) + 1 FROM dispatch_leases WHERE attempt_id = $1",
        )
        .bind(&attempt_id)
        .fetch_one(&mut **txn)
        .await
        .map_err(persist_error)?;
        let lease_id = self.next_id("lease");
        let expires_at = now + TimeDelta::seconds(LEASE_TTL_SECS);
        sqlx::query(
            "INSERT INTO dispatch_leases (
                lease_id, attempt_id, environment_id, worker_id, generation, status,
                claimed_at, expires_at
             ) VALUES ($1, $2, $3, $4, $5, 'claimed', $6, $7)",
        )
        .bind(&lease_id)
        .bind(&attempt_id)
        .bind(environment_id)
        .bind(worker_id)
        .bind(generation)
        .bind(now)
        .bind(expires_at)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        sqlx::query(
            "UPDATE build_attempts
             SET status = 'leased', worker_id = $3, lease_id = $4, updated_at = $5
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(&attempt_id)
        .bind(environment_id)
        .bind(worker_id)
        .bind(&lease_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        sqlx::query(
            "UPDATE tasks SET status = 'running', updated_at = $3
             WHERE task_id = $1 AND environment_id = $2",
        )
        .bind(&task_id)
        .bind(environment_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            environment_id,
            Some(&task_id),
            Some(&attempt_id),
            "attempt.leased",
            &json!({ "lease_id": lease_id, "worker_id": worker_id }),
            now,
        )
        .await?;
        Ok(Some(ClaimResult {
            attempt_id,
            lease_id,
            task_id,
        }))
    }

    pub async fn ack_lease(
        &self,
        environment_id: &str,
        worker_id: &str,
        lease_id: &str,
        accepted: bool,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.ack_lease_in_txn(&mut txn, environment_id, worker_id, lease_id, accepted, now)
            .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn ack_lease_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        worker_id: &str,
        lease_id: &str,
        accepted: bool,
        now: DateTime<Utc>,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("worker_id", worker_id)?;
        validate_id("lease_id", lease_id)?;
        let lease = sqlx::query(
            "SELECT status, worker_id, attempt_id FROM dispatch_leases
             WHERE lease_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(lease_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(lease) = lease else {
            return Err(stale_lease("lease was not found"));
        };
        let lease_status: String = lease.try_get("status").map_err(persist_error)?;
        let lease_worker: String = lease.try_get("worker_id").map_err(persist_error)?;
        let attempt_id: String = lease.try_get("attempt_id").map_err(persist_error)?;
        if lease_worker != worker_id {
            return Err(stale_lease("lease worker does not match"));
        }
        if lease_status == "acked" {
            if accepted {
                return Ok(());
            }
            return Err(conflict("acked lease cannot be nacked"));
        }
        if lease_status != "claimed" {
            return Err(stale_lease("lease is not claimed"));
        }
        let attempt = sqlx::query(
            "SELECT lease_id, status, task_id FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&attempt_id)
        .bind(environment_id)
        .fetch_one(&mut **txn)
        .await
        .map_err(persist_error)?;
        let current_lease: Option<String> = attempt.try_get("lease_id").map_err(persist_error)?;
        let attempt_status: String = attempt.try_get("status").map_err(persist_error)?;
        let task_id: String = attempt.try_get("task_id").map_err(persist_error)?;
        if current_lease.as_deref() != Some(lease_id) {
            return Err(stale_lease("attempt is not bound to this lease"));
        }
        if accepted {
            sqlx::query(
                "UPDATE dispatch_leases SET status = 'acked', acked_at = $3
                 WHERE lease_id = $1 AND environment_id = $2",
            )
            .bind(lease_id)
            .bind(environment_id)
            .bind(now)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
            sqlx::query(
                "UPDATE build_attempts
                 SET status = 'running', started_at = $3, updated_at = $3
                 WHERE attempt_id = $1 AND environment_id = $2",
            )
            .bind(&attempt_id)
            .bind(environment_id)
            .bind(now)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
            return Ok(());
        }
        sqlx::query(
            "UPDATE dispatch_leases SET status = 'released'
             WHERE lease_id = $1 AND environment_id = $2",
        )
        .bind(lease_id)
        .bind(environment_id)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        if attempt_status == "leased" {
            requeue_attempt_if_current(txn, environment_id, &attempt_id, lease_id, now).await?;
        }
        sqlx::query(
            "UPDATE tasks SET status = 'accepted', updated_at = $3
             WHERE task_id = $1 AND environment_id = $2",
        )
        .bind(&task_id)
        .bind(environment_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            environment_id,
            Some(&task_id),
            Some(&attempt_id),
            "lease.rejected",
            &json!({
                "lease_id": lease_id,
                "worker_id": worker_id,
                "attempt_id": attempt_id
            }),
            now,
        )
        .await?;
        Ok(())
    }

    pub async fn complete_attempt(&self, req: CompleteAttempt) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.complete_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn complete_in_txn(&self, txn: &mut PgTxn<'_>, req: CompleteAttempt) -> Result<()> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("worker_id", &req.worker_id)?;
        validate_id("lease_id", &req.lease_id)?;
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;
        let lease = sqlx::query(
            "SELECT status, worker_id, attempt_id FROM dispatch_leases
             WHERE lease_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&req.lease_id)
        .bind(&req.environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(lease) = lease else {
            return Err(stale_lease("lease was not found"));
        };
        let lease_status: String = lease.try_get("status").map_err(persist_error)?;
        let lease_worker: String = lease.try_get("worker_id").map_err(persist_error)?;
        let attempt_id: String = lease.try_get("attempt_id").map_err(persist_error)?;
        if lease_worker != req.worker_id || !(lease_status == "claimed" || lease_status == "acked")
        {
            return Err(stale_lease("lease is not the current active lease"));
        }
        let attempt = sqlx::query(
            "SELECT lease_id, task_id FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&attempt_id)
        .bind(&req.environment_id)
        .fetch_one(&mut **txn)
        .await
        .map_err(persist_error)?;
        let current_lease: Option<String> = attempt.try_get("lease_id").map_err(persist_error)?;
        let task_id: String = attempt.try_get("task_id").map_err(persist_error)?;
        if current_lease.as_deref() != Some(req.lease_id.as_str()) {
            return Err(stale_lease("attempt is not bound to this lease"));
        }
        let attempt_status = if req.success { "succeeded" } else { "failed" };
        let task_status = if req.success { "succeeded" } else { "failed" };
        sqlx::query(
            "UPDATE dispatch_leases SET status = 'released'
             WHERE lease_id = $1 AND environment_id = $2",
        )
        .bind(&req.lease_id)
        .bind(&req.environment_id)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        sqlx::query(
            "UPDATE build_attempts
             SET status = $3, exit_code = $4, completed_at = $5, updated_at = $5
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(&attempt_id)
        .bind(&req.environment_id)
        .bind(attempt_status)
        .bind(req.exit_code)
        .bind(req.now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        sqlx::query(
            "UPDATE tasks SET status = $3, updated_at = $4
             WHERE task_id = $1 AND environment_id = $2",
        )
        .bind(&task_id)
        .bind(&req.environment_id)
        .bind(task_status)
        .bind(req.now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            &req.environment_id,
            Some(&task_id),
            Some(&attempt_id),
            "attempt.completed",
            &json!({ "success": req.success, "exit_code": req.exit_code }),
            req.now,
        )
        .await?;
        insert_audit(
            txn,
            &self.next_id("aud"),
            &req.environment_id,
            &req.request_id,
            &req.actor,
            "attempt.complete",
            "attempt",
            &attempt_id,
            req.now,
        )
        .await?;
        Ok(())
    }

    pub async fn expire_leases(
        &self,
        now: DateTime<Utc>,
        query: ExpireLeasesQuery,
    ) -> Result<ExpireLeasesResult> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let result = self.expire_leases_in_txn(&mut txn, now, query).await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(result)
    }

    pub async fn expire_leases_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        now: DateTime<Utc>,
        query: ExpireLeasesQuery,
    ) -> Result<ExpireLeasesResult> {
        let limit = query.limit.unwrap_or(EXPIRE_LEASES_LIMIT_DEFAULT);
        if !(EXPIRE_LEASES_LIMIT_MIN..=EXPIRE_LEASES_LIMIT_MAX).contains(&limit) {
            return Err(invalid_request("expire leases limit must be 1..=100"));
        }
        let fetch_limit = i64::from(limit) + 1;
        let rows = sqlx::query(
            "SELECT lease_id, attempt_id, environment_id FROM dispatch_leases
             WHERE status IN ('claimed', 'acked') AND expires_at <= $1
             ORDER BY expires_at ASC, lease_id ASC
             LIMIT $2
             FOR UPDATE SKIP LOCKED",
        )
        .bind(now)
        .bind(fetch_limit)
        .fetch_all(&mut **txn)
        .await
        .map_err(persist_error)?;
        let has_more = rows.len() as u32 > limit;
        let take = usize::min(rows.len(), limit as usize);
        let mut expired = 0u64;
        for row in rows.into_iter().take(take) {
            let lease_id: String = row.try_get("lease_id").map_err(persist_error)?;
            let attempt_id: String = row.try_get("attempt_id").map_err(persist_error)?;
            let environment_id: String = row.try_get("environment_id").map_err(persist_error)?;
            sqlx::query(
                "UPDATE dispatch_leases SET status = 'expired'
                 WHERE lease_id = $1 AND environment_id = $2",
            )
            .bind(&lease_id)
            .bind(&environment_id)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
            let attempt = sqlx::query(
                "SELECT lease_id, status, task_id FROM build_attempts
                 WHERE attempt_id = $1 AND environment_id = $2
                 FOR UPDATE",
            )
            .bind(&attempt_id)
            .bind(&environment_id)
            .fetch_one(&mut **txn)
            .await
            .map_err(persist_error)?;
            let current_lease: Option<String> =
                attempt.try_get("lease_id").map_err(persist_error)?;
            let attempt_status: String = attempt.try_get("status").map_err(persist_error)?;
            let task_id: String = attempt.try_get("task_id").map_err(persist_error)?;
            if current_lease.as_deref() == Some(lease_id.as_str())
                && (attempt_status == "leased" || attempt_status == "running")
            {
                let cursor_status: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM build_log_cursors
                     WHERE attempt_id = $1 AND environment_id = $2",
                )
                .bind(&attempt_id)
                .bind(&environment_id)
                .fetch_optional(&mut **txn)
                .await
                .map_err(persist_error)?;
                let finalized = cursor_status.as_deref() == Some("complete");
                let next_attempt_status = if finalized { "failed" } else { "pending" };
                let next_task_status = if finalized { "failed" } else { "accepted" };
                sqlx::query(
                    "UPDATE build_attempts
                     SET status = $3, worker_id = NULL, lease_id = NULL, updated_at = $4
                     WHERE attempt_id = $1 AND environment_id = $2",
                )
                .bind(&attempt_id)
                .bind(&environment_id)
                .bind(next_attempt_status)
                .bind(now)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;
                sqlx::query(
                    "UPDATE tasks SET status = $3, updated_at = $4
                     WHERE task_id = $1 AND environment_id = $2",
                )
                .bind(&task_id)
                .bind(&environment_id)
                .bind(next_task_status)
                .bind(now)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;
            }
            insert_lifecycle(
                txn,
                &self.next_id("evt"),
                &environment_id,
                Some(&task_id),
                Some(&attempt_id),
                "lease.expired",
                &json!({ "lease_id": lease_id, "attempt_id": attempt_id }),
                now,
            )
            .await?;
            expired += 1;
        }
        Ok(ExpireLeasesResult { expired, has_more })
    }

    pub async fn get_active_lease(
        &self,
        environment_id: &str,
        worker_id: &str,
        now: DateTime<Utc>,
    ) -> Result<LeaseRecord> {
        validate_id("environment_id", environment_id)?;
        validate_id("worker_id", worker_id)?;
        let row = sqlx::query(
            "SELECT lease_id, attempt_id, environment_id, worker_id, generation, status,
                    claimed_at, expires_at, acked_at
             FROM dispatch_leases
             WHERE environment_id = $1 AND worker_id = $2
               AND status IN ('claimed', 'acked') AND expires_at > $3
             ORDER BY claimed_at DESC, lease_id DESC
             LIMIT 1",
        )
        .bind(environment_id)
        .bind(worker_id)
        .bind(now)
        .fetch_optional(&self.pool)
        .await
        .map_err(persist_error)?;
        let Some(row) = row else {
            return Err(not_found("active lease was not found"));
        };
        Ok(LeaseRecord {
            lease_id: row.try_get("lease_id").map_err(persist_error)?,
            attempt_id: row.try_get("attempt_id").map_err(persist_error)?,
            environment_id: row.try_get("environment_id").map_err(persist_error)?,
            worker_id: row.try_get("worker_id").map_err(persist_error)?,
            generation: row.try_get("generation").map_err(persist_error)?,
            status: row.try_get("status").map_err(persist_error)?,
            claimed_at: row.try_get("claimed_at").map_err(persist_error)?,
            expires_at: row.try_get("expires_at").map_err(persist_error)?,
            acked_at: row.try_get("acked_at").map_err(persist_error)?,
        })
    }

    pub async fn require_active_lease(
        &self,
        environment_id: &str,
        worker_id: &str,
        lease_id: &str,
        attempt_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.require_active_lease_in_txn(
            &mut txn,
            environment_id,
            worker_id,
            lease_id,
            attempt_id,
            now,
        )
        .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn require_active_lease_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        worker_id: &str,
        lease_id: &str,
        attempt_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("worker_id", worker_id)?;
        validate_id("lease_id", lease_id)?;
        validate_id("attempt_id", attempt_id)?;
        let lease = sqlx::query(
            "SELECT worker_id, attempt_id, status, expires_at FROM dispatch_leases
             WHERE lease_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(lease_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(lease) = lease else {
            return Err(stale_lease("lease was not found"));
        };
        let lease_worker: String = lease.try_get("worker_id").map_err(persist_error)?;
        let lease_attempt: String = lease.try_get("attempt_id").map_err(persist_error)?;
        let lease_status: String = lease.try_get("status").map_err(persist_error)?;
        let expires_at: DateTime<Utc> = lease.try_get("expires_at").map_err(persist_error)?;
        if lease_worker != worker_id {
            return Err(stale_lease("lease worker does not match"));
        }
        if lease_attempt != attempt_id {
            return Err(stale_lease("lease attempt does not match"));
        }
        if lease_status != "claimed" && lease_status != "acked" {
            return Err(stale_lease("lease is not the current active lease"));
        }
        if expires_at <= now {
            return Err(stale_lease("lease has expired"));
        }
        let attempt = sqlx::query(
            "SELECT lease_id FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(attempt) = attempt else {
            return Err(stale_lease("attempt was not found for this environment"));
        };
        let current_lease: Option<String> = attempt.try_get("lease_id").map_err(persist_error)?;
        if current_lease.as_deref() != Some(lease_id) {
            return Err(stale_lease("attempt is not bound to this lease"));
        }
        Ok(())
    }
}

async fn requeue_attempt_if_current(
    txn: &mut PgTxn<'_>,
    environment_id: &str,
    attempt_id: &str,
    lease_id: &str,
    now: DateTime<Utc>,
) -> Result<()> {
    let attempt = sqlx::query(
        "SELECT lease_id, status, task_id FROM build_attempts
         WHERE attempt_id = $1 AND environment_id = $2
         FOR UPDATE",
    )
    .bind(attempt_id)
    .bind(environment_id)
    .fetch_one(&mut **txn)
    .await
    .map_err(persist_error)?;
    let current_lease: Option<String> = attempt.try_get("lease_id").map_err(persist_error)?;
    let attempt_status: String = attempt.try_get("status").map_err(persist_error)?;
    let task_id: String = attempt.try_get("task_id").map_err(persist_error)?;
    if current_lease.as_deref() != Some(lease_id) {
        return Ok(());
    }
    if attempt_status != "leased" && attempt_status != "running" {
        return Ok(());
    }
    sqlx::query(
        "UPDATE build_attempts
         SET status = 'pending', worker_id = NULL, lease_id = NULL, updated_at = $3
         WHERE attempt_id = $1 AND environment_id = $2",
    )
    .bind(attempt_id)
    .bind(environment_id)
    .bind(now)
    .execute(&mut **txn)
    .await
    .map_err(persist_error)?;
    sqlx::query(
        "UPDATE tasks SET status = 'accepted', updated_at = $3
         WHERE task_id = $1 AND environment_id = $2",
    )
    .bind(&task_id)
    .bind(environment_id)
    .bind(now)
    .execute(&mut **txn)
    .await
    .map_err(persist_error)?;
    Ok(())
}
