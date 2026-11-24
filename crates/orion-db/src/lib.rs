//! Persistence crate for orion2 domain state.
//!
//! This crate does not implement HTTP/WS/SSE servers, JWT middleware, or
//! Mega adapters. Schema is applied with `sqlx::migrate!` from `./migrations`.

#![deny(unsafe_code)]

pub mod ci_outbox;
pub mod clock;
pub mod connect;
pub mod constants;
pub mod ids;
pub mod images;
pub mod leases;
pub mod log_cursor;
pub mod migrate;
pub mod store;
pub mod target_status;
pub mod tasks;

pub use ci_outbox::{
    CI_OUTBOX_CLAIM_LIMIT_MAX, CI_OUTBOX_LIST_LIMIT_DEFAULT, CI_OUTBOX_LIST_LIMIT_MAX,
    CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX, CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MIN,
    CI_OUTBOX_REDRIVE_LIMIT_MAX,
};
pub use clock::{Clock, FrozenClock, SystemClock};
pub use connect::{
    AdvisoryLock, AdvisoryLockError, acquire_advisory_lock, advisory_lock_key, connect,
    connect_with_max_connections,
};
pub use constants::{
    EXPIRE_LEASES_LIMIT_DEFAULT, EXPIRE_LEASES_LIMIT_MAX, EXPIRE_LEASES_LIMIT_MIN, ID_PREFIXES,
    LEASE_TTL_SECS, MAX_ACTIVE_LEASES_PER_WORKER, MAX_PENDING_ATTEMPTS_PER_ENVIRONMENT,
    MAX_TARGETS_PER_TASK,
};
pub use ids::{IdGenerator, RandomIdGenerator, SeqIdGenerator};
pub use migrate::migrate;
pub use store::{
    AcceptClWebhook, AcceptClWebhookOutcome, AcceptClWebhookResult, AttemptRecord, CancelTask,
    CancelTaskResult, CancelledLeaseInfo, CiCallbackOutboxRecord, ClaimResult, CompleteAttempt,
    ExpireLeasesQuery, ExpireLeasesResult, FinalizeLogCursor, IDEMPOTENCY_NS_CREATE_TASK,
    IDEMPOTENCY_NS_MEGA2_WEBHOOK, ImageListQuery, ImageListResult, ImageRecord, LeaseRecord,
    LogCursorRecord, OrionDb, RedriveCiCallbacksResult, RegisterImage, RegisterImageResult,
    RegisterSession, RetryTask, RetryTaskResult, STALE_HEAD_REVISION_CODE, SubmitClTask,
    SubmitClTaskResult, SubmitTask, SubmitTaskResult, TargetStatusListQuery,
    TargetStatusListResult, TargetStatusRecord, TaskListQuery, TaskListResult, TaskRecord,
    TaskSummaryRecord, UpsertTargetStatus, WorkerSessionListQuery, WorkerSessionListResult,
    WorkerSessionRecord,
};
