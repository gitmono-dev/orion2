use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use orion_contracts::{TaskSourceRef, WsMessage};
use orion_worker::config::WorkspaceBackend;
use orion_worker::coordinator::{
    CleanupStatus, ExecutorTaskRunner, FrameSink, LeaseBoundEmitter, TaskAssignment, TaskRunner,
    WorkspaceBackendRunner,
};
use orion_worker::executor::buck2_agent::{
    AGENT_DEGRADED_FILE, AgentErrorResponse, AgentExecRequest, Buck2Agent, Buck2AgentConfig,
    INFLIGHT_EXECS_DIR, InflightExecRecord, ReconcileRequest, verify_clean_and_clear_degraded,
};
use orion_worker::executor::buck2_remote::{RemoteBuck2Config, RemoteBuck2Executor};
use orion_worker::executor::{BuildExecutor, ExecutionRequest};
use orion_worker::libra::CancellationToken;
use orion_worker::scorpio::{
    MountProbe, MountProbeResult, SCORPIO_WORKSPACES_SUBDIR, ScorpioDirtyState,
    ScorpioHydrationState, ScorpioLeaseState, ScorpioMountState, ScorpioPinState,
    ScorpioWorkspaceProvider, ScorpioWorkspaceStatus,
};
use orion_worker::shutdown::run_worker_startup_reconcile;
use orion_worker::workspace::WorkspaceManager;
use orion_worker::ws::WsError;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio::task::JoinHandle;
use url::Url;

const TEST_COMMIT_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

async fn post_clear_degraded_tolerating_proc_transient(
    client: &reqwest::Client,
    base_url: &Url,
) -> (StatusCode, String) {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let resp = client
            .post(format!("{base_url}v1/recover/clear-degraded"))
            .send()
            .await
            .expect("clear-degraded");
        let status = resp.status();
        let body = resp.text().await.expect("clear-degraded body");
        if status == StatusCode::CONFLICT
            && body.contains("/proc/")
            && body.contains("Permission denied")
            && Instant::now() < deadline
        {
            // A shared CI host may briefly spawn a non-dumpable process (e.g. ssh-agent).
            // Production clear-degraded stays fail-closed; retry only that explicit transient.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        }
        return (status, body);
    }
}

struct AlwaysNotMountedProbe;

impl MountProbe for AlwaysNotMountedProbe {
    fn probe(&self, _path: &Path) -> Result<MountProbeResult, std::io::Error> {
        Ok(MountProbeResult::NotFuse)
    }
}

struct TestAgentServer {
    agent: Arc<Buck2Agent>,
    base_url: Url,
    handle: JoinHandle<()>,
}

impl TestAgentServer {
    async fn start(config: Buck2AgentConfig) -> Self {
        let agent = Buck2Agent::start(config).expect("start Buck2Agent");
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind agent listener");
        let addr = listener.local_addr().expect("agent local_addr");
        let router = Arc::clone(&agent).router();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base_url = Url::parse(&format!("http://{addr}/")).expect("valid agent url");
        Self {
            agent,
            base_url,
            handle,
        }
    }

    async fn shutdown(self) {
        self.handle.abort();
        let _ = self.handle.await;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Arc::strong_count(&self.agent) > 1 && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(self.agent);
    }
}

/// Real `orion-worker buck2-agent` OS subprocess that can be crash-killed (`SIGKILL`) mid-exec
/// so restart recovery organically converts real `.inflight_execs/*.json` into `.agent_degraded.json`.
struct SubprocessAgent {
    child: std::process::Child,
    base_url: Url,
}

impl SubprocessAgent {
    async fn start(state_root: &Path, buck2_bin: &Path) -> Self {
        let probe_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free port");
        let addr = probe_listener.local_addr().expect("local_addr");
        drop(probe_listener);

        let bin = env!("CARGO_BIN_EXE_orion-worker");
        let mut child = Command::new(bin)
            .args([
                "buck2-agent",
                "--listen",
                &addr.to_string(),
                "--state-root",
                state_root.to_str().expect("utf8 state_root"),
                "--buck2-bin",
                buck2_bin.to_str().expect("utf8 buck2_bin"),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn buck2-agent subprocess");

        let base_url = Url::parse(&format!("http://{addr}/")).expect("valid subprocess agent url");
        let client = http_client();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(Some(status)) = child.try_wait() {
                panic!("buck2-agent subprocess exited early: {status}");
            }
            if let Ok(resp) = client.get(format!("{base_url}health")).send().await
                && (resp.status() == StatusCode::OK
                    || resp.status() == StatusCode::SERVICE_UNAVAILABLE)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for buck2-agent subprocess at {base_url}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        Self { child, base_url }
    }

    fn pid(&self) -> i32 {
        self.child.id() as i32
    }

    /// Finds the direct `PreLockSpawner` helper child PID of this `buck2-agent` subprocess.
    fn spawner_child_pid(&self) -> Option<i32> {
        let parent_pid = self.pid();
        let entries = fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<i32>() else {
                continue;
            };
            let Ok(status) = fs::read_to_string(entry.path().join("status")) else {
                continue;
            };
            let is_direct_child = status.lines().any(|line| {
                line.strip_prefix("PPid:")
                    .and_then(|v| v.trim().parse::<i32>().ok())
                    == Some(parent_pid)
            });
            if is_direct_child {
                return Some(pid);
            }
        }
        None
    }

    fn kill_sigkill(mut self) {
        let spawner_pid = self.spawner_child_pid();
        let _ = self.child.kill();
        if let Some(spid) = spawner_pid {
            // SAFETY: test-only SIGKILL+SIGCONT of our own PreLockSpawner child.
            unsafe {
                let _ = libc::kill(spid, libc::SIGKILL);
                let _ = libc::kill(spid, libc::SIGCONT);
            }
        }
        let _ = self.child.wait();
    }
}

/// Kills any process group recorded in `.inflight_execs/*.json` (used after crash-killing a
/// subprocess agent so slow test stubs do not linger in the background) without touching the
/// inflight JSON files themselves.
fn kill_inflight_pgids(state_root: &Path) {
    let inflight_dir = state_root.join(INFLIGHT_EXECS_DIR);
    let Ok(entries) = fs::read_dir(&inflight_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(bytes) = fs::read(entry.path()) else {
            continue;
        };
        if let Ok(rec) = serde_json::from_slice::<InflightExecRecord>(&bytes)
            && let Some(pgid) = rec.pgid
            && pgid > 0
        {
            // SAFETY: test-only SIGKILL and targeted reap of our own stub process group recorded
            // in this tempdir (reparented to the subreaper test process after agent SIGKILL).
            unsafe {
                let _ = libc::kill(-pgid, libc::SIGKILL);
                let _ = libc::kill(-pgid, libc::SIGCONT);
            }
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                let mut st = 0 as libc::c_int;
                // SAFETY: targeted non-blocking reap strictly for `-pgid`.
                let _ = unsafe { libc::waitpid(-pgid, &mut st, libc::WNOHANG) };
                // SAFETY: signal 0 probes whether `-pgid` has reached ESRCH.
                let rc = unsafe { libc::kill(-pgid, 0) };
                if rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[derive(Clone)]
struct MockScorpioState {
    store_root: PathBuf,
    workspaces: Arc<AsyncMutex<BTreeMap<String, ScorpioWorkspaceStatus>>>,
    next_id: Arc<AtomicUsize>,
    destroy_calls: Arc<AtomicUsize>,
}

impl MockScorpioState {
    fn new(store_root: PathBuf) -> Self {
        Self {
            store_root,
            workspaces: Arc::new(AsyncMutex::new(BTreeMap::new())),
            next_id: Arc::new(AtomicUsize::new(1)),
            destroy_calls: Arc::new(AtomicUsize::new(0)),
        }
    }

    async fn live_count(&self) -> usize {
        self.workspaces.lock().await.len()
    }

    fn destroy_count(&self) -> usize {
        self.destroy_calls.load(Ordering::SeqCst)
    }

    async fn force_remove_all(&self) {
        let ids: Vec<String> = self.workspaces.lock().await.keys().cloned().collect();
        self.workspaces.lock().await.clear();
        for id in ids {
            let ws_dir = self.store_root.join(SCORPIO_WORKSPACES_SUBDIR).join(&id);
            let _ = fs::remove_dir_all(&ws_dir);
        }
    }
}

async fn scorpio_health() -> impl IntoResponse {
    (StatusCode::OK, Json(json!({ "status": "ok" })))
}

async fn scorpio_list(State(st): State<MockScorpioState>) -> impl IntoResponse {
    let items: Vec<ScorpioWorkspaceStatus> = st.workspaces.lock().await.values().cloned().collect();
    (StatusCode::OK, Json(items))
}

async fn scorpio_create(State(st): State<MockScorpioState>) -> impl IntoResponse {
    let idx = st.next_id.fetch_add(1, Ordering::SeqCst);
    let id = format!("ws-wk37-{idx}");
    let mount = st
        .store_root
        .join(SCORPIO_WORKSPACES_SUBDIR)
        .join(&id)
        .join("mount");
    fs::create_dir_all(&mount).expect("mkdir mock scorpio mount");
    let status = ScorpioWorkspaceStatus {
        workspace_id: id.clone(),
        generation: "1".to_owned(),
        snapshot_id: Some("sha256:snap".to_owned()),
        mountpoint: mount.to_string_lossy().into_owned(),
        mount_state: ScorpioMountState::Mounted,
        metadata_ready: true,
        hydration_state: ScorpioHydrationState::Complete,
        dirty_state: ScorpioDirtyState::Clean,
        lease_state: ScorpioLeaseState::GrantedLocally,
        local_pin_state: ScorpioPinState::CompleteSnapshot,
        last_error: None,
    };
    st.workspaces.lock().await.insert(id, status.clone());
    (StatusCode::CREATED, Json(status))
}

async fn scorpio_destroy(
    State(st): State<MockScorpioState>,
    AxumPath(id): AxumPath<String>,
) -> impl IntoResponse {
    st.destroy_calls.fetch_add(1, Ordering::SeqCst);
    st.workspaces.lock().await.remove(&id);
    let ws_dir = st.store_root.join(SCORPIO_WORKSPACES_SUBDIR).join(&id);
    let _ = fs::remove_dir_all(&ws_dir);
    StatusCode::NO_CONTENT
}

struct MockScorpioServer {
    state: MockScorpioState,
    base_url: Url,
    handle: JoinHandle<()>,
}

impl MockScorpioServer {
    async fn start(store_root: PathBuf) -> Self {
        let state = MockScorpioState::new(store_root);
        let router = Router::new()
            .route("/health", get(scorpio_health))
            .route("/v3/workspaces", get(scorpio_list).post(scorpio_create))
            .route("/v3/workspaces/{id}/destroy", post(scorpio_destroy))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base_url = Url::parse(&format!("http://{addr}/")).expect("url");
        Self {
            state,
            base_url,
            handle,
        }
    }

    async fn shutdown(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// Controllable proxy in front of `Buck2Agent` that can:
/// - interrupt the NDJSON `/v1/exec` stream mid-flight after the first line
/// - allow or block `/v1/exec/{id}/cancel`
#[derive(Clone)]
struct StreamBreakProxyState {
    upstream: Url,
    client: reqwest::Client,
    break_exec_stream: Arc<AtomicBool>,
    block_cancel: Arc<AtomicBool>,
    exec_seen: Arc<AtomicUsize>,
    cancel_seen: Arc<AtomicUsize>,
}

async fn proxy_reconcile(
    State(st): State<StreamBreakProxyState>,
    Json(req): Json<ReconcileRequest>,
) -> Response {
    let url = format!("{}v1/reconcile", st.upstream);
    match st.client.post(&url).json(&req).send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let bytes = resp.bytes().await.unwrap_or_default();
            (
                status,
                [(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                bytes,
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(AgentErrorResponse {
                code: "PROXY_ERROR".to_owned(),
                message: err.to_string(),
            }),
        )
            .into_response(),
    }
}

async fn proxy_exec(
    State(st): State<StreamBreakProxyState>,
    Json(req): Json<AgentExecRequest>,
) -> Response {
    st.exec_seen.fetch_add(1, Ordering::SeqCst);
    let url = format!("{}v1/exec", st.upstream);
    let resp = match st.client.post(&url).json(&req).send().await {
        Ok(r) => r,
        Err(err) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(AgentErrorResponse {
                    code: "PROXY_ERROR".to_owned(),
                    message: err.to_string(),
                }),
            )
                .into_response();
        }
    };
    let status =
        StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if !status.is_success() {
        let bytes = resp.bytes().await.unwrap_or_default();
        return (
            status,
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            )],
            bytes,
        )
            .into_response();
    }

    let break_after_first = st.break_exec_stream.load(Ordering::SeqCst);
    let upstream_stream = resp.bytes_stream();
    let (tx, rx) = mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(16);
    tokio::spawn(async move {
        let mut upstream_stream = upstream_stream;
        while let Some(item) = upstream_stream.next().await {
            match item {
                Ok(chunk) => {
                    if tx.send(Ok(chunk)).await.is_err() {
                        break;
                    }
                    if break_after_first {
                        let _ = tx
                            .send(Err(std::io::Error::new(
                                std::io::ErrorKind::ConnectionReset,
                                "proxy simulated NDJSON stream break",
                            )))
                            .await;
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx.send(Err(std::io::Error::other(err.to_string()))).await;
                    break;
                }
            }
        }
    });
    let body_stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    let mut response = Response::new(Body::from_stream(body_stream));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson"),
    );
    response
}

async fn proxy_cancel(
    State(st): State<StreamBreakProxyState>,
    AxumPath(exec_id): AxumPath<String>,
) -> Response {
    st.cancel_seen.fetch_add(1, Ordering::SeqCst);
    if st.block_cancel.load(Ordering::SeqCst) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(AgentErrorResponse {
                code: "PROXY_CANCEL_BLOCKED".to_owned(),
                message: "simulated blocked /cancel confirmation".to_owned(),
            }),
        )
            .into_response();
    }
    let url = format!("{}v1/exec/{exec_id}/cancel", st.upstream);
    match st.client.post(&url).send().await {
        Ok(resp) => {
            let status = StatusCode::from_u16(resp.status().as_u16())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let bytes = resp.bytes().await.unwrap_or_default();
            (
                status,
                [(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                )],
                bytes,
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_GATEWAY,
            Json(AgentErrorResponse {
                code: "PROXY_ERROR".to_owned(),
                message: err.to_string(),
            }),
        )
            .into_response(),
    }
}

struct StreamBreakProxy {
    state: StreamBreakProxyState,
    base_url: Url,
    handle: JoinHandle<()>,
}

impl StreamBreakProxy {
    async fn start(upstream: Url, break_exec_stream: bool, block_cancel: bool) -> Self {
        let state = StreamBreakProxyState {
            upstream,
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("proxy client"),
            break_exec_stream: Arc::new(AtomicBool::new(break_exec_stream)),
            block_cancel: Arc::new(AtomicBool::new(block_cancel)),
            exec_seen: Arc::new(AtomicUsize::new(0)),
            cancel_seen: Arc::new(AtomicUsize::new(0)),
        };
        let router = Router::new()
            .route("/v1/reconcile", post(proxy_reconcile))
            .route("/v1/exec", post(proxy_exec))
            .route("/v1/exec/{exec_id}/cancel", post(proxy_cancel))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let base_url = Url::parse(&format!("http://{addr}/")).expect("url");
        Self {
            state,
            base_url,
            handle,
        }
    }

    async fn shutdown(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

#[derive(Default)]
struct RecordingSink {
    frames: AsyncMutex<Vec<WsMessage>>,
}

#[async_trait]
impl FrameSink for RecordingSink {
    async fn send_message(&self, message: WsMessage) -> Result<(), WsError> {
        self.frames.lock().await.push(message);
        Ok(())
    }
}

fn write_stub_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).expect("write stub script");
    let mut perms = fs::metadata(&path).expect("stub metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod +x stub");
    path
}

fn make_agent_config(state_root: PathBuf, buck2_bin: PathBuf) -> Buck2AgentConfig {
    let mut cfg = Buck2AgentConfig::new(state_root);
    cfg.buck2_bin = buck2_bin;
    cfg.cancel_sigterm_grace = Duration::from_millis(250);
    cfg.cancel_total_timeout = Duration::from_secs(5);
    cfg.reconcile_drain_timeout = Duration::from_secs(10);
    cfg
}

async fn wait_until_async(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    pred()
}

fn sample_source() -> TaskSourceRef {
    TaskSourceRef {
        repo_path: "/project".to_owned(),
        commit_sha: TEST_COMMIT_SHA.to_owned(),
        cl_link: None,
        ref_name: Some("main".to_owned()),
        head_revision: None,
    }
}

fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("reqwest client")
}

// =============================================================================
// 1. scorpiofs: single-worker restart reconciles 200 & cleans workspace
// =============================================================================
#[tokio::test]
async fn scorpiofs_single_worker_restart_reconciles_200_and_cleans_workspace() {
    let tmp = TempDir::new().expect("tempdir");
    let store_root = tmp.path().join("scorpio-store");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let started_file = tmp.path().join("buck2-started.pid");

    let stub = write_stub_script(
        tmp.path(),
        "slow-buck2.sh",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${{iso}}"
echo "$$" > "{}"
echo "slow-build-running"
sleep 60
"#,
            started_file.display()
        ),
    );

