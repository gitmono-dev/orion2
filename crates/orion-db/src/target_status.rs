use chrono::{DateTime, SecondsFormat, Utc};
use orion_contracts::Result;
use orion_contracts::ids::{validate_id, validate_target};
use sqlx::Row;

use crate::Clock;
use crate::ids::IdGenerator;
use crate::store::{
    OrionDb, TargetStatusListQuery, TargetStatusListResult, TargetStatusRecord, UpsertTargetStatus,
    invalid_request, not_found, persist_error, stale_lease,
};
use crate::tasks::PgTxn;

impl<C: Clock, G: IdGenerator> OrionDb<C, G> {
    pub async fn upsert_target_status(&self, req: UpsertTargetStatus) -> Result<()> {
        let mut txn = self.pool.begin().await.map_err(persist_error)?;
        self.upsert_target_status_in_txn(&mut txn, req).await?;
        txn.commit().await.map_err(persist_error)
    }

    pub async fn upsert_target_status_in_txn(
        &self,
        txn: &mut PgTxn<'_>,
        req: UpsertTargetStatus,
    ) -> Result<()> {
        validate_id("environment_id", &req.environment_id)?;
        validate_id("attempt_id", &req.attempt_id)?;
        validate_id("lease_id", &req.lease_id)?;
        validate_id("worker_id", &req.worker_id)?;
        validate_target(&req.target_path)?;
        validate_status_field("target_package", &req.target_package, 0)?;
        validate_status_field("target_name", &req.target_name, 1)?;
        validate_status_field("target_configuration", &req.target_configuration, 0)?;
        validate_status_field("category", &req.category, 0)?;
        validate_status_field("identifier", &req.identifier, 0)?;
        validate_status_field("action", &req.action, 0)?;
        match req.status.as_str() {
            "pending" | "running" | "success" | "failed" => {}
            _ => return Err(invalid_request("target status is not allowed")),
        }

        // Lockless lookup of task_id, then strictly follow global row-lock partial order:
        // `tasks < build_attempts < dispatch_leases`.
        let task_id: Option<String> = sqlx::query_scalar(
            "SELECT task_id FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(&req.attempt_id)
        .bind(&req.environment_id)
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
        .bind(&req.environment_id)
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
            "SELECT task_id, status, worker_id, lease_id FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2
             FOR UPDATE",
        )
        .bind(&req.attempt_id)
        .bind(&req.environment_id)
        .fetch_optional(&mut **txn)
        .await
        .map_err(persist_error)?;
        let Some(attempt) = attempt else {
            return Err(stale_lease("attempt was not found for this environment"));
        };
        let task_id: String = attempt.try_get("task_id").map_err(persist_error)?;
        let attempt_status: String = attempt.try_get("status").map_err(persist_error)?;
        let attempt_worker: Option<String> = attempt.try_get("worker_id").map_err(persist_error)?;
        let attempt_lease: Option<String> = attempt.try_get("lease_id").map_err(persist_error)?;
        if !(attempt_status == "leased" || attempt_status == "running")
            || attempt_lease.as_deref() != Some(req.lease_id.as_str())
            || attempt_worker.as_deref() != Some(req.worker_id.as_str())
        {
            return Err(stale_lease("attempt is not bound to this worker lease"));
        }

        let lease = sqlx::query(
            "SELECT attempt_id, worker_id, status FROM dispatch_leases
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
        let lease_attempt: String = lease.try_get("attempt_id").map_err(persist_error)?;
        let lease_worker: String = lease.try_get("worker_id").map_err(persist_error)?;
        let lease_status: String = lease.try_get("status").map_err(persist_error)?;
        if lease_attempt != req.attempt_id
            || lease_worker != req.worker_id
            || !(lease_status == "claimed" || lease_status == "acked")
        {
            return Err(stale_lease("lease is not the current active lease"));
        }

        let target_exists: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM targets WHERE task_id = $1 AND target_path = $2",
        )
        .bind(&task_id)
        .bind(&req.target_path)
        .fetch_one(&mut **txn)
        .await
        .map_err(persist_error)?;
        if target_exists == 0 {
            return Err(not_found("target path was not found for this task"));
        }

        let now = self.now();
        let status_id = self.next_id("tst");
        sqlx::query(
            "INSERT INTO target_statuses (
                status_id, attempt_id, task_id, environment_id, target_path,
                target_package, target_name, target_configuration, category, identifier, action,
                status, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13)
             ON CONFLICT (attempt_id, target_path, category, identifier, action)
             DO UPDATE SET
                status = EXCLUDED.status,
                target_package = EXCLUDED.target_package,
                target_name = EXCLUDED.target_name,
                target_configuration = EXCLUDED.target_configuration,
                updated_at = EXCLUDED.updated_at",
        )
        .bind(&status_id)
        .bind(&req.attempt_id)
        .bind(&task_id)
        .bind(&req.environment_id)
        .bind(&req.target_path)
        .bind(&req.target_package)
        .bind(&req.target_name)
        .bind(&req.target_configuration)
        .bind(&req.category)
        .bind(&req.identifier)
        .bind(&req.action)
        .bind(&req.status)
        .bind(now)
        .execute(&mut **txn)
        .await
        .map_err(persist_error)?;
        Ok(())
    }

    pub async fn list_target_statuses(
        &self,
        environment_id: &str,
        attempt_id: &str,
        query: TargetStatusListQuery,
    ) -> Result<TargetStatusListResult> {
        validate_id("environment_id", environment_id)?;
        validate_id("attempt_id", attempt_id)?;
        let limit = query.limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return Err(invalid_request("target status list limit must be 1..=100"));
        }
        let cursor = match query.cursor.as_deref() {
            Some(raw) => Some(parse_target_status_cursor(raw)?),
            None => None,
        };
        let exists: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM build_attempts WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_one(&self.pool)
        .await
        .map_err(persist_error)?;
        if exists == 0 {
            return Err(not_found("attempt was not found for this environment"));
        }

        let fetch_limit = i64::from(limit) + 1;
        let rows = match cursor {
            Some((updated_at, status_id)) => sqlx::query(
                "SELECT status_id, attempt_id, task_id, environment_id, target_path,
                        target_package, target_name, target_configuration, category, identifier,
                        action, status, created_at, updated_at
                 FROM target_statuses
                 WHERE environment_id = $1 AND attempt_id = $2
                   AND (updated_at, status_id) >= ($3, $4)
                 ORDER BY updated_at ASC, status_id ASC
                 LIMIT $5",
            )
            .bind(environment_id)
            .bind(attempt_id)
            .bind(updated_at)
            .bind(status_id)
            .bind(fetch_limit)
            .fetch_all(&self.pool)
            .await
            .map_err(persist_error)?,
            None => sqlx::query(
                "SELECT status_id, attempt_id, task_id, environment_id, target_path,
                        target_package, target_name, target_configuration, category, identifier,
                        action, status, created_at, updated_at
                 FROM target_statuses
                 WHERE environment_id = $1 AND attempt_id = $2
                 ORDER BY updated_at ASC, status_id ASC
                 LIMIT $3",
            )
            .bind(environment_id)
            .bind(attempt_id)
            .bind(fetch_limit)
            .fetch_all(&self.pool)
            .await
            .map_err(persist_error)?,
        };
        let has_more = rows.len() as u32 > limit;
        let next_cursor = if has_more {
            let next = target_status_record(&rows[limit as usize])?;
            Some(encode_target_status_cursor(&next))
        } else {
            None
        };
        let take = usize::min(rows.len(), limit as usize);
        let mut items = Vec::with_capacity(take);
        for row in rows.into_iter().take(take) {
            items.push(target_status_record(&row)?);
        }
        Ok(TargetStatusListResult { items, next_cursor })
    }

    pub async fn get_target_status(
        &self,
        environment_id: &str,
        attempt_id: &str,
        target_path: &str,
        category: &str,
        identifier: &str,
        action: &str,
    ) -> Result<Option<TargetStatusRecord>> {
        validate_id("environment_id", environment_id)?;
        validate_id("attempt_id", attempt_id)?;
        validate_target(target_path)?;
        let exists: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM build_attempts
             WHERE attempt_id = $1 AND environment_id = $2",
        )
        .bind(attempt_id)
        .bind(environment_id)
        .fetch_one(&self.pool)
        .await
        .map_err(persist_error)?;
        if exists == 0 {
            return Err(not_found("attempt was not found for this environment"));
        }
        let row = sqlx::query(
            "SELECT status_id, attempt_id, task_id, environment_id, target_path,
                    target_package, target_name, target_configuration, category, identifier, action,
                    status, created_at, updated_at
             FROM target_statuses
             WHERE environment_id = $1 AND attempt_id = $2 AND target_path = $3
               AND category = $4 AND identifier = $5 AND action = $6",
        )
        .bind(environment_id)
        .bind(attempt_id)
        .bind(target_path)
        .bind(category)
        .bind(identifier)
        .bind(action)
        .fetch_optional(&self.pool)
        .await
        .map_err(persist_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        Ok(Some(TargetStatusRecord {
            status_id: row.try_get("status_id").map_err(persist_error)?,
            attempt_id: row.try_get("attempt_id").map_err(persist_error)?,
            task_id: row.try_get("task_id").map_err(persist_error)?,
            environment_id: row.try_get("environment_id").map_err(persist_error)?,
            target_path: row.try_get("target_path").map_err(persist_error)?,
            target_package: row.try_get("target_package").map_err(persist_error)?,
            target_name: row.try_get("target_name").map_err(persist_error)?,
            target_configuration: row.try_get("target_configuration").map_err(persist_error)?,
            category: row.try_get("category").map_err(persist_error)?,
            identifier: row.try_get("identifier").map_err(persist_error)?,
            action: row.try_get("action").map_err(persist_error)?,
            status: row.try_get("status").map_err(persist_error)?,
            created_at: row.try_get("created_at").map_err(persist_error)?,
            updated_at: row.try_get("updated_at").map_err(persist_error)?,
        }))
    }
}

