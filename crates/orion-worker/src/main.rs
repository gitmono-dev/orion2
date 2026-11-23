use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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
use futures_util::StreamExt;
use orion_contracts::TaskSourceRef;
use orion_worker::artifacts::{ArtifactUploader, BuildArtifactSummary};
use orion_worker::auth::CredentialProvider;
use orion_worker::config::{
    DEFAULT_CACHE_ROOT, DEFAULT_SCORPIO_ENDPOINT, DEFAULT_SCORPIO_STORE_ROOT, DEFAULT_WORK_ROOT,
    ExecutorKind, WorkerConfig, WorkspaceBackend,
};
use orion_worker::coordinator::{
    AbortReason, CleanupStatus, ExecutorTaskRunner, LeaseBoundEmitter, TaskAssignment,
    TaskCoordinator, TaskExecutionOutcome, TaskRunner, WorkspaceBackendRunner,
};
use orion_worker::executor::buck2_agent::{
    AgentErrorResponse, AgentHealthResponse, Buck2Agent, Buck2AgentConfig, ClearDegradedResponse,
    verify_clean_and_clear_degraded,
};
use orion_worker::executor::{
    BuildExecutor, DEFAULT_FLUSH_INTERVAL, DEFAULT_MAX_AGENT_RESPONSE_BYTES,
    DEFAULT_MAX_CHUNK_BYTES, DEFAULT_MAX_TOTAL_OUTPUT_BYTES, ExecError, ExecutionEvent,
    ExecutionOutcome, ExecutionRequest, FakeBuck2Config, MIN_CHUNK_BYTES, OutputChunkerConfig,
    RemoteBuck2Config, RemoteBuck2Executor, create_fake_executor_if_explicit,
};
use orion_worker::libra::{CancellationToken, LibraFetcher};
use orion_worker::parser::TargetParsingExecutor;
use orion_worker::scorpio::{
    SCORPIO_WORKSPACES_SUBDIR, ScorpioHealthResponse, ScorpioWorkspaceProvider,
};
use orion_worker::shutdown::{
    AgentShutdownState, DEFAULT_SHUTDOWN_GRACE_PERIOD, ShutdownController,
    allocate_worker_boot_seq, drain_agent_on_shutdown, run_coordinator_until_shutdown,
    run_worker_startup_reconcile,
};
use orion_worker::tls::build_client_tls_config;
use orion_worker::workspace::{AttemptWorkspace, WorkspaceManager};
use orion_worker::ws::{ReconnectBackoff, WsClient};
use reqwest::redirect::Policy;
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use url::Url;

const MAX_EXEC_INTERCEPT_BODY_BYTES: usize = 256 * 1024;
const EXEC_REQUEST_BODY_TIMEOUT: Duration = Duration::from_secs(10);
const AGENT_SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(15);
const AGENT_HTTP_DRAIN_WAIT: Duration = Duration::from_secs(2);
const HEALTH_PROBE_MAX_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_MEGA2_TOKEN_FILE_BYTES: u64 = 16 * 1024;

#[derive(Debug)]
enum CliCommand {
    Run {
        check_config: bool,
    },
    CheckEnvFile {
        path: PathBuf,
    },
    Buck2Agent {
        listen: SocketAddr,
        state_root: PathBuf,
        buck2_bin: PathBuf,
    },
    Buck2AgentClearDegraded {
        state_root: Option<PathBuf>,
        agent_url: Option<Url>,
        verify_clean: bool,
    },
    ClearDirtyState {
        verify_clean: bool,
        buck2_agent_url: Url,
        work_root: Option<PathBuf>,
        cache_root: Option<PathBuf>,
        workspace_backend: Option<WorkspaceBackend>,
        scorpio_endpoint: Option<Url>,
        scorpio_store_root: Option<PathBuf>,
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
            let mut check_config = false;
            for arg in it {
                match arg.as_str() {
                    "--check-config" => check_config = true,
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    other => {
                        return Err(format!("unexpected argument for `run`: '{other}'"));
                    }
                }
            }
            Ok(CliCommand::Run { check_config })
        }
        "check-env-file" => {
            let mut path: Option<PathBuf> = None;
            for arg in it {
                match arg.as_str() {
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    other if other.starts_with('-') => {
                        return Err(format!("unexpected flag for `check-env-file`: '{other}'"));
                    }
                    val => {
                        if path.is_some() {
                            return Err(format!(
                                "unexpected extra argument for `check-env-file`: '{val}'"
                            ));
                        }
                        if val.is_empty() {
                            return Err("env file path must not be empty".to_owned());
                        }
                        path = Some(PathBuf::from(val));
                    }
                }
            }
            let path =
                path.ok_or_else(|| "missing required <path> for `check-env-file`".to_owned())?;
            Ok(CliCommand::CheckEnvFile { path })
        }
        "buck2-agent" => parse_buck2_agent_args(it),
        "clear-dirty-state" => parse_clear_dirty_state_args(it),
        other => Err(format!("unknown subcommand '{other}'\n\n{}", usage_text())),
    }
}

