use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, TimeDelta, Utc};
use orion_contracts::Result;
use orion_contracts::ids::validate_id;
use serde_json::json;
use sqlx::Row;

use crate::Clock;
use crate::ci_outbox::{EnqueueCiCallback, enqueue_ci_callback_in_txn};
use crate::constants::{
    EXPIRE_LEASES_LIMIT_DEFAULT, EXPIRE_LEASES_LIMIT_MAX, EXPIRE_LEASES_LIMIT_MIN, LEASE_TTL_SECS,
    MAX_ACTIVE_LEASES_PER_WORKER,
};
use crate::ids::IdGenerator;
use crate::store::{
    ClaimResult, CompleteAttempt, ExpireLeasesQuery, ExpireLeasesResult, LeaseRecord, OrionDb,
    RegisterSession, WorkerSessionListQuery, WorkerSessionListResult, WorkerSessionRecord,
    conflict, invalid_request, not_found, persist_error, stale_lease, unique_violation_conflict,
};
use crate::tasks::{PgTxn, insert_audit, insert_lifecycle};

struct CandidateLease {
    lease_id: String,
    attempt_id: String,
    task_id: String,
    environment_id: String,
}

struct LockedTask {
    status: String,
    cl_link: Option<String>,
    commit_sha: Option<String>,
    cl_head_revision: Option<i64>,
}

struct LockedAttempt {
    lease_id: Option<String>,
    status: String,
    ci_generation: i64,
}

