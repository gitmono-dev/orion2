use chrono::{DateTime, Utc};
use orion_contracts::ids::{validate_id, validate_target};
use orion_contracts::{Result, TaskSourceRef};
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};

use crate::Clock;
use crate::constants::{MAX_PENDING_ATTEMPTS_PER_ENVIRONMENT, MAX_TARGETS_PER_TASK};
use crate::ids::IdGenerator;
use crate::store::{
    AttemptRecord, CancelTask, CancelTaskResult, CancelledLeaseInfo, OrionDb, RetryTask,
    RetryTaskResult, SubmitTask, SubmitTaskResult, TaskRecord, conflict, invalid_request,
    not_found, persist_error, unavailable,
};

pub type PgTxn<'a> = Transaction<'a, Postgres>;

impl<C: Clock, G: IdGenerator> OrionDb<C, G> {
    pub async fn ensure_environment(&self, environment_id: &str) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.ensure_environment_in_txn(&mut txn, environment_id)
            .await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn ensure_environment_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
    ) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        let now = self.now();
        sqlx::query(
            "INSERT INTO environments (environment_id, created_at)
             VALUES ($1, $2)
             ON CONFLICT (environment_id) DO NOTHING",
        )
        .bind(environment_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        Ok(())
    }

    pub async fn submit_task(&self, req: SubmitTask) -> Result<SubmitTaskResult> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let result = self.submit_task_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(result)
    }

    pub async fn submit_task_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: SubmitTask,
    ) -> Result<SubmitTaskResult> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("idempotency_key", &req.idempotency_key)?;
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;
        if let Some(source) = &req.source {
            source.validate()?;
        }
        let canonical = canonicalize_targets(&req.targets)?;
        let canonical_json = serde_json::to_string(&canonical)
            .map_err(|_| invalid_request("canonical targets could not be encoded"))?;
        let size: i32 = sqlx::query_scalar("SELECT octet_length($1::jsonb::text)")
            .bind(&canonical_json)
            .fetch_one(&mut **txn)
            .await
            .map_err(persist_error)?;
        if size > 65536 {
            return Err(invalid_request(
                "canonical request_targets exceeds 65536 bytes",
            ));
        }

        self.ensure_environment_in_txn(txn, &req.environment_id)
            .await?;
        lock_environment_in_txn(txn, &req.environment_id).await?;

        let existing = sqlx::query(
            "SELECT task_id, request_targets::text AS request_targets,
                    repo_path, commit_sha, cl_link, ref_name
             FROM tasks
             WHERE environment_id = $1 AND idempotency_key = $2
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(&req.idempotency_key)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;

        if let Some(row) = existing {
            let task_id: String = row.try_get("task_id").map_err(persist_error)?;
            let stored_text: String = row.try_get("request_targets").map_err(persist_error)?;
            let stored: Value = serde_json::from_str(&stored_text)
                .map_err(|_| invalid_request("stored targets"))?;
            let stored_source = decode_source_from_row(&row)?;
            let expected = Value::Array(
                canonical
                    .iter()
                    .map(|target| Value::String(target.clone()))
                    .collect(),
            );
            if stored != expected || stored_source != req.source {
                return Err(conflict(
                    "idempotency key already bound to a different request",
                ));
            }
            let attempt_id: String = sqlx::query_scalar(
                "SELECT attempt_id FROM build_attempts
                 WHERE task_id = $1 AND environment_id = $2 AND attempt_number = 1",
            )
            .bind(&task_id)
            .bind(&req.environment_id)
            .fetch_one(&mut **txn)
            .await
            .map_err(persist_error)?;
            return Ok(SubmitTaskResult {
                task_id,
                attempt_id,
                status: "accepted".to_owned(),
            });
        }

        require_pending_capacity_in_txn(txn, &req.environment_id).await?;
        let now = self.now();
        let task_id = self.next_id("task");
        let attempt_id = self.next_id("att");
        let (repo_path, commit_sha, cl_link, ref_name) = match &req.source {
            Some(source) => (
                Some(source.repo_path.as_str()),
                Some(source.commit_sha.as_str()),
                source.cl_link.as_deref(),
                source.ref_name.as_deref(),
            ),
            None => (None, None, None, None),
        };
        sqlx::query(
            "INSERT INTO tasks (
                task_id, environment_id, idempotency_key, status, request_targets,
                repo_path, commit_sha, cl_link, ref_name,
                created_at, updated_at
             ) VALUES ($1, $2, $3, 'accepted', $4::jsonb, $5, $6, $7, $8, $9, $9)",
        )
        .bind(&task_id)
        .bind(&req.environment_id)
        .bind(&req.idempotency_key)
        .bind(&canonical_json)
        .bind(repo_path)
        .bind(commit_sha)
        .bind(cl_link)
        .bind(ref_name)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;

        sqlx::query(
            "INSERT INTO build_attempts (
                attempt_id, task_id, environment_id, attempt_number, status,
                created_at, updated_at
             ) VALUES ($1, $2, $3, 1, 'pending', $4, $4)",
        )
        .bind(&attempt_id)
        .bind(&task_id)
        .bind(&req.environment_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;

        for target_path in &canonical {
            let target_id = self.next_id("tgt");
            sqlx::query(
                "INSERT INTO targets (target_id, task_id, environment_id, target_path)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&target_id)
            .bind(&task_id)
            .bind(&req.environment_id)
            .bind(target_path)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
        }

        let lifecycle_payload = json!({
            "attempt_id": attempt_id,
            "idempotency_key": req.idempotency_key,
        });
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            &req.environment_id,
            Some(&task_id),
            Some(&attempt_id),
            "task.accepted",
            &lifecycle_payload,
            now,
        )
        .await?;
        insert_audit(
            txn,
            &self.next_id("aud"),
            &req.environment_id,
            &req.request_id,
            &req.actor,
            "task.submit",
            "task",
            &task_id,
            now,
        )
        .await?;

        Ok(SubmitTaskResult {
            task_id,
            attempt_id,
            status: "accepted".to_owned(),
        })
    }

    pub async fn retry_task(&self, req: RetryTask) -> Result<RetryTaskResult> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let result = self.retry_task_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(result)
    }

    pub async fn retry_task_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: RetryTask,
    ) -> Result<RetryTaskResult> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("task_id", &req.task_id)?;
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;
        lock_environment_in_txn(txn, &req.environment_id).await?;

        let task = sqlx::query(
            "SELECT status FROM tasks
             WHERE environment_id = $1 AND task_id = $2
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(&req.task_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(task) = task else {
            return Err(not_found("task was not found in this environment"));
        };
        let task_status: String = task.try_get("status").map_err(persist_error)?;

        let latest = sqlx::query(
            "SELECT attempt_id, attempt_number, status
             FROM build_attempts
             WHERE environment_id = $1 AND task_id = $2
             ORDER BY attempt_number DESC
             LIMIT 1
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(&req.task_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(latest) = latest else {
            return Err(not_found("task was not found in this environment"));
        };
        let old_attempt_id: String = latest.try_get("attempt_id").map_err(persist_error)?;
        let old_number: i32 = latest.try_get("attempt_number").map_err(persist_error)?;
        let attempt_status: String = latest.try_get("status").map_err(persist_error)?;
        if task_status != "failed" || attempt_status != "failed" {
            return Err(conflict(
                "retry is only allowed when task and latest attempt are failed",
            ));
        }

        require_pending_capacity_in_txn(txn, &req.environment_id).await?;
        let now = self.now();
        let new_attempt_id = self.next_id("att");
        sqlx::query(
            "INSERT INTO build_attempts (
                attempt_id, task_id, environment_id, attempt_number, status,
                created_at, updated_at
             ) VALUES ($1, $2, $3, $4, 'pending', $5, $5)",
        )
        .bind(&new_attempt_id)
        .bind(&req.task_id)
        .bind(&req.environment_id)
        .bind(old_number + 1)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;

        sqlx::query(
            "UPDATE tasks SET status = 'accepted', updated_at = $3
             WHERE environment_id = $1 AND task_id = $2",
        )
        .bind(&req.environment_id)
        .bind(&req.task_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;

        let lifecycle_payload = json!({
            "old_attempt_id": old_attempt_id,
            "new_attempt_id": new_attempt_id,
        });
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            &req.environment_id,
            Some(&req.task_id),
            Some(&new_attempt_id),
            "task.retried",
            &lifecycle_payload,
            now,
        )
        .await?;
        insert_audit(
            txn,
            &self.next_id("aud"),
            &req.environment_id,
            &req.request_id,
            &req.actor,
            "task.retry",
            "task",
            &req.task_id,
            now,
        )
        .await?;

        Ok(RetryTaskResult {
            task_id: req.task_id,
            attempt_id: new_attempt_id,
        })
    }

    /// Atomically cancels an `accepted` or `running` task, strictly following the global row-lock
    /// partial order: `tasks < build_attempts < dispatch_leases`.
    pub async fn cancel_task(&self, req: CancelTask) -> Result<CancelTaskResult> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let result = self.cancel_task_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(result)
    }

    pub async fn cancel_task_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: CancelTask,
    ) -> Result<CancelTaskResult> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("task_id", &req.task_id)?;
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;

        // 1. Lock `tasks` first — unique linearization point for task cancellation.
        let task = sqlx::query(
            "SELECT status FROM tasks
             WHERE environment_id = $1 AND task_id = $2
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(&req.task_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(task) = task else {
            return Err(not_found("task was not found in this environment"));
        };
        let task_status: String = task.try_get("status").map_err(persist_error)?;
        if task_status != "accepted" && task_status != "running" {
            return Err(conflict("task is already in a terminal state"));
        }

        // 2. Lock latest `build_attempts` row (strictly after `tasks`).
        let latest = sqlx::query(
            "SELECT attempt_id, status, lease_id
             FROM build_attempts
             WHERE environment_id = $1 AND task_id = $2
             ORDER BY attempt_number DESC
             LIMIT 1
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(&req.task_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;

        let now = self.now();
        let mut cancelled_attempt_id: Option<String> = None;
        let mut cancelled_lease: Option<CancelledLeaseInfo> = None;

        if let Some(latest) = latest {
            let attempt_id: String = latest.try_get("attempt_id").map_err(persist_error)?;
            let attempt_status: String = latest.try_get("status").map_err(persist_error)?;
            if !matches!(attempt_status.as_str(), "pending" | "leased" | "running") {
                return Err(conflict("task attempt is already in a terminal state"));
            }

            // 3. Lock active `dispatch_leases` in ascending PK order (strictly after `build_attempts`).
            let active_leases = sqlx::query(
                "SELECT lease_id, worker_id
                 FROM dispatch_leases
                 WHERE environment_id = $1 AND attempt_id = $2 AND status IN ('claimed', 'acked')
                 ORDER BY lease_id ASC
                 FOR UPDATE",
            )
            .bind(&req.environment_id)
            .bind(&attempt_id)
            .fetch_all(&mut **txn)
            .await
            .map_err(persist_error)?;

            for lease_row in active_leases {
                let lease_id: String = lease_row.try_get("lease_id").map_err(persist_error)?;
                let worker_id: String = lease_row.try_get("worker_id").map_err(persist_error)?;
                sqlx::query(
                    "UPDATE dispatch_leases SET status = 'released'
                     WHERE lease_id = $1 AND environment_id = $2",
                )
                .bind(&lease_id)
                .bind(&req.environment_id)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;
                if cancelled_lease.is_none() {
                    cancelled_lease = Some(CancelledLeaseInfo {
                        worker_id,
                        attempt_id: attempt_id.clone(),
                        lease_id,
                    });
                }
            }

            sqlx::query(
                "UPDATE build_attempts
                 SET status = 'cancelled', worker_id = NULL, lease_id = NULL,
                     completed_at = $3, updated_at = $3
                 WHERE attempt_id = $1 AND environment_id = $2",
            )
            .bind(&attempt_id)
            .bind(&req.environment_id)
            .bind(now)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
            cancelled_attempt_id = Some(attempt_id);
        }

        sqlx::query(
            "UPDATE tasks SET status = 'cancelled', updated_at = $3
             WHERE environment_id = $1 AND task_id = $2",
        )
        .bind(&req.environment_id)
        .bind(&req.task_id)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;

        let lifecycle_payload = json!({
            "attempt_id": cancelled_attempt_id,
            "lease_id": cancelled_lease.as_ref().map(|l| &l.lease_id),
            "worker_id": cancelled_lease.as_ref().map(|l| &l.worker_id),
        });
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            &req.environment_id,
            Some(&req.task_id),
            cancelled_attempt_id.as_deref(),
            "task.cancelled",
            &lifecycle_payload,
            now,
        )
        .await?;
        insert_audit(
            txn,
            &self.next_id("aud"),
            &req.environment_id,
            &req.request_id,
            &req.actor,
            "task.cancel",
            "task",
            &req.task_id,
            now,
        )
        .await?;

        Ok(CancelTaskResult {
            task_id: req.task_id,
            attempt_id: cancelled_attempt_id,
            status: "cancelled".to_owned(),
            cancelled_lease,
        })
    }

    pub async fn get_task(&self, environment_id: &str, task_id: &str) -> Result<TaskRecord> {
        validate_id("environment_id", environment_id)?;
        validate_id("task_id", task_id)?;
        let row = sqlx::query(
            "SELECT task_id, environment_id, status, idempotency_key,
                    request_targets::text AS request_targets,
                    repo_path, commit_sha, cl_link, ref_name,
                    created_at, updated_at
             FROM tasks
             WHERE environment_id = $1 AND task_id = $2",
        )
        .bind(environment_id)
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(persist_error)?;
        let Some(row) = row else {
            return Err(not_found("task was not found in this environment"));
        };
        load_task_record(row)
    }

    pub async fn get_latest_attempt(
        &self,
        environment_id: &str,
        task_id: &str,
    ) -> Result<AttemptRecord> {
        validate_id("environment_id", environment_id)?;
        validate_id("task_id", task_id)?;
        let row = sqlx::query(
            "SELECT attempt_id, task_id, environment_id, attempt_number, status,
                    worker_id, lease_id, exit_code, created_at, started_at, completed_at, updated_at
             FROM build_attempts
             WHERE environment_id = $1 AND task_id = $2
             ORDER BY attempt_number DESC
             LIMIT 1",
        )
        .bind(environment_id)
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(persist_error)?;
        let Some(row) = row else {
            return Err(not_found("task was not found in this environment"));
        };
        Ok(AttemptRecord {
            attempt_id: row.try_get("attempt_id").map_err(persist_error)?,
            task_id: row.try_get("task_id").map_err(persist_error)?,
            environment_id: row.try_get("environment_id").map_err(persist_error)?,
            attempt_number: row.try_get("attempt_number").map_err(persist_error)?,
            status: row.try_get("status").map_err(persist_error)?,
            worker_id: row.try_get("worker_id").map_err(persist_error)?,
            lease_id: row.try_get("lease_id").map_err(persist_error)?,
            exit_code: row.try_get("exit_code").map_err(persist_error)?,
            created_at: row.try_get("created_at").map_err(persist_error)?,
            started_at: row.try_get("started_at").map_err(persist_error)?,
            completed_at: row.try_get("completed_at").map_err(persist_error)?,
            updated_at: row.try_get("updated_at").map_err(persist_error)?,
        })
    }
}

async fn lock_environment_in_txn(txn: &mut PgTxn<'_>, environment_id: &str) -> Result<()> {
    let locked =
        sqlx::query("SELECT environment_id FROM environments WHERE environment_id = $1 FOR UPDATE")
            .bind(environment_id)
            .fetch_optional(&mut **txn)
            .await
            .map_err(persist_error)?;
    if locked.is_none() {
        return Err(not_found("task was not found in this environment"));
    }
    Ok(())
}

async fn require_pending_capacity_in_txn(txn: &mut PgTxn<'_>, environment_id: &str) -> Result<()> {
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM build_attempts WHERE environment_id = $1 AND status = 'pending'",
    )
    .bind(environment_id)
    .fetch_one(&mut **txn)
    .await
    .map_err(persist_error)?;
    if pending >= i64::from(MAX_PENDING_ATTEMPTS_PER_ENVIRONMENT) {
        return Err(unavailable("pending attempt queue is full"));
    }
    Ok(())
}