fn parse_buck2_agent_args<I: Iterator<Item = String>>(mut it: I) -> Result<CliCommand, String> {
    let mut is_clear_degraded = false;
    let mut listen: Option<SocketAddr> = None;
    let mut state_root: Option<PathBuf> = None;
    let mut buck2_bin: Option<PathBuf> = None;
    let mut agent_url: Option<Url> = None;
    let mut verify_clean = false;

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "clear-degraded" => {
                is_clear_degraded = true;
            }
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
            "--agent-url" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value for --agent-url".to_owned())?;
                let url = Url::parse(&val)
                    .map_err(|err| format!("invalid --agent-url '{val}': {err}"))?;
                validate_agent_origin_url(&url, "--agent-url")?;
                agent_url = Some(url);
            }
            "--verify-clean" => {
                verify_clean = true;
            }
            "-h" | "--help" => return Ok(CliCommand::Help),
            other => {
                return Err(format!("unexpected argument for `buck2-agent`: '{other}'"));
            }
        }
    }

    if is_clear_degraded {
        if listen.is_some() || buck2_bin.is_some() {
            return Err(
                "`buck2-agent clear-degraded` does not accept --listen or --buck2-bin".to_owned(),
            );
        }
        if !verify_clean {
            return Err("`buck2-agent clear-degraded` requires --verify-clean".to_owned());
        }
        if agent_url.is_none() && state_root.is_none() {
            return Err(
                "`buck2-agent clear-degraded` requires either --agent-url <url> or --state-root <dir>"
                    .to_owned(),
            );
        }
        return Ok(CliCommand::Buck2AgentClearDegraded {
            state_root,
            agent_url,
            verify_clean,
        });
    }

    if verify_clean || agent_url.is_some() {
        return Err(
            "--verify-clean and --agent-url are only valid with `buck2-agent clear-degraded`"
                .to_owned(),
        );
    }

    let listen = listen.ok_or_else(|| "missing required --listen <addr>".to_owned())?;
    let state_root = state_root.ok_or_else(|| "missing required --state-root <dir>".to_owned())?;
    let buck2_bin = buck2_bin
        .or_else(|| env::var_os("ORION_BUCK2_BIN").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("buck2"));
    Ok(CliCommand::Buck2Agent {
        listen,
        state_root,
        buck2_bin,
    })
}

