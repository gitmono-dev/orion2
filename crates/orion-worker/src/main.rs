use std::collections::HashMap;
use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::Json;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use orion_contracts::TaskSourceRef;
use orion_worker::artifacts::{ArtifactUploader, BuildArtifactSummary};
use orion_worker::auth::CredentialProvider;
use orion_worker::config::{ExecutorKind, WorkerConfig, WorkspaceBackend};
use orion_worker::coordinator::{
    AbortReason, CleanupStatus, ExecutorTaskRunner, LeaseBoundEmitter, TaskAssignment,
    TaskCoordinator, TaskExecutionOutcome, TaskRunner, WorkspaceBackendRunner,
};
use orion_worker::executor::buck2_agent::{AgentErrorResponse, Buck2Agent, Buck2AgentConfig};
use orion_worker::executor::{
    BuildExecutor, DEFAULT_FLUSH_INTERVAL, DEFAULT_MAX_CHUNK_BYTES, DEFAULT_MAX_TOTAL_OUTPUT_BYTES,
    ExecError, ExecutionEvent, ExecutionOutcome, ExecutionRequest, FakeBuck2Config,
    MIN_CHUNK_BYTES, OutputChunkerConfig, RemoteBuck2Config, RemoteBuck2Executor,
    create_fake_executor_if_explicit,
};
use orion_worker::libra::{CancellationToken, LibraFetcher};
use orion_worker::parser::TargetParsingExecutor;
use orion_worker::scorpio::ScorpioWorkspaceProvider;
use orion_worker::shutdown::{
    AgentShutdownState, DEFAULT_SHUTDOWN_GRACE_PERIOD, ShutdownController, drain_agent_on_shutdown,
    run_coordinator_until_shutdown, run_worker_startup_reconcile,
};
use orion_worker::workspace::{AttemptWorkspace, WorkspaceManager};
use orion_worker::ws::{ReconnectBackoff, WsClient};
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};

const MAX_EXEC_INTERCEPT_BODY_BYTES: usize = 256 * 1024;
const EXEC_REQUEST_BODY_TIMEOUT: Duration = Duration::from_secs(10);
const AGENT_SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(15);
const AGENT_HTTP_DRAIN_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug)]
enum CliCommand {
    Run,
    Buck2Agent {
        listen: SocketAddr,
        state_root: PathBuf,
        buck2_bin: PathBuf,
    },
    Help,
}

fn parse_cli_args<I: IntoIterator<Item = String>>(args: I) -> Result<CliCommand, String> {
    let mut it = args.into_iter();
    let _program = it.next();
    let Some(subcmd) = it.next() else {
        return Err(usage_text().to_owned());
    };

    match subcmd.as_str() {
        "-h" | "--help" | "help" => Ok(CliCommand::Help),
        "run" => {
            if let Some(extra) = it.next() {
                return Err(format!("unexpected argument for `run`: '{extra}'"));
            }
            Ok(CliCommand::Run)
        }
        "buck2-agent" => {
            let mut listen: Option<SocketAddr> = None;
            let mut state_root: Option<PathBuf> = None;
            let mut buck2_bin: Option<PathBuf> = None;
            while let Some(flag) = it.next() {
                match flag.as_str() {
                    "--listen" => {
                        let val = it
                            .next()
                            .ok_or_else(|| "missing value for --listen".to_owned())?;
                        let addr = val
                            .parse::<SocketAddr>()
                            .map_err(|err| format!("invalid --listen '{val}': {err}"))?;
                        listen = Some(addr);
                    }
                    "--state-root" => {
                        let val = it
                            .next()
                            .ok_or_else(|| "missing value for --state-root".to_owned())?;
                        if val.is_empty() {
                            return Err("--state-root must not be empty".to_owned());
                        }
                        state_root = Some(PathBuf::from(val));
                    }
                    "--buck2-bin" => {
                        let val = it
                            .next()
                            .ok_or_else(|| "missing value for --buck2-bin".to_owned())?;
                        if val.is_empty() {
                            return Err("--buck2-bin must not be empty".to_owned());
                        }
                        buck2_bin = Some(PathBuf::from(val));
                    }
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    other => {
                        return Err(format!("unexpected argument for `buck2-agent`: '{other}'"));
                    }
                }
            }
            let listen = listen.ok_or_else(|| "missing required --listen <addr>".to_owned())?;
            let state_root =
                state_root.ok_or_else(|| "missing required --state-root <dir>".to_owned())?;
            let buck2_bin = buck2_bin
                .or_else(|| env::var_os("ORION_BUCK2_BIN").map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("buck2"));
            Ok(CliCommand::Buck2Agent {
                listen,
                state_root,
                buck2_bin,
            })
        }
        other => Err(format!("unknown subcommand '{other}'\n\n{}", usage_text())),
    }
}