struct LockedLease {
    worker_id: String,
    attempt_id: String,
    status: String,
    expires_at: DateTime<Utc>,
}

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

    pub async fn list_worker_sessions(
        &self,
        environment_id: &str,
        query: WorkerSessionListQuery,
    ) -> Result<WorkerSessionListResult> {
        validate_id("environment_id", environment_id)?;
        if let Some(status) = &query.status
            && !matches!(status.as_str(), "connected" | "disconnected" | "revoked")
        {
            return Err(invalid_request("worker session status filter is illegal"));
        }
        let limit = query.limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return Err(invalid_request("worker status list limit must be 1..=100"));
        }
        if let Some(cursor) = &query.cursor {
            validate_id("cursor", cursor)?;
        }
        let fetch_limit = i64::from(limit) + 1;
        let rows = sqlx::query(
            "SELECT session_id, environment_id, worker_id, hostname, status,
                    last_seen_at, connected_at
             FROM (
                 SELECT DISTINCT ON (worker_id)
                        session_id, environment_id, worker_id, hostname, status,
                        last_seen_at, connected_at
                 FROM worker_sessions
                 WHERE environment_id = $1
                 ORDER BY worker_id ASC,
                          CASE WHEN status = 'connected' THEN 0 ELSE 1 END ASC,
                          last_seen_at DESC,
                          session_id DESC
             ) latest_sessions
             WHERE ($2::text IS NULL OR status = $2)
               AND ($3::text IS NULL OR worker_id >= $3)
             ORDER BY worker_id ASC
             LIMIT $4",
        )
        .bind(environment_id)
        .bind(query.status.as_deref())
        .bind(query.cursor.as_deref())
        .bind(fetch_limit)
        .fetch_all(&self.pool)
        .await
        .map_err(persist_error)?;

        let has_more = rows.len() as u32 > limit;
        let next_cursor = if has_more {
            let next_worker_id: String = rows[limit as usize]
                .try_get("worker_id")
                .map_err(persist_error)?;
            Some(next_worker_id)
        } else {
            None
        };
        let take = usize::min(rows.len(), limit as usize);
        let mut items = Vec::with_capacity(take);
        for row in rows.into_iter().take(take) {
            items.push(WorkerSessionRecord {
                session_id: row.try_get("session_id").map_err(persist_error)?,
                environment_id: row.try_get("environment_id").map_err(persist_error)?,
                worker_id: row.try_get("worker_id").map_err(persist_error)?,
                hostname: row.try_get("hostname").map_err(persist_error)?,
                status: row.try_get("status").map_err(persist_error)?,
                last_seen_at: row.try_get("last_seen_at").map_err(persist_error)?,
                connected_at: row.try_get("connected_at").map_err(persist_error)?,
            });
        }
        Ok(WorkerSessionListResult { items, next_cursor })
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
        // Global row-lock order: `worker_sessions < dispatch_leases` (ascending `lease_id`).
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
        let lease_ids: Vec<String> = sqlx::query_scalar(
            "SELECT lease_id FROM dispatch_leases
             WHERE environment_id = $1 AND worker_id = $2
               AND status IN ('claimed', 'acked') AND expires_at > $3
             ORDER BY lease_id ASC
             FOR UPDATE",
        )
        .bind(environment_id)
        .bind(worker_id)
        .bind(now)
        .fetch_all(&mut **txn)
        .await
        .map_err(persist_error)?;
        for lease_id in lease_ids {
            sqlx::query(
                "UPDATE dispatch_leases SET expires_at = $3
                 WHERE lease_id = $1 AND environment_id = $2",
            )
            .bind(&lease_id)
            .bind(environment_id)
            .bind(expires_at)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
        }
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
        // Global row-lock order: `worker_sessions < tasks < build_attempts < dispatch_leases`.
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

        // Lockless candidate lookup so all locks below follow ascending (table_rank, pk).
        let candidate_rows = sqlx::query(
            "SELECT l.lease_id, l.attempt_id, a.task_id
             FROM dispatch_leases l
             JOIN build_attempts a
               ON a.attempt_id = l.attempt_id AND a.environment_id = l.environment_id
             WHERE l.environment_id = $1 AND l.worker_id = $2
               AND l.status IN ('claimed', 'acked')
             ORDER BY a.task_id ASC, l.attempt_id ASC, l.lease_id ASC",
        )
        .bind(environment_id)
        .bind(worker_id)
        .fetch_all(&mut **txn)
        .await
        .map_err(persist_error)?;

        let mut candidates = Vec::with_capacity(candidate_rows.len());
        for row in candidate_rows {
            candidates.push(CandidateLease {
                lease_id: row.try_get("lease_id").map_err(persist_error)?,
                attempt_id: row.try_get("attempt_id").map_err(persist_error)?,
                task_id: row.try_get("task_id").map_err(persist_error)?,
                environment_id: environment_id.to_owned(),
            });
        }

        if !candidates.is_empty() {
            let (locked_tasks, locked_attempts, locked_leases) =
                lock_candidates_in_order(txn, &candidates).await?;
            for candidate in &candidates {
                let Some(lease) = locked_leases.get(&candidate.lease_id) else {
                    continue;
                };
                if lease.worker_id != worker_id
                    || lease.attempt_id != candidate.attempt_id
                    || !(lease.status == "claimed" || lease.status == "acked")
                {
                    continue;
                }
                let Some(task) = locked_tasks.get(&candidate.task_id) else {
                    continue;
                };
                if task.status == "cancelled" {
                    continue;
                }
                sqlx::query(
                    "UPDATE dispatch_leases SET status = 'superseded'
                     WHERE lease_id = $1 AND environment_id = $2",
                )
                .bind(&candidate.lease_id)
                .bind(environment_id)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;

                if let Some(attempt) = locked_attempts.get(&candidate.attempt_id)
                    && attempt.lease_id.as_deref() == Some(candidate.lease_id.as_str())
                    && (attempt.status == "leased" || attempt.status == "running")
                {
                    sqlx::query(
                        "UPDATE build_attempts
                         SET status = 'pending', worker_id = NULL, lease_id = NULL, updated_at = $3
                         WHERE attempt_id = $1 AND environment_id = $2",
                    )
                    .bind(&candidate.attempt_id)
                    .bind(environment_id)
                    .bind(now)
                    .execute(&mut **txn)
                    .await
                    .map_err(persist_error)?;
                    sqlx::query(
                        "UPDATE tasks SET status = 'accepted', updated_at = $3
                         WHERE task_id = $1 AND environment_id = $2",
                    )
                    .bind(&candidate.task_id)
                    .bind(environment_id)
                    .bind(now)
                    .execute(&mut **txn)
                    .await
                    .map_err(persist_error)?;
                }
            }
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
        // Global row-lock order: `worker_sessions < tasks < build_attempts < dispatch_leases`.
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

        // Lock `tasks` FIRST via `FOR UPDATE OF t SKIP LOCKED`, then lock `build_attempts`.
        let pending = sqlx::query(
            "SELECT t.task_id, a.attempt_id
             FROM tasks t
             JOIN build_attempts a
               ON a.task_id = t.task_id AND a.environment_id = t.environment_id
             WHERE a.environment_id = $1
               AND a.status = 'pending'
               AND t.status = 'accepted'
             ORDER BY a.created_at ASC, a.attempt_id ASC
             LIMIT 1
             FOR UPDATE OF t SKIP LOCKED",
        )
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(pending) = pending else {
            return Ok(None);
        };
        let task_id: String = pending.try_get("task_id").map_err(persist_error)?;
        let attempt_id: String = pending.try_get("attempt_id").map_err(persist_error)?;

        let locked_attempt = sqlx::query(
            "SELECT status FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&attempt_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(locked_attempt) = locked_attempt else {
            return Ok(None);
        };
        let attempt_status: String = locked_attempt.try_get("status").map_err(persist_error)?;
        if attempt_status != "pending" {
            return Ok(None);
        }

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

        // Lockless FK lookup, then strictly lock `tasks < build_attempts < dispatch_leases`.
        let lookup = sqlx::query(
            "SELECT l.attempt_id, a.task_id
             FROM dispatch_leases l
             JOIN build_attempts a
               ON a.attempt_id = l.attempt_id AND a.environment_id = l.environment_id
             WHERE l.lease_id = $1 AND l.environment_id = $2",
        )
        .bind(lease_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(lookup) = lookup else {
            return Err(stale_lease("lease was not found"));
        };
        let attempt_id: String = lookup.try_get("attempt_id").map_err(persist_error)?;
        let task_id: String = lookup.try_get("task_id").map_err(persist_error)?;

        let task = sqlx::query(
            "SELECT status, cl_link, commit_sha, cl_head_revision FROM tasks
             WHERE task_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&task_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(task) = task else {
            return Err(stale_lease("task was not found for this environment"));
        };
        let task_status: String = task.try_get("status").map_err(persist_error)?;
        let cl_link: Option<String> = task.try_get("cl_link").map_err(persist_error)?;
        let commit_sha: Option<String> = task.try_get("commit_sha").map_err(persist_error)?;
        let cl_head_revision: Option<i64> =
            task.try_get("cl_head_revision").map_err(persist_error)?;
        if task_status == "cancelled" {
            return Err(stale_lease("task has been cancelled"));
        }

        let attempt = sqlx::query(
            "SELECT lease_id, status, ci_generation FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&attempt_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(attempt) = attempt else {
            return Err(stale_lease("attempt was not found for this environment"));
        };
        let current_lease: Option<String> = attempt.try_get("lease_id").map_err(persist_error)?;
        let attempt_status: String = attempt.try_get("status").map_err(persist_error)?;
        let ci_generation: i64 = attempt.try_get("ci_generation").map_err(persist_error)?;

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
        let lease_attempt: String = lease.try_get("attempt_id").map_err(persist_error)?;
        if lease_worker != worker_id || lease_attempt != attempt_id {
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
            if let (Some(cl_link), Some(commit_sha), Some(head_revision)) =
                (cl_link.as_deref(), commit_sha.as_deref(), cl_head_revision)
            {
                enqueue_ci_callback_in_txn(
                    txn,
                    EnqueueCiCallback {
                        environment_id,
                        task_id: &task_id,
                        attempt_id: &attempt_id,
                        cl_link,
                        commit_sha,
                        head_revision,
                        ci_generation,
                        status: "running",
                        summary: "Build running",
                        now,
                    },
                )
                .await?;
            }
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
            sqlx::query(
                "UPDATE build_attempts
                 SET status = 'pending', worker_id = NULL, lease_id = NULL, updated_at = $3
                 WHERE attempt_id = $1 AND environment_id = $2",
            )
            .bind(&attempt_id)
            .bind(environment_id)
            .bind(now)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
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

        // Lockless FK lookup, then strictly lock `tasks < build_attempts < dispatch_leases`.
        let lookup = sqlx::query(
            "SELECT l.attempt_id, a.task_id
             FROM dispatch_leases l
             JOIN build_attempts a
               ON a.attempt_id = l.attempt_id AND a.environment_id = l.environment_id
             WHERE l.lease_id = $1 AND l.environment_id = $2",
        )
        .bind(&req.lease_id)
        .bind(&req.environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(lookup) = lookup else {
            return Err(stale_lease("lease was not found"));
        };
        let attempt_id: String = lookup.try_get("attempt_id").map_err(persist_error)?;
        let task_id: String = lookup.try_get("task_id").map_err(persist_error)?;

        let task = sqlx::query(
            "SELECT status, cl_link, commit_sha, cl_head_revision FROM tasks
             WHERE task_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&task_id)
        .bind(&req.environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(task) = task else {
            return Err(stale_lease("task was not found for this environment"));
        };
        let task_status: String = task.try_get("status").map_err(persist_error)?;
        let cl_link: Option<String> = task.try_get("cl_link").map_err(persist_error)?;
        let commit_sha: Option<String> = task.try_get("commit_sha").map_err(persist_error)?;
        let cl_head_revision: Option<i64> =
            task.try_get("cl_head_revision").map_err(persist_error)?;
        if !matches!(task_status.as_str(), "accepted" | "running") {
            return Err(stale_lease("task is already in a terminal state"));
        }

        let attempt = sqlx::query(
            "SELECT lease_id, status, worker_id, ci_generation FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&attempt_id)
        .bind(&req.environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(attempt) = attempt else {
            return Err(stale_lease("attempt was not found for this environment"));
        };
        let current_lease: Option<String> = attempt.try_get("lease_id").map_err(persist_error)?;
        let attempt_status: String = attempt.try_get("status").map_err(persist_error)?;
        let attempt_worker: Option<String> = attempt.try_get("worker_id").map_err(persist_error)?;
        let ci_generation: i64 = attempt.try_get("ci_generation").map_err(persist_error)?;
        if !(attempt_status == "leased" || attempt_status == "running")
            || current_lease.as_deref() != Some(req.lease_id.as_str())
            || attempt_worker.as_deref() != Some(req.worker_id.as_str())
        {
            return Err(stale_lease("attempt is not bound to this lease"));
        }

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
        let lease_attempt: String = lease.try_get("attempt_id").map_err(persist_error)?;
        if lease_worker != req.worker_id
            || lease_attempt != attempt_id
            || !(lease_status == "claimed" || lease_status == "acked")
        {
            return Err(stale_lease("lease is not the current active lease"));
        }

        let next_attempt_status = if req.success { "succeeded" } else { "failed" };
        let next_task_status = if req.success { "succeeded" } else { "failed" };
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
        .bind(next_attempt_status)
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
        .bind(next_task_status)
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
        if let (Some(cl_link), Some(commit_sha), Some(head_revision)) =
            (cl_link.as_deref(), commit_sha.as_deref(), cl_head_revision)
        {
            let ci_status = if req.success { "passed" } else { "failed" };
            let summary = match (req.success, req.exit_code) {
                (true, Some(code)) => format!("Build passed (exit_code={code})"),
                (true, None) => "Build passed".to_owned(),
                (false, Some(code)) => format!("Build failed (exit_code={code})"),
                (false, None) => "Build failed".to_owned(),
            };
            enqueue_ci_callback_in_txn(
                txn,
                EnqueueCiCallback {
                    environment_id: &req.environment_id,
                    task_id: &task_id,
                    attempt_id: &attempt_id,
                    cl_link,
                    commit_sha,
                    head_revision,
                    ci_generation,
                    status: ci_status,
                    summary: &summary,
                    now: req.now,
                },
            )
            .await?;
        }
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
        // Lockless candidate scan; actual row locks follow global partial order:
        // `tasks (PK ASC) < build_attempts (PK ASC) < dispatch_leases (PK ASC) < build_log_cursors (PK ASC)`.
        let rows = sqlx::query(
            "SELECT l.lease_id, l.attempt_id, l.environment_id, a.task_id
             FROM dispatch_leases l
             JOIN build_attempts a
               ON a.attempt_id = l.attempt_id AND a.environment_id = l.environment_id
             WHERE l.status IN ('claimed', 'acked') AND l.expires_at <= $1
             ORDER BY l.expires_at ASC, l.lease_id ASC
             LIMIT $2",
        )
        .bind(now)
        .bind(fetch_limit)
        .fetch_all(&mut **txn)
        .await
        .map_err(persist_error)?;
        let has_more = rows.len() as u32 > limit;
        let take = usize::min(rows.len(), limit as usize);
        let mut candidates = Vec::with_capacity(take);
        for row in rows.into_iter().take(take) {
            candidates.push(CandidateLease {
                lease_id: row.try_get("lease_id").map_err(persist_error)?,
                attempt_id: row.try_get("attempt_id").map_err(persist_error)?,
                task_id: row.try_get("task_id").map_err(persist_error)?,
                environment_id: row.try_get("environment_id").map_err(persist_error)?,
            });
        }
        if candidates.is_empty() {
            return Ok(ExpireLeasesResult {
                expired: 0,
                has_more: false,
            });
        }

        let (locked_tasks, locked_attempts, locked_leases) =
            lock_candidates_in_order(txn, &candidates).await?;

        let mut expired = 0u64;
        for candidate in &candidates {
            let Some(lease) = locked_leases.get(&candidate.lease_id) else {
                continue;
            };
            if !(lease.status == "claimed" || lease.status == "acked") || lease.expires_at > now {
                continue;
            }
            let Some(task) = locked_tasks.get(&candidate.task_id) else {
                continue;
            };
            if task.status == "cancelled" {
                continue;
            }

            sqlx::query(
                "UPDATE dispatch_leases SET status = 'expired'
                 WHERE lease_id = $1 AND environment_id = $2",
            )
            .bind(&candidate.lease_id)
            .bind(&candidate.environment_id)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;

            if let Some(attempt) = locked_attempts.get(&candidate.attempt_id)
                && attempt.lease_id.as_deref() == Some(candidate.lease_id.as_str())
                && (attempt.status == "leased" || attempt.status == "running")
            {
                let cursor_status: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM build_log_cursors
                     WHERE attempt_id = $1 AND environment_id = $2",
                )
                .bind(&candidate.attempt_id)
                .bind(&candidate.environment_id)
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
                .bind(&candidate.attempt_id)
                .bind(&candidate.environment_id)
                .bind(next_attempt_status)
                .bind(now)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;
                sqlx::query(
                    "UPDATE tasks SET status = $3, updated_at = $4
                     WHERE task_id = $1 AND environment_id = $2",
                )
                .bind(&candidate.task_id)
                .bind(&candidate.environment_id)
                .bind(next_task_status)
                .bind(now)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;
                if finalized
                    && let (Some(cl_link), Some(commit_sha), Some(head_revision)) = (
                        task.cl_link.as_deref(),
                        task.commit_sha.as_deref(),
                        task.cl_head_revision,
                    )
                {
                    enqueue_ci_callback_in_txn(
                        txn,
                        EnqueueCiCallback {
                            environment_id: &candidate.environment_id,
                            task_id: &candidate.task_id,
                            attempt_id: &candidate.attempt_id,
                            cl_link,
                            commit_sha,
                            head_revision,
                            ci_generation: attempt.ci_generation,
                            status: "failed",
                            summary: "Worker lease expired before completion",
                            now,
                        },
                    )
                    .await?;
                }
            }
            insert_lifecycle(
                txn,
                &self.next_id("evt"),
                &candidate.environment_id,
                Some(&candidate.task_id),
                Some(&candidate.attempt_id),
                "lease.expired",
                &json!({ "lease_id": candidate.lease_id, "attempt_id": candidate.attempt_id }),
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

    /// Validates an active worker lease before accepting build output chunks or log finalization.
    /// Acquires locks in global partial order (`tasks < build_attempts < dispatch_leases`),
    /// permitting callers to subsequently lock `build_log_cursors` in the same transaction.
    pub async fn validate_active_lease_for_output(
        &self,
        environment_id: &str,
        worker_id: &str,
        lease_id: &str,
        attempt_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.require_active_lease(environment_id, worker_id, lease_id, attempt_id, now)
            .await
    }

    pub async fn validate_active_lease_for_output_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        worker_id: &str,
        lease_id: &str,
        attempt_id: &str,
        now: DateTime<Utc>,
    ) -> Result<()> {
        self.require_active_lease_in_txn(txn, environment_id, worker_id, lease_id, attempt_id, now)
            .await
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

        // Lockless FK lookup, then strictly lock `tasks < build_attempts < dispatch_leases`.
        let task_id: Option<String> = sqlx::query_scalar(
            "SELECT task_id FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(task_id) = task_id else {
            return Err(stale_lease("attempt was not found for this environment"));
        };

        let task = sqlx::query(
            "SELECT status FROM tasks
             WHERE task_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&task_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(task) = task else {
            return Err(stale_lease("task was not found for this environment"));
        };
        let task_status: String = task.try_get("status").map_err(persist_error)?;
        if !matches!(task_status.as_str(), "accepted" | "running") {
            return Err(stale_lease("task is not active"));
        }

        let attempt = sqlx::query(
            "SELECT lease_id, status, worker_id FROM build_attempts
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
        let attempt_status: String = attempt.try_get("status").map_err(persist_error)?;
        let attempt_worker: Option<String> = attempt.try_get("worker_id").map_err(persist_error)?;
        if !(attempt_status == "leased" || attempt_status == "running")
            || current_lease.as_deref() != Some(lease_id)
            || attempt_worker.as_deref() != Some(worker_id)
        {
            return Err(stale_lease("attempt is not bound to this lease"));
        }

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
        Ok(())
    }
}

/// Acquires row locks across a batch of lease candidates strictly in total order:
/// `tasks (task_id ASC) < build_attempts (attempt_id ASC) < dispatch_leases (lease_id ASC)`.
async fn lock_candidates_in_order(
    txn: &mut PgTxn<'_>,
    candidates: &[CandidateLease],
) -> Result<(
    HashMap<String, LockedTask>,
    HashMap<String, LockedAttempt>,
    HashMap<String, LockedLease>,
)> {
    let mut task_keys: BTreeMap<&str, &str> = BTreeMap::new();
    let mut attempt_keys: BTreeMap<&str, &str> = BTreeMap::new();
    let mut lease_keys: BTreeMap<&str, &str> = BTreeMap::new();
    for c in candidates {
        task_keys.insert(c.task_id.as_str(), c.environment_id.as_str());
        attempt_keys.insert(c.attempt_id.as_str(), c.environment_id.as_str());
        lease_keys.insert(c.lease_id.as_str(), c.environment_id.as_str());
    }

    let mut locked_tasks = HashMap::with_capacity(task_keys.len());
    for (task_id, environment_id) in task_keys {
        let row = sqlx::query(
            "SELECT status, cl_link, commit_sha, cl_head_revision FROM tasks
             WHERE task_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(task_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        if let Some(row) = row {
            locked_tasks.insert(
                task_id.to_owned(),
                LockedTask {
                    status: row.try_get("status").map_err(persist_error)?,
                    cl_link: row.try_get("cl_link").map_err(persist_error)?,
                    commit_sha: row.try_get("commit_sha").map_err(persist_error)?,
                    cl_head_revision: row.try_get("cl_head_revision").map_err(persist_error)?,
                },
            );
        }
    }

    let mut locked_attempts = HashMap::with_capacity(attempt_keys.len());
    for (attempt_id, environment_id) in attempt_keys {
        let row = sqlx::query(
            "SELECT lease_id, status, ci_generation FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        if let Some(row) = row {
            locked_attempts.insert(
                attempt_id.to_owned(),
                LockedAttempt {
                    lease_id: row.try_get("lease_id").map_err(persist_error)?,
                    status: row.try_get("status").map_err(persist_error)?,
                    ci_generation: row.try_get("ci_generation").map_err(persist_error)?,
                },
            );
        }
    }

    let mut locked_leases = HashMap::with_capacity(lease_keys.len());
    for (lease_id, environment_id) in lease_keys {
        let row = sqlx::query(
            "SELECT worker_id, attempt_id, status, expires_at FROM dispatch_leases
             WHERE lease_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(lease_id)
        .bind(environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        if let Some(row) = row {
            locked_leases.insert(
                lease_id.to_owned(),
                LockedLease {
                    worker_id: row.try_get("worker_id").map_err(persist_error)?,
                    attempt_id: row.try_get("attempt_id").map_err(persist_error)?,
                    status: row.try_get("status").map_err(persist_error)?,
                    expires_at: row.try_get("expires_at").map_err(persist_error)?,
                },
            );
        }
    }

    Ok((locked_tasks, locked_attempts, locked_leases))
}
