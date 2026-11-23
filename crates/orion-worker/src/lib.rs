pub mod artifacts;
pub mod auth;
pub mod config;
pub mod coordinator;
pub mod executor;
pub mod libra;
pub mod mst2_fixture;
pub mod parser;
pub mod scorpio;
pub mod shutdown;
pub mod tls;
pub mod workspace;
pub mod ws;

pub use artifacts::{
    ArtifactError, ArtifactUploadOutcome, ArtifactUploader, BUILD_SUMMARY_ARTIFACT_PATH,
    BuildArtifactSummary, DEFAULT_ARTIFACT_NAMESPACE, DEFAULT_ARTIFACT_OBJECT_TYPE,
    DEFAULT_ARTIFACT_UPLOAD_TIMEOUT_SECS, MAX_ARTIFACT_PAYLOAD_BYTES, MAX_ARTIFACT_RESPONSE_BYTES,
    build_artifact_endpoint_url, validate_trusted_base_url,
};
pub use auth::{ActiveCredential, AuthError, CredentialProvider};
pub use config::{ConfigError, ExecutorKind, WorkerConfig, WorkerLimits, WorkspaceBackend};
pub use coordinator::{
    AbortReason, COORDINATOR_EVENT_CHANNEL_CAPACITY, CleanupStatus, CoordinatorError,
    CoordinatorEvent, CoordinatorStateSnapshot, ExecutorTaskRunner, FrameSink, LeaseBoundEmitter,
    TargetStatusUpdate, TaskAssignment, TaskCoordinator, TaskExecutionOutcome, TaskRunner,
    WorkspaceBackendRunner,
};
pub use executor::{
    BuildExecutor, ChunkAccumulator, DEFAULT_EXEC_EVENT_CHANNEL_CAPACITY, DEFAULT_FLUSH_INTERVAL,
    DEFAULT_MAX_AGENT_RESPONSE_BYTES, DEFAULT_MAX_CHUNK_BYTES, DEFAULT_MAX_NDJSON_LINE_BYTES,
    DEFAULT_MAX_TOTAL_OUTPUT_BYTES, DEFAULT_REMOTE_AGENT_CANCEL_TIMEOUT,
    DEFAULT_REMOTE_AGENT_CONNECT_TIMEOUT, DEFAULT_REMOTE_AGENT_RECONCILE_TIMEOUT, ExecError,
    ExecutionEvent, ExecutionOutcome, ExecutionRequest, FakeBuck2Config, FakeBuck2Executor,
    MIN_CHUNK_BYTES, OUTPUT_TRUNCATION_NOTICE, OutputChunker, OutputChunkerConfig,
    OutputChunkerStats, RemoteBuck2Config, RemoteBuck2Executor, create_fake_executor_if_explicit,
};
pub use libra::{
    CancellationToken, DEFAULT_LIBRA_FETCH_TIMEOUT_SECS, LibraCheckoutResult, LibraError,
    LibraFetcher, compose_trusted_remote_url, validate_repo_path_strict,
};
pub use mst2_fixture::{
    CanonicalErrorDetail, CanonicalErrorEnvelope, DEFAULT_FIXTURE_INSTANCE_ID, FixtureBlob,
    FixtureDirectory, MAX_FIXTURE_FILE_BYTES, MAX_JSON_REQUEST_BYTES, Mst2CapabilitiesResponse,
    Mst2DescriptorWire, Mst2Fixture, Mst2FixtureError, Mst2HealthResponse, Mst2ResolveRequest,
    Mst2ResolveResponse, Mst2ResolveTarget,
};
pub use parser::{
    MAX_PARSER_LINE_BYTES, TargetParsingExecutor, TargetStatusParser, to_ws_target_status,
};
pub use scorpio::{
    DEFAULT_SCORPIO_HTTP_TIMEOUT_SECS, MAX_SCORPIO_RESPONSE_BYTES, MST2_NAMESPACE_VIEW_DOMAIN,
    ProvisionedScorpioWorkspace, SCORPIO_WORKSPACES_SUBDIR, ScorpioDirtyState, ScorpioError,
    ScorpioHealthResponse, ScorpioHydrationState, ScorpioLeaseState, ScorpioMountState,
    ScorpioPinState, ScorpioWorkspaceProvider, ScorpioWorkspaceStatus, derive_mst2_view_id,
    validate_workspace_id,
};
pub use shutdown::{
    AgentShutdownState, BootEpochError, DEFAULT_SHUTDOWN_GRACE_PERIOD, ShutdownController,
    StartupReconcileError, StartupReconcileReport, allocate_worker_boot_seq,
    drain_agent_on_shutdown, run_coordinator_until_shutdown, run_worker_startup_reconcile,
    wait_for_os_signal,
};
pub use tls::{TlsError, build_client_tls_config};
pub use workspace::{
    ATTEMPT_SRC_DIR_NAME, ATTEMPTS_DIR_NAME, AUTH_DIR_NAME, AttemptWorkspace, BOOT_EPOCH_FILE,
    BOOT_EPOCH_LOCK_FILE, CacheEvictionReport, DEFAULT_MAX_CACHE_BYTES, DIRTY_WORKSPACES_FILE,
    DIRTY_WORKSPACES_SCHEMA_VERSION, DirtyWorkspaceEntry, DirtyWorkspacesRecord,
    MAX_ATTEMPT_ISO_LEN, OrphanCleanupReport, RESERVED_AUTH_CONTROL_FILES, SpaceProbe,
    StatvfsSpaceProbe, WORKER_INSTANCE_LOCK_FILE, WORKER_RECOVERY_LOCK_FILE, WorkerInstanceLock,
    WorkspaceError, WorkspaceManager, derive_attempt_iso, is_reserved_auth_control_file,
    validate_attempt_id, validate_attempt_iso,
};
pub use ws::{
    ActiveManagedSession, ConnectedWsSession, IncomingFrame, MAX_WS_FRAME_BYTES,
    MAX_WS_MESSAGE_BYTES, ManagedWsEvent, ManagedWsHandle, ReconnectBackoff, ServerErrorCode,
    SessionTermination, TaggedManagedWsHandle, WsClient, WsError, WsOutboundHandle, WsSessionEvent,
    decode_server_text_frame,
};