fn usage_text() -> &'static str {
    "Usage:\n  orion-worker run\n  orion-worker buck2-agent --listen <addr> --state-root <dir> [--buck2-bin <path>]"
}

#[derive(Clone)]
struct AttemptContext {
    task_id: String,
    source: Option<TaskSourceRef>,
}

/// Bridges `TaskAssignment` metadata (`source`, `task_id`) into the execution pipeline while
/// preserving 100% of [`ExecutorTaskRunner`]'s fail-closed workspace & stop-confirmation semantics.
struct PipelineExecutor {
    inner: Arc<dyn BuildExecutor>,
    ws_mgr: Arc<WorkspaceManager>,
    libra_fetcher: Option<Arc<LibraFetcher>>,
    artifact_uploader: Arc<ArtifactUploader>,
    attempts: Arc<AsyncMutex<HashMap<String, AttemptContext>>>,
    worker_id: String,
    environment_id: String,
}

#[async_trait]
impl BuildExecutor for PipelineExecutor {
    async fn reconcile_startup(&self) -> Result<(), ExecError> {
        self.inner.reconcile_startup().await
    }

    async fn execute(
        &self,
        request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        let ctx = self.attempts.lock().await.get(&request.attempt_id).cloned();

        // Optional Libra checkout when running with `WorkspaceBackend::Libra` and configured Mega2
        // base URL. Failures return `ConfirmedFailure` (process stopped & auth dir cleaned by RAII).
        if let Some(ref fetcher) = self.libra_fetcher {
            let source = ctx.as_ref().and_then(|c| c.source.as_ref());
            let attempt_ws = AttemptWorkspace {
                attempt_id: request.attempt_id.clone(),
                attempt_iso: request.attempt_iso.clone(),
                attempt_dir: self.ws_mgr.attempts_root().join(&request.attempt_id),
                src_dir: request.workdir.clone(),
                auth_dir: self.ws_mgr.auth_root().join(&request.attempt_id),
            };
            fetcher
                .fetch_checkout(&attempt_ws, source, &cancel)
                .await
                .map_err(|err| ExecError::ConfirmedFailure {
                    reason: format!("libra checkout failed: {err}"),
                })?;
        }

        let started = Instant::now();
        let exec_result = self.inner.execute(request.clone(), event_tx, cancel).await;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        // Optional best-effort artifact summary upload (disabled by default; never interrupts
        // subsequent workspace cleanup or masks execution outcome).
        if self.artifact_uploader.is_enabled()
            && let Ok(ref outcome) = exec_result
            && let Some(ref ctx) = ctx
            && let Some(ref source) = ctx.source
        {
            let summary = BuildArtifactSummary {
                worker_id: self.worker_id.clone(),
                environment_id: self.environment_id.clone(),
                task_id: ctx.task_id.clone(),
                attempt_id: request.attempt_id.clone(),
                repo_path: source.repo_path.clone(),
                commit_sha: source.commit_sha.clone(),
                targets: request.targets.clone(),
                success: outcome.success,
                exit_code: outcome.exit_code,
                duration_ms,
                finished_at: chrono::Utc::now().to_rfc3339(),
                notes: None,
            };
            let _ = self.artifact_uploader.upload_build_summary(&summary).await;
        }

        exec_result
    }
}