fn parse_clear_dirty_state_args<I: Iterator<Item = String>>(
    mut it: I,
) -> Result<CliCommand, String> {
    let mut verify_clean = false;
    let mut buck2_agent_url: Option<Url> = None;
    let mut work_root: Option<PathBuf> = None;
    let mut cache_root: Option<PathBuf> = None;
    let mut workspace_backend: Option<WorkspaceBackend> = None;
    let mut scorpio_endpoint: Option<Url> = None;
    let mut scorpio_store_root: Option<PathBuf> = None;

    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--verify-clean" => verify_clean = true,
            "--buck2-agent-url" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value for --buck2-agent-url".to_owned())?;
                let url = Url::parse(&val)
                    .map_err(|err| format!("invalid --buck2-agent-url '{val}': {err}"))?;
                validate_agent_origin_url(&url, "--buck2-agent-url")?;
                buck2_agent_url = Some(url);
            }
            "--work-root" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value for --work-root".to_owned())?;
                if val.is_empty() {
                    return Err("--work-root must not be empty".to_owned());
                }
                work_root = Some(PathBuf::from(val));
            }
            "--cache-root" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value for --cache-root".to_owned())?;
                if val.is_empty() {
                    return Err("--cache-root must not be empty".to_owned());
                }
                cache_root = Some(PathBuf::from(val));
            }
            "--workspace-backend" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value for --workspace-backend".to_owned())?;
                workspace_backend = Some(match val.as_str() {
                    "scorpiofs" => WorkspaceBackend::ScorpioFs,
                    "libra" => WorkspaceBackend::Libra,
                    other => {
                        return Err(format!(
                            "invalid --workspace-backend '{other}': expected scorpiofs or libra"
                        ));
                    }
                });
            }
            "--scorpio-endpoint" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value for --scorpio-endpoint".to_owned())?;
                let url = Url::parse(&val)
                    .map_err(|err| format!("invalid --scorpio-endpoint '{val}': {err}"))?;
                validate_agent_origin_url(&url, "--scorpio-endpoint")?;
                scorpio_endpoint = Some(url);
            }
            "--scorpio-store-root" => {
                let val = it
                    .next()
                    .ok_or_else(|| "missing value for --scorpio-store-root".to_owned())?;
                if val.is_empty() {
                    return Err("--scorpio-store-root must not be empty".to_owned());
                }
                scorpio_store_root = Some(PathBuf::from(val));
            }
            "-h" | "--help" => return Ok(CliCommand::Help),
            other => {
                return Err(format!(
                    "unexpected argument for `clear-dirty-state`: '{other}'"
                ));
            }
        }
    }

    if !verify_clean {
        return Err("`clear-dirty-state` requires --verify-clean".to_owned());
    }
    let buck2_agent_url = buck2_agent_url
        .ok_or_else(|| "`clear-dirty-state` requires --buck2-agent-url <url>".to_owned())?;

    Ok(CliCommand::ClearDirtyState {
        verify_clean,
        buck2_agent_url,
        work_root,
        cache_root,
        workspace_backend,
        scorpio_endpoint,
        scorpio_store_root,
    })
}

fn validate_agent_origin_url(url: &Url, flag_name: &str) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{flag_name} must use http or https scheme"));
    }
    if url.host_str().is_none() {
        return Err(format!("{flag_name} must contain a host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{flag_name} must not contain embedded credentials"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!("{flag_name} must not contain query or fragment"));
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(format!(
            "{flag_name} must point to origin root '/', got path '{}'",
            url.path()
        ));
    }
    Ok(())
}

fn usage_text() -> &'static str {
    "Usage:\n  \
     orion-worker run [--check-config]\n  \
     orion-worker check-env-file <path>\n  \
     orion-worker buck2-agent --listen <addr> --state-root <dir> [--buck2-bin <path>]\n  \
     orion-worker buck2-agent [--state-root <dir>] clear-degraded --verify-clean [--agent-url <url>]\n  \
     orion-worker clear-dirty-state --verify-clean --buck2-agent-url <url> [--work-root <dir>] [--cache-root <dir>] [--workspace-backend <scorpiofs|libra>] [--scorpio-endpoint <url>] [--scorpio-store-root <dir>]"
}

async fn read_bounded_http_body(
    resp: reqwest::Response,
    max_bytes: usize,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut stream = resp.bytes_stream();
    let mut out = Vec::new();
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("timed out reading HTTP response body".to_owned());
        }
        let next = tokio::time::timeout(remaining, stream.next())
            .await
            .map_err(|_| "timed out reading HTTP response body".to_owned())?;
        match next {
            Some(Ok(chunk)) => {
                if out.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(format!(
                        "HTTP response body exceeded limit of {max_bytes} bytes"
                    ));
                }
                out.extend_from_slice(&chunk);
            }
            Some(Err(err)) => return Err(format!("HTTP stream error: {err}")),
            None => return Ok(out),
        }
    }
}

fn build_strict_http_client(timeout: Duration) -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(timeout)
        .timeout(timeout)
        .build()
        .map_err(|err| format!("failed building HTTP client: {err}"))
}