fn canonicalize_targets(targets: &[String]) -> Result<Vec<String>> {
    if targets.is_empty() {
        return Err(invalid_request("targets must not be empty"));
    }
    let mut seen = Vec::new();
    let mut canonical = Vec::new();
    for target in targets {
        validate_target(target)?;
        if !seen.iter().any(|existing: &String| existing == target) {
            seen.push(target.clone());
            canonical.push(target.clone());
        }
    }
    if canonical.is_empty() {
        return Err(invalid_request("targets must not be empty"));
    }
    if canonical.len() > MAX_TARGETS_PER_TASK as usize {
        return Err(invalid_request(
            "unique targets exceed MAX_TARGETS_PER_TASK",
        ));
    }
    Ok(canonical)
}

fn decode_source_from_row(row: &sqlx::postgres::PgRow) -> Result<Option<TaskSourceRef>> {
    let repo_path: Option<String> = row.try_get("repo_path").map_err(persist_error)?;
    let commit_sha: Option<String> = row.try_get("commit_sha").map_err(persist_error)?;
    let cl_link: Option<String> = row.try_get("cl_link").map_err(persist_error)?;
    let ref_name: Option<String> = row.try_get("ref_name").map_err(persist_error)?;
    match (repo_path, commit_sha) {
        (Some(repo_path), Some(commit_sha)) => {
            let source = TaskSourceRef {
                repo_path,
                commit_sha,
                cl_link,
                ref_name,
            };
            source.validate()?;
            Ok(Some(source))
        }
        (None, None) if cl_link.is_none() && ref_name.is_none() => Ok(None),
        _ => Err(invalid_request(
            "stored task source columns are inconsistent",
        )),
    }
}