struct WorkerTaskRunner {
    inner: ExecutorTaskRunner,
    attempts: Arc<AsyncMutex<HashMap<String, AttemptContext>>>,
}

#[async_trait]
impl TaskRunner for WorkerTaskRunner {
    async fn run(
        &self,
        assignment: TaskAssignment,
        emitter: LeaseBoundEmitter,
        cancel_rx: watch::Receiver<Option<AbortReason>>,
    ) -> TaskExecutionOutcome {
        self.attempts.lock().await.insert(
            assignment.attempt_id.clone(),
            AttemptContext {
                task_id: assignment.task_id.clone(),
                source: assignment.source.clone(),
            },
        );
        self.inner.run(assignment, emitter, cancel_rx).await
    }

    async fn cleanup(
        &self,
        assignment: &TaskAssignment,
        abort_reason: Option<AbortReason>,
    ) -> CleanupStatus {
        let status = self.inner.cleanup(assignment, abort_reason).await;
        self.attempts.lock().await.remove(&assignment.attempt_id);
        status
    }
}

async fn run_worker_subcommand() -> Result<(), String> {
    let config = WorkerConfig::from_env().map_err(|err| format!("configuration error: {err}"))?;
    let credentials = CredentialProvider::from_config(&config)
        .map_err(|err| format!("credential configuration error: {err}"))?;

    let ws_mgr = Arc::new(
        WorkspaceManager::new(
            &config.work_root,
            &config.cache_root,
            config.workspace_backend,
        )
        .map_err(|err| format!("workspace manager init error: {err}"))?
        .with_min_free_space_bytes(config.limits.min_free_space_bytes),
    );

    let (workspace_backend, scorpio_provider) = match config.workspace_backend {
        WorkspaceBackend::Libra => (WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)), None),
        WorkspaceBackend::ScorpioFs => {
            let provider = ScorpioWorkspaceProvider::with_timeout(
                config.scorpio_endpoint.clone(),
                &config.scorpio_store_root,
                Duration::from_secs(config.limits.http_timeout_secs),
            )
            .map_err(|err| format!("scorpio provider init error: {err}"))?;
            let runner_backend = WorkspaceBackendRunner::scorpio(provider, Arc::clone(&ws_mgr))
                .map_err(|err| format!("scorpio backend binding error: {err}"))?;
            let bound = runner_backend.scorpio_provider().map(Arc::clone);
            (runner_backend, bound)
        }
    };

    let chunker_config = OutputChunkerConfig {
        max_chunk_bytes: config
            .limits
            .output_chunk_bytes
            .clamp(MIN_CHUNK_BYTES, DEFAULT_MAX_CHUNK_BYTES),
        flush_interval: Duration::from_millis(config.limits.output_flush_ms)
            .min(DEFAULT_FLUSH_INTERVAL),
        max_total_bytes: (config.limits.output_max_bytes as u64)
            .min(DEFAULT_MAX_TOTAL_OUTPUT_BYTES),
    };

    let (base_executor, remote_buck2): (Arc<dyn BuildExecutor>, Option<Arc<RemoteBuck2Executor>>) =
        match config.executor {
            ExecutorKind::Buck2 => {
                let mut remote_cfg = RemoteBuck2Config::new(config.buck2_agent_url.clone(), 1);
                remote_cfg.chunker_config = chunker_config;
                let remote = Arc::new(
                    RemoteBuck2Executor::new(remote_cfg)
                        .map_err(|err| format!("remote buck2 executor init error: {err}"))?,
                );
                let dyn_exec: Arc<dyn BuildExecutor> =
                    Arc::clone(&remote) as Arc<dyn BuildExecutor>;
                (dyn_exec, Some(remote))
            }
            ExecutorKind::Fake => {
                let fake =
                    create_fake_executor_if_explicit(config.executor, FakeBuck2Config::default())
                        .map_err(|err| format!("fake executor init error: {err}"))?;
                (Arc::new(fake), None)
            }
        };

    // Strict startup reconcile barrier:
    // 1) O_CLOEXEC + LOCK_NB .worker_instance.lock
    // 2) O_CLOEXEC .boot_epoch.lock -> monotonic worker_boot_seq
    // 3) .worker_dirty_workspaces.json check + buck2-agent POST /v1/reconcile
    // 4) cleanup_orphans(confirmed) & scorpio.reconcile_startup(confirmed)
    let reconcile_report = run_worker_startup_reconcile(
        &ws_mgr,
        scorpio_provider.as_deref(),
        base_executor.as_ref(),
        remote_buck2.as_deref(),
    )
    .await
    .map_err(|err| format!("startup reconcile barrier error: {err}"))?;

    // Keep `_instance_lock` alive for the entire process lifetime!
    let _instance_lock = reconcile_report.instance_lock;

    let libra_fetcher = if config.workspace_backend == WorkspaceBackend::Libra {
        match config.mega2_base_url.clone() {
            Some(base_url) => {
                let fetcher = LibraFetcher::new(
                    base_url,
                    config.mega2_username.clone(),
                    config.mega2_token_file.clone(),
                )
                .map_err(|err| format!("libra fetcher init error: {err}"))?;
                Some(Arc::new(fetcher))
            }
            None => None,
        }
    } else {
        None
    };

    let artifact_uploader = Arc::new(
        ArtifactUploader::from_config(&config)
            .map_err(|err| format!("artifact uploader init error: {err}"))?,
    );

    let parsing_executor: Arc<dyn BuildExecutor> =
        Arc::new(TargetParsingExecutor::new(base_executor));
    let attempts = Arc::new(AsyncMutex::new(HashMap::new()));
    let pipeline_executor: Arc<dyn BuildExecutor> = Arc::new(PipelineExecutor {
        inner: parsing_executor,
        ws_mgr: Arc::clone(&ws_mgr),
        libra_fetcher,
        artifact_uploader,
        attempts: Arc::clone(&attempts),
        worker_id: config.worker_id.clone(),
        environment_id: config.environment_id.clone(),
    });

    let inner_runner = ExecutorTaskRunner::new(
        pipeline_executor,
        workspace_backend,
        Duration::from_secs(config.limits.build_timeout_secs),
    );
    let task_runner: Arc<dyn TaskRunner> = Arc::new(WorkerTaskRunner {
        inner: inner_runner,
        attempts,
    });

    let mut coordinator =
        TaskCoordinator::new(&config.worker_id, &config.environment_id, task_runner)
            .with_abort_grace_period(DEFAULT_SHUTDOWN_GRACE_PERIOD);
    if let Some(reason) = reconcile_report.degraded_reason {
        eprintln!("orion-worker starting in DEGRADED mode: {reason}");
        coordinator.mark_degraded(reason);
    } else {
        eprintln!(
            "orion-worker startup reconcile clean (worker_boot_seq={})",
            reconcile_report.worker_boot_seq
        );
    }

    let ws_client = WsClient::from_config(&config, credentials)
        .map_err(|err| format!("ws client init error: {err}"))?
        .with_heartbeat_interval(Duration::from_secs(config.limits.heartbeat_interval_secs))
        .with_renewal_margin_secs(config.limits.renewal_margin_secs);
    let managed_ws = ws_client.start_managed_tagged(ReconnectBackoff::default_worker());

    let shutdown = ShutdownController::new();
    let signal_task = shutdown.install_signal_handler();
    run_coordinator_until_shutdown(&mut coordinator, managed_ws, shutdown.subscribe()).await;
    signal_task.abort();
    Ok(())
}