async fn probe_buck2_agent_health(base_url: &Url, timeout: Duration) -> Result<(), String> {
    let mut origin = base_url.clone();
    origin.set_path("/");
    let url = origin
        .join("health")
        .map_err(|err| format!("invalid buck2-agent health URL: {err}"))?;
    let client = build_strict_http_client(timeout)?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("buck2-agent /health request failed: {err}"))?;
    let status = resp.status();
    let body = read_bounded_http_body(resp, DEFAULT_MAX_AGENT_RESPONSE_BYTES, timeout).await?;
    if status != reqwest::StatusCode::OK {
        let detail = String::from_utf8_lossy(&body);
        return Err(format!(
            "buck2-agent /health returned HTTP {}: {}",
            status.as_u16(),
            detail.trim()
        ));
    }
    let parsed: AgentHealthResponse = serde_json::from_slice(&body)
        .map_err(|err| format!("buck2-agent /health returned invalid JSON: {err}"))?;
    if parsed.status != "ok" {
        return Err(format!(
            "buck2-agent /health reported non-ok status '{}' ({:?})",
            parsed.status, parsed.reason
        ));
    }
    Ok(())
}

async fn probe_scorpio_health(base_url: &Url, timeout: Duration) -> Result<(), String> {
    let mut origin = base_url.clone();
    origin.set_path("/");
    let url = origin
        .join("health")
        .map_err(|err| format!("invalid scorpiofs health URL: {err}"))?;
    let client = build_strict_http_client(timeout)?;
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|err| format!("scorpiofs /health probe failed: {err}"))?;
    let status = resp.status();
    let body = read_bounded_http_body(resp, DEFAULT_MAX_AGENT_RESPONSE_BYTES, timeout).await?;
    if status != reqwest::StatusCode::OK {
        let detail = String::from_utf8_lossy(&body);
        return Err(format!(
            "scorpiofs /health returned HTTP {}: {}",
            status.as_u16(),
            detail.trim()
        ));
    }
    let parsed: ScorpioHealthResponse = serde_json::from_slice(&body)
        .map_err(|err| format!("scorpiofs /health returned invalid JSON: {err}"))?;
    if parsed.status != "ok" {
        return Err(format!(
            "scorpiofs /health reported non-ok status '{}'",
            parsed.status
        ));
    }
    Ok(())
}

fn validate_live_mega2_token_file(path: &Path) -> Result<(), String> {
    let meta = fs::metadata(path).map_err(|err| {
        format!(
            "ORION_WORKER_MEGA2_TOKEN_FILE is unreadable: {}",
            err.kind()
        )
    })?;
    if !meta.is_file() {
        return Err("ORION_WORKER_MEGA2_TOKEN_FILE must be a regular file".to_owned());
    }
    if meta.len() > MAX_MEGA2_TOKEN_FILE_BYTES {
        return Err(format!(
            "ORION_WORKER_MEGA2_TOKEN_FILE exceeds {MAX_MEGA2_TOKEN_FILE_BYTES} bytes"
        ));
    }
    let file = File::open(path).map_err(|err| {
        format!(
            "failed opening ORION_WORKER_MEGA2_TOKEN_FILE: {}",
            err.kind()
        )
    })?;
    let mut raw = Vec::new();
    file.take(MAX_MEGA2_TOKEN_FILE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|err| {
            format!(
                "failed reading ORION_WORKER_MEGA2_TOKEN_FILE: {}",
                err.kind()
            )
        })?;
    if (raw.len() as u64) > MAX_MEGA2_TOKEN_FILE_BYTES {
        return Err(format!(
            "ORION_WORKER_MEGA2_TOKEN_FILE exceeds {MAX_MEGA2_TOKEN_FILE_BYTES} bytes"
        ));
    }
    let text = String::from_utf8(raw)
        .map_err(|_| "ORION_WORKER_MEGA2_TOKEN_FILE is not valid UTF-8".to_owned())?;
    // Allow at most a single trailing LF/CRLF line ending; reject leading/trailing blank lines,
    // whitespace, or any control characters so malformed secrets never pass preflight silently.
    let token = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if token.is_empty() {
        return Err("ORION_WORKER_MEGA2_TOKEN_FILE must not be empty".to_owned());
    }
    if token
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7f || b == b'\r' || b == b'\n')
    {
        return Err(
            "ORION_WORKER_MEGA2_TOKEN_FILE must contain a single-line token without whitespace or control characters"
                .to_owned(),
        );
    }
    Ok(())
}

