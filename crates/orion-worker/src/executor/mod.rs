pub mod buck2_agent;
pub mod buck2_remote;
pub mod chunker;
pub(crate) mod compile_scope;
pub mod fake;

use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;
use tokio::sync::mpsc;

use crate::config::ExecutorKind;
use crate::coordinator::TargetStatusUpdate;
use crate::libra::CancellationToken;

pub use buck2_agent::{
    AGENT_DEGRADED_FILE, AGENT_INSTANCE_LOCK_FILE, AGENT_RECOVERY_LOCK_FILE, AgentDegradedRecord,
    AgentErrorResponse, AgentExecEvent, AgentExecRequest, AgentHealthResponse, Buck2Agent,
    Buck2AgentConfig, Buck2AgentError, CancelExecResponse, ClearDegradedResponse, ExecLifecycle,
    ExecTerminalOutcome, INFLIGHT_EXECS_DIR, InflightExecRecord, PreLockSpawner,
    RECONCILE_OWNER_FILE, ReconcileOwnerRecord, ReconcileRequest, ReconcileResponse,
    confirm_pgid_stopped, validate_attempt_iso, validate_exec_id, validate_worker_target,
    verify_clean_and_clear_degraded, verify_clean_and_clear_degraded_locked,
};
pub use buck2_remote::{
    DEFAULT_MAX_AGENT_RESPONSE_BYTES, DEFAULT_MAX_NDJSON_LINE_BYTES,
    DEFAULT_REMOTE_AGENT_CANCEL_TIMEOUT, DEFAULT_REMOTE_AGENT_CONNECT_TIMEOUT,
    DEFAULT_REMOTE_AGENT_RECONCILE_TIMEOUT, RemoteBuck2Config, RemoteBuck2Executor,
};
pub use chunker::{
    ChunkAccumulator, DEFAULT_FLUSH_INTERVAL, DEFAULT_MAX_CHUNK_BYTES,
    DEFAULT_MAX_TOTAL_OUTPUT_BYTES, MIN_CHUNK_BYTES, OUTPUT_TRUNCATION_NOTICE, OutputChunker,
    OutputChunkerConfig, OutputChunkerStats,
};
pub use fake::{FakeBuck2Config, FakeBuck2Executor};

/// Default bounded channel capacity for streaming `ExecutionEvent`s from a `BuildExecutor` to the
/// coordinator emitter (zero unbounded memory buffering).
pub const DEFAULT_EXEC_EVENT_CHANNEL_CAPACITY: usize = 64;

/// Inputs passed to [`BuildExecutor::execute`] for a single attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionRequest {
    pub operation: orion_contracts::TaskOperation,
    /// Opaque derived CL identity. Never a filesystem path or an authorization grant.
    pub compile_scope: Option<[u8; 32]>,
    pub attempt_id: String,
    pub attempt_iso: String,
    pub workdir: PathBuf,
    pub targets: Vec<String>,
    pub timeout: Duration,
}

/// Bounded streaming events emitted by a [`BuildExecutor`] during an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionEvent {
    TargetProgress(TargetStatusUpdate),
    OutputChunk(String),
}

/// Terminal outcome of an attempt whose execution process has been **confirmed stopped** and
/// whose executor-side cleanup has succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionOutcome {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub timed_out: bool,
}

/// Executor error contract explicitly distinguishing:
/// - confirmed-stop failures (`InvalidRequest`, `ConfirmedFailure`), where workspace cleanup is safe;
/// - **unconfirmed stop** (`UnconfirmedStop`), where a build process may still hold files in the
///   shared workspace; and
/// - **cleanup failed after exit** (`CleanupFailedDegraded`), where the process exited cleanly but
///   post-exit executor cleanup (`buck-out/<attempt_iso>` / `<state_root>/<attempt_iso>`) failed.
///
/// Both `UnconfirmedStop` and `CleanupFailedDegraded` (as well as `Degraded`) MUST cause the
/// coordinator to preserve the shared workspace, refuse `Complete(success=true)`, and immediately
/// transition to `Degraded`.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ExecError {
    #[error("executor rejected invalid request: {reason}")]
    InvalidRequest { reason: String },
    #[error("executor failed with confirmed process stop: {reason}")]
    ConfirmedFailure { reason: String },
    #[error(
        "executor stop could not be confirmed (workspace must be preserved and worker degraded): {reason}"
    )]
    UnconfirmedStop { reason: String },
    #[error(
        "executor process exited but post-exit cleanup failed (workspace must be preserved and worker degraded): {reason}"
    )]
    CleanupFailedDegraded { reason: String },
    #[error("executor is degraded and refusing new executions: {reason}")]
    Degraded { reason: String },
}

impl ExecError {
    /// Returns `true` when the shared workspace MUST NOT be deleted and the worker MUST enter
    /// `Degraded` immediately.
    pub fn requires_workspace_preservation_and_degrade(&self) -> bool {
        matches!(
            self,
            Self::UnconfirmedStop { .. }
                | Self::CleanupFailedDegraded { .. }
                | Self::Degraded { .. }
        )
    }

    pub fn is_unconfirmed_stop(&self) -> bool {
        matches!(self, Self::UnconfirmedStop { .. })
    }

    pub fn is_cleanup_failed_degraded(&self) -> bool {
        matches!(self, Self::CleanupFailedDegraded { .. })
    }

    pub fn dirty_reason_tag(&self) -> &'static str {
        match self {
            Self::UnconfirmedStop { .. } => "exec_unconfirmed_stop",
            Self::CleanupFailedDegraded { .. } => "exec_cleanup_failed_degraded",
            Self::Degraded { .. } => "exec_degraded",
            Self::InvalidRequest { .. } => "exec_invalid_request",
            Self::ConfirmedFailure { .. } => "exec_confirmed_failure",
        }
    }
}

/// Abstract build execution engine implemented by [`FakeBuck2Executor`] (explicit test mode only)
/// and remote `buck2-agent` executors.
#[async_trait]
pub trait BuildExecutor: Send + Sync {
    async fn execute(
        &self,
        request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError>;

    /// Startup reconciliation hook (defaults to `Ok(())` for stateless/fake executors).
    async fn reconcile_startup(&self) -> Result<(), ExecError> {
        Ok(())
    }
}

/// Constructs [`FakeBuck2Executor`] ONLY when `kind == ExecutorKind::Fake`.
///
/// Explicitly rejects `ExecutorKind::Buck2` so production defaults can NEVER silently fall back
/// to the fake executor.
pub fn create_fake_executor_if_explicit(
    kind: ExecutorKind,
    config: FakeBuck2Config,
) -> Result<FakeBuck2Executor, ExecError> {
    FakeBuck2Executor::from_executor_kind(kind, config)
}
