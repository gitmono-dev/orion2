pub mod auth;
pub mod config;
pub mod coordinator;
pub mod tls;
pub mod ws;

pub use auth::{ActiveCredential, AuthError, CredentialProvider};
pub use config::{ConfigError, ExecutorKind, WorkerConfig, WorkerLimits, WorkspaceBackend};
pub use coordinator::{
    AbortReason, COORDINATOR_EVENT_CHANNEL_CAPACITY, CleanupStatus, CoordinatorError,
    CoordinatorEvent, CoordinatorStateSnapshot, FrameSink, LeaseBoundEmitter, TargetStatusUpdate,
    TaskAssignment, TaskCoordinator, TaskExecutionOutcome, TaskRunner,
};
pub use tls::{TlsError, build_client_tls_config};
pub use ws::{
    ActiveManagedSession, ConnectedWsSession, IncomingFrame, MAX_WS_FRAME_BYTES,
    MAX_WS_MESSAGE_BYTES, ManagedWsEvent, ManagedWsHandle, ReconnectBackoff, ServerErrorCode,
    SessionTermination, TaggedManagedWsHandle, WsClient, WsError, WsOutboundHandle, WsSessionEvent,
    decode_server_text_frame,
};