/// Implements `orion-worker run --check-config`: validates runtime config, loads and verifies
/// live credentials (JWT/HMAC, optional custom CA PEM bundle, optional live Mega2 token file),
/// and probes BOTH configured `scorpiofs` `/health` and `buck2-agent` `/health` endpoints without
/// connecting to `orion-server` WebSocket.
async fn run_check_config_subcommand() -> Result<(), String> {
    let config = WorkerConfig::from_env().map_err(|err| format!("configuration error: {err}"))?;
    let credentials = CredentialProvider::from_config(&config)
        .map_err(|err| format!("credential configuration error: {err}"))?;
    let _active = credentials
        .load_credential()
        .map_err(|err| format!("credential load/validation error: {err}"))?;

    // Validate custom CA PEM bundle (if configured) and WS client TLS/config setup WITHOUT
    // opening any WebSocket connection.
    let _tls = build_client_tls_config(config.ca_file.as_deref())
        .map_err(|err| format!("TLS/CA configuration error: {err}"))?;
    let _ws_client = WsClient::from_config(&config, credentials)
        .map_err(|err| format!("ws client configuration error: {err}"))?;

    // Validate workspace manager root paths & optional uploader/fetcher configuration formats.
    let _ws_mgr = WorkspaceManager::new(
        &config.work_root,
        &config.cache_root,
        config.workspace_backend,
    )
    .map_err(|err| format!("workspace configuration error: {err}"))?;
    let _uploader = ArtifactUploader::from_config(&config)
        .map_err(|err| format!("artifact uploader configuration error: {err}"))?;
    if config.workspace_backend == WorkspaceBackend::Libra
        && let Some(ref mega2_url) = config.mega2_base_url
    {
        let _fetcher = LibraFetcher::new(
            mega2_url.clone(),
            config.mega2_username.clone(),
            config.mega2_token_file.clone(),
        )
        .map_err(|err| format!("libra fetcher configuration error: {err}"))?;
    }
    if let Some(ref token_file) = config.mega2_token_file {
        validate_live_mega2_token_file(token_file)?;
    }

    let probe_timeout =
        Duration::from_secs(config.limits.http_timeout_secs).min(HEALTH_PROBE_MAX_TIMEOUT);

    // Validate ScorpioFS configuration format, then probe BOTH configured `scorpiofs /health`
    // and `buck2-agent /health` endpoints unconditionally via the strict no-redirect, no-proxy
    // HTTP client.
    let _provider = ScorpioWorkspaceProvider::with_timeout(
        config.scorpio_endpoint.clone(),
        &config.scorpio_store_root,
        probe_timeout,
    )
    .map_err(|err| format!("scorpio configuration error: {err}"))?;
    probe_scorpio_health(&config.scorpio_endpoint, probe_timeout).await?;

    probe_buck2_agent_health(&config.buck2_agent_url, probe_timeout).await?;

    println!(
        "orion-worker config check OK (worker_id={}, backend={}, executor={})",
        config.worker_id,
        config.workspace_backend.as_str(),
        config.executor.as_str()
    );
    Ok(())
}

/// Implements `orion-worker check-env-file <path>`: parses dotenv key-value pairs and validates via
/// real [`WorkerConfig::from_env_map`] (including strict `SUPPORTED_ENV_KEYS` check) and
/// [`CredentialProvider::from_config`] format checks without requiring container-runtime secret
/// files on host disk.
fn run_check_env_file_subcommand(path: &Path) -> Result<(), String> {
    let config = WorkerConfig::from_env_file(path)
        .map_err(|err| format!("env file validation failed ({}): {err}", path.display()))?;
    let _credentials = CredentialProvider::from_config(&config)
        .map_err(|err| format!("credential format validation failed: {err}"))?;
    let _ws_mgr = WorkspaceManager::new(
        &config.work_root,
        &config.cache_root,
        config.workspace_backend,
    )
    .map_err(|err| format!("workspace path validation failed: {err}"))?;
    let _uploader = ArtifactUploader::from_config(&config)
        .map_err(|err| format!("artifact uploader config validation failed: {err}"))?;
    if config.workspace_backend == WorkspaceBackend::Libra
        && let Some(ref mega2_url) = config.mega2_base_url
    {
        let _fetcher = LibraFetcher::new(
            mega2_url.clone(),
            config.mega2_username.clone(),
            config.mega2_token_file.clone(),
        )
        .map_err(|err| format!("libra fetcher config validation failed: {err}"))?;
    }
    println!(
        "orion-worker env file OK: {} (backend={}, executor={})",
        path.display(),
        config.workspace_backend.as_str(),
        config.executor.as_str()
    );
    Ok(())
}