fn parse_target_status_cursor(raw: &str) -> Result<(DateTime<Utc>, String)> {
    let Some((time_raw, status_id)) = raw.split_once('|') else {
        return Err(invalid_request("target status list cursor is malformed"));
    };
    if time_raw.is_empty() || status_id.contains('|') {
        return Err(invalid_request("target status list cursor is malformed"));
    }
    validate_id("status_id", status_id)?;
    let parsed = DateTime::parse_from_rfc3339(time_raw)
        .map_err(|_| invalid_request("target status list cursor timestamp is illegal"))?;
    Ok((parsed.with_timezone(&Utc), status_id.to_owned()))
}

fn encode_target_status_cursor(item: &TargetStatusRecord) -> String {
    format!(
        "{}|{}",
        item.updated_at.to_rfc3339_opts(SecondsFormat::Nanos, true),
        item.status_id
    )
}

fn target_status_record(row: &sqlx::postgres::PgRow) -> Result<TargetStatusRecord> {
    Ok(TargetStatusRecord {
        status_id: row.try_get("status_id").map_err(persist_error)?,
        attempt_id: row.try_get("attempt_id").map_err(persist_error)?,
        task_id: row.try_get("task_id").map_err(persist_error)?,
        environment_id: row.try_get("environment_id").map_err(persist_error)?,
        target_path: row.try_get("target_path").map_err(persist_error)?,
        target_package: row.try_get("target_package").map_err(persist_error)?,
        target_name: row.try_get("target_name").map_err(persist_error)?,
        target_configuration: row.try_get("target_configuration").map_err(persist_error)?,
        category: row.try_get("category").map_err(persist_error)?,
        identifier: row.try_get("identifier").map_err(persist_error)?,
        action: row.try_get("action").map_err(persist_error)?,
        status: row.try_get("status").map_err(persist_error)?,
        created_at: row.try_get("created_at").map_err(persist_error)?,
        updated_at: row.try_get("updated_at").map_err(persist_error)?,
    })
}

fn validate_status_field(field: &str, value: &str, min_chars: usize) -> Result<()> {
    let chars = value.chars().count();
    if chars < min_chars || chars > 256 {
        return Err(invalid_request(format!(
            "{field} length must be {min_chars} to 256 characters"
        )));
    }
    if value.contains("..") {
        return Err(invalid_request(format!("{field} must not contain '..'")));
    }
    Ok(())
}