struct HttpExecGuard {
    state: Arc<AgentShutdownState>,
    exec_id: Option<String>,
}

impl Drop for HttpExecGuard {
    fn drop(&mut self) {
        self.state.end_http_exec();
        if let Some(exec_id) = self.exec_id.take() {
            let state = Arc::clone(&self.state);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    state.untrack_exec_id(&exec_id).await;
                });
            }
        }
    }
}

async fn agent_shutdown_middleware(
    axum::extract::State(state): axum::extract::State<Arc<AgentShutdownState>>,
    req: Request,
    next: Next,
) -> Response {
    let is_exec = req.method() == axum::http::Method::POST && req.uri().path() == "/v1/exec";
    if !is_exec {
        return next.run(req).await;
    }
    if state.is_shutting_down() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(AgentErrorResponse {
                code: "AGENT_SHUTTING_DOWN".to_owned(),
                message: "buck2-agent is shutting down and refusing new executions".to_owned(),
            }),
        )
            .into_response();
    }

    state.begin_http_exec();
    let (parts, body) = req.into_parts();
    let mut shutdown_rx = state.subscribe_shutdown();
    let bytes = tokio::select! {
        biased;
        _ = shutdown_rx.wait_for(|v| *v) => {
            state.end_http_exec();
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(AgentErrorResponse {
                    code: "AGENT_SHUTTING_DOWN".to_owned(),
                    message: "buck2-agent is shutting down while reading /v1/exec body".to_owned(),
                }),
            )
                .into_response();
        }
        res = tokio::time::timeout(
            EXEC_REQUEST_BODY_TIMEOUT,
            to_bytes(body, MAX_EXEC_INTERCEPT_BODY_BYTES),
        ) => match res {
            Ok(Ok(b)) => b,
            Ok(Err(err)) => {
                state.end_http_exec();
                return (
                    StatusCode::BAD_REQUEST,
                    Json(AgentErrorResponse {
                        code: "INVALID_REQUEST".to_owned(),
                        message: format!("failed reading /v1/exec request body: {err}"),
                    }),
                )
                    .into_response();
            }
            Err(_) => {
                state.end_http_exec();
                return (
                    StatusCode::REQUEST_TIMEOUT,
                    Json(AgentErrorResponse {
                        code: "REQUEST_BODY_TIMEOUT".to_owned(),
                        message: "timed out reading /v1/exec request body".to_owned(),
                    }),
                )
                    .into_response();
            }
        }
    };

    let exec_id = serde_json::from_slice::<serde_json::Value>(&bytes)
        .ok()
        .and_then(|v| v.get("exec_id").and_then(|s| s.as_str()).map(str::to_owned));
    if let Some(ref id) = exec_id {
        state.track_exec_id(id.clone()).await;
    }

    let _guard = HttpExecGuard {
        state: Arc::clone(&state),
        exec_id,
    };

    if state.is_shutting_down() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(AgentErrorResponse {
                code: "AGENT_SHUTTING_DOWN".to_owned(),
                message: "buck2-agent is shutting down and refusing new executions".to_owned(),
            }),
        )
            .into_response();
    }

    let rebuilt = Request::from_parts(parts, Body::from(bytes));
    next.run(rebuilt).await
}