/// Implements `orion-worker buck2-agent [--state-root <dir>] clear-degraded --verify-clean [--agent-url <url>]`.
async fn run_buck2_agent_clear_degraded_subcommand(
    state_root: Option<PathBuf>,
    agent_url: Option<Url>,
) -> Result<(), String> {
    if let Some(base_url) = agent_url {
        let mut origin = base_url;
        origin.set_path("/");
        let url = origin
            .join("v1/recover/clear-degraded")
            .map_err(|err| format!("invalid clear-degraded URL: {err}"))?;
        let timeout = Duration::from_secs(15);
        let client = build_strict_http_client(timeout)?;
        let resp = client
            .post(url)
            .send()
            .await
            .map_err(|err| format!("POST /v1/recover/clear-degraded transport error: {err}"))?;
        let status = resp.status();
        let body = read_bounded_http_body(resp, DEFAULT_MAX_AGENT_RESPONSE_BYTES, timeout).await?;
        if status != reqwest::StatusCode::OK {
            let detail = match serde_json::from_slice::<AgentErrorResponse>(&body) {
                Ok(e) => format!("{}: {}", e.code, e.message),
                Err(_) => String::from_utf8_lossy(&body).trim().to_owned(),
            };
            return Err(format!(
                "POST /v1/recover/clear-degraded failed (HTTP {}): {}",
                status.as_u16(),
                detail
            ));
        }
        let parsed: ClearDegradedResponse = serde_json::from_slice(&body)
            .map_err(|err| format!("invalid /v1/recover/clear-degraded JSON response: {err}"))?;
        if parsed.status != "cleared" {
            return Err(format!(
                "unexpected /v1/recover/clear-degraded status '{}'",
                parsed.status
            ));
        }
        println!("buck2-agent live clear-degraded OK (status=cleared)");
        return Ok(());
    }

    let Some(state_root) = state_root else {
        return Err(
            "offline `buck2-agent clear-degraded` requires --state-root <dir> when --agent-url is omitted"
                .to_owned(),
        );
    };
    verify_clean_and_clear_degraded(&state_root)
        .map_err(|err| format!("offline clear-degraded failed: {err}"))?;
    println!(
        "buck2-agent offline clear-degraded OK (state_root={})",
        state_root.display()
    );
    Ok(())
}

