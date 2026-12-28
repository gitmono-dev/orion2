use chrono::{DateTime, Utc};
use orion_contracts::TaskSourceRef;
use sqlx::{PgPool, Postgres, Transaction};

use crate::clock::Clock;
use crate::ids::IdGenerator;

/// Persistence handle. Clock and ID generator are injected so tests can freeze time.
pub struct OrionDb<C, G> {
    pub(crate) pool: PgPool,
    clock: C,
    ids: G,
}

impl<C, G> OrionDb<C, G> {
    pub fn new(pool: PgPool, clock: C, ids: G) -> Self {
        Self { pool, clock, ids }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn clock(&self) -> &C {
        &self.clock
    }
}

impl<C: Clock, G: IdGenerator> OrionDb<C, G> {
    pub(crate) fn now(&self) -> DateTime<Utc> {
        self.clock.now()
    }

    pub(crate) fn next_id(&self, prefix: &'static str) -> String {
        self.ids.next(prefix)
    }

    pub async fn begin(&self) -> orion_contracts::Result<Transaction<'_, Postgres>> {
        self.pool.begin().await.map_err(persist_error)
    }
}

/// Caller-provided submit input. Generated PKs are allocated inside the transaction.
#[derive(Debug, Clone)]
pub struct SubmitTask {
    pub operation: orion_contracts::TaskOperation,
    pub environment_id: String,
    pub idempotency_key: String,
    pub targets: Vec<String>,
    pub source: Option<TaskSourceRef>,
    pub request_id: String,
    pub actor: String,
}

/// Caller-provided retry input.
#[derive(Debug, Clone)]
pub struct RetryTask {
    pub environment_id: String,
    pub task_id: String,
    pub idempotency_key: Option<String>,
    pub request_id: String,
    pub actor: String,
}

/// Caller-provided cancel input.
#[derive(Debug, Clone)]
pub struct CancelTask {
    pub environment_id: String,
    pub task_id: String,
    pub request_id: String,
    pub actor: String,
}

