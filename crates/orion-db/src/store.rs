use chrono::{DateTime, Utc};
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
    pub environment_id: String,
    pub idempotency_key: String,
    pub targets: Vec<String>,
    pub request_id: String,
    pub actor: String,
}

/// Caller-provided retry input.
#[derive(Debug, Clone)]
pub struct RetryTask {
    pub environment_id: String,
    pub task_id: String,
    pub request_id: String,
    pub actor: String,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRecord {
    pub task_id: String,
    pub environment_id: String,
    pub status: String,
    pub idempotency_key: String,
    pub request_targets: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

pub(crate) fn persist_error(_err: sqlx::Error) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(
        orion_contracts::ErrorEnvelope::INVALID_REQUEST,
        "persistence operation failed",
    )
}

pub(crate) fn conflict(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(orion_contracts::ErrorEnvelope::CONFLICT, message)
}

pub(crate) fn not_found(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(orion_contracts::ErrorEnvelope::NOT_FOUND, message)
}

pub(crate) fn invalid_request(message: impl Into<String>) -> orion_contracts::ErrorEnvelope {
    orion_contracts::ErrorEnvelope::new(orion_contracts::ErrorEnvelope::INVALID_REQUEST, message)
}