    let scorpio_srv = MockScorpioServer::start(store_root.clone()).await;
    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;

    // Worker-1 boots (boot_seq=1), reconciles clean, creates scorpiofs workspace, starts slow build
    let ws_mgr_1 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_1"),
    );
    let scorpio_1 = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio_1")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let runner_backend_1 =
        WorkspaceBackendRunner::scorpio(scorpio_1, Arc::clone(&ws_mgr_1)).expect("bind scorpio_1");
    let scorpio_1_ref = runner_backend_1.scorpio_provider().cloned().expect("bound");

    let remote_1 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 1))
            .expect("remote_1"),
    );
    let rep1 = run_worker_startup_reconcile(
        &ws_mgr_1,
        Some(scorpio_1_ref.as_ref()),
        remote_1.as_ref(),
        Some(remote_1.as_ref()),
    )
    .await
    .expect("reconcile 1");
    assert_eq!(rep1.worker_boot_seq, 1);
    assert!(rep1.degraded_reason.is_none());

    let ws_handle = scorpio_1_ref
        .create_workspace(Some(&sample_source()))
        .await
        .expect("create scorpio workspace");
    assert_eq!(scorpio_srv.state.live_count().await, 1);

    let (ev_tx, _ev_rx) = mpsc::channel(16);
    let exec_task = {
        let remote_1 = Arc::clone(&remote_1);
        let workdir = ws_handle.mountpoint.clone();
        tokio::spawn(async move {
            let _ = remote_1
                .execute(
                    ExecutionRequest {
                        operation: Default::default(),
                        compile_scope: None,
                        attempt_id: "att-wk37-scp-restart".to_owned(),
                        attempt_iso: "att-wk37-scp-restart".to_owned(),
                        workdir,
                        targets: vec!["//smoke:slow".to_owned()],
                        timeout: Duration::from_secs(60),
                    },
                    ev_tx,
                    CancellationToken::new(),
                )
                .await;
        })
    };

    assert!(
        wait_until_async(Duration::from_secs(30), || {
            fs::read_to_string(&started_file)
                .ok()
                .is_some_and(|s| !s.trim().is_empty())
        })
        .await,
        "buck2 build must have started before worker restart"
    );
    let child_pid: i32 = fs::read_to_string(&started_file)
        .expect("read pid")
        .trim()
        .parse()
        .expect("parse pid");

    // Simulate Worker-1 sudden crash/restart (drop lock & exec task handle; agent stays running!)
    exec_task.abort();
    drop(rep1.instance_lock);

    // Worker-2 boots (boot_seq=2), calls /v1/reconcile -> 200 clean, then destroys orphaned scorpiofs ws!
    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_2"),
    );
    let scorpio_2 = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio_2")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let runner_backend_2 =
        WorkspaceBackendRunner::scorpio(scorpio_2, Arc::clone(&ws_mgr_2)).expect("bind scorpio_2");
    let scorpio_2_ref = runner_backend_2.scorpio_provider().cloned().expect("bound");
    let remote_2 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 2))
            .expect("remote_2"),
    );
    let rep2 = run_worker_startup_reconcile(
        &ws_mgr_2,
        Some(scorpio_2_ref.as_ref()),
        remote_2.as_ref(),
        Some(remote_2.as_ref()),
    )
    .await
    .expect("reconcile 2");
    assert_eq!(rep2.worker_boot_seq, 2);
    assert!(
        rep2.degraded_reason.is_none(),
        "clean worker restart must not degrade: {:?}",
        rep2.degraded_reason
    );

    // Child process must be dead (ESRCH) and scorpiofs workspace destroyed!
    let alive = unsafe { libc::kill(child_pid, 0) } == 0;
    assert!(!alive, "orphan buck2 pid {child_pid} must be reaped");
    assert_eq!(
        scorpio_srv.state.live_count().await,
        0,
        "scorpiofs workspace must be cleaned after confirmed /v1/reconcile"
    );
    assert!(!state_root.join("att-wk37-scp-restart").exists());

    drop(rep2.instance_lock);
    agent_srv.shutdown().await;
    scorpio_srv.shutdown().await;
}