async fn run_buck2_agent_subcommand(
    listen: SocketAddr,
    state_root: PathBuf,
    buck2_bin: PathBuf,
) -> Result<(), String> {
    let mut cfg = Buck2AgentConfig::new(state_root);
    cfg.buck2_bin = buck2_bin;

    // `Buck2Agent::start` initializes `PreLockSpawner` (confirming `'R'`) strictly BEFORE opening
    // `.agent_instance.lock` (`O_CLOEXEC` + `LOCK_NB`), enables `PR_SET_CHILD_SUBREAPER`, and
    // converts startup `.agent_degraded.json`/`.inflight_execs` (or cleans `<state_root>/*`).
    let agent =
        Buck2Agent::start(cfg).map_err(|err| format!("buck2-agent startup failed: {err}"))?;
    let listener = TcpListener::bind(listen)
        .await
        .map_err(|err| format!("failed binding buck2-agent listener on {listen}: {err}"))?;
    let bound_addr = listener
        .local_addr()
        .map_err(|err| format!("failed reading bound listener address: {err}"))?;
    eprintln!(
        "orion-worker buck2-agent listening on {bound_addr} (state_root={})",
        agent.state_root().display()
    );

    let shutdown_state = AgentShutdownState::new();
    let app = Arc::clone(&agent)
        .router()
        .layer(middleware::from_fn_with_state(
            Arc::clone(&shutdown_state),
            agent_shutdown_middleware,
        ));

    let shutdown_ctrl = ShutdownController::new();
    let signal_task = shutdown_ctrl.install_signal_handler();
    let mut serve_shutdown_rx = shutdown_ctrl.subscribe();
    let mut main_shutdown_rx = shutdown_ctrl.subscribe();

    let mut serve_handle = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async move {
                let _ = serve_shutdown_rx.wait_for(|v| *v).await;
            })
            .await
    });

    // Wait until either SIGTERM/SIGINT fires or the HTTP server exits unexpectedly.
    let mut early_serve_res: Option<Result<std::io::Result<()>, tokio::task::JoinError>> = None;
    tokio::select! {
        _ = main_shutdown_rx.wait_for(|v| *v) => {}
        res = &mut serve_handle => {
            early_serve_res = Some(res);
        }
    }

    // Wake any stalled request-body readers immediately and cancel/drain all active executions
    // (each execution is either cleanly stopped to ESRCH + cleaned or persistently degraded).
    shutdown_ctrl.trigger();
    shutdown_state.mark_shutting_down();
    let settled_clean = drain_agent_on_shutdown(
        Arc::clone(&agent),
        Arc::clone(&shutdown_state),
        AGENT_SHUTDOWN_GRACE_PERIOD,
    )
    .await;
    if !settled_clean {
        eprintln!(
            "orion-worker buck2-agent shutdown persisted .agent_degraded.json for unresolved executions"
        );
    }
    signal_task.abort();

    // Bound waiting for idle/stalled HTTP connections so shutdown always finishes and reaps
    // `PreLockSpawner`.
    let serve_res = match early_serve_res {
        Some(res) => match res {
            Ok(io_res) => io_res,
            Err(join_err) => Err(std::io::Error::other(format!(
                "buck2-agent server task failed: {join_err}"
            ))),
        },
        None => match tokio::time::timeout(AGENT_HTTP_DRAIN_WAIT, &mut serve_handle).await {
            Ok(Ok(io_res)) => io_res,
            Ok(Err(join_err)) => Err(std::io::Error::other(format!(
                "buck2-agent server task failed: {join_err}"
            ))),
            Err(_) => {
                serve_handle.abort();
                let _ = serve_handle.await;
                Ok(())
            }
        },
    };

    // Wait briefly for Axum router clones to drop so `drop(agent)` reaps `PreLockSpawner` cleanly.
    let drop_deadline = Instant::now() + Duration::from_secs(5);
    while Arc::strong_count(&agent) > 1 && Instant::now() < drop_deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    drop(agent);

    serve_res.map_err(|err| format!("buck2-agent server error: {err}"))
}

#[tokio::main]
async fn main() -> ExitCode {
    let cmd = match parse_cli_args(env::args()) {
        Ok(cmd) => cmd,
        Err(msg) => {
            eprintln!("{msg}");
            return ExitCode::FAILURE;
        }
    };

    match cmd {
        CliCommand::Help => {
            println!("{}", usage_text());
            ExitCode::SUCCESS
        }
        CliCommand::Run => match run_worker_subcommand().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("orion-worker run failed: {err}");
                ExitCode::FAILURE
            }
        },
        CliCommand::Buck2Agent {
            listen,
            state_root,
            buck2_bin,
        } => match run_buck2_agent_subcommand(listen, state_root, buck2_bin).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("orion-worker buck2-agent failed: {err}");
                ExitCode::FAILURE
            }
        },
    }
}
