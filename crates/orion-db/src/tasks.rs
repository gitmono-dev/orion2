use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use orion_contracts::ids::{validate_commit_sha, validate_id, validate_repo_path, validate_target};
use orion_contracts::{Result, TaskOperation, TaskSourceRef};
use serde_json::{Value, json};
use sqlx::{Postgres, Row, Transaction};

use crate::Clock;
use crate::ci_outbox::{EnqueueCiCallback, enqueue_ci_callback_in_txn};
use crate::constants::{MAX_PENDING_ATTEMPTS_PER_ENVIRONMENT, MAX_TARGETS_PER_TASK};
use crate::ids::IdGenerator;
use crate::store::{
    AcceptClWebhook, AcceptClWebhookOutcome, AcceptClWebhookResult, AttemptRecord, CancelTask,
    CancelTaskResult, CancelledLeaseInfo, IDEMPOTENCY_NS_CREATE_TASK, IDEMPOTENCY_NS_MEGA2_WEBHOOK,
    OrionDb, RetryTask, RetryTaskResult, SubmitClTask, SubmitClTaskResult, SubmitTask,
    SubmitTaskResult, TaskListQuery, TaskListResult, TaskRecord, TaskSummaryRecord, conflict,
    invalid_request, not_found, persist_error, stale_head_revision, unavailable,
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
            "SELECT task_id, request_targets::text AS request_targets, operation,
                    repo_path, commit_sha, cl_link, ref_name, cl_head_revision
             FROM tasks
             WHERE environment_id = $1
               AND idempotency_namespace = $2
               AND idempotency_key = $3
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(IDEMPOTENCY_NS_CREATE_TASK)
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
            if decode_operation(&row)? != req.operation
                || stored != expected
                || stored_source != req.source
            {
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
        let (repo_path, commit_sha, cl_link, ref_name, cl_head_revision) = match &req.source {
            Some(source) => (
                Some(source.repo_path.as_str()),
                Some(source.commit_sha.as_str()),
                source.cl_link.as_deref(),
                source.ref_name.as_deref(),
                source.head_revision,
            ),
            None => (None, None, None, None, None),
        };
        sqlx::query(
            "INSERT INTO tasks (
                task_id, environment_id, idempotency_key, status, request_targets,
                repo_path, commit_sha, cl_link, ref_name, cl_head_revision,
                created_at, updated_at, operation
             ) VALUES ($1, $2, $3, 'accepted', $4::jsonb, $5, $6, $7, $8, $9, $10, $10, $11)",
        )
        .bind(&task_id)
        .bind(&req.environment_id)
        .bind(&req.idempotency_key)
        .bind(&canonical_json)
        .bind(repo_path)
        .bind(commit_sha)
        .bind(cl_link)
        .bind(ref_name)
        .bind(cl_head_revision)
        .bind(now)
        .bind(req.operation.as_str())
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

    /// Submits a CL build task with monotonic `head_revision` watermark serialization.
    /// Global row-lock order: `environments < cl_head_watermarks < tasks < build_attempts < dispatch_leases < ci_callback_outbox`.
    pub async fn submit_cl_task_with_watermark(
        &self,
        req: SubmitClTask,
    ) -> Result<SubmitClTaskResult> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let result = self
            .submit_cl_task_with_watermark_in_txn(&mut txn, req)
            .await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(result)
    }

    pub async fn submit_cl_task_with_watermark_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: SubmitClTask,
    ) -> Result<SubmitClTaskResult> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("idempotency_key", &req.idempotency_key)?;
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;
        req.source.validate()?;
        let cl_link = req
            .source
            .cl_link
            .as_deref()
            .ok_or_else(|| invalid_request("CL task submission requires source.cl_link"))?;
        if req.head_revision < 1 {
            return Err(invalid_request("head_revision must be >= 1"));
        }
        if req.source.head_revision != Some(req.head_revision) {
            return Err(invalid_request(
                "source.head_revision must match head_revision",
            ));
        }
        let (canonical, canonical_json) =
            validate_and_encode_targets_in_txn(txn, &req.targets).await?;

        // 1. Lock `environments` first.
        self.ensure_environment_in_txn(txn, &req.environment_id)
            .await?;
        lock_environment_in_txn(txn, &req.environment_id).await?;

        // 2. Lock `cl_head_watermarks` strictly after `environments` and before `tasks`.
        let watermark = lock_cl_head_watermark_in_txn(txn, &req.environment_id, cl_link).await?;

        // Fail closed immediately on stale head_revision before consulting idempotency cache.
        if let Some((accepted_rev, _)) = &watermark
            && req.head_revision < *accepted_rev
        {
            return Err(stale_head_revision(format!(
                "head_revision {} is older than accepted watermark {}",
                req.head_revision, accepted_rev
            )));
        }

        // 3. Check idempotency key in `create_task` namespace (strictly after watermark).
        let existing = sqlx::query(
            "SELECT task_id, request_targets::text AS request_targets, operation,
                    repo_path, commit_sha, cl_link, ref_name, cl_head_revision
             FROM tasks
             WHERE environment_id = $1
               AND idempotency_namespace = $2
               AND idempotency_key = $3
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(IDEMPOTENCY_NS_CREATE_TASK)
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
            let stored_rev: Option<i64> = row.try_get("cl_head_revision").map_err(persist_error)?;
            let expected = Value::Array(
                canonical
                    .iter()
                    .map(|target| Value::String(target.clone()))
                    .collect(),
            );
            if decode_operation(&row)? != req.operation
                || stored != expected
                || stored_source.as_ref() != Some(&req.source)
                || stored_rev != Some(req.head_revision)
            {
                return Err(conflict(
                    "idempotency key already bound to a different request",
                ));
            }
            let attempt_row = sqlx::query(
                "SELECT attempt_id, ci_generation FROM build_attempts
                 WHERE task_id = $1 AND environment_id = $2 AND attempt_number = 1",
            )
            .bind(&task_id)
            .bind(&req.environment_id)
            .fetch_one(&mut **txn)
            .await
            .map_err(persist_error)?;
            let attempt_id: String = attempt_row.try_get("attempt_id").map_err(persist_error)?;
            let ci_generation: i64 = attempt_row
                .try_get("ci_generation")
                .map_err(persist_error)?;
            return Ok(SubmitClTaskResult {
                task_id,
                attempt_id,
                status: "accepted".to_owned(),
                head_revision: req.head_revision,
                ci_generation,
                deduplicated: true,
                cancelled_leases: Vec::new(),
            });
        }

        let now = self.now();
        let mut cancelled_leases = Vec::new();
        match watermark {
            None => {
                sqlx::query(
                    "INSERT INTO cl_head_watermarks (
                        environment_id, cl_link, accepted_head_revision, head_commit_sha, updated_at
                     ) VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(&req.environment_id)
                .bind(cl_link)
                .bind(req.head_revision)
                .bind(&req.source.commit_sha)
                .bind(now)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;

                // Cancel any legacy pre-0004 active CL tasks (`cl_head_revision IS NULL`) for this CL.
                cancelled_leases = self
                    .cancel_superseded_cl_tasks_in_txn(
                        txn,
                        &req.environment_id,
                        cl_link,
                        req.head_revision,
                        &req.request_id,
                        &req.actor,
                        now,
                    )
                    .await?;
            }
            Some((accepted_rev, head_sha)) => {
                if req.head_revision < accepted_rev {
                    return Err(stale_head_revision(format!(
                        "head_revision {} is older than accepted watermark {}",
                        req.head_revision, accepted_rev
                    )));
                }
                if req.head_revision == accepted_rev && req.source.commit_sha != head_sha {
                    return Err(conflict(
                        "commit_sha does not match accepted watermark for this head_revision",
                    ));
                }
                if req.head_revision > accepted_rev {
                    sqlx::query(
                        "UPDATE cl_head_watermarks
                         SET accepted_head_revision = $3, head_commit_sha = $4, updated_at = $5
                         WHERE environment_id = $1 AND cl_link = $2",
                    )
                    .bind(&req.environment_id)
                    .bind(cl_link)
                    .bind(req.head_revision)
                    .bind(&req.source.commit_sha)
                    .bind(now)
                    .execute(&mut **txn)
                    .await
                    .map_err(persist_error)?;

                    cancelled_leases = self
                        .cancel_superseded_cl_tasks_in_txn(
                            txn,
                            &req.environment_id,
                            cl_link,
                            req.head_revision,
                            &req.request_id,
                            &req.actor,
                            now,
                        )
                        .await?;
                }
            }
        }

        require_pending_capacity_in_txn(txn, &req.environment_id).await?;
        let (task_id, attempt_id, ci_generation) = self
            .insert_cl_task_rows_in_txn(
                txn,
                &req.environment_id,
                IDEMPOTENCY_NS_CREATE_TASK,
                &req.idempotency_key,
                req.operation,
                &canonical,
                &canonical_json,
                &req.source,
                cl_link,
                req.head_revision,
                &req.request_id,
                &req.actor,
                now,
            )
            .await?;

        Ok(SubmitClTaskResult {
            task_id,
            attempt_id,
            status: "accepted".to_owned(),
            head_revision: req.head_revision,
            ci_generation,
            deduplicated: false,
            cancelled_leases,
        })
    }

    /// Transactionally processes a verified `mega2` CL webhook event with replay protection,
    /// durable business-level idempotency across replay expiry, and monotonic `cl_head_watermarks`.
    /// Global row-lock order: `environments < cl_head_watermarks < webhook_replay_events < tasks < build_attempts < dispatch_leases < ci_callback_outbox`.
    pub async fn accept_cl_webhook(&self, req: AcceptClWebhook) -> Result<AcceptClWebhookResult> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        let result = self.accept_cl_webhook_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)?;
        Ok(result)
    }

    pub async fn accept_cl_webhook_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: AcceptClWebhook,
    ) -> Result<AcceptClWebhookResult> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("event_id", &req.event_id)?;
        if req.event_type.is_empty() || req.event_type.len() > 64 || req.event_type.contains("..") {
            return Err(invalid_request("webhook event_type is illegal"));
        }
        if req.body_sha256.len() != 64
            || !req
                .body_sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid_request(
                "webhook body_sha256 must be 64 lowercase hex characters",
            ));
        }
        if req.replay_retention_secs < 1 {
            return Err(invalid_request("replay_retention_secs must be >= 1"));
        }
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;
        req.source.validate()?;
        let cl_link = req
            .source
            .cl_link
            .as_deref()
            .ok_or_else(|| invalid_request("CL webhook requires source.cl_link"))?;
        if req.head_revision < 1 {
            return Err(invalid_request("head_revision must be >= 1"));
        }
        if req.source.head_revision != Some(req.head_revision) {
            return Err(invalid_request(
                "source.head_revision must match head_revision",
            ));
        }
        let (canonical, canonical_json) =
            validate_and_encode_targets_in_txn(txn, &req.targets).await?;

        // 1. Lock `environments` first.
        self.ensure_environment_in_txn(txn, &req.environment_id)
            .await?;
        lock_environment_in_txn(txn, &req.environment_id).await?;

        // 2. Lock `cl_head_watermarks` strictly after `environments` and before `tasks`.
        let watermark = lock_cl_head_watermark_in_txn(txn, &req.environment_id, cl_link).await?;

        // 3. Check `webhook_replay_events` for `(environment_id, event_id)`.
        let replay_row = sqlx::query(
            "SELECT event_type, body_sha256, task_id, attempt_id
             FROM webhook_replay_events
             WHERE environment_id = $1 AND event_id = $2
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(&req.event_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;

        if let Some(row) = replay_row {
            let stored_event_type: String = row.try_get("event_type").map_err(persist_error)?;
            let stored_body_sha: String = row.try_get("body_sha256").map_err(persist_error)?;
            if stored_event_type != req.event_type || stored_body_sha != req.body_sha256 {
                return Err(conflict(
                    "webhook event_id replayed with different event_type or body_sha256",
                ));
            }
            let task_id: Option<String> = row.try_get("task_id").map_err(persist_error)?;
            let attempt_id: Option<String> = row.try_get("attempt_id").map_err(persist_error)?;
            let accepted_head_revision = watermark
                .as_ref()
                .map(|(rev, _)| *rev)
                .unwrap_or(req.head_revision);
            let outcome = if task_id.is_some() {
                AcceptClWebhookOutcome::Deduplicated
            } else {
                AcceptClWebhookOutcome::IgnoredStaleRevision
            };
            return Ok(AcceptClWebhookResult {
                outcome,
                task_id,
                attempt_id,
                head_revision: req.head_revision,
                accepted_head_revision,
                cancelled_leases: Vec::new(),
            });
        }

        let now = self.now();
        let expires_at = now + TimeDelta::seconds(req.replay_retention_secs);
        let webhook_idem_key = format!("mega2-cl:{cl_link}:rev:{}", req.head_revision);

        // 4. Reject stale head_revision BEFORE durable business-level dedupe so that a post-purge
        //    ack-loss redrive of an older revision after head advancement returns IgnoredStaleRevision
        //    per ADR-CLB-02 (zero duplicate task, zero cancellation).
        if let Some((accepted_rev, _)) = &watermark
            && req.head_revision < *accepted_rev
        {
            insert_webhook_replay_event_in_txn(
                txn,
                &req.environment_id,
                &req.event_id,
                &req.event_type,
                &req.body_sha256,
                None,
                None,
                expires_at,
                now,
            )
            .await?;
            return Ok(AcceptClWebhookResult {
                outcome: AcceptClWebhookOutcome::IgnoredStaleRevision,
                task_id: None,
                attempt_id: None,
                head_revision: req.head_revision,
                accepted_head_revision: *accepted_rev,
                cancelled_leases: Vec::new(),
            });
        }

        // 5. Durable business-level idempotency via `tasks(environment_id, 'mega2-webhook', 'mega2-cl:{link}:rev:{rev}')`
        //    so ack-loss redrive after `webhook_replay_events` expiry never creates duplicate tasks.
        let existing_task = sqlx::query(
            "SELECT task_id, commit_sha
             FROM tasks
             WHERE environment_id = $1
               AND idempotency_namespace = $2
               AND idempotency_key = $3
             FOR UPDATE",
        )
        .bind(&req.environment_id)
        .bind(IDEMPOTENCY_NS_MEGA2_WEBHOOK)
        .bind(&webhook_idem_key)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;

        if let Some(row) = existing_task {
            let task_id: String = row.try_get("task_id").map_err(persist_error)?;
            let stored_commit: Option<String> = row.try_get("commit_sha").map_err(persist_error)?;
            if stored_commit.as_deref() != Some(req.source.commit_sha.as_str()) {
                return Err(conflict(
                    "commit_sha does not match existing webhook task for this head_revision",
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

            insert_webhook_replay_event_in_txn(
                txn,
                &req.environment_id,
                &req.event_id,
                &req.event_type,
                &req.body_sha256,
                Some(&task_id),
                Some(&attempt_id),
                expires_at,
                now,
            )
            .await?;

            let accepted_head_revision = watermark
                .as_ref()
                .map(|(rev, _)| *rev)
                .unwrap_or(req.head_revision);
            return Ok(AcceptClWebhookResult {
                outcome: AcceptClWebhookOutcome::Deduplicated,
                task_id: Some(task_id),
                attempt_id: Some(attempt_id),
                head_revision: req.head_revision,
                accepted_head_revision,
                cancelled_leases: Vec::new(),
            });
        }

        // 6. Monotonic watermark enforcement (req.head_revision >= accepted_rev guaranteed above).
        let mut cancelled_leases = Vec::new();
        match watermark {
            None => {
                sqlx::query(
                    "INSERT INTO cl_head_watermarks (
                        environment_id, cl_link, accepted_head_revision, head_commit_sha, updated_at
                     ) VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(&req.environment_id)
                .bind(cl_link)
                .bind(req.head_revision)
                .bind(&req.source.commit_sha)
                .bind(now)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;

                // Cancel any legacy pre-0004 active CL tasks (`cl_head_revision IS NULL`) for this CL.
                cancelled_leases = self
                    .cancel_superseded_cl_tasks_in_txn(
                        txn,
                        &req.environment_id,
                        cl_link,
                        req.head_revision,
                        &req.request_id,
                        &req.actor,
                        now,
                    )
                    .await?;
            }
            Some((accepted_rev, head_sha)) => {
                if req.head_revision == accepted_rev && req.source.commit_sha != head_sha {
                    return Err(conflict(
                        "commit_sha does not match accepted watermark for this head_revision",
                    ));
                }
                if req.head_revision > accepted_rev {
                    sqlx::query(
                        "UPDATE cl_head_watermarks
                         SET accepted_head_revision = $3, head_commit_sha = $4, updated_at = $5
                         WHERE environment_id = $1 AND cl_link = $2",
                    )
                    .bind(&req.environment_id)
                    .bind(cl_link)
                    .bind(req.head_revision)
                    .bind(&req.source.commit_sha)
                    .bind(now)
                    .execute(&mut **txn)
                    .await
                    .map_err(persist_error)?;

                    cancelled_leases = self
                        .cancel_superseded_cl_tasks_in_txn(
                            txn,
                            &req.environment_id,
                            cl_link,
                            req.head_revision,
                            &req.request_id,
                            &req.actor,
                            now,
                        )
                        .await?;
                }
            }
        }

        require_pending_capacity_in_txn(txn, &req.environment_id).await?;
        let (task_id, attempt_id, _ci_generation) = self
            .insert_cl_task_rows_in_txn(
                txn,
                &req.environment_id,
                IDEMPOTENCY_NS_MEGA2_WEBHOOK,
                &webhook_idem_key,
                TaskOperation::Build,
                &canonical,
                &canonical_json,
                &req.source,
                cl_link,
                req.head_revision,
                &req.request_id,
                &req.actor,
                now,
            )
            .await?;

        insert_webhook_replay_event_in_txn(
            txn,
            &req.environment_id,
            &req.event_id,
            &req.event_type,
            &req.body_sha256,
            Some(&task_id),
            Some(&attempt_id),
            expires_at,
            now,
        )
        .await?;

        Ok(AcceptClWebhookResult {
            outcome: AcceptClWebhookOutcome::Created,
            task_id: Some(task_id),
            attempt_id: Some(attempt_id),
            head_revision: req.head_revision,
            accepted_head_revision: req.head_revision,
            cancelled_leases,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn insert_cl_task_rows_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        idempotency_namespace: &str,
        idempotency_key: &str,
        operation: TaskOperation,
        canonical: &[String],
        canonical_json: &str,
        source: &TaskSourceRef,
        cl_link: &str,
        head_revision: i64,
        request_id: &str,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<(String, String, i64)> {
        let task_id = self.next_id("task");
        let attempt_id = self.next_id("att");
        sqlx::query(
            "INSERT INTO tasks (
                task_id, environment_id, idempotency_namespace, idempotency_key,
                status, request_targets, repo_path, commit_sha, cl_link, ref_name,
                cl_head_revision, created_at, updated_at, operation
             ) VALUES (
                $1, $2, $3, $4,
                'accepted', $5::jsonb, $6, $7, $8, $9,
                $10, $11, $11, $12
             )",
        )
        .bind(&task_id)
        .bind(environment_id)
        .bind(idempotency_namespace)
        .bind(idempotency_key)
        .bind(canonical_json)
        .bind(&source.repo_path)
        .bind(&source.commit_sha)
        .bind(cl_link)
        .bind(source.ref_name.as_deref())
        .bind(head_revision)
        .bind(now)
        .bind(operation.as_str())
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;

        let ci_generation: i64 = sqlx::query_scalar(
            "INSERT INTO build_attempts (
                attempt_id, task_id, environment_id, attempt_number, status,
                created_at, updated_at
             ) VALUES ($1, $2, $3, 1, 'pending', $4, $4)
             RETURNING ci_generation",
        )
        .bind(&attempt_id)
        .bind(&task_id)
        .bind(environment_id)
        .bind(now)
        .fetch_one(&mut **txn)
        .await
        .map_err(persist_error)?;

        for target_path in canonical {
            let target_id = self.next_id("tgt");
            sqlx::query(
                "INSERT INTO targets (target_id, task_id, environment_id, target_path)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&target_id)
            .bind(&task_id)
            .bind(environment_id)
            .bind(target_path)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;
        }

        let lifecycle_payload = json!({
            "attempt_id": attempt_id,
            "idempotency_key": idempotency_key,
            "cl_link": cl_link,
            "head_revision": head_revision,
        });
        insert_lifecycle(
            txn,
            &self.next_id("evt"),
            environment_id,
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
            environment_id,
            request_id,
            actor,
            "task.submit",
            "task",
            &task_id,
            now,
        )
        .await?;
        enqueue_ci_callback_in_txn(
            txn,
            EnqueueCiCallback {
                environment_id,
                task_id: &task_id,
                attempt_id: &attempt_id,
                cl_link,
                commit_sha: &source.commit_sha,
                head_revision,
                ci_generation,
                status: "pending",
                summary: "Build queued",
                now,
            },
        )
        .await?;

        Ok((task_id, attempt_id, ci_generation))
    }

    /// Atomically cancels all active (`accepted`/`running`) tasks for `(environment_id, cl_link)`
    /// whose `cl_head_revision` is NULL or strictly less than `new_head_revision`, strictly
    /// batch-acquiring all row locks in global table-rank & ascending PK order:
    /// `tasks (task_id ASC) < build_attempts (attempt_id ASC) < dispatch_leases (lease_id ASC) < ci_callback_outbox`.
    #[allow(clippy::too_many_arguments)]
    async fn cancel_superseded_cl_tasks_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        environment_id: &str,
        cl_link: &str,
        new_head_revision: i64,
        request_id: &str,
        actor: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<CancelledLeaseInfo>> {
        // Lockless candidate scan sorted by `task_id ASC`.
        let candidate_task_ids: Vec<String> = sqlx::query_scalar(
            "SELECT task_id
             FROM tasks
             WHERE environment_id = $1
               AND cl_link = $2
               AND status IN ('accepted', 'running')
               AND (cl_head_revision IS NULL OR cl_head_revision < $3)
             ORDER BY task_id ASC",
        )
        .bind(environment_id)
        .bind(cl_link)
        .bind(new_head_revision)
        .fetch_all(&mut **txn)
        .await
        .map_err(persist_error)?;

        if candidate_task_ids.is_empty() {
            return Ok(Vec::new());
        }

        // Phase 1: Lock ALL candidate `tasks` rows strictly in `task_id ASC` order.
        struct LockedSupersededTask {
            task_id: String,
            cl_link: Option<String>,
            commit_sha: Option<String>,
            cl_head_revision: Option<i64>,
        }
        let mut active_tasks: Vec<LockedSupersededTask> =
            Vec::with_capacity(candidate_task_ids.len());
        for task_id in candidate_task_ids {
            let row = sqlx::query(
                "SELECT status, cl_link, commit_sha, cl_head_revision
                 FROM tasks
                 WHERE environment_id = $1 AND task_id = $2
                 FOR UPDATE",
            )
            .bind(environment_id)
            .bind(&task_id)
            .fetch_optional(&mut **txn)
            .await
            .map_err(persist_error)?;
            let Some(row) = row else {
                continue;
            };
            let status: String = row.try_get("status").map_err(persist_error)?;
            if status != "accepted" && status != "running" {
                continue;
            }
            active_tasks.push(LockedSupersededTask {
                task_id,
                cl_link: row.try_get("cl_link").map_err(persist_error)?,
                commit_sha: row.try_get("commit_sha").map_err(persist_error)?,
                cl_head_revision: row.try_get("cl_head_revision").map_err(persist_error)?,
            });
        }
        if active_tasks.is_empty() {
            return Ok(Vec::new());
        }

        // Phase 2: Lockless lookup of latest attempt per active task, then lock ALL
        //          candidate `build_attempts` strictly in `attempt_id ASC` order.
        let mut attempt_to_task: BTreeMap<String, String> = BTreeMap::new();
        for task in &active_tasks {
            let latest_attempt_id: Option<String> = sqlx::query_scalar(
                "SELECT attempt_id
                 FROM build_attempts
                 WHERE environment_id = $1 AND task_id = $2
                 ORDER BY attempt_number DESC
                 LIMIT 1",
            )
            .bind(environment_id)
            .bind(&task.task_id)
            .fetch_optional(&mut **txn)
            .await
            .map_err(persist_error)?;
            if let Some(attempt_id) = latest_attempt_id {
                attempt_to_task.insert(attempt_id, task.task_id.clone());
            }
        }

        struct LockedSupersededAttempt {
            attempt_id: String,
            ci_generation: i64,
        }
        let mut active_attempt_by_task: HashMap<String, LockedSupersededAttempt> =
            HashMap::with_capacity(attempt_to_task.len());
        for (attempt_id, task_id) in &attempt_to_task {
            let row = sqlx::query(
                "SELECT status, ci_generation
                 FROM build_attempts
                 WHERE environment_id = $1 AND attempt_id = $2
                 FOR UPDATE",
            )
            .bind(environment_id)
            .bind(attempt_id)
            .fetch_optional(&mut **txn)
            .await
            .map_err(persist_error)?;
            let Some(row) = row else {
                continue;
            };
            let status: String = row.try_get("status").map_err(persist_error)?;
            if !matches!(status.as_str(), "pending" | "leased" | "running") {
                continue;
            }
            let ci_generation: i64 = row.try_get("ci_generation").map_err(persist_error)?;
            active_attempt_by_task.insert(
                task_id.clone(),
                LockedSupersededAttempt {
                    attempt_id: attempt_id.clone(),
                    ci_generation,
                },
            );
        }

        // Phase 3: Lockless lookup of active leases across all locked attempts, then lock ALL
        //          candidate `dispatch_leases` strictly in `lease_id ASC` order.
        let mut lease_to_attempt: BTreeMap<String, (String, String)> = BTreeMap::new();
        for (task_id, attempt) in &active_attempt_by_task {
            let lease_ids: Vec<String> = sqlx::query_scalar(
                "SELECT lease_id
                 FROM dispatch_leases
                 WHERE environment_id = $1 AND attempt_id = $2 AND status IN ('claimed', 'acked')
                 ORDER BY lease_id ASC",
            )
            .bind(environment_id)
            .bind(&attempt.attempt_id)
            .fetch_all(&mut **txn)
            .await
            .map_err(persist_error)?;
            for lease_id in lease_ids {
                lease_to_attempt.insert(lease_id, (attempt.attempt_id.clone(), task_id.clone()));
            }
        }

        let mut active_leases_by_attempt: HashMap<String, Vec<CancelledLeaseInfo>> = HashMap::new();
        for (lease_id, (attempt_id, task_id)) in &lease_to_attempt {
            let row = sqlx::query(
                "SELECT status, worker_id
                 FROM dispatch_leases
                 WHERE environment_id = $1 AND lease_id = $2
                 FOR UPDATE",
            )
            .bind(environment_id)
            .bind(lease_id)
            .fetch_optional(&mut **txn)
            .await
            .map_err(persist_error)?;
            let Some(row) = row else {
                continue;
            };
            let status: String = row.try_get("status").map_err(persist_error)?;
            if status != "claimed" && status != "acked" {
                continue;
            }
            let worker_id: String = row.try_get("worker_id").map_err(persist_error)?;
            active_leases_by_attempt
                .entry(attempt_id.clone())
                .or_default()
                .push(CancelledLeaseInfo {
                    task_id: task_id.clone(),
                    worker_id,
                    attempt_id: attempt_id.clone(),
                    lease_id: lease_id.clone(),
                });
        }

        // Phase 4: All `tasks`, `build_attempts`, and `dispatch_leases` locks are now held.
        //          Apply all mutations and enqueue `ci_callback_outbox` rows.
        let mut cancelled_leases = Vec::new();
        for task in active_tasks {
            let attempt = active_attempt_by_task.get(&task.task_id);
            let mut primary_lease: Option<CancelledLeaseInfo> = None;

            if let Some(attempt) = attempt {
                if let Some(leases) = active_leases_by_attempt.remove(&attempt.attempt_id) {
                    for lease in leases {
                        sqlx::query(
                            "UPDATE dispatch_leases SET status = 'released'
                             WHERE lease_id = $1 AND environment_id = $2",
                        )
                        .bind(&lease.lease_id)
                        .bind(environment_id)
                        .execute(&mut **txn)
                        .await
                        .map_err(persist_error)?;
                        if primary_lease.is_none() {
                            primary_lease = Some(lease.clone());
                        }
                        cancelled_leases.push(lease);
                    }
                }
                sqlx::query(
                    "UPDATE build_attempts
                     SET status = 'cancelled', worker_id = NULL, lease_id = NULL,
                         completed_at = $3, updated_at = $3
                     WHERE attempt_id = $1 AND environment_id = $2",
                )
                .bind(&attempt.attempt_id)
                .bind(environment_id)
                .bind(now)
                .execute(&mut **txn)
                .await
                .map_err(persist_error)?;
            }

            sqlx::query(
                "UPDATE tasks SET status = 'cancelled', updated_at = $3
                 WHERE environment_id = $1 AND task_id = $2",
            )
            .bind(environment_id)
            .bind(&task.task_id)
            .bind(now)
            .execute(&mut **txn)
            .await
            .map_err(persist_error)?;

            let attempt_id = attempt.map(|a| a.attempt_id.as_str());
            let lifecycle_payload = json!({
                "attempt_id": attempt_id,
                "lease_id": primary_lease.as_ref().map(|l| &l.lease_id),
                "worker_id": primary_lease.as_ref().map(|l| &l.worker_id),
            });
            insert_lifecycle(
                txn,
                &self.next_id("evt"),
                environment_id,
                Some(&task.task_id),
                attempt_id,
                "task.cancelled",
                &lifecycle_payload,
                now,
            )
            .await?;
            insert_audit(
                txn,
                &self.next_id("aud"),
                environment_id,
                request_id,
                actor,
                "task.cancel",
                "task",
                &task.task_id,
                now,
            )
            .await?;

            if let (Some(attempt), Some(cl_link), Some(commit_sha), Some(head_revision)) = (
                attempt,
                task.cl_link.as_deref(),
                task.commit_sha.as_deref(),
                task.cl_head_revision,
            ) {
                enqueue_ci_callback_in_txn(
                    txn,
                    EnqueueCiCallback {
                        environment_id,
                        task_id: &task.task_id,
                        attempt_id: &attempt.attempt_id,
                        cl_link,
                        commit_sha,
                        head_revision,
                        ci_generation: attempt.ci_generation,
                        status: "cancelled",
                        summary: "Superseded by newer CL head_revision",
                        now,
                    },
                )
                .await?;
            }
        }
        Ok(cancelled_leases)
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
        if let Some(ref key) = req.idempotency_key {
            validate_id("idempotency_key", key)?;
        }
        validate_id("request_id", &req.request_id)?;
        validate_id("actor", &req.actor)?;
        // Global row-lock order: `environments < cl_head_watermarks < tasks < build_attempts`.
        lock_environment_in_txn(txn, &req.environment_id).await?;

        // Lockless lookup of immutable `cl_link` so `cl_head_watermarks` can be locked before `tasks`.
        let lookup_cl_link: Option<Option<String>> = sqlx::query_scalar(
            "SELECT cl_link FROM tasks
             WHERE environment_id = $1 AND task_id = $2",
        )
        .bind(&req.environment_id)
        .bind(&req.task_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let locked_watermark = match lookup_cl_link.flatten() {
            Some(cl_link) => {
                lock_cl_head_watermark_in_txn(txn, &req.environment_id, &cl_link).await?
            }
            None => None,
        };

        let task = sqlx::query(
            "SELECT status, cl_link, commit_sha, cl_head_revision FROM tasks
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
        let cl_link: Option<String> = task.try_get("cl_link").map_err(persist_error)?;
        let commit_sha: Option<String> = task.try_get("commit_sha").map_err(persist_error)?;
        let cl_head_revision: Option<i64> =
            task.try_get("cl_head_revision").map_err(persist_error)?;
        if cl_link.is_some() {
            let Some(task_rev) = cl_head_revision else {
                return Err(stale_head_revision(
                    "CL task has no head_revision and cannot be retried",
                ));
            };
            if let Some((accepted_rev, head_sha)) = locked_watermark.as_ref()
                && (task_rev < *accepted_rev
                    || (task_rev == *accepted_rev
                        && commit_sha.as_deref() != Some(head_sha.as_str())))
            {
                return Err(stale_head_revision(format!(
                    "task head_revision {} is stale against accepted watermark {}",
                    task_rev, accepted_rev
                )));
            }
        }

        // Optional idempotency lookup after `tasks FOR UPDATE` and watermark verification,
        // before status/capacity checks so retries of the same key replay the original attempt_id
        // without creating extra attempts or outbox rows.
        if let Some(ref idempotency_key) = req.idempotency_key {
            let existing_attempt_id: Option<String> = sqlx::query_scalar(
                "SELECT attempt_id
                 FROM build_attempts
                 WHERE environment_id = $1
                   AND task_id = $2
                   AND idempotency_key = $3",
            )
            .bind(&req.environment_id)
            .bind(&req.task_id)
            .bind(idempotency_key)
            .fetch_optional(&mut **txn)
            .await
            .map_err(persist_error)?;
            if let Some(attempt_id) = existing_attempt_id {
                return Ok(RetryTaskResult {
                    task_id: req.task_id,
                    attempt_id,
                    replayed: true,
                });
            }
        }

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
        let ci_generation: i64 = sqlx::query_scalar(
            "INSERT INTO build_attempts (
                attempt_id, task_id, environment_id, attempt_number, status,
                idempotency_key, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, 'pending', $5, $6, $6)
             RETURNING ci_generation",
        )
        .bind(&new_attempt_id)
        .bind(&req.task_id)
        .bind(&req.environment_id)
        .bind(old_number + 1)
        .bind(req.idempotency_key.as_deref())
        .bind(now)
        .fetch_one(&mut **txn)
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
        if let (Some(cl_link), Some(commit_sha), Some(head_revision)) =
            (cl_link.as_deref(), commit_sha.as_deref(), cl_head_revision)
        {
            enqueue_ci_callback_in_txn(
                txn,
                EnqueueCiCallback {
                    environment_id: &req.environment_id,
                    task_id: &req.task_id,
                    attempt_id: &new_attempt_id,
                    cl_link,
                    commit_sha,
                    head_revision,
                    ci_generation,
                    status: "pending",
                    summary: "Build retry queued",
                    now,
                },
            )
            .await?;
        }

        Ok(RetryTaskResult {
            task_id: req.task_id,
            attempt_id: new_attempt_id,
            replayed: false,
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
            "SELECT status, cl_link, commit_sha, cl_head_revision FROM tasks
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
        let cl_link: Option<String> = task.try_get("cl_link").map_err(persist_error)?;
        let commit_sha: Option<String> = task.try_get("commit_sha").map_err(persist_error)?;
        let cl_head_revision: Option<i64> =
            task.try_get("cl_head_revision").map_err(persist_error)?;
        if task_status != "accepted" && task_status != "running" {
            return Err(conflict("task is already in a terminal state"));
        }

        // 2. Lock latest `build_attempts` row (strictly after `tasks`).
        let latest = sqlx::query(
            "SELECT attempt_id, status, lease_id, ci_generation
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
        let mut cancelled_attempt_ci_gen: Option<i64> = None;
        let mut cancelled_lease: Option<CancelledLeaseInfo> = None;

        if let Some(latest) = latest {
            let attempt_id: String = latest.try_get("attempt_id").map_err(persist_error)?;
            let attempt_status: String = latest.try_get("status").map_err(persist_error)?;
            let ci_generation: i64 = latest.try_get("ci_generation").map_err(persist_error)?;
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
                        task_id: req.task_id.clone(),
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
            cancelled_attempt_ci_gen = Some(ci_generation);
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
        if let (
            Some(attempt_id),
            Some(ci_generation),
            Some(cl_link),
            Some(commit_sha),
            Some(head_revision),
        ) = (
            cancelled_attempt_id.as_deref(),
            cancelled_attempt_ci_gen,
            cl_link.as_deref(),
            commit_sha.as_deref(),
            cl_head_revision,
        ) {
            enqueue_ci_callback_in_txn(
                txn,
                EnqueueCiCallback {
                    environment_id: &req.environment_id,
                    task_id: &req.task_id,
                    attempt_id,
                    cl_link,
                    commit_sha,
                    head_revision,
                    ci_generation,
                    status: "cancelled",
                    summary: "Build cancelled",
                    now,
                },
            )
            .await?;
        }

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
                    request_targets::text AS request_targets, operation,
                    repo_path, commit_sha, cl_link, ref_name, cl_head_revision,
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

    pub async fn list_tasks(
        &self,
        environment_id: &str,
        query: TaskListQuery,
    ) -> Result<TaskListResult> {
        validate_id("environment_id", environment_id)?;
        if let Some(cl_link) = &query.cl_link {
            validate_id("cl_link", cl_link)?;
        }
        if let Some(commit_sha) = &query.commit_sha {
            validate_commit_sha(commit_sha)?;
        }
        if let Some(repo_path) = &query.repo_path {
            validate_repo_path(repo_path)?;
        }
        if let Some(attempt_id) = &query.attempt_id {
            validate_id("attempt_id", attempt_id)?;
        }
        if let Some(status) = &query.status
            && !matches!(
                status.as_str(),
                "pending" | "leased" | "running" | "succeeded" | "failed" | "cancelled"
            )
        {
            return Err(invalid_request("task list status filter is illegal"));
        }
        let limit = query.limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return Err(invalid_request("task list limit must be 1..=100"));
        }
        let cursor = match query.cursor.as_deref() {
            Some(raw) => Some(parse_task_list_cursor(raw)?),
            None => None,
        };
        let (cursor_created_at, cursor_task_id) = match cursor {
            Some((ts, id)) => (Some(ts), Some(id)),
            None => (None, None),
        };
        let fetch_limit = i64::from(limit) + 1;
        let rows = sqlx::query(
            "SELECT t.task_id, t.environment_id,
                    latest.attempt_id AS latest_attempt_id,
                    latest.status AS latest_status,
                    t.request_targets::text AS request_targets, t.operation,
                    t.repo_path, t.commit_sha, t.cl_link, t.ref_name, t.cl_head_revision,
                    t.created_at, t.updated_at
             FROM tasks t
             JOIN LATERAL (
                 SELECT ba.attempt_id, ba.status
                 FROM build_attempts ba
                 WHERE ba.environment_id = t.environment_id
                   AND ba.task_id = t.task_id
                 ORDER BY ba.attempt_number DESC
                 LIMIT 1
             ) latest ON TRUE
             WHERE t.environment_id = $1
               AND ($2::text IS NULL OR t.cl_link = $2)
               AND ($3::text IS NULL OR t.commit_sha = $3)
               AND ($4::text IS NULL OR t.repo_path = $4)
               AND ($5::text IS NULL OR latest.status = $5)
               AND (
                   $6::text IS NULL
                   OR EXISTS (
                       SELECT 1
                       FROM build_attempts ba_match
                       WHERE ba_match.environment_id = t.environment_id
                         AND ba_match.task_id = t.task_id
                         AND ba_match.attempt_id = $6
                   )
               )
               AND (
                   $7::timestamptz IS NULL
                   OR (t.created_at, t.task_id) <= ($7, $8)
               )
             ORDER BY t.created_at DESC, t.task_id DESC
             LIMIT $9",
        )
        .bind(environment_id)
        .bind(query.cl_link.as_deref())
        .bind(query.commit_sha.as_deref())
        .bind(query.repo_path.as_deref())
        .bind(query.status.as_deref())
        .bind(query.attempt_id.as_deref())
        .bind(cursor_created_at)
        .bind(cursor_task_id.as_deref())
        .bind(fetch_limit)
        .fetch_all(&self.pool)
        .await
        .map_err(persist_error)?;

        let has_more = rows.len() as u32 > limit;
        let matched_attempt_id = query.attempt_id;
        let next_cursor = if has_more {
            let next = load_task_summary_record(&rows[limit as usize], matched_attempt_id.clone())?;
            Some(encode_task_list_cursor(&next))
        } else {
            None
        };
        let take = usize::min(rows.len(), limit as usize);
        let mut items = Vec::with_capacity(take);
        for row in rows.into_iter().take(take) {
            items.push(load_task_summary_record(&row, matched_attempt_id.clone())?);
        }
        Ok(TaskListResult { items, next_cursor })
    }
}

fn parse_task_list_cursor(raw: &str) -> Result<(DateTime<Utc>, String)> {
    let Some((time_raw, task_id)) = raw.split_once('|') else {
        return Err(invalid_request("task list cursor is malformed"));
    };
    if time_raw.is_empty() || task_id.contains('|') {
        return Err(invalid_request("task list cursor is malformed"));
    }
    validate_id("task_id", task_id)?;
    let parsed = DateTime::parse_from_rfc3339(time_raw)
        .map_err(|_| invalid_request("task list cursor timestamp is illegal"))?;
    Ok((parsed.with_timezone(&Utc), task_id.to_owned()))
}

fn encode_task_list_cursor(item: &TaskSummaryRecord) -> String {
    format!(
        "{}|{}",
        item.created_at.to_rfc3339_opts(SecondsFormat::Nanos, true),
        item.task_id
    )
}

fn load_task_summary_record(
    row: &sqlx::postgres::PgRow,
    matched_attempt_id: Option<String>,
) -> Result<TaskSummaryRecord> {
    let request_targets_text: String = row.try_get("request_targets").map_err(persist_error)?;
    let request_targets: Vec<String> = serde_json::from_str(&request_targets_text)
        .map_err(|_| invalid_request("stored request_targets is not a JSON string array"))?;
    let source = decode_source_from_row(row)?;
    Ok(TaskSummaryRecord {
        operation: decode_operation(row)?,
        task_id: row.try_get("task_id").map_err(persist_error)?,
        environment_id: row.try_get("environment_id").map_err(persist_error)?,
        attempt_id: row.try_get("latest_attempt_id").map_err(persist_error)?,
        matched_attempt_id,
        status: row.try_get("latest_status").map_err(persist_error)?,
        request_targets,
        source,
        created_at: row.try_get("created_at").map_err(persist_error)?,
        updated_at: row.try_get("updated_at").map_err(persist_error)?,
    })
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

async fn lock_cl_head_watermark_in_txn(
    txn: &mut PgTxn<'_>,
    environment_id: &str,
    cl_link: &str,
) -> Result<Option<(i64, String)>> {
    let row = sqlx::query(
        "SELECT accepted_head_revision, head_commit_sha
         FROM cl_head_watermarks
         WHERE environment_id = $1 AND cl_link = $2
         FOR UPDATE",
    )
    .bind(environment_id)
    .bind(cl_link)
    .fetch_optional(&mut **txn)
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

async fn validate_and_encode_targets_in_txn(
    txn: &mut PgTxn<'_>,
    targets: &[String],
) -> Result<(Vec<String>, String)> {
    let canonical = canonicalize_targets(targets)?;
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
    Ok((canonical, canonical_json))
}

#[allow(clippy::too_many_arguments)]
async fn insert_webhook_replay_event_in_txn(
    txn: &mut PgTxn<'_>,
    environment_id: &str,
    event_id: &str,
    event_type: &str,
    body_sha256: &str,
    task_id: Option<&str>,
    attempt_id: Option<&str>,
    expires_at: DateTime<Utc>,
    created_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO webhook_replay_events (
            environment_id, event_id, event_type, body_sha256,
            task_id, attempt_id, expires_at, created_at
         ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(environment_id)
    .bind(event_id)
    .bind(event_type)
    .bind(body_sha256)
    .bind(task_id)
    .bind(attempt_id)
    .bind(expires_at)
    .bind(created_at)
    .execute(&mut **txn)
    .await
    .map_err(persist_error)?;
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

fn decode_operation(row: &sqlx::postgres::PgRow) -> Result<TaskOperation> {
    match row.try_get::<&str, _>("operation").map_err(persist_error)? {
        "build" => Ok(TaskOperation::Build),
        "test" => Ok(TaskOperation::Test),
        _ => Err(invalid_request("invalid stored task operation")),
    }
}

fn decode_source_from_row(row: &sqlx::postgres::PgRow) -> Result<Option<TaskSourceRef>> {
    let repo_path: Option<String> = row.try_get("repo_path").map_err(persist_error)?;
    let commit_sha: Option<String> = row.try_get("commit_sha").map_err(persist_error)?;
    let cl_link: Option<String> = row.try_get("cl_link").map_err(persist_error)?;
    let ref_name: Option<String> = row.try_get("ref_name").map_err(persist_error)?;
    let head_revision: Option<i64> = row.try_get("cl_head_revision").map_err(persist_error)?;
    match (repo_path, commit_sha) {
        (Some(repo_path), Some(commit_sha)) => {
            let source = TaskSourceRef {
                repo_path,
                commit_sha,
                cl_link,
                ref_name,
                head_revision,
            };
            source.validate_read()?;
            Ok(Some(source))
        }
        (None, None) if cl_link.is_none() && ref_name.is_none() && head_revision.is_none() => {
            Ok(None)
        }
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
        operation: decode_operation(&row)?,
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