// =============================================================================
// 2. scorpiofs: stream break with confirmed /cancel destroys workspace cleanly
// =============================================================================
#[tokio::test]
async fn scorpiofs_stream_break_confirmed_cancel_destroys_workspace() {
    let tmp = TempDir::new().expect("tempdir");
    let store_root = tmp.path().join("scorpio-store");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");

    let stub = write_stub_script(
        tmp.path(),
        "stream-buck2.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}"
echo "streaming-line-1"
sleep 20
"#,
    );

    let scorpio_srv = MockScorpioServer::start(store_root.clone()).await;
    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let proxy = StreamBreakProxy::start(agent_srv.base_url.clone(), true, false).await;

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr"),
    );
    let scorpio = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend =
        WorkspaceBackendRunner::scorpio(scorpio, Arc::clone(&ws_mgr)).expect("bind scorpio");
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(proxy.base_url.clone(), 1))
            .expect("remote"),
    );
    remote.reconcile_startup(1).await.expect("reconcile clean");

    let runner = ExecutorTaskRunner::new(remote, backend, Duration::from_secs(30));
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk37-break-ok".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: "att-wk37-scp-break-ok".to_owned(),
        task_id: "task-wk37-break-ok".to_owned(),
        lease_id: "lease-wk37-break-ok".to_owned(),
        targets: vec!["//smoke:slow".to_owned()],
        source: Some(sample_source()),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, rx).await;
    assert!(!outcome.success);
    let cleanup = runner.cleanup(&assignment, None).await;
    assert_eq!(cleanup, CleanupStatus::Clean);
    assert!(proxy.state.cancel_seen.load(Ordering::SeqCst) >= 1);
    assert_eq!(
        scorpio_srv.state.live_count().await,
        0,
        "confirmed /cancel after stream break must destroy scorpiofs workspace"
    );
    assert!(!ws_mgr.dirty_workspaces_path().exists());

    proxy.shutdown().await;
    agent_srv.shutdown().await;
    scorpio_srv.shutdown().await;
}

// =============================================================================
// 3a. scorpiofs: unconfirmed /cancel + agent crash persists organically across
//     BOTH agent & worker restarts, enforces every negative guard in isolation
//     with exact error assertions, hot-clears live agent without restart, then
//     clears worker dirty state under .worker_instance.lock
// =============================================================================
#[tokio::test]
async fn scorpiofs_unconfirmed_stop_persists_across_dual_restart_and_hot_recovers() {
    let tmp = TempDir::new().expect("tempdir");
    let store_root = tmp.path().join("scorpio-store");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let bin = env!("CARGO_BIN_EXE_orion-worker");

    // Slow stub creates real buck-out/<iso> and stays alive while stream breaks & /cancel is blocked.
    let stub = write_stub_script(
        tmp.path(),
        "unconfirmed-buck2.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}"
echo "unconfirmed-line-1"
sleep 15
"#,
    );

    let scorpio_srv = MockScorpioServer::start(store_root.clone()).await;
    let agent_proc = SubprocessAgent::start(&state_root, &stub).await;
    // Proxy breaks NDJSON stream AND blocks /cancel -> organic UnconfirmedStop!
    let proxy = StreamBreakProxy::start(agent_proc.base_url.clone(), true, true).await;

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr"),
    );
    let scorpio = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend =
        WorkspaceBackendRunner::scorpio(scorpio, Arc::clone(&ws_mgr)).expect("bind scorpio");
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(proxy.base_url.clone(), 1))
            .expect("remote"),
    );
    remote.reconcile_startup(1).await.expect("reconcile 1");

    let runner = ExecutorTaskRunner::new(remote, backend, Duration::from_secs(30));
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk37-scp-unconf".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: "att-wk37-scp-unconf".to_owned(),
        task_id: "task-wk37-scp-unconf".to_owned(),
        lease_id: "lease-wk37-scp-unconf".to_owned(),
        targets: vec!["//smoke:slow".to_owned()],
        source: Some(sample_source()),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, rx).await;
    assert!(!outcome.success);
    let cleanup = runner.cleanup(&assignment, None).await;
    assert!(matches!(cleanup, CleanupStatus::FailedDegraded { .. }));
    assert!(
        ws_mgr.dirty_workspaces_path().is_file(),
        "worker must organically persist .worker_dirty_workspaces.json on UnconfirmedStop"
    );
    assert_eq!(scorpio_srv.state.destroy_count(), 0);
    assert_eq!(scorpio_srv.state.live_count().await, 1);

    let ws_mount = scorpio_srv
        .state
        .workspaces
        .lock()
        .await
        .values()
        .next()
        .expect("preserved workspace")
        .mountpoint
        .clone();
    let residual_buck_out = PathBuf::from(&ws_mount)
        .join("buck-out")
        .join("att-wk37-scp-unconf");
    assert!(
        residual_buck_out.is_dir(),
        "stub must have organically materialized residual buck-out/<iso>"
    );
    let inflight_dir = state_root.join(INFLIGHT_EXECS_DIR);
    assert!(
        fs::read_dir(&inflight_dir)
            .expect("rd inflight")
            .next()
            .is_some(),
        "live buck2-agent must have organic .inflight_execs record before crash"
    );

    // Crash-kill real buck2-agent subprocess mid-flight (ZERO hand-written .agent_degraded.json!)
    agent_proc.kill_sigkill();
    proxy.shutdown().await;
    // Terminate the orphaned slow stub process group so only crash artifacts remain.
    kill_inflight_pgids(&state_root);
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Restart Buck2Agent on the same state_root -> MUST organically convert .inflight_execs
    // into persistent .agent_degraded.json and serve HTTP 503 /health!
    let agent_srv_2 = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    assert!(
        state_root.join(AGENT_DEGRADED_FILE).is_file(),
        "restarted buck2-agent must organically persist .agent_degraded.json from crash inflight record"
    );
    let client = http_client();
    let h503 = client
        .get(format!("{}health", agent_srv_2.base_url))
        .send()
        .await
        .expect("health");
    assert_eq!(h503.status(), StatusCode::SERVICE_UNAVAILABLE);

    // Restart Worker (boot_seq=2) -> MUST preserve scorpiofs workspace & stay Degraded!
    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_2"),
    );
    let scorpio_2 = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio_2")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend_2 =
        WorkspaceBackendRunner::scorpio(scorpio_2, Arc::clone(&ws_mgr_2)).expect("bind scorpio_2");
    let scorpio_2_ref = backend_2.scorpio_provider().cloned().expect("bound");
    let remote_2 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv_2.base_url.clone(), 2))
            .expect("remote_2"),
    );
    let rep2 = run_worker_startup_reconcile(
        &ws_mgr_2,
        Some(scorpio_2_ref.as_ref()),
        remote_2.as_ref(),
        Some(remote_2.as_ref()),
    )
    .await
    .expect("reconcile 2");
    assert!(
        rep2.degraded_reason.is_some(),
        "restarted worker must stay Degraded while persistent markers exist"
    );
    assert_eq!(
        scorpio_srv.state.destroy_count(),
        0,
        "restarted worker MUST NOT destroy preserved scorpiofs workspace"
    );
    assert_eq!(scorpio_srv.state.live_count().await, 1);

    // Guard 1 (isolated): offline clear-degraded WITHOUT --agent-url while agent is live -> EWOULDBLOCK!
    let offline_err = verify_clean_and_clear_degraded(&state_root)
        .expect_err("offline clear-degraded must reject live resident agent");
    assert!(
        offline_err.to_string().contains("EWOULDBLOCK"),
        "expected EWOULDBLOCK, got: {offline_err}"
    );

    // Guard 2 (isolated): online clear-dirty-state while worker holds .worker_instance.lock -> EWOULDBLOCK!
    let dirty_while_live = Command::new(bin)
        .args([
            "clear-dirty-state",
            "--verify-clean",
            "--buck2-agent-url",
            agent_srv_2.base_url.as_str(),
            "--work-root",
            work_root.to_str().expect("utf8"),
            "--cache-root",
            cache_root.to_str().expect("utf8"),
            "--workspace-backend",
            "scorpiofs",
            "--scorpio-endpoint",
            scorpio_srv.base_url.as_str(),
            "--scorpio-store-root",
            store_root.to_str().expect("utf8"),
        ])
        .output()
        .expect("run clear-dirty-state");
    assert!(!dirty_while_live.status.success());
    let live_stderr = String::from_utf8_lossy(&dirty_while_live.stderr);
    assert!(
        live_stderr.contains("EWOULDBLOCK"),
        "expected EWOULDBLOCK from online clear-dirty-state, got: {live_stderr}"
    );

    // Guard 3 (isolated): release worker lock, clear-dirty-state still fails while agent is degraded!
    drop(rep2.instance_lock);
    let dirty_while_agent_degraded = Command::new(bin)
        .args([
            "clear-dirty-state",
            "--verify-clean",
            "--buck2-agent-url",
            agent_srv_2.base_url.as_str(),
            "--work-root",
            work_root.to_str().expect("utf8"),
            "--cache-root",
            cache_root.to_str().expect("utf8"),
            "--workspace-backend",
            "scorpiofs",
            "--scorpio-endpoint",
            scorpio_srv.base_url.as_str(),
            "--scorpio-store-root",
            store_root.to_str().expect("utf8"),
        ])
        .output()
        .expect("run clear-dirty-state");
    assert!(!dirty_while_agent_degraded.status.success());
    let deg_stderr = String::from_utf8_lossy(&dirty_while_agent_degraded.stderr);
    assert!(
        deg_stderr.contains("DEGRADED") || deg_stderr.contains("degraded"),
        "expected degraded agent refusal, got: {deg_stderr}"
    );

    // Guard 4 (isolated): live POST /v1/recover/clear-degraded while residual buck-out still exists!
    let (buckout_status, buckout_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!buckout_status.is_success());
    assert!(
        buckout_body.contains("buck-out") || buckout_body.contains("still exists"),
        "expected residual buck-out refusal, got: {buckout_body}"
    );

    // Clean ALL residual attempt dirs & workspace FIRST so subsequent negative guards are 100% isolated!
    fs::remove_dir_all(&residual_buck_out).expect("rm residual buck-out");
    let state_iso_dir = state_root.join("att-wk37-scp-unconf");
    if state_iso_dir.exists() {
        fs::remove_dir_all(&state_iso_dir).expect("rm state iso dir");
    }
    scorpio_srv.state.force_remove_all().await;

    // Guard 5 (isolated, zero residual dirs): running inflight record missing pgid blocks clear-degraded!
    let bad_running = inflight_dir.join("bad-running.json");
    fs::write(
        &bad_running,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "exec_id": "bad-running",
            "attempt_iso": "att-bad",
            "cwd": ws_mount,
            "state": "running",
            "pgid": null,
            "leader_start_ticks": null,
            "recorded_at_utc": "2026-11-23T00:00:00Z"
        }))
        .expect("json"),
    )
    .expect("write bad running");
    let (bad_running_status, bad_running_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!bad_running_status.is_success());
    assert!(
        bad_running_body.contains("missing valid pgid"),
        "expected missing valid pgid refusal, got: {bad_running_body}"
    );
    fs::remove_file(&bad_running).expect("rm bad_running");

    // Guard 6 (isolated, zero residual dirs): corrupt .agent_degraded.json blocks clear-degraded!
    let orig_degraded_bytes = fs::read(state_root.join(AGENT_DEGRADED_FILE)).expect("read deg");
    fs::write(state_root.join(AGENT_DEGRADED_FILE), b"{not-valid-json").expect("corrupt deg");
    let (corrupt_deg_status, corrupt_deg_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!corrupt_deg_status.is_success());
    assert!(
        corrupt_deg_body.contains("corrupt .agent_degraded.json"),
        "expected corrupt .agent_degraded.json refusal, got: {corrupt_deg_body}"
    );
    fs::write(state_root.join(AGENT_DEGRADED_FILE), &orig_degraded_bytes).expect("restore deg");

    // Now hot-clear live agent -> /health IMMEDIATELY returns 200 without restart!
    let (hot_clear_status, hot_clear_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert_eq!(
        hot_clear_status,
        StatusCode::OK,
        "live POST /v1/recover/clear-degraded must succeed once residual dirs are clean: body={hot_clear_body}"
    );
    assert_eq!(
        client
            .get(format!("{}health", agent_srv_2.base_url))
            .send()
            .await
            .expect("health 200")
            .status(),
        StatusCode::OK
    );

    // Guard 7 (isolated, agent clean): missing & corrupt .worker_dirty_workspaces.json fail closed!
    let dirty_path = ws_mgr_2.dirty_workspaces_path();
    let orig_dirty_bytes = fs::read(&dirty_path).expect("read dirty");
    fs::remove_file(&dirty_path).expect("remove dirty temporarily");
    let missing_dirty_err = ws_mgr_2
        .verify_and_clear_dirty_state(true, true)
        .expect_err("missing dirty marker must be rejected");
    assert!(
        missing_dirty_err.to_string().contains("does not exist"),
        "expected missing dirty marker error, got: {missing_dirty_err}"
    );
    fs::write(&dirty_path, b"{corrupt-dirty-json").expect("write corrupt dirty");
    let corrupt_dirty_err = ws_mgr_2
        .verify_and_clear_dirty_state(true, true)
        .expect_err("corrupt dirty marker must be rejected");
    assert!(
        corrupt_dirty_err
            .to_string()
            .to_lowercase()
            .contains("corrupt")
            || corrupt_dirty_err
                .to_string()
                .to_lowercase()
                .contains("parse")
            || corrupt_dirty_err
                .to_string()
                .to_lowercase()
                .contains("json"),
        "expected corrupt dirty marker error, got: {corrupt_dirty_err}"
    );
    fs::write(&dirty_path, &orig_dirty_bytes).expect("restore dirty");

    // Now run offline `orion-worker clear-dirty-state --verify-clean` -> succeeds!
    let clear_dirty_ok = tokio::task::spawn_blocking({
        let agent_url = agent_srv_2.base_url.as_str().to_owned();
        let scorpio_url = scorpio_srv.base_url.as_str().to_owned();
        let work_root = work_root.clone();
        let cache_root = cache_root.clone();
        let store_root = store_root.clone();
        move || {
            Command::new(bin)
                .args([
                    "clear-dirty-state",
                    "--verify-clean",
                    "--buck2-agent-url",
                    &agent_url,
                    "--work-root",
                    work_root.to_str().expect("utf8"),
                    "--cache-root",
                    cache_root.to_str().expect("utf8"),
                    "--workspace-backend",
                    "scorpiofs",
                    "--scorpio-endpoint",
                    &scorpio_url,
                    "--scorpio-store-root",
                    store_root.to_str().expect("utf8"),
                ])
                .output()
                .expect("run clear-dirty-state")
        }
    })
    .await
    .expect("join");
    assert!(
        clear_dirty_ok.status.success(),
        "clear-dirty-state must succeed after hot agent clear + scorpio cleanup: stderr={}",
        String::from_utf8_lossy(&clear_dirty_ok.stderr)
    );
    assert!(!ws_mgr_2.dirty_workspaces_path().exists());

    // Final worker boot reconciles 100% clean!
    let ws_mgr_3 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_3"),
    );
    let scorpio_3 = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio_3")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend_3 =
        WorkspaceBackendRunner::scorpio(scorpio_3, Arc::clone(&ws_mgr_3)).expect("bind scorpio_3");
    let scorpio_3_ref = backend_3.scorpio_provider().cloned().expect("bound");
    let remote_3 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv_2.base_url.clone(), 99))
            .expect("remote_3"),
    );
    let rep3 = run_worker_startup_reconcile(
        &ws_mgr_3,
        Some(scorpio_3_ref.as_ref()),
        remote_3.as_ref(),
        Some(remote_3.as_ref()),
    )
    .await
    .expect("reconcile 3");
    assert!(
        rep3.degraded_reason.is_none(),
        "worker must recover cleanly after ordered recovery: {:?}",
        rep3.degraded_reason
    );

    drop(rep3.instance_lock);
    agent_srv_2.shutdown().await;
    scorpio_srv.shutdown().await;
}

