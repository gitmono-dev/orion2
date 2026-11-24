//! Persistence crate for orion2 domain state.
//!
//! This crate does not implement HTTP/WS/SSE servers, JWT middleware, or
//! Mega adapters. Schema is applied with `sqlx::migrate!` from `./migrations`.

#![deny(unsafe_code)]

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
    AttemptRecord, CancelTask, CancelTaskResult, CancelledLeaseInfo, ClaimResult, CompleteAttempt,
    ExpireLeasesQuery, ExpireLeasesResult, FinalizeLogCursor, ImageListQuery, ImageListResult,
    ImageRecord, LeaseRecord, LogCursorRecord, OrionDb, RegisterImage, RegisterImageResult,
    RegisterSession, RetryTask, RetryTaskResult, SubmitTask, SubmitTaskResult,
    TargetStatusListQuery, TargetStatusListResult, TargetStatusRecord, TaskListQuery,
    TaskListResult, TaskRecord, TaskSummaryRecord, UpsertTargetStatus, WorkerSessionListQuery,
    WorkerSessionListResult, WorkerSessionRecord,
};