/// Active lease released atomically by `cancel_task`, returned for post-commit WS `Cancel` push.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelledLeaseInfo {
    pub task_id: String,
    pub worker_id: String,
    pub attempt_id: String,
    pub lease_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelTaskResult {
    pub task_id: String,
    pub attempt_id: Option<String>,
    pub status: String,
    pub cancelled_lease: Option<CancelledLeaseInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitTaskResult {
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryTaskResult {
    pub task_id: String,
    pub attempt_id: String,
    pub replayed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttemptRecord {
    pub attempt_id: String,
    pub task_id: String,
    pub environment_id: String,
    pub attempt_number: i32,
    pub status: String,
    pub worker_id: Option<String>,
    pub lease_id: Option<String>,
    pub exit_code: Option<i32>,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRecord {
    pub operation: orion_contracts::TaskOperation,
    pub task_id: String,
    pub environment_id: String,
    pub status: String,
    pub idempotency_key: String,
    pub request_targets: Vec<String>,
    pub source: Option<TaskSourceRef>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default)]
pub struct TaskListQuery {
    pub cl_link: Option<String>,
    pub commit_sha: Option<String>,
    pub repo_path: Option<String>,
    pub status: Option<String>,
    pub attempt_id: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSummaryRecord {
    pub operation: orion_contracts::TaskOperation,
    pub task_id: String,
    pub environment_id: String,
    pub attempt_id: String,
    pub matched_attempt_id: Option<String>,
    pub status: String,
    pub request_targets: Vec<String>,
    pub source: Option<TaskSourceRef>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskListResult {
    pub items: Vec<TaskSummaryRecord>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RegisterSession {
    pub environment_id: String,
    pub worker_id: String,
    pub hostname: String,
    pub credential_id: String,
    pub request_id: String,
    pub actor: String,
}

#[derive(Debug, Clone, Default)]
pub struct WorkerSessionListQuery {
    pub status: Option<String>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSessionRecord {
    pub session_id: String,
    pub environment_id: String,
    pub worker_id: String,
    pub hostname: String,
    pub status: String,
    pub last_seen_at: DateTime<Utc>,
    pub connected_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSessionListResult {
    pub items: Vec<WorkerSessionRecord>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CompleteAttempt {
    pub environment_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub request_id: String,
    pub actor: String,
    pub now: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpireLeasesQuery {
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimResult {
    pub attempt_id: String,
    pub lease_id: String,
    pub task_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseRecord {
    pub lease_id: String,
    pub attempt_id: String,
    pub environment_id: String,
    pub worker_id: String,
    pub generation: i32,
    pub status: String,
    pub claimed_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub acked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpireLeasesResult {
    pub expired: u64,
    pub has_more: bool,
}

#[derive(Debug, Clone)]
pub struct UpsertTargetStatus {
    pub environment_id: String,
    pub attempt_id: String,
    pub lease_id: String,
    pub worker_id: String,
    pub target_path: String,
    pub target_package: String,
    pub target_name: String,
    pub target_configuration: String,
    pub category: String,
    pub identifier: String,
    pub action: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetStatusRecord {
    pub status_id: String,
    pub attempt_id: String,
    pub task_id: String,
    pub environment_id: String,
    pub target_path: String,
    pub target_package: String,
    pub target_name: String,
    pub target_configuration: String,
    pub category: String,
    pub identifier: String,
    pub action: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct TargetStatusListQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetStatusListResult {
    pub items: Vec<TargetStatusRecord>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RegisterImage {
    pub environment_id: String,
    pub digest: String,
    pub size_bytes: Option<i64>,
    pub request_id: String,
    pub actor: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterImageResult {
    pub image_id: String,
    pub object_key: String,
}

#[derive(Debug, Clone)]
pub struct ImageListQuery {
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageRecord {
    pub image_id: String,
    pub environment_id: String,
    pub digest: String,
    pub object_key: String,
    pub size_bytes: Option<i64>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageListResult {
    pub items: Vec<ImageRecord>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogCursorRecord {
    pub latest_committed_sequence: i64,
    pub manifest_object_key: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct FinalizeLogCursor {
    pub environment_id: String,
    pub worker_id: String,
    pub lease_id: String,
    pub attempt_id: String,
    pub manifest_object_key: String,
    pub expected_last_sequence: i64,
    pub now: DateTime<Utc>,
}

/// Idempotency namespace for caller-submitted `POST /v1/tasks` requests.
pub const IDEMPOTENCY_NS_CREATE_TASK: &str = "create_task";

/// Idempotency namespace for `mega2` webhook-created CL build tasks.
pub const IDEMPOTENCY_NS_MEGA2_WEBHOOK: &str = "mega2-webhook";

/// Machine-readable error code for stale CL head revision rejection.
pub const STALE_HEAD_REVISION_CODE: &str = orion_contracts::ErrorEnvelope::STALE_HEAD_REVISION;

/// Caller-provided CL task submit input with monotonic `head_revision` watermark serialization.
#[derive(Debug, Clone)]
pub struct SubmitClTask {
    pub operation: orion_contracts::TaskOperation,
    pub environment_id: String,
    pub idempotency_key: String,
    pub targets: Vec<String>,
    pub source: TaskSourceRef,
    pub head_revision: i64,
    pub request_id: String,
    pub actor: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitClTaskResult {
    pub task_id: String,
    pub attempt_id: String,
    pub status: String,
    pub head_revision: i64,
    pub ci_generation: i64,
    pub deduplicated: bool,
    pub cancelled_leases: Vec<CancelledLeaseInfo>,
}

/// Verified `mega2` CL webhook input for transactional replay + watermark + task creation.
#[derive(Debug, Clone)]
pub struct AcceptClWebhook {
    pub environment_id: String,
    pub event_id: String,
    pub event_type: String,
    pub body_sha256: String,
    pub replay_retention_secs: i64,
    pub targets: Vec<String>,
    pub source: TaskSourceRef,
    pub head_revision: i64,
    pub request_id: String,
    pub actor: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcceptClWebhookOutcome {
    Created,
    Deduplicated,
    IgnoredStaleRevision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptClWebhookResult {
    pub outcome: AcceptClWebhookOutcome,
    pub task_id: Option<String>,
    pub attempt_id: Option<String>,
    pub head_revision: i64,
    pub accepted_head_revision: i64,
    pub cancelled_leases: Vec<CancelledLeaseInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiCallbackOutboxRecord {
    pub id: i64,
    pub environment_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub cl_link: String,
    pub commit_sha: String,
    pub head_revision: i64,
    pub ci_generation: i64,
    pub status: String,
    pub summary: String,
    pub payload_json: Option<String>,
    pub nonce: String,
    pub state: String,
    pub lease_owner: Option<String>,
    pub lease_epoch: i64,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub attempt_count: i32,
    pub next_retry_at: DateTime<Utc>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RedriveCiCallbacksResult {
    pub redriven_count: u64,
    pub skipped_expired_count: u64,
}

pub(crate) fn persist_error(_err: sqlx::Error) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(
        orion_contracts::ErrorEnvelope::INVALID_REQUEST,
        "persistence operation failed",
    )
}

pub(crate) fn unique_violation_conflict(
    err: sqlx::Error,
    message: impl Into<String>,
) -> orion_contracts::ErrorEnvelope {
    if let sqlx::Error::Database(db_err) = &err
        && db_err.code().as_deref() == Some("23505")
    {
        return conflict(message);
    }
    persist_error(err)
}

pub(crate) fn conflict(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(orion_contracts::ErrorEnvelope::CONFLICT, message)
}

pub(crate) fn stale_head_revision(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(STALE_HEAD_REVISION_CODE, message)
}

pub(crate) fn not_found(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(orion_contracts::ErrorEnvelope::NOT_FOUND, message)
}

pub(crate) fn stale_lease(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(orion_contracts::ErrorEnvelope::STALE_LEASE, message)
}

pub(crate) fn invalid_request(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(orion_contracts::ErrorEnvelope::INVALID_REQUEST, message)
}

pub(crate) fn unavailable(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(orion_contracts::ErrorEnvelope::UNAVAILABLE, message)
}