// =============================================================================
// 3b. scorpiofs: dual-directory cleanup failure (CleanupFailedDegraded) persists
//     organically across BOTH agent & worker restarts and recovers via hot clear
// =============================================================================
#[tokio::test]
async fn scorpiofs_cleanup_failure_persists_across_dual_restart_and_hot_recovers() {
    let tmp = TempDir::new().expect("tempdir");
    let store_root = tmp.path().join("scorpio-store");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let bin = env!("CARGO_BIN_EXE_orion-worker");

    // Stub creates undeletable (0500) buck-out/<iso>/locked -> organic Stage 1 cleanup failure!
    let stub = write_stub_script(
        tmp.path(),
        "lock-scp-buck2.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}/locked"
echo "undeletable" > "buck-out/${iso}/locked/file"
chmod 0500 "buck-out/${iso}/locked"
echo "pretend-ok"
exit 0
"#,
    );

    let scorpio_srv = MockScorpioServer::start(store_root.clone()).await;
    let agent_srv =
        TestAgentServer::start(make_agent_config(state_root.clone(), stub.clone())).await;
    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr"),
    );
    let scorpio = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend =
        WorkspaceBackendRunner::scorpio(scorpio, Arc::clone(&ws_mgr)).expect("bind scorpio");
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 1))
            .expect("remote"),
    );
    remote.reconcile_startup(1).await.expect("reconcile 1");

    let runner = ExecutorTaskRunner::new(remote, backend, Duration::from_secs(30));
    let attempt_id = "att-wk37-scp-cleanup-fail";
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk37-scp-cleanup".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: attempt_id.to_owned(),
        task_id: "task-wk37-scp-cleanup".to_owned(),
        lease_id: "lease-wk37-scp-cleanup".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: Some(sample_source()),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, rx).await;
    assert!(!outcome.success);
    assert!(matches!(
        runner.cleanup(&assignment, None).await,
        CleanupStatus::FailedDegraded { .. }
    ));
    assert!(state_root.join(AGENT_DEGRADED_FILE).is_file());
    assert!(ws_mgr.dirty_workspaces_path().is_file());
    assert_eq!(scorpio_srv.state.destroy_count(), 0);
    assert_eq!(scorpio_srv.state.live_count().await, 1);

    let ws_mount = scorpio_srv
        .state
        .workspaces
        .lock()
        .await
        .values()
        .next()
        .expect("preserved ws")
        .mountpoint
        .clone();

    // Restart BOTH Buck2Agent and Worker!
    agent_srv.shutdown().await;
    let agent_srv_2 = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let client = http_client();
    assert_eq!(
        client
            .get(format!("{}health", agent_srv_2.base_url))
            .send()
            .await
            .expect("health")
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_2"),
    );
    let scorpio_2 = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio_2")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend_2 =
        WorkspaceBackendRunner::scorpio(scorpio_2, Arc::clone(&ws_mgr_2)).expect("bind scorpio_2");
    let scorpio_2_ref = backend_2.scorpio_provider().cloned().expect("bound");
    let remote_2 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv_2.base_url.clone(), 2))
            .expect("remote_2"),
    );
    let rep2 = run_worker_startup_reconcile(
        &ws_mgr_2,
        Some(scorpio_2_ref.as_ref()),
        remote_2.as_ref(),
        Some(remote_2.as_ref()),
    )
    .await
    .expect("reconcile 2");
    assert!(rep2.degraded_reason.is_some());
    assert_eq!(scorpio_srv.state.destroy_count(), 0);
    assert_eq!(scorpio_srv.state.live_count().await, 1);
    drop(rep2.instance_lock);

    // Hot clear rejected while undeletable buck-out/<iso> remains!
    let (rej_status, rej_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!rej_status.is_success());
    assert!(
        rej_body.contains("buck-out") || rej_body.contains("still exists"),
        "expected residual buck-out refusal, got: {rej_body}"
    );

    // Fix perms, clean residual buck-out + workspace, hot-clear agent -> immediate HTTP 200!
    let locked_dir = PathBuf::from(&ws_mount)
        .join("buck-out")
        .join(attempt_id)
        .join("locked");
    let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755));
    fs::remove_dir_all(PathBuf::from(&ws_mount).join("buck-out").join(attempt_id))
        .expect("rm buck-out");
    scorpio_srv.state.force_remove_all().await;

    let (ok_status, ok_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert_eq!(ok_status, StatusCode::OK, "hot clear body={ok_body}");
    assert_eq!(
        client
            .get(format!("{}health", agent_srv_2.base_url))
            .send()
            .await
            .expect("health 200")
            .status(),
        StatusCode::OK
    );

    let out = tokio::task::spawn_blocking({
        let agent_url = agent_srv_2.base_url.as_str().to_owned();
        let scorpio_url = scorpio_srv.base_url.as_str().to_owned();
        let work_root = work_root.clone();
        let cache_root = cache_root.clone();
        let store_root = store_root.clone();
        move || {
            Command::new(bin)
                .args([
                    "clear-dirty-state",
                    "--verify-clean",
                    "--buck2-agent-url",
                    &agent_url,
                    "--work-root",
                    work_root.to_str().expect("utf8"),
                    "--cache-root",
                    cache_root.to_str().expect("utf8"),
                    "--workspace-backend",
                    "scorpiofs",
                    "--scorpio-endpoint",
                    &scorpio_url,
                    "--scorpio-store-root",
                    store_root.to_str().expect("utf8"),
                ])
                .output()
                .expect("clear-dirty-state")
        }
    })
    .await
    .expect("join");
    assert!(
        out.status.success(),
        "clear-dirty-state failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!ws_mgr_2.dirty_workspaces_path().exists());

    agent_srv_2.shutdown().await;
    scorpio_srv.shutdown().await;
}

// =============================================================================
// 4. scorpiofs: genuine pre-'G' spawning crash (SIGSTOP PreLockSpawner + SIGKILL
//    before fork/'G' barrier — ZERO rewritten inflight JSON) persists across
//    dual restart & recovers via 4-part proof
// =============================================================================
#[tokio::test]
async fn scorpiofs_spawning_crash_persists_across_dual_restart_and_recovers_via_4_part_proof() {
    let tmp = TempDir::new().expect("tempdir");
    let store_root = tmp.path().join("scorpio-store");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let bin = env!("CARGO_BIN_EXE_orion-worker");
    let stub = write_stub_script(
        tmp.path(),
        "noop-spawn-scp.sh",
        "#!/usr/bin/env bash\nexit 0\n",
    );

    let scorpio_srv = MockScorpioServer::start(store_root.clone()).await;
    let agent_proc = SubprocessAgent::start(&state_root, &stub).await;

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr"),
    );
    let scorpio = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend =
        WorkspaceBackendRunner::scorpio(scorpio, Arc::clone(&ws_mgr)).expect("bind scorpio");
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_proc.base_url.clone(), 1))
            .expect("remote"),
    );
    remote.reconcile_startup(1).await.expect("reconcile 1");

    // Pause PreLockSpawner BEFORE /v1/exec so real buck2-agent writes genuine state="spawning"
    // (pgid=null, leader_start_ticks=null) and blocks in ReservedSpawning prior to fork/'G'!
    let spawner_pid = agent_proc
        .spawner_child_pid()
        .expect("locate PreLockSpawner child pid");
    // SAFETY: test-only SIGSTOP of our own subprocess agent's PreLockSpawner helper.
    assert_eq!(unsafe { libc::kill(spawner_pid, libc::SIGSTOP) }, 0);

    let runner = Arc::new(ExecutorTaskRunner::new(
        remote,
        backend,
        Duration::from_secs(30),
    ));
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk37-spawn-scp".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: "att-spawn-scp".to_owned(),
        task_id: "task-spawn-scp".to_owned(),
        lease_id: "lease-spawn-scp".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: Some(sample_source()),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let run_handle = {
        let runner = Arc::clone(&runner);
        let assignment = assignment.clone();
        tokio::spawn(async move { runner.run(assignment, emitter, rx).await })
    };

    // Wait for real buck2-agent to organically persist the final `.inflight_execs/*.json` record
    // in `spawning` state (explicitly ignoring `.tmp-*` atomic-write staging files).
    let inflight_dir = state_root.join(INFLIGHT_EXECS_DIR);
    let state_iso_dir = state_root.join("att-spawn-scp");
    let inflight_file = {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Ok(rd) = fs::read_dir(&inflight_dir)
                && let Some(path) = rd.flatten().map(|e| e.path()).find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|name| !name.starts_with('.') && name.ends_with(".json"))
                })
                && state_iso_dir.is_dir()
            {
                break path;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for organic spawning inflight record and state home"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let organic_rec: InflightExecRecord =
        serde_json::from_slice(&fs::read(&inflight_file).expect("read inflight")).expect("parse");
    assert_eq!(
        organic_rec.state, "spawning",
        "buck2-agent must organically be in pre-'G' spawning state"
    );
    assert!(organic_rec.pgid.is_none());
    assert!(organic_rec.leader_start_ticks.is_none());

    // Crash-kill buck2-agent + paused PreLockSpawner right inside the pre-'G' spawning window!
    agent_proc.kill_sigkill();

    let outcome = run_handle.await.expect("join run");
    assert!(!outcome.success);
    assert!(matches!(
        runner.cleanup(&assignment, None).await,
        CleanupStatus::FailedDegraded { .. }
    ));
    assert!(ws_mgr.dirty_workspaces_path().is_file());
    assert_eq!(scorpio_srv.state.live_count().await, 1);

    // Verify inflight record on disk is STILL untouched genuine state="spawning"
    let post_crash_rec: InflightExecRecord =
        serde_json::from_slice(&fs::read(&inflight_file).expect("read post-crash")).expect("parse");
    assert_eq!(post_crash_rec.state, "spawning");
    assert!(post_crash_rec.pgid.is_none());
    assert!(post_crash_rec.leader_start_ticks.is_none());

    // Restart #1: Buck2Agent organically converts genuine `spawning` record -> .agent_degraded.json
    let agent_srv_1 =
        TestAgentServer::start(make_agent_config(state_root.clone(), stub.clone())).await;
    assert!(state_root.join(AGENT_DEGRADED_FILE).is_file());
    agent_srv_1.shutdown().await;

    // Restart #2 (dual restart): BOTH Buck2Agent and Worker restart and preserve workspace!
    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let client = http_client();
    assert_eq!(
        client
            .get(format!("{}health", agent_srv.base_url))
            .send()
            .await
            .expect("health")
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_2"),
    );
    let scorpio_2 = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio_2")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend_2 =
        WorkspaceBackendRunner::scorpio(scorpio_2, Arc::clone(&ws_mgr_2)).expect("bind scorpio_2");
    let scorpio_2_ref = backend_2.scorpio_provider().cloned().expect("bound");
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 2))
            .expect("remote"),
    );
    let rep = run_worker_startup_reconcile(
        &ws_mgr_2,
        Some(scorpio_2_ref.as_ref()),
        remote.as_ref(),
        Some(remote.as_ref()),
    )
    .await
    .expect("reconcile");
    assert!(rep.degraded_reason.is_some());
    assert_eq!(scorpio_srv.state.live_count().await, 1);
    drop(rep.instance_lock);

    // Hot clear-degraded rejected while organic <state_root>/<iso> directory still exists!
    let (rej_status, rej_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv.base_url).await;
    assert!(!rej_status.is_success());
    assert!(
        rej_body.contains("still exists") || rej_body.contains("att-spawn-scp"),
        "expected residual state_root/<iso> refusal, got: {rej_body}"
    );

    // Clean organic <state_root>/<iso> + scorpiofs workspace -> hot clear-degraded succeeds (4-part spawning proof)!
    assert!(state_iso_dir.is_dir());
    fs::remove_dir_all(&state_iso_dir).expect("rm state iso");
    scorpio_srv.state.force_remove_all().await;

    let (ok_status, ok_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv.base_url).await;
    assert_eq!(ok_status, StatusCode::OK, "clear ok body={ok_body}");
    assert_eq!(
        client
            .get(format!("{}health", agent_srv.base_url))
            .send()
            .await
            .expect("health 200")
            .status(),
        StatusCode::OK
    );

    // Offline clear-dirty-state clears worker marker
    let out = tokio::task::spawn_blocking({
        let agent_url = agent_srv.base_url.as_str().to_owned();
        let scorpio_url = scorpio_srv.base_url.as_str().to_owned();
        let work_root = work_root.clone();
        let cache_root = cache_root.clone();
        let store_root = store_root.clone();
        move || {
            Command::new(bin)
                .args([
                    "clear-dirty-state",
                    "--verify-clean",
                    "--buck2-agent-url",
                    &agent_url,
                    "--work-root",
                    work_root.to_str().expect("utf8"),
                    "--cache-root",
                    cache_root.to_str().expect("utf8"),
                    "--workspace-backend",
                    "scorpiofs",
                    "--scorpio-endpoint",
                    &scorpio_url,
                    "--scorpio-store-root",
                    store_root.to_str().expect("utf8"),
                ])
                .output()
                .expect("clear-dirty-state")
        }
    })
    .await
    .expect("join");
    assert!(
        out.status.success(),
        "clear-dirty-state failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!ws_mgr_2.dirty_workspaces_path().exists());

    agent_srv.shutdown().await;
    scorpio_srv.shutdown().await;
}