/// Implements `orion-worker clear-dirty-state --verify-clean --buck2-agent-url <url> [...]`.
///
/// Strictly enforces lock partial order:
/// `.worker_instance.lock` (`LOCK_EX | LOCK_NB`, refusing live workers with `EWOULDBLOCK`)
/// -> `.worker_recovery.lock` (`LOCK_EX`)
/// -> `.boot_epoch.lock` (new monotonic `worker_boot_seq`)
/// -> `POST /v1/reconcile` (`200 clean`)
/// -> verify ScorpioFS & shared `/attempts` clean & `.worker_dirty_workspaces.json` valid
/// -> remove `.worker_dirty_workspaces.json` + `fsync` parent dir.
async fn run_clear_dirty_state_subcommand(
    buck2_agent_url: Url,
    work_root: Option<PathBuf>,
    cache_root: Option<PathBuf>,
    workspace_backend: Option<WorkspaceBackend>,
    scorpio_endpoint: Option<Url>,
    scorpio_store_root: Option<PathBuf>,
) -> Result<(), String> {
    let work_root = work_root
        .or_else(|| env::var_os("ORION_WORKER_WORK_ROOT").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_WORK_ROOT));
    let cache_root = cache_root
        .or_else(|| env::var_os("ORION_WORKER_CACHE_ROOT").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_CACHE_ROOT));
    let backend = match workspace_backend {
        Some(b) => b,
        None => match env::var("ORION_WORKER_WORKSPACE_BACKEND") {
            Ok(raw) => match raw.trim() {
                "scorpiofs" => WorkspaceBackend::ScorpioFs,
                "libra" => WorkspaceBackend::Libra,
                other => {
                    return Err(format!("invalid ORION_WORKER_WORKSPACE_BACKEND '{other}'"));
                }
            },
            Err(_) => WorkspaceBackend::ScorpioFs,
        },
    };
    let scorpio_endpoint = match scorpio_endpoint {
        Some(u) => u,
        None => {
            let raw = env::var("ORION_WORKER_SCORPIO_ENDPOINT")
                .unwrap_or_else(|_| DEFAULT_SCORPIO_ENDPOINT.to_owned());
            let parsed = Url::parse(raw.trim())
                .map_err(|err| format!("invalid scorpio endpoint '{raw}': {err}"))?;
            validate_agent_origin_url(&parsed, "scorpio endpoint")?;
            parsed
        }
    };
    let scorpio_store_root = scorpio_store_root
        .or_else(|| env::var_os("ORION_WORKER_SCORPIO_STORE_ROOT").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SCORPIO_STORE_ROOT));

    let ws_mgr = WorkspaceManager::new(&work_root, &cache_root, backend)
        .map_err(|err| format!("invalid workspace manager paths: {err}"))?;

    // 1. Refuse to run while a resident `orion-worker run` is alive (`LOCK_EX | LOCK_NB`).
    let _instance_lock = ws_mgr
        .acquire_instance_lock()
        .map_err(|err| format!("cannot clear dirty state while worker is active: {err}"))?;

    // 2. Acquire `.worker_recovery.lock` (`O_CLOEXEC` + `flock(LOCK_EX)`).
    let recovery_lock_path = ws_mgr.recovery_lock_path();
    let _recovery_lock = acquire_blocking_lock_cloexec(&recovery_lock_path)?;

    // 3. Allocate a fresh strictly monotonic `worker_boot_seq` via `.boot_epoch.lock`.
    let worker_boot_seq = allocate_worker_boot_seq(&ws_mgr.auth_root())
        .map_err(|err| format!("failed allocating monotonic worker_boot_seq: {err}"))?;

    // 4. MUST confirm `buck2-agent` `POST /v1/reconcile` returns strict `200 clean` FIRST!
    let remote = RemoteBuck2Executor::new(RemoteBuck2Config::new(buck2_agent_url, worker_boot_seq))
        .map_err(|err| format!("failed initializing remote buck2-agent client: {err}"))?;
    remote.reconcile_startup(worker_boot_seq).await.map_err(|err| {
        format!("buck2-agent reconcile must succeed (200 clean) before clearing worker dirty state: {err}")
    })?;

    // 5. Require an existing, valid `.worker_dirty_workspaces.json` (fail-closed on missing or
    //    corrupt record!).
    let dirty_path = ws_mgr.dirty_workspaces_path();
    let Some(_record) = ws_mgr
        .read_dirty_record()
        .map_err(|err| format!("corrupt/unreadable dirty workspace record: {err}"))?
    else {
        return Err(format!(
            "dirty workspace marker '{}' does not exist",
            dirty_path.display()
        ));
    };

    // 6. Verify shared `/attempts` directory contains zero remaining entries (fail-closed on I/O
    //    errors).
    verify_dir_absent_or_empty(&ws_mgr.attempts_root(), "shared attempts directory")?;

    // 7. When ScorpioFS backend is active, verify zero live API workspaces AND zero residual
    //    entries under `<scorpio_store_root>/workspaces-v3/`.
    if backend == WorkspaceBackend::ScorpioFs {
        let provider = ScorpioWorkspaceProvider::with_timeout(
            scorpio_endpoint,
            &scorpio_store_root,
            HEALTH_PROBE_MAX_TIMEOUT,
        )
        .map_err(|err| format!("scorpio provider init error: {err}"))?;
        let active_ws = provider
            .list_workspaces()
            .await
            .map_err(|err| format!("failed listing scorpiofs workspaces: {err}"))?;
        if !active_ws.is_empty() {
            let ids: Vec<String> = active_ws.into_iter().map(|w| w.workspace_id).collect();
            return Err(format!(
                "scorpiofs still has active workspaces: [{}]",
                ids.join(", ")
            ));
        }
        let scorpio_ws_dir = scorpio_store_root.join(SCORPIO_WORKSPACES_SUBDIR);
        verify_dir_absent_or_empty(&scorpio_ws_dir, "scorpiofs workspaces-v3 directory")?;
    }

    // 8. All preconditions verified while holding `.worker_instance.lock` + `.worker_recovery.lock`:
    //    remove `.worker_dirty_workspaces.json` and fsync parent auth directory.
    fs::remove_file(&dirty_path)
        .map_err(|err| format!("failed removing '{}': {err}", dirty_path.display()))?;
    sync_dir_path(&ws_mgr.auth_root())?;

    println!(
        "orion-worker clear-dirty-state OK (worker_boot_seq={}, cleared={})",
        worker_boot_seq,
        dirty_path.display()
    );
    Ok(())
}