fn load_task_record(row: sqlx::postgres::PgRow) -> Result<TaskRecord> {
    let request_targets_text: String = row.try_get("request_targets").map_err(persist_error)?;
    let request_targets: Vec<String> = serde_json::from_str(&request_targets_text)
        .map_err(|_| invalid_request("stored request_targets is not a JSON string array"))?;
    let source = decode_source_from_row(&row)?;
    Ok(TaskRecord {
        task_id: row.try_get("task_id").map_err(persist_error)?,
        environment_id: row.try_get("environment_id").map_err(persist_error)?,
        status: row.try_get("status").map_err(persist_error)?,
        idempotency_key: row.try_get("idempotency_key").map_err(persist_error)?,
        request_targets,
        source,
        created_at: row.try_get("created_at").map_err(persist_error)?,
        updated_at: row.try_get("updated_at").map_err(persist_error)?,
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_lifecycle(
    txn: &mut PgTxn<'_>,
    event_id: &str,
    environment_id: &str,
    task_id: Option<&str>,
    attempt_id: Option<&str>,
    event_type: &str,
    payload: &Value,
    created_at: DateTime<Utc>,
) -> Result<()> {
    let payload = serde_json::to_string(payload)
        .map_err(|_| invalid_request("lifecycle payload could not be encoded"))?;
    sqlx::query(
        "INSERT INTO lifecycle_events (
            event_id, environment_id, task_id, attempt_id, event_type, payload, created_at
         ) VALUES ($1, $2, $3, $4, $5, $6::jsonb, $7)",
    )
    .bind(event_id)
    .bind(environment_id)
    .bind(task_id)
    .bind(attempt_id)
    .bind(event_type)
    .bind(payload)
    .bind(created_at)
    .execute(&mut **txn)
    .await
    .map_err(persist_error)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_audit(
    txn: &mut PgTxn<'_>,
    audit_id: &str,
    environment_id: &str,
    request_id: &str,
    actor: &str,
    action: &str,
    resource_type: &str,
    resource_id: &str,
    created_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_events (
            audit_id, environment_id, request_id, actor, action, resource_type, resource_id, payload, created_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, '{}'::jsonb, $8)
         ON CONFLICT (environment_id, request_id, action, resource_id) DO NOTHING",
    )
    .bind(audit_id)
    .bind(environment_id)
    .bind(request_id)
    .bind(actor)
    .bind(action)
    .bind(resource_type)
    .bind(resource_id)
    .bind(created_at)
    .execute(&mut **txn)
    .await
    .map_err(persist_error)?;
    Ok(())
}