// =============================================================================
// 5. scorpiofs: bidirectional generation fence interleaving — delayed Worker-old
//    (boot_seq=1) /v1/reconcile & /v1/exec rejected 409 STALE_* while Worker-new
//    (boot_seq=2) is actively building (never DEGRADED_PRESERVED, never disrupts)
// =============================================================================
#[tokio::test]
async fn scorpiofs_bidirectional_generation_fence_rejects_delayed_old_reconcile_and_exec_409() {
    let tmp = TempDir::new().expect("tempdir");
    let store_root = tmp.path().join("scorpio-store");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let gate_file = tmp.path().join("release-build.gate");
    let started_file = tmp.path().join("new-build.started");

    let stub = write_stub_script(
        tmp.path(),
        "gated-buck2.sh",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${{iso}}"
echo "started" > "{}"
while [ ! -f "{}" ]; do sleep 0.05; done
echo "BUILD SUCCEEDED worker-new"
exit 0
"#,
            started_file.display(),
            gate_file.display()
        ),
    );

    let scorpio_srv = MockScorpioServer::start(store_root.clone()).await;
    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let client = http_client();

    // Worker-old (boot_seq=1) reconciles first to obtain epoch=1
    let r_old_init = client
        .post(format!("{}v1/reconcile", agent_srv.base_url))
        .json(&ReconcileRequest {
            worker_boot_seq: 1,
            session_id: "sess-old-scp".to_owned(),
            reconcile_seq: 1,
        })
        .send()
        .await
        .expect("old reconcile 1");
    assert_eq!(r_old_init.status(), StatusCode::OK);
    let old_epoch: u64 = r_old_init.json::<serde_json::Value>().await.expect("json")["agent_epoch"]
        .as_u64()
        .expect("epoch");

    // Worker-new (boot_seq=2) reconciles and launches active build on its scorpiofs workspace
    let ws_mgr_new = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_new"),
    );
    let scorpio_new = ScorpioWorkspaceProvider::new(scorpio_srv.base_url.clone(), &store_root)
        .expect("scorpio_new")
        .with_mount_probe(Arc::new(AlwaysNotMountedProbe));
    let backend_new = WorkspaceBackendRunner::scorpio(scorpio_new, Arc::clone(&ws_mgr_new))
        .expect("bind scorpio_new");
    let remote_new = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 2))
            .expect("remote_new"),
    );
    remote_new
        .reconcile_startup(2)
        .await
        .expect("new reconcile");

    let runner_new = ExecutorTaskRunner::new(remote_new, backend_new, Duration::from_secs(60));
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-new-scp".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: "att-wk37-new-scp".to_owned(),
        task_id: "task-wk37-new-scp".to_owned(),
        lease_id: "lease-wk37-new-scp".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: Some(sample_source()),
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let new_task = {
        let assignment = assignment.clone();
        tokio::spawn(async move {
            let outcome = runner_new.run(assignment.clone(), emitter, rx).await;
            let cleanup = runner_new.cleanup(&assignment, None).await;
            (outcome, cleanup)
        })
    };

    assert!(
        wait_until_async(Duration::from_secs(30), || started_file.is_file()).await,
        "Worker-new build must be active inside buck2-agent"
    );

    // Delayed Worker-old (boot_seq=1) POST /v1/reconcile arrives mid-build -> 409 STALE_RECONCILE_EPOCH!
    let stale_rec = client
        .post(format!("{}v1/reconcile", agent_srv.base_url))
        .json(&ReconcileRequest {
            worker_boot_seq: 1,
            session_id: "sess-old-scp".to_owned(),
            reconcile_seq: 2,
        })
        .send()
        .await
        .expect("stale reconcile");
    assert_eq!(stale_rec.status(), StatusCode::CONFLICT);
    let stale_rec_body: AgentErrorResponse = stale_rec.json().await.expect("json");
    assert_eq!(stale_rec_body.code, "STALE_RECONCILE_EPOCH");

    // Delayed Worker-old (boot_seq=1) POST /v1/exec arrives mid-build -> 409 STALE_WORKER_SESSION!
    let stale_exec = client
        .post(format!("{}v1/exec", agent_srv.base_url))
        .json(&AgentExecRequest {
            operation: Default::default(),
            compile_scope: None,
            exec_id: "exec-old-stale-scp".to_owned(),
            attempt_iso: "att-old-stale-scp".to_owned(),
            cwd: tmp.path().to_path_buf(),
            targets: vec!["//smoke:ok".to_owned()],
            session_id: Some("sess-old-scp".to_owned()),
            agent_epoch: Some(old_epoch),
        })
        .send()
        .await
        .expect("stale exec");
    assert_eq!(stale_exec.status(), StatusCode::CONFLICT);
    let stale_exec_body: AgentErrorResponse = stale_exec.json().await.expect("json");
    assert_eq!(stale_exec_body.code, "STALE_WORKER_SESSION");

    // Release Worker-new build -> MUST complete cleanly & destroy its scorpiofs workspace!
    fs::write(&gate_file, "go\n").expect("write gate");
    let (outcome, cleanup) = new_task.await.expect("join new_task");
    assert!(outcome.success, "Worker-new build must succeed undisturbed");
    assert_eq!(cleanup, CleanupStatus::Clean);
    assert_eq!(scorpio_srv.state.live_count().await, 0);

    agent_srv.shutdown().await;
    scorpio_srv.shutdown().await;
}