fn verify_dir_absent_or_empty(dir: &Path, label: &str) -> Result<(), String> {
    let read_dir = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => {
            return Err(format!("failed reading {label} '{}': {err}", dir.display()));
        }
    };
    let mut remaining = Vec::new();
    for entry_res in read_dir {
        let entry = entry_res.map_err(|err| {
            format!(
                "failed iterating entry in {label} '{}': {err}",
                dir.display()
            )
        })?;
        remaining.push(entry.file_name().to_string_lossy().into_owned());
    }
    if !remaining.is_empty() {
        return Err(format!(
            "{label} '{}' is not empty ({} remaining: {})",
            dir.display(),
            remaining.len(),
            remaining.join(", ")
        ));
    }
    Ok(())
}

fn acquire_blocking_lock_cloexec(lock_path: &Path) -> Result<File, String> {
    if let Ok(meta) = fs::symlink_metadata(lock_path)
        && meta.file_type().is_symlink()
    {
        return Err(format!(
            "refusing symlink lock file '{}'",
            lock_path.display()
        ));
    }
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
        .map_err(|err| format!("failed opening lock file '{}': {err}", lock_path.display()))?;
    let _ = fs::set_permissions(lock_path, fs::Permissions::from_mode(0o600));
    loop {
        // SAFETY: `file.as_raw_fd()` is a valid open file descriptor.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            return Ok(file);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(format!(
            "flock(LOCK_EX) failed on '{}': {err}",
            lock_path.display()
        ));
    }
}

fn sync_dir_path(dir: &Path) -> Result<(), String> {
    let dir_file = File::open(dir)
        .map_err(|err| format!("failed opening dir '{}' for fsync: {err}", dir.display()))?;
    dir_file
        .sync_all()
        .map_err(|err| format!("failed fsync dir '{}': {err}", dir.display()))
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
        CliCommand::Run { check_config: true } => match run_check_config_subcommand().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("orion-worker run --check-config failed: {err}");
                ExitCode::FAILURE
            }
        },
        CliCommand::Run {
            check_config: false,
        } => match run_worker_subcommand().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("orion-worker run failed: {err}");
                ExitCode::FAILURE
            }
        },
        CliCommand::CheckEnvFile { path } => match run_check_env_file_subcommand(&path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("orion-worker check-env-file failed: {err}");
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
        CliCommand::Buck2AgentClearDegraded {
            state_root,
            agent_url,
            verify_clean: true,
        } => match run_buck2_agent_clear_degraded_subcommand(state_root, agent_url).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("orion-worker buck2-agent clear-degraded failed: {err}");
                ExitCode::FAILURE
            }
        },
        CliCommand::Buck2AgentClearDegraded {
            verify_clean: false,
            ..
        } => {
            eprintln!("`buck2-agent clear-degraded` requires --verify-clean");
            ExitCode::FAILURE
        }
        CliCommand::ClearDirtyState {
            verify_clean: true,
            buck2_agent_url,
            work_root,
            cache_root,
            workspace_backend,
            scorpio_endpoint,
            scorpio_store_root,
        } => match run_clear_dirty_state_subcommand(
            buck2_agent_url,
            work_root,
            cache_root,
            workspace_backend,
            scorpio_endpoint,
            scorpio_store_root,
        )
        .await
        {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("orion-worker clear-dirty-state failed: {err}");
                ExitCode::FAILURE
            }
        },
        CliCommand::ClearDirtyState {
            verify_clean: false,
            ..
        } => {
            eprintln!("`clear-dirty-state` requires --verify-clean");
            ExitCode::FAILURE
        }
    }
}