// =============================================================================
// 6. libra: single-worker restart & stream break confirmed /cancel clean /attempts
// =============================================================================
#[tokio::test]
async fn libra_single_worker_restart_and_stream_break_confirmed_cancel_cleans_attempts() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let started_file = tmp.path().join("libra-started.pid");

    let stub = write_stub_script(
        tmp.path(),
        "slow-libra-buck2.sh",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${{iso}}"
echo "$$" > "{}"
echo "libra-running"
sleep 60
"#,
            started_file.display()
        ),
    );

    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let proxy = StreamBreakProxy::start(agent_srv.base_url.clone(), true, false).await;

    // Sub-flow A: Stream break WITH confirmed /cancel -> cleans /attempts/<id>
    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr"),
    );
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(proxy.base_url.clone(), 1))
            .expect("remote"),
    );
    remote.reconcile_startup(1).await.expect("reconcile 1");

    let runner = ExecutorTaskRunner::new(
        remote,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(30),
    );
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk37-libra-ok".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: "att-wk37-libra-break-ok".to_owned(),
        task_id: "task-wk37-libra-break-ok".to_owned(),
        lease_id: "lease-wk37-libra-break-ok".to_owned(),
        targets: vec!["//smoke:slow".to_owned()],
        source: None,
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, rx).await;
    assert!(!outcome.success);
    assert_eq!(
        runner.cleanup(&assignment, None).await,
        CleanupStatus::Clean
    );
    assert!(proxy.state.cancel_seen.load(Ordering::SeqCst) >= 1);
    assert_eq!(fs::read_dir(ws_mgr.attempts_root()).expect("rd").count(), 0);
    assert!(!ws_mgr.dirty_workspaces_path().exists());

    // Sub-flow B: Worker single restart mid-build -> /v1/reconcile 200 clean -> cleans orphan /attempts/<id>
    let _ = fs::remove_file(&started_file);
    let orphan_ws = ws_mgr
        .prepare_attempt("att-wk37-libra-orphan")
        .expect("prep");
    let remote_direct_1 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 2))
            .expect("remote_direct_1"),
    );
    remote_direct_1
        .reconcile_startup(2)
        .await
        .expect("reconcile 2");
    let (ev_tx, _ev_rx) = mpsc::channel(16);
    let exec_task = {
        let remote_direct_1 = Arc::clone(&remote_direct_1);
        let workdir = orphan_ws.src_dir.clone();
        tokio::spawn(async move {
            let _ = remote_direct_1
                .execute(
                    ExecutionRequest {
                        operation: Default::default(),
                        compile_scope: None,
                        attempt_id: "att-wk37-libra-orphan".to_owned(),
                        attempt_iso: "att-wk37-libra-orphan".to_owned(),
                        workdir,
                        targets: vec!["//smoke:slow".to_owned()],
                        timeout: Duration::from_secs(60),
                    },
                    ev_tx,
                    CancellationToken::new(),
                )
                .await;
        })
    };
    assert!(wait_until_async(Duration::from_secs(30), || started_file.is_file()).await);
    exec_task.abort();

    // Restart worker -> run_worker_startup_reconcile reconciles clean and deletes /attempts/<id>!
    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr_2"),
    );
    // Advance boot_epoch to 2 so next startup allocates 3 > 2
    fs::write(ws_mgr_2.auth_root().join(".boot_epoch"), "2\n").expect("seed boot_epoch");
    let remote_direct_2 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 3))
            .expect("remote_direct_2"),
    );
    let rep = run_worker_startup_reconcile(
        &ws_mgr_2,
        None,
        remote_direct_2.as_ref(),
        Some(remote_direct_2.as_ref()),
    )
    .await
    .expect("startup reconcile");
    assert!(rep.degraded_reason.is_none());
    assert_eq!(
        fs::read_dir(ws_mgr_2.attempts_root()).expect("rd").count(),
        0,
        "orphan libra /attempts/<id> must be removed after clean reconcile"
    );

    drop(rep.instance_lock);
    proxy.shutdown().await;
    agent_srv.shutdown().await;
}

// =============================================================================
// 7a. libra: unconfirmed /cancel + agent crash persists organically across
//     BOTH agent & worker restarts, enforces every negative guard in isolation
//     with exact error assertions, then recovers in strict order
// =============================================================================
#[tokio::test]
async fn libra_unconfirmed_stop_persists_across_dual_restart_and_recovers_in_order() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let bin = env!("CARGO_BIN_EXE_orion-worker");

    let stub = write_stub_script(
        tmp.path(),
        "unconfirmed-libra-buck2.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}"
echo "libra-unconfirmed-line"
sleep 15
"#,
    );

    let agent_proc = SubprocessAgent::start(&state_root, &stub).await;
    let proxy = StreamBreakProxy::start(agent_proc.base_url.clone(), true, true).await;

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr"),
    );
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(proxy.base_url.clone(), 1))
            .expect("remote"),
    );
    remote.reconcile_startup(1).await.expect("reconcile 1");

    let runner = ExecutorTaskRunner::new(
        remote,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(30),
    );
    let attempt_id = "att-wk37-libra-unconf";
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk37-libra-unconf".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: attempt_id.to_owned(),
        task_id: "task-wk37-libra-unconf".to_owned(),
        lease_id: "lease-wk37-libra-unconf".to_owned(),
        targets: vec!["//smoke:slow".to_owned()],
        source: None,
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, rx).await;
    assert!(!outcome.success);
    assert!(matches!(
        runner.cleanup(&assignment, None).await,
        CleanupStatus::FailedDegraded { .. }
    ));

    let preserved_attempt_dir = ws_mgr.attempts_root().join(attempt_id);
    assert!(preserved_attempt_dir.exists());
    assert!(ws_mgr.dirty_workspaces_path().is_file());
    assert!(
        preserved_attempt_dir
            .join("src/buck-out")
            .join(attempt_id)
            .is_dir()
    );

    // Crash-kill real buck2-agent subprocess mid-flight (ZERO hand-written .agent_degraded.json!)
    agent_proc.kill_sigkill();
    proxy.shutdown().await;
    kill_inflight_pgids(&state_root);
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Restart BOTH Buck2Agent and Worker!
    let agent_srv_2 = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    assert!(state_root.join(AGENT_DEGRADED_FILE).is_file());
    let client = http_client();
    assert_eq!(
        client
            .get(format!("{}health", agent_srv_2.base_url))
            .send()
            .await
            .expect("health")
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr_2"),
    );
    let remote_2 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv_2.base_url.clone(), 2))
            .expect("remote_2"),
    );
    let rep2 =
        run_worker_startup_reconcile(&ws_mgr_2, None, remote_2.as_ref(), Some(remote_2.as_ref()))
            .await
            .expect("reconcile 2");
    assert!(rep2.degraded_reason.is_some());
    assert!(preserved_attempt_dir.exists());

    // Isolated Guard 1: offline clear-degraded without --agent-url -> EWOULDBLOCK!
    let off_err = verify_clean_and_clear_degraded(&state_root)
        .expect_err("offline clear-degraded must reject live agent");
    assert!(
        off_err.to_string().contains("EWOULDBLOCK"),
        "expected EWOULDBLOCK, got: {off_err}"
    );

    // Isolated Guard 2: online clear-dirty-state while worker holds .worker_instance.lock -> EWOULDBLOCK!
    let online_dirty = Command::new(bin)
        .args([
            "clear-dirty-state",
            "--verify-clean",
            "--buck2-agent-url",
            agent_srv_2.base_url.as_str(),
            "--work-root",
            work_root.to_str().expect("utf8"),
            "--cache-root",
            cache_root.to_str().expect("utf8"),
            "--workspace-backend",
            "libra",
        ])
        .output()
        .expect("clear-dirty-state");
    assert!(!online_dirty.status.success());
    assert!(
        String::from_utf8_lossy(&online_dirty.stderr).contains("EWOULDBLOCK"),
        "expected EWOULDBLOCK, got: {}",
        String::from_utf8_lossy(&online_dirty.stderr)
    );

    // Isolated Guard 3: release worker lock, still fails while agent is degraded!
    drop(rep2.instance_lock);
    let dirty_before_agent = Command::new(bin)
        .args([
            "clear-dirty-state",
            "--verify-clean",
            "--buck2-agent-url",
            agent_srv_2.base_url.as_str(),
            "--work-root",
            work_root.to_str().expect("utf8"),
            "--cache-root",
            cache_root.to_str().expect("utf8"),
            "--workspace-backend",
            "libra",
        ])
        .output()
        .expect("clear-dirty-state");
    assert!(!dirty_before_agent.status.success());
    let deg_err = String::from_utf8_lossy(&dirty_before_agent.stderr);
    assert!(
        deg_err.contains("DEGRADED") || deg_err.contains("degraded"),
        "expected degraded refusal, got: {deg_err}"
    );

    // Isolated Guard 4: live POST /v1/recover/clear-degraded fails while residual buck-out/<iso> exists
    let (rej_buckout_status, rej_buckout_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!rej_buckout_status.is_success());
    assert!(
        rej_buckout_body.contains("buck-out") || rej_buckout_body.contains("still exists"),
        "expected residual buck-out refusal, got: {rej_buckout_body}"
    );

    // Clean ALL residual attempt & state dirs FIRST so every remaining guard is strictly isolated!
    fs::remove_dir_all(&preserved_attempt_dir).expect("rm preserved attempt");
    let state_iso_dir = state_root.join(attempt_id);
    if state_iso_dir.exists() {
        fs::remove_dir_all(&state_iso_dir).expect("rm state iso");
    }

    // Isolated Guard 5: running inflight record missing pgid blocks recovery!
    let inflight_dir = state_root.join(INFLIGHT_EXECS_DIR);
    let bad_running = inflight_dir.join("bad-running-libra.json");
    fs::write(
        &bad_running,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "exec_id": "bad-running-libra",
            "attempt_iso": attempt_id,
            "cwd": preserved_attempt_dir.join("src").to_string_lossy(),
            "pgid": null,
            "leader_start_ticks": null,
            "state": "running",
            "recorded_at_utc": "2026-11-23T00:00:00Z"
        }))
        .expect("json"),
    )
    .expect("write bad running");
    let (rej_pgid_status, rej_pgid_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!rej_pgid_status.is_success());
    assert!(
        rej_pgid_body.contains("missing valid pgid"),
        "expected missing valid pgid, got: {rej_pgid_body}"
    );
    fs::remove_file(&bad_running).expect("rm bad_running");

    // Isolated Guard 6: corrupt .agent_degraded.json blocks recovery!
    let orig_deg = fs::read(state_root.join(AGENT_DEGRADED_FILE)).expect("read deg");
    fs::write(state_root.join(AGENT_DEGRADED_FILE), b"{corrupt").expect("corrupt deg");
    let (rej_corrupt_status, rej_corrupt_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!rej_corrupt_status.is_success());
    assert!(
        rej_corrupt_body.contains("corrupt .agent_degraded.json"),
        "expected corrupt .agent_degraded.json, got: {rej_corrupt_body}"
    );
    fs::write(state_root.join(AGENT_DEGRADED_FILE), &orig_deg).expect("restore deg");

    // Isolated Guard 7: live /proc matching pgid (own process group via process_group(0)) blocks hot clear-degraded!
    let mut sleeper = {
        use std::os::unix::process::CommandExt;
        let mut cmd = Command::new("sleep");
        cmd.arg("90")
            .env("ORION_EXEC_ID", "live-proc")
            .process_group(0);
        cmd.spawn().expect("spawn sleeper")
    };
    let sleeper_pid = sleeper.id() as i32;
    let live_proc_rec = inflight_dir.join("live-proc.json");
    fs::write(
        &live_proc_rec,
        serde_json::to_vec(&json!({
            "schema_version": 1,
            "exec_id": "live-proc",
            "attempt_iso": attempt_id,
            "cwd": preserved_attempt_dir.join("src").to_string_lossy(),
            "pgid": sleeper_pid,
            "leader_start_ticks": 1,
            "state": "running",
            "recorded_at_utc": "2026-11-23T00:00:00Z"
        }))
        .expect("json"),
    )
    .expect("write live proc rec");
    let (rej_proc_status, rej_proc_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!rej_proc_status.is_success());
    assert!(
        rej_proc_body.contains("still alive") || rej_proc_body.contains("process group"),
        "expected live /proc pgid refusal, got: {rej_proc_body}"
    );
    let _ = sleeper.kill();
    let _ = sleeper.wait();
    fs::remove_file(&live_proc_rec).expect("rm live proc rec");

    // Ordered recovery Step 1: hot clear-degraded immediately restores /health 200 without restart!
    let (hot_clear_status, hot_clear_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert_eq!(
        hot_clear_status,
        StatusCode::OK,
        "hot clear body={hot_clear_body}"
    );
    assert_eq!(
        client
            .get(format!("{}health", agent_srv_2.base_url))
            .send()
            .await
            .expect("health 200")
            .status(),
        StatusCode::OK
    );

    // Isolated Guard 8: missing & corrupt .worker_dirty_workspaces.json fail closed!
    let dirty_path = ws_mgr_2.dirty_workspaces_path();
    let orig_dirty = fs::read(&dirty_path).expect("read dirty");
    fs::remove_file(&dirty_path).expect("rm dirty temp");
    let miss_err = ws_mgr_2
        .verify_and_clear_dirty_state(true, true)
        .expect_err("missing dirty marker must fail");
    assert!(
        miss_err.to_string().contains("does not exist"),
        "expected does not exist, got: {miss_err}"
    );
    fs::write(&dirty_path, b"{bad-json").expect("corrupt dirty");
    let bad_dirty_err = ws_mgr_2
        .verify_and_clear_dirty_state(true, true)
        .expect_err("corrupt dirty marker must fail");
    assert!(
        bad_dirty_err.to_string().to_lowercase().contains("corrupt")
            || bad_dirty_err.to_string().to_lowercase().contains("parse")
            || bad_dirty_err.to_string().to_lowercase().contains("json"),
        "expected corrupt dirty marker error, got: {bad_dirty_err}"
    );
    fs::write(&dirty_path, &orig_dirty).expect("restore dirty");

    // Ordered recovery Step 2: offline clear-dirty-state succeeds!
    let clear_dirty_ok = tokio::task::spawn_blocking({
        let agent_url = agent_srv_2.base_url.as_str().to_owned();
        let work_root = work_root.clone();
        let cache_root = cache_root.clone();
        move || {
            Command::new(bin)
                .args([
                    "clear-dirty-state",
                    "--verify-clean",
                    "--buck2-agent-url",
                    &agent_url,
                    "--work-root",
                    work_root.to_str().expect("utf8"),
                    "--cache-root",
                    cache_root.to_str().expect("utf8"),
                    "--workspace-backend",
                    "libra",
                ])
                .output()
                .expect("clear-dirty-state")
        }
    })
    .await
    .expect("join");
    assert!(
        clear_dirty_ok.status.success(),
        "clear-dirty-state must succeed: {}",
        String::from_utf8_lossy(&clear_dirty_ok.stderr)
    );
    assert!(!ws_mgr_2.dirty_workspaces_path().exists());

    agent_srv_2.shutdown().await;
}

// =============================================================================
// 7b. libra: dual-directory cleanup failure (CleanupFailedDegraded) persists
//     organically across BOTH agent & worker restarts and recovers in order
// =============================================================================
#[tokio::test]
async fn libra_cleanup_failure_persists_across_dual_restart_and_recovers_in_order() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let bin = env!("CARGO_BIN_EXE_orion-worker");

    // Stub makes buck-out/<iso> undeletable (0500) -> Stage 1 cleanup failure -> CleanupFailedDegraded!
    let stub = write_stub_script(
        tmp.path(),
        "lock-libra-buck2.sh",
        r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${iso}/locked"
echo "undeletable" > "buck-out/${iso}/locked/file"
chmod 0500 "buck-out/${iso}/locked"
echo "pretend-ok"
exit 0
"#,
    );

    let agent_srv =
        TestAgentServer::start(make_agent_config(state_root.clone(), stub.clone())).await;
    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr"),
    );
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 1))
            .expect("remote"),
    );
    remote.reconcile_startup(1).await.expect("reconcile 1");

    let runner = ExecutorTaskRunner::new(
        remote,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(30),
    );
    let attempt_id = "att-wk37-libra-cleanup-fail";
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk37-libra-deg".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: attempt_id.to_owned(),
        task_id: "task-wk37-libra-deg".to_owned(),
        lease_id: "lease-wk37-libra-deg".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: None,
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let outcome = runner.run(assignment.clone(), emitter, rx).await;
    assert!(!outcome.success);
    assert!(matches!(
        runner.cleanup(&assignment, None).await,
        CleanupStatus::FailedDegraded { .. }
    ));

    let preserved_attempt_dir = ws_mgr.attempts_root().join(attempt_id);
    assert!(preserved_attempt_dir.exists());
    assert!(state_root.join(AGENT_DEGRADED_FILE).is_file());
    assert!(ws_mgr.dirty_workspaces_path().is_file());

    // Restart BOTH Buck2Agent and Worker!
    agent_srv.shutdown().await;
    let agent_srv_2 = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let client = http_client();
    assert_eq!(
        client
            .get(format!("{}health", agent_srv_2.base_url))
            .send()
            .await
            .expect("health")
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr_2"),
    );
    let remote_2 = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv_2.base_url.clone(), 2))
            .expect("remote_2"),
    );
    let rep2 =
        run_worker_startup_reconcile(&ws_mgr_2, None, remote_2.as_ref(), Some(remote_2.as_ref()))
            .await
            .expect("reconcile 2");
    assert!(rep2.degraded_reason.is_some());
    assert!(
        preserved_attempt_dir.exists(),
        "shared /attempts/<id> must remain preserved across dual restart"
    );
    drop(rep2.instance_lock);

    // Hot clear rejected citing residual buck-out
    let (rej_status, rej_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert!(!rej_status.is_success());
    assert!(
        rej_body.contains("buck-out") || rej_body.contains("still exists"),
        "expected residual buck-out refusal, got: {rej_body}"
    );

    // Restore permissions & remove residual buck-out + preserved attempt dir
    let locked_dir = preserved_attempt_dir
        .join("src/buck-out")
        .join(attempt_id)
        .join("locked");
    let _ = fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o755));
    fs::remove_dir_all(&preserved_attempt_dir).expect("rm preserved attempt");

    // Ordered recovery Step 1: hot clear-degraded immediately restores /health 200 without restart!
    let (hot_clear_status, hot_clear_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv_2.base_url).await;
    assert_eq!(
        hot_clear_status,
        StatusCode::OK,
        "hot clear body={hot_clear_body}"
    );
    assert_eq!(
        client
            .get(format!("{}health", agent_srv_2.base_url))
            .send()
            .await
            .expect("health 200")
            .status(),
        StatusCode::OK
    );

    // Ordered recovery Step 2: offline clear-dirty-state succeeds!
    let clear_dirty_ok = tokio::task::spawn_blocking({
        let agent_url = agent_srv_2.base_url.as_str().to_owned();
        let work_root = work_root.clone();
        let cache_root = cache_root.clone();
        move || {
            Command::new(bin)
                .args([
                    "clear-dirty-state",
                    "--verify-clean",
                    "--buck2-agent-url",
                    &agent_url,
                    "--work-root",
                    work_root.to_str().expect("utf8"),
                    "--cache-root",
                    cache_root.to_str().expect("utf8"),
                    "--workspace-backend",
                    "libra",
                ])
                .output()
                .expect("clear-dirty-state")
        }
    })
    .await
    .expect("join");
    assert!(
        clear_dirty_ok.status.success(),
        "clear-dirty-state must succeed: {}",
        String::from_utf8_lossy(&clear_dirty_ok.stderr)
    );
    assert!(!ws_mgr_2.dirty_workspaces_path().exists());

    agent_srv_2.shutdown().await;
}

// =============================================================================
// 8. libra: genuine pre-'G' spawning crash (SIGSTOP PreLockSpawner + SIGKILL
//    before fork/'G' barrier — ZERO rewritten inflight JSON) persists across
//    dual restart & recovers in order
// =============================================================================
#[tokio::test]
async fn libra_spawning_crash_persists_across_dual_restart_and_recovers_in_order() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let bin = env!("CARGO_BIN_EXE_orion-worker");
    let stub = write_stub_script(
        tmp.path(),
        "noop-spawn-libra.sh",
        "#!/usr/bin/env bash\nexit 0\n",
    );

    let agent_proc = SubprocessAgent::start(&state_root, &stub).await;

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr"),
    );
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_proc.base_url.clone(), 1))
            .expect("remote"),
    );
    remote.reconcile_startup(1).await.expect("reconcile 1");

    // Pause PreLockSpawner BEFORE /v1/exec so real buck2-agent writes genuine state="spawning"
    // (pgid=null, leader_start_ticks=null) and blocks in ReservedSpawning prior to fork/'G'!
    let spawner_pid = agent_proc
        .spawner_child_pid()
        .expect("locate PreLockSpawner child pid");
    // SAFETY: test-only SIGSTOP of our own subprocess agent's PreLockSpawner helper.
    assert_eq!(unsafe { libc::kill(spawner_pid, libc::SIGSTOP) }, 0);

    let runner = Arc::new(ExecutorTaskRunner::new(
        remote,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(30),
    ));
    let attempt_id = "att-spawn-libra";
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-wk37-spawn-libra".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: attempt_id.to_owned(),
        task_id: "task-spawn-libra".to_owned(),
        lease_id: "lease-spawn-libra".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: None,
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let run_handle = {
        let runner = Arc::clone(&runner);
        let assignment = assignment.clone();
        tokio::spawn(async move { runner.run(assignment, emitter, rx).await })
    };

    // Wait for real buck2-agent to organically persist the final `.inflight_execs/*.json` record
    // in `spawning` state (explicitly ignoring `.tmp-*` atomic-write staging files).
    let inflight_dir = state_root.join(INFLIGHT_EXECS_DIR);
    let state_iso_dir = state_root.join(attempt_id);
    let inflight_file = {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            if let Ok(rd) = fs::read_dir(&inflight_dir)
                && let Some(path) = rd.flatten().map(|e| e.path()).find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|name| !name.starts_with('.') && name.ends_with(".json"))
                })
                && state_iso_dir.is_dir()
            {
                break path;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for organic spawning inflight record and state home"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let organic_rec: InflightExecRecord =
        serde_json::from_slice(&fs::read(&inflight_file).expect("read inflight")).expect("parse");
    assert_eq!(organic_rec.state, "spawning");
    assert!(organic_rec.pgid.is_none());
    assert!(organic_rec.leader_start_ticks.is_none());

    // Crash-kill buck2-agent + paused PreLockSpawner right inside the pre-'G' spawning window!
    agent_proc.kill_sigkill();

    let outcome = run_handle.await.expect("join run");
    assert!(!outcome.success);
    assert!(matches!(
        runner.cleanup(&assignment, None).await,
        CleanupStatus::FailedDegraded { .. }
    ));
    let attempt_dir = ws_mgr.attempts_root().join(attempt_id);
    assert!(attempt_dir.exists());
    assert!(ws_mgr.dirty_workspaces_path().is_file());

    // Verify inflight record on disk is STILL untouched genuine state="spawning"
    let post_crash_rec: InflightExecRecord =
        serde_json::from_slice(&fs::read(&inflight_file).expect("read post-crash")).expect("parse");
    assert_eq!(post_crash_rec.state, "spawning");
    assert!(post_crash_rec.pgid.is_none());
    assert!(post_crash_rec.leader_start_ticks.is_none());

    // Restart #1: Buck2Agent organically converts genuine `spawning` record -> .agent_degraded.json
    let agent_srv_1 =
        TestAgentServer::start(make_agent_config(state_root.clone(), stub.clone())).await;
    assert!(state_root.join(AGENT_DEGRADED_FILE).is_file());
    agent_srv_1.shutdown().await;

    // Restart #2 (dual restart): BOTH Buck2Agent and Worker restart and preserve /attempts/<id>!
    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let client = http_client();
    assert_eq!(
        client
            .get(format!("{}health", agent_srv.base_url))
            .send()
            .await
            .expect("health")
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr_2"),
    );
    let remote = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 2))
            .expect("remote"),
    );
    let rep = run_worker_startup_reconcile(&ws_mgr_2, None, remote.as_ref(), Some(remote.as_ref()))
        .await
        .expect("reconcile");
    assert!(rep.degraded_reason.is_some());
    assert!(attempt_dir.exists());
    drop(rep.instance_lock);

    // Hot clear rejected while organic <state_root>/<iso> remains
    let (rej_status, rej_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv.base_url).await;
    assert!(!rej_status.is_success());
    assert!(
        rej_body.contains("still exists") || rej_body.contains(attempt_id),
        "expected residual state_root/<iso> refusal, got: {rej_body}"
    );

    // Clean organic <state_root>/<iso> & /attempts/<id>, hot-clear agent, then clear-dirty-state
    assert!(state_iso_dir.is_dir());
    fs::remove_dir_all(&state_iso_dir).expect("rm state iso");
    fs::remove_dir_all(&attempt_dir).expect("rm attempt");

    let (hot_clear_status, hot_clear_body) =
        post_clear_degraded_tolerating_proc_transient(&client, &agent_srv.base_url).await;
    assert_eq!(
        hot_clear_status,
        StatusCode::OK,
        "hot clear body={hot_clear_body}"
    );
    assert_eq!(
        client
            .get(format!("{}health", agent_srv.base_url))
            .send()
            .await
            .expect("health 200")
            .status(),
        StatusCode::OK
    );

    let out = tokio::task::spawn_blocking({
        let agent_url = agent_srv.base_url.as_str().to_owned();
        let work_root = work_root.clone();
        let cache_root = cache_root.clone();
        move || {
            Command::new(bin)
                .args([
                    "clear-dirty-state",
                    "--verify-clean",
                    "--buck2-agent-url",
                    &agent_url,
                    "--work-root",
                    work_root.to_str().expect("utf8"),
                    "--cache-root",
                    cache_root.to_str().expect("utf8"),
                    "--workspace-backend",
                    "libra",
                ])
                .output()
                .expect("clear-dirty-state")
        }
    })
    .await
    .expect("join");
    assert!(
        out.status.success(),
        "clear-dirty-state failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!ws_mgr_2.dirty_workspaces_path().exists());

    agent_srv.shutdown().await;
}

// =============================================================================
// 9. libra: bidirectional generation fence interleaving — delayed Worker-old
//    (boot_seq=1) /v1/reconcile & /v1/exec rejected 409 STALE_* while Worker-new
//    (boot_seq=2) is actively building on /attempts/<id>
// =============================================================================
#[tokio::test]
async fn libra_bidirectional_generation_fence_rejects_delayed_old_reconcile_and_exec_409() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let gate_file = tmp.path().join("libra-release.gate");
    let started_file = tmp.path().join("libra-new.started");

    let stub = write_stub_script(
        tmp.path(),
        "gated-libra-buck2.sh",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${{iso}}"
echo "started" > "{}"
while [ ! -f "{}" ]; do sleep 0.05; done
echo "BUILD SUCCEEDED libra-worker-new"
exit 0
"#,
            started_file.display(),
            gate_file.display()
        ),
    );

    let agent_srv = TestAgentServer::start(make_agent_config(state_root.clone(), stub)).await;
    let client = http_client();

    // Worker-old (boot_seq=1) reconciles first
    let r_old = client
        .post(format!("{}v1/reconcile", agent_srv.base_url))
        .json(&ReconcileRequest {
            worker_boot_seq: 1,
            session_id: "sess-old-libra".to_owned(),
            reconcile_seq: 1,
        })
        .send()
        .await
        .expect("old reconcile");
    assert_eq!(r_old.status(), StatusCode::OK);
    let old_epoch: u64 = r_old.json::<serde_json::Value>().await.expect("json")["agent_epoch"]
        .as_u64()
        .expect("epoch");

    // Worker-new (boot_seq=2) reconciles and launches active build on /attempts/<id>
    let ws_mgr_new = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra)
            .expect("ws_mgr_new"),
    );
    let remote_new = Arc::new(
        RemoteBuck2Executor::new(RemoteBuck2Config::new(agent_srv.base_url.clone(), 2))
            .expect("remote_new"),
    );
    remote_new
        .reconcile_startup(2)
        .await
        .expect("new reconcile");

    let runner_new = ExecutorTaskRunner::new(
        remote_new,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr_new)),
        Duration::from_secs(60),
    );
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-new-libra".to_owned(),
        environment_id: "env-wk37".to_owned(),
        attempt_id: "att-wk37-new-libra".to_owned(),
        task_id: "task-wk37-new-libra".to_owned(),
        lease_id: "lease-wk37-new-libra".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        source: None,
    };
    let sink = Arc::new(RecordingSink::default());
    let emitter = LeaseBoundEmitter::new(&assignment, sink, Arc::new(AtomicBool::new(false)));
    let (_tx, rx) = tokio::sync::watch::channel(None);

    let new_task = {
        let assignment = assignment.clone();
        tokio::spawn(async move {
            let outcome = runner_new.run(assignment.clone(), emitter, rx).await;
            let cleanup = runner_new.cleanup(&assignment, None).await;
            (outcome, cleanup)
        })
    };

    assert!(
        wait_until_async(Duration::from_secs(30), || started_file.is_file()).await,
        "Worker-new libra build must be active inside buck2-agent"
    );

    // Delayed Worker-old (boot_seq=1) /v1/reconcile -> 409 STALE_RECONCILE_EPOCH!
    let stale_rec = client
        .post(format!("{}v1/reconcile", agent_srv.base_url))
        .json(&ReconcileRequest {
            worker_boot_seq: 1,
            session_id: "sess-old-libra".to_owned(),
            reconcile_seq: 2,
        })
        .send()
        .await
        .expect("stale reconcile");
    assert_eq!(stale_rec.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale_rec
            .json::<AgentErrorResponse>()
            .await
            .expect("json")
            .code,
        "STALE_RECONCILE_EPOCH"
    );

    // Delayed Worker-old (boot_seq=1) /v1/exec -> 409 STALE_WORKER_SESSION!
    let stale_exec = client
        .post(format!("{}v1/exec", agent_srv.base_url))
        .json(&AgentExecRequest {
            operation: Default::default(),
            compile_scope: None,
            exec_id: "exec-old-stale-libra".to_owned(),
            attempt_iso: "att-old-stale-libra".to_owned(),
            cwd: tmp.path().to_path_buf(),
            targets: vec!["//smoke:ok".to_owned()],
            session_id: Some("sess-old-libra".to_owned()),
            agent_epoch: Some(old_epoch),
        })
        .send()
        .await
        .expect("stale exec");
    assert_eq!(stale_exec.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale_exec
            .json::<AgentErrorResponse>()
            .await
            .expect("json")
            .code,
        "STALE_WORKER_SESSION"
    );

    // Release Worker-new build -> completes cleanly and removes /attempts/<id>!
    fs::write(&gate_file, "go\n").expect("write gate");
    let (outcome, cleanup) = new_task.await.expect("join new_task");
    assert!(outcome.success);
    assert_eq!(cleanup, CleanupStatus::Clean);
    assert_eq!(
        fs::read_dir(ws_mgr_new.attempts_root())
            .expect("rd")
            .count(),
        0,
        "Worker-new /attempts/<id> must be cleanly removed"
    );

    agent_srv.shutdown().await;
}
