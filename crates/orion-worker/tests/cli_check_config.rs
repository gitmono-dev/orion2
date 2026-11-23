use std::fs;
use std::net::TcpListener as StdTcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use orion_contracts::ws::WsMessage;
use orion_contracts::{ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION};
use orion_worker::config::WorkspaceBackend;
use orion_worker::coordinator::{
    ExecutorTaskRunner, TaskCoordinator, TaskRunner, WorkspaceBackendRunner,
};
use orion_worker::executor::buck2_agent::{
    AgentErrorResponse, Buck2Agent, Buck2AgentConfig, ReconcileRequest, ReconcileResponse,
};
use orion_worker::executor::buck2_remote::{RemoteBuck2Config, RemoteBuck2Executor};
use orion_worker::executor::{
    BuildExecutor, ExecError, ExecutionEvent, ExecutionOutcome, ExecutionRequest,
};
use orion_worker::libra::CancellationToken;
use orion_worker::parser::{TargetParsingExecutor, to_ws_target_status};
use orion_worker::scorpio::{
    ScorpioDirtyState, ScorpioHydrationState, ScorpioLeaseState, ScorpioMountState,
    ScorpioPinState, ScorpioWorkspaceProvider, ScorpioWorkspaceStatus,
};
use orion_worker::shutdown::{
    BootEpochError, StartupReconcileError, allocate_worker_boot_seq, run_worker_startup_reconcile,
};
use orion_worker::workspace::WorkspaceManager;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use tokio_tungstenite::tungstenite::Message as TungMessage;
use url::Url;

fn reserve_free_port() -> u16 {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").port()
}

fn write_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).expect("write script");
    let mut perms = fs::metadata(&path).expect("meta").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).expect("chmod +x");
    path
}

fn pid_exists(pid: i32) -> bool {
    // SAFETY: kill(pid, 0) only probes process existence.
    let rc = unsafe { libc::kill(pid, 0) };
    if rc == 0 {
        true
    } else {
        std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
    }
}

fn send_sigterm(pid: u32) {
    // SAFETY: sends SIGTERM to the spawned test child process.
    let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    assert_eq!(rc, 0, "failed sending SIGTERM to pid {pid}");
}

async fn wait_until_async(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    pred()
}

fn write_hmac_secret(dir: &Path) -> PathBuf {
    let path = dir.join("jwt-secret.txt");
    fs::write(&path, "super-secret-hmac-key-for-wk10-cli-tests-0123456789").expect("write secret");
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    path
}

#[derive(Clone)]
struct OrderedMockState {
    events: Arc<AsyncMutex<Vec<String>>>,
    agent_degraded: Arc<std::sync::atomic::AtomicBool>,
    scorpio_workspaces: Arc<AsyncMutex<Vec<String>>>,
    scorpio_destroys: Arc<AsyncMutex<Vec<String>>>,
}

async fn mock_agent_reconcile(
    State(st): State<OrderedMockState>,
    Json(req): Json<ReconcileRequest>,
) -> Response {
    st.events
        .lock()
        .await
        .push(format!("agent_reconcile:boot={}", req.worker_boot_seq));
    if st.agent_degraded.load(std::sync::atomic::Ordering::Acquire) {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(AgentErrorResponse {
                code: "DEGRADED_PRESERVED".to_owned(),
                message: "simulated degraded agent".to_owned(),
            }),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(ReconcileResponse {
            status: "clean".to_owned(),
            worker_boot_seq: req.worker_boot_seq,
            session_id: req.session_id,
            reconcile_seq: req.reconcile_seq,
            agent_epoch: req.worker_boot_seq,
        }),
    )
        .into_response()
}

async fn mock_scorpio_health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "version": "0.4.1",
        "uptime_secs": 10,
        "mount_count": 0
    }))
}

async fn mock_scorpio_list(
    State(st): State<OrderedMockState>,
) -> Json<Vec<ScorpioWorkspaceStatus>> {
    st.events.lock().await.push("scorpio_list".to_owned());
    let ids = st.scorpio_workspaces.lock().await.clone();
    let list = ids
        .into_iter()
        .map(|id| ScorpioWorkspaceStatus {
            workspace_id: id.clone(),
            generation: "gen-1".to_owned(),
            snapshot_id: None,
            mountpoint: format!("/tmp/mock-scorpio/{id}"),
            mount_state: ScorpioMountState::Mounted,
            metadata_ready: true,
            hydration_state: ScorpioHydrationState::Complete,
            dirty_state: ScorpioDirtyState::Clean,
            lease_state: ScorpioLeaseState::GrantedLocally,
            local_pin_state: ScorpioPinState::CompleteSnapshot,
            last_error: None,
        })
        .collect();
    Json(list)
}

async fn mock_scorpio_destroy(
    State(st): State<OrderedMockState>,
    axum::extract::Path(id): axum::extract::Path<String>,
) -> StatusCode {
    st.events.lock().await.push(format!("scorpio_destroy:{id}"));
    st.scorpio_destroys.lock().await.push(id.clone());
    st.scorpio_workspaces.lock().await.retain(|w| w != &id);
    StatusCode::NO_CONTENT
}

#[tokio::test]
async fn startup_reconciles_buck2_before_workspace_cleanup_and_degrades_if_unconfirmed() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let scorpio_store = tmp.path().join("scorpio-store");
    fs::create_dir_all(&work_root).expect("mkdir work");
    fs::create_dir_all(&cache_root).expect("mkdir cache");
    fs::create_dir_all(&scorpio_store).expect("mkdir scorpio store");

    let mock_state = OrderedMockState {
        events: Arc::new(AsyncMutex::new(Vec::new())),
        agent_degraded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        scorpio_workspaces: Arc::new(AsyncMutex::new(vec!["ws-orphan-1".to_owned()])),
        scorpio_destroys: Arc::new(AsyncMutex::new(Vec::new())),
    };
    let router = Router::new()
        .route("/v1/reconcile", post(mock_agent_reconcile))
        .route("/health", get(mock_scorpio_health))
        .route("/v3/workspaces", get(mock_scorpio_list))
        .route("/v3/workspaces/{id}/destroy", post(mock_scorpio_destroy))
        .with_state(mock_state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let base_url = Url::parse(&format!("http://{addr}/")).expect("url");

    // Part A: Clean startup reconciles buck2-agent STRICTLY BEFORE scorpio/local cleanup.
    let orphan_dir = work_root.join("attempts/orphan-clean/src");
    fs::create_dir_all(&orphan_dir).expect("create orphan");
    fs::write(orphan_dir.join("f.txt"), "stale").expect("write");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr"),
    );
    let scorpio = ScorpioWorkspaceProvider::new(base_url.clone(), &scorpio_store)
        .expect("scorpio")
        .with_workspace_manager(Arc::clone(&ws_mgr))
        .expect("bind ws_mgr");
    let remote =
        RemoteBuck2Executor::new(RemoteBuck2Config::new(base_url.clone(), 1)).expect("remote");

    let report_clean =
        run_worker_startup_reconcile(&ws_mgr, Some(&scorpio), &remote, Some(&remote))
            .await
            .expect("clean reconcile ok");
    assert_eq!(report_clean.worker_boot_seq, 1);
    assert!(report_clean.confirmed);
    assert_eq!(report_clean.degraded_reason, None);
    assert!(!work_root.join("attempts/orphan-clean").exists());
    assert_eq!(
        *mock_state.scorpio_destroys.lock().await,
        vec!["ws-orphan-1"]
    );

    let events = mock_state.events.lock().await.clone();
    assert!(
        events.len() >= 3 && events[0] == "agent_reconcile:boot=1",
        "buck2-agent reconcile MUST run strictly first, got {events:?}"
    );
    assert_eq!(events[1], "scorpio_list");
    assert_eq!(events[2], "scorpio_destroy:ws-orphan-1");
    drop(report_clean.instance_lock);

    // Part B: Unconfirmed buck2-agent (500 DEGRADED_PRESERVED) preserves BOTH /attempts/* and
    // scorpiofs workspaces across restarts and starts coordinator in Degraded mode!
    mock_state
        .agent_degraded
        .store(true, std::sync::atomic::Ordering::Release);
    mock_state
        .scorpio_workspaces
        .lock()
        .await
        .push("ws-preserve-2".to_owned());
    mock_state.scorpio_destroys.lock().await.clear();

    let preserve_dir = work_root.join("attempts/orphan-preserve/src");
    fs::create_dir_all(&preserve_dir).expect("create preserve orphan");
    fs::write(preserve_dir.join("keep.txt"), "important").expect("write");

    let ws_mgr_2 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_2"),
    );
    let scorpio_2 = ScorpioWorkspaceProvider::new(base_url.clone(), &scorpio_store)
        .expect("scorpio_2")
        .with_workspace_manager(Arc::clone(&ws_mgr_2))
        .expect("bind");
    let remote_2 =
        RemoteBuck2Executor::new(RemoteBuck2Config::new(base_url.clone(), 2)).expect("remote_2");

    let report_deg =
        run_worker_startup_reconcile(&ws_mgr_2, Some(&scorpio_2), &remote_2, Some(&remote_2))
            .await
            .expect("degraded startup returns report rather than panicking");
    assert_eq!(report_deg.worker_boot_seq, 2);
    assert!(!report_deg.confirmed);
    assert!(report_deg.degraded_reason.is_some());
    assert!(
        work_root.join("attempts/orphan-preserve").exists(),
        "orphan attempt MUST be preserved when buck2-agent is unconfirmed"
    );
    assert!(
        mock_state.scorpio_destroys.lock().await.is_empty(),
        "scorpiofs workspaces MUST NOT be destroyed when unconfirmed"
    );
    assert!(
        ws_mgr_2.dirty_workspaces_path().exists(),
        ".worker_dirty_workspaces.json must be persisted"
    );
    drop(report_deg.instance_lock);

    // Part C: Cross-restart persistence — even after buck2-agent recovers to 200 clean,
    // uncleared `.worker_dirty_workspaces.json` STILL preserves workspaces and keeps Degraded!
    mock_state
        .agent_degraded
        .store(false, std::sync::atomic::Ordering::Release);
    let ws_mgr_3 = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr_3"),
    );
    let scorpio_3 = ScorpioWorkspaceProvider::new(base_url.clone(), &scorpio_store)
        .expect("scorpio_3")
        .with_workspace_manager(Arc::clone(&ws_mgr_3))
        .expect("bind");
    let remote_3 = RemoteBuck2Executor::new(RemoteBuck2Config::new(base_url, 3)).expect("remote_3");

    let report_restart =
        run_worker_startup_reconcile(&ws_mgr_3, Some(&scorpio_3), &remote_3, Some(&remote_3))
            .await
            .expect("restart reconcile");
    assert_eq!(report_restart.worker_boot_seq, 3);
    assert!(!report_restart.confirmed);
    assert!(report_restart.degraded_reason.is_some());
    assert!(work_root.join("attempts/orphan-preserve").exists());
    assert!(mock_state.scorpio_destroys.lock().await.is_empty());

    // Wiring degraded report into TaskCoordinator starts it in Degraded mode.
    let runner: Arc<dyn TaskRunner> = Arc::new(ExecutorTaskRunner::new(
        Arc::new(remote_3),
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr_3)),
        Duration::from_secs(10),
    ));
    let mut coord = TaskCoordinator::new("worker-1", "env-1", runner);
    if let Some(reason) = report_restart.degraded_reason {
        coord.mark_degraded(reason);
    }
    assert!(coord.is_degraded());

    handle.abort();
    let _ = handle.await;
}

#[test]
fn boot_epoch_lock_concurrent_allocations_are_unique_and_monotonic() {
    let tmp = TempDir::new().expect("tempdir");
    let auth_root = tmp.path().join("auth");
    let mut handles = Vec::new();
    for _ in 0..16 {
        let dir = auth_root.clone();
        handles.push(std::thread::spawn(move || allocate_worker_boot_seq(&dir)));
    }
    let mut seqs: Vec<u64> = handles
        .into_iter()
        .map(|h| h.join().expect("thread join").expect("alloc seq"))
        .collect();
    seqs.sort_unstable();
    let expected: Vec<u64> = (1..=16).collect();
    assert_eq!(seqs, expected, "concurrent boot_seq must be unique 1..=16");
    assert_eq!(
        fs::read_to_string(auth_root.join(".boot_epoch"))
            .expect("read .boot_epoch")
            .trim(),
        "16"
    );
    assert!(!auth_root.join(".boot_epoch.tmp").exists());
}

#[test]
fn boot_epoch_handles_leftover_tmp_and_fails_closed_on_corrupt_zero_overflow() {
    let tmp = TempDir::new().expect("tempdir");
    let auth_root = tmp.path().join("auth");
    fs::create_dir_all(&auth_root).expect("mkdir auth");

    // Leftover `.boot_epoch.tmp` from a prior crash is removed and valid `.boot_epoch` advances.
    fs::write(auth_root.join(".boot_epoch"), "5\n").expect("write epoch");
    fs::write(auth_root.join(".boot_epoch.tmp"), "partial-junk").expect("write stale tmp");
    let next = allocate_worker_boot_seq(&auth_root).expect("clean stale tmp & advance");
    assert_eq!(next, 6);
    assert!(!auth_root.join(".boot_epoch.tmp").exists());

    // Corrupt / empty / zero values fail closed with BootEpochError::Corrupt.
    for bad in ["", "   \n", "0\n", "not-a-number\n", "-1\n"] {
        fs::write(auth_root.join(".boot_epoch"), bad).expect("write bad epoch");
        let err = allocate_worker_boot_seq(&auth_root)
            .expect_err("corrupt or zero .boot_epoch must fail closed");
        assert!(
            matches!(err, BootEpochError::Corrupt { .. }),
            "expected Corrupt for {bad:?}, got {err:?}"
        );
    }

    // u64::MAX fails closed with BootEpochError::Overflow.
    fs::write(auth_root.join(".boot_epoch"), format!("{}\n", u64::MAX)).expect("write max");
    let err = allocate_worker_boot_seq(&auth_root).expect_err("overflow must fail closed");
    assert!(matches!(err, BootEpochError::Overflow { .. }));

    // Symlink `.boot_epoch` fails closed with BootEpochError::Corrupt.
    let decoy = tmp.path().join("decoy");
    fs::write(&decoy, "1\n").expect("write decoy");
    fs::remove_file(auth_root.join(".boot_epoch")).expect("rm");
    std::os::unix::fs::symlink(&decoy, auth_root.join(".boot_epoch")).expect("symlink");
    let err = allocate_worker_boot_seq(&auth_root).expect_err("symlink must fail closed");
    assert!(matches!(err, BootEpochError::Corrupt { .. }));
}

#[tokio::test]
async fn worker_instance_lock_prevents_concurrent_worker_and_is_cloexec() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let ws_mgr =
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr");

    let lock = ws_mgr.acquire_instance_lock().expect("first lock ok");

    // Second worker cannot start while instance lock is held.
    let fake = orion_worker::executor::FakeBuck2Executor::from_executor_kind(
        orion_worker::config::ExecutorKind::Fake,
        Default::default(),
    )
    .expect("fake executor");
    let err = match run_worker_startup_reconcile(&ws_mgr, None, &fake, None).await {
        Ok(_) => panic!("second worker must fail when .worker_instance.lock is held"),
        Err(err) => err,
    };
    assert!(matches!(err, StartupReconcileError::InstanceLock(_)));

    // Spawn a child subprocess while lock is held, wait until `execve` has definitely completed
    // (proven by receiving "READY\n" from `/bin/sh` stdout), then drop parent lock and verify the
    // lock is IMMEDIATELY re-acquirable while the child is still alive (proves O_CLOEXEC!).
    let mut child = Command::new("/bin/sh")
        .args(["-c", "echo READY; sleep 2"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn child");
    {
        use std::io::{BufRead, BufReader};
        let stdout = child.stdout.take().expect("child stdout");
        let mut line = String::new();
        let mut reader = BufReader::new(stdout);
        reader.read_line(&mut line).expect("read READY");
        assert_eq!(line.trim(), "READY");
    }
    drop(lock);
    // Retry briefly (up to 500ms) in case a parallel test thread's `PreLockSpawner::spawn()`
    // forked while our FD was open and is still closing extra FDs; `/bin/sh` sleeps for 2s, and we
    // assert it is STILL alive after reacquiring, proving `O_CLOEXEC` closed the FD on `execve`!
    let mut reacquired = None;
    let retry_deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < retry_deadline {
        if let Ok(guard) = ws_mgr.acquire_instance_lock() {
            reacquired = Some(guard);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let reacquired =
        reacquired.expect("child process MUST NOT inherit .worker_instance.lock (O_CLOEXEC)");
    assert!(
        child.try_wait().expect("try_wait").is_none(),
        "child process must still be running when lock is reacquired"
    );
    drop(reacquired);
    let _ = child.kill();
    let _ = child.wait();
}

struct ScriptedExecutor;

#[async_trait::async_trait]
impl BuildExecutor for ScriptedExecutor {
    async fn execute(
        &self,
        _request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        _cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        let _ = event_tx
            .send(ExecutionEvent::OutputChunk(
                "random unparsed line\nBUILD SUCCEEDED root//app:one (cfg#1)\n".to_owned(),
            ))
            .await;
        Ok(ExecutionOutcome {
            success: true,
            exit_code: Some(0),
            cancelled: false,
            timed_out: false,
        })
    }
}

#[tokio::test]
async fn target_parsing_executor_preserves_output_and_emits_valid_target_status() {
    let executor = TargetParsingExecutor::new(Arc::new(ScriptedExecutor));
    let (tx, mut rx) = mpsc::channel(32);
    let outcome = executor
        .execute(
            ExecutionRequest {
                attempt_id: "att-parse-1".to_owned(),
                attempt_iso: "iso-parse-1".to_owned(),
                workdir: PathBuf::from("/tmp"),
                targets: vec!["//app:one".to_owned(), "//app:two".to_owned()],
                timeout: Duration::from_secs(5),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .expect("exec ok");
    assert!(outcome.success);

    let mut chunks = Vec::new();
    let mut statuses = Vec::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            ExecutionEvent::OutputChunk(c) => chunks.push(c),
            ExecutionEvent::TargetProgress(u) => {
                to_ws_target_status(&u, "w1", "t1", "att-parse-1", "lease-1")
                    .expect("every emitted update must pass WsMessage::validate()");
                statuses.push((u.target_path, u.status));
            }
        }
    }
    assert!(chunks.concat().contains("random unparsed line"));
    assert!(statuses.contains(&("//app:one".to_owned(), "running".to_owned())));
    assert!(statuses.contains(&("//app:two".to_owned(), "running".to_owned())));
    assert!(statuses.contains(&("//app:one".to_owned(), "success".to_owned())));
    assert!(statuses.contains(&("//app:two".to_owned(), "success".to_owned())));
}

#[tokio::test]
async fn cli_buck2_agent_subcommand_serves_health_reconcile_exec_and_graceful_sigterm() {
    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("agent-state");
    let workdir = tmp.path().join("work");
    fs::create_dir_all(&workdir).expect("mkdir workdir");
    let child_pid_file = tmp.path().join("child.pid");

    let stub = write_executable_script(
        tmp.path(),
        "stub-buck2-sleep.sh",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${{iso}}"
echo "artifact" > "buck-out/${{iso}}/out.txt"
echo "state" > "${{HOME}}/state.txt"
sleep 60 &
cpid=$!
echo "${{cpid}}" > "{}"
echo "AGENT_EXEC_STARTED"
wait "${{cpid}}"
"#,
            child_pid_file.display()
        ),
    );

    let port = reserve_free_port();
    let listen = format!("127.0.0.1:{port}");
    let mut child = Command::new(env!("CARGO_BIN_EXE_orion-worker"))
        .args([
            "buck2-agent",
            "--listen",
            &listen,
            "--state-root",
            state_root.to_str().expect("utf8"),
            "--buck2-bin",
            stub.to_str().expect("utf8"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orion-worker buck2-agent");

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let health_url = format!("http://{listen}/health");
    let ready_deadline = Instant::now() + Duration::from_secs(5);
    let mut ready = false;
    while Instant::now() < ready_deadline {
        if let Ok(resp) = client.get(&health_url).send().await
            && resp.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ready, "buck2-agent /health did not become ready");

    let base_url = Url::parse(&format!("http://{listen}/")).expect("url");
    let remote =
        Arc::new(RemoteBuck2Executor::new(RemoteBuck2Config::new(base_url, 1)).expect("remote"));
    remote.reconcile_startup(1).await.expect("reconcile ok");

    // Start a long-running exec on the spawned `orion-worker buck2-agent` binary.
    let remote_bg = Arc::clone(&remote);
    let workdir_bg = workdir.clone();
    let (ev_tx, mut ev_rx) = mpsc::channel(16);
    let exec_task = tokio::spawn(async move {
        remote_bg
            .execute(
                ExecutionRequest {
                    attempt_id: "att-sigterm-agent".to_owned(),
                    attempt_iso: "iso-sigterm-agent".to_owned(),
                    workdir: workdir_bg,
                    targets: vec!["//app:slow".to_owned()],
                    timeout: Duration::from_secs(30),
                },
                ev_tx,
                CancellationToken::new(),
            )
            .await
    });

    // Wait until stub outputs AGENT_EXEC_STARTED so child PID and both dirs exist!
    let started = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = ev_rx.recv().await {
            if let ExecutionEvent::OutputChunk(s) = ev
                && s.contains("AGENT_EXEC_STARTED")
            {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(started, "stub did not emit AGENT_EXEC_STARTED");

    let descendant_pid: i32 = fs::read_to_string(&child_pid_file)
        .expect("read child pid")
        .trim()
        .parse()
        .expect("parse pid");

    // Send SIGTERM to `orion-worker buck2-agent`!
    send_sigterm(child.id());

    let exited = wait_until_async(Duration::from_secs(8), || {
        child.try_wait().expect("try_wait").is_some()
    })
    .await;
    assert!(exited, "orion-worker buck2-agent did not exit on SIGTERM");
    let status = child.wait().expect("wait");
    assert!(
        status.success(),
        "buck2-agent should exit 0 on SIGTERM, got {status:?}"
    );

    let _ = exec_task.await;
    assert!(
        wait_until_async(Duration::from_secs(3), || !pid_exists(descendant_pid)).await,
        "descendant pid {descendant_pid} must be stopped on agent SIGTERM"
    );
    assert!(
        !workdir.join("buck-out/iso-sigterm-agent").exists(),
        "buck-out/<iso> must be cleaned on agent SIGTERM"
    );
    assert!(
        !state_root.join("iso-sigterm-agent").exists(),
        "<state_root>/<iso> must be cleaned on agent SIGTERM"
    );

    // Instance lock must be released cleanly so a new Buck2Agent starts immediately.
    let restart_cfg = Buck2AgentConfig::new(state_root);
    let restarted = Buck2Agent::start(restart_cfg).expect("restarted agent acquires lock cleanly");
    drop(restarted);
}

#[tokio::test]
async fn cli_run_subcommand_sigterm_graceful_shutdown_cancels_active_task_and_cleans_workspace() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let state_root = tmp.path().join("agent-state");
    let secret_file = write_hmac_secret(tmp.path());
    let stub_pid_file = tmp.path().join("live-build.pid");

    // Start a real Buck2Agent with a sleeping stub so SIGTERM cancels a genuinely live task!
    let stub = write_executable_script(
        tmp.path(),
        "live-sleep-buck2.sh",
        &format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
iso="$2"
mkdir -p "buck-out/${{iso}}"
echo "busy" > "buck-out/${{iso}}/artifact"
echo "$$" > "{}"
echo "LIVE_BUILD_RUNNING"
sleep 60
"#,
            stub_pid_file.display()
        ),
    );
    let mut agent_cfg = Buck2AgentConfig::new(state_root.clone());
    agent_cfg.buck2_bin = stub;
    agent_cfg.cancel_sigterm_grace = Duration::from_millis(250);
    let agent = Buck2Agent::start(agent_cfg).expect("start real buck2-agent");
    let agent_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind agent");
    let agent_addr = agent_listener.local_addr().expect("agent addr");
    let agent_router = Arc::clone(&agent).router();
    let agent_handle = tokio::spawn(async move {
        let _ = axum::serve(agent_listener, agent_router).await;
    });

    // Mock orion-server WebSocket accepting Register, dispatching a Task, waiting for live Output.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let ws_addr = listener.local_addr().expect("ws addr");
    let (live_tx, live_rx) = tokio::sync::oneshot::channel::<()>();
    let ws_server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("ws handshake");
        let reg = ws.next().await.expect("reg frame").expect("ok");
        let text = reg.into_text().expect("text");
        let parsed: WsMessage = serde_json::from_str(&text).expect("parse register");
        assert!(matches!(parsed, WsMessage::Register { .. }));

        let task_msg = WsMessage::Task {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: "worker-sigterm-1".to_owned(),
            environment_id: "env-sigterm-1".to_owned(),
            task_id: "task-sigterm-1".to_owned(),
            attempt_id: "att-sigterm-1".to_owned(),
            lease_id: "lease-sigterm-1".to_owned(),
            targets: vec!["//smoke:ok".to_owned()],
            source: None,
        };
        ws.send(TungMessage::Text(
            serde_json::to_string(&task_msg).expect("json").into(),
        ))
        .await
        .expect("send task");

        let mut live_tx = Some(live_tx);
        while let Some(Ok(frame)) = ws.next().await {
            if let TungMessage::Text(t) = frame
                && let Ok(WsMessage::Output { chunk, .. }) = serde_json::from_str::<WsMessage>(&t)
                && chunk.contains("LIVE_BUILD_RUNNING")
                && let Some(tx) = live_tx.take()
            {
                let _ = tx.send(());
            }
        }
    });

    let mut child = Command::new(env!("CARGO_BIN_EXE_orion-worker"))
        .arg("run")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env(
            "ORION_WORKER_SERVER_WS_URL",
            format!("ws://{ws_addr}/v1/workers"),
        )
        .env("ORION_WORKER_ID", "worker-sigterm-1")
        .env("ORION_WORKER_ENVIRONMENT_ID", "env-sigterm-1")
        .env("ORION_WORKER_HOSTNAME", "worker-host-1")
        .env("ORION_WORKER_WORK_ROOT", &work_root)
        .env("ORION_WORKER_CACHE_ROOT", &cache_root)
        .env("ORION_WORKER_WORKSPACE_BACKEND", "libra")
        .env("ORION_WORKER_EXECUTOR", "buck2")
        .env(
            "ORION_WORKER_BUCK2_AGENT_URL",
            format!("http://{agent_addr}/"),
        )
        .env("ORION_WORKER_LOCAL_SIGNING", "1")
        .env("ORION_WORKER_JWT_HMAC_SECRET_FILE", &secret_file)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn orion-worker run");

    tokio::time::timeout(Duration::from_secs(5), live_rx)
        .await
        .expect("worker must register, ack, and run live build")
        .expect("live oneshot");

    let build_pid: i32 = fs::read_to_string(&stub_pid_file)
        .expect("read live build pid")
        .trim()
        .parse()
        .expect("parse pid");

    send_sigterm(child.id());

    let exited = wait_until_async(Duration::from_secs(8), || {
        child.try_wait().expect("try_wait").is_some()
    })
    .await;
    assert!(
        exited,
        "orion-worker run did not exit gracefully on SIGTERM"
    );
    let status = child.wait().expect("wait");
    assert!(
        status.success(),
        "orion-worker run must exit 0 on SIGTERM, got {status:?}"
    );
    ws_server.abort();
    agent_handle.abort();
    let _ = agent_handle.await;
    drop(agent);

    assert!(
        wait_until_async(Duration::from_secs(3), || !pid_exists(build_pid)).await,
        "active build pid {build_pid} must be cancelled & stopped on worker SIGTERM"
    );
    assert_eq!(
        fs::read_to_string(work_root.join("auth/.boot_epoch"))
            .expect("read .boot_epoch")
            .trim(),
        "1"
    );
    assert!(
        !work_root.join("attempts/att-sigterm-1").exists(),
        "attempt workspace must be destroyed after confirmed stop on SIGTERM"
    );
    let ws_mgr =
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::Libra).expect("ws_mgr");
    let _lock = ws_mgr
        .acquire_instance_lock()
        .expect("instance lock must be released after SIGTERM");
}

#[tokio::test]
async fn cli_run_subcommand_degrades_on_unconfirmed_agent_and_preserves_orphan_workspace() {
    let tmp = TempDir::new().expect("tempdir");
    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let secret_file = write_hmac_secret(tmp.path());

    // Pre-create an orphan attempt workspace that MUST be preserved when buck2-agent fails reconcile.
    let orphan_src = work_root.join("attempts/orphan-keep-cli/src");
    fs::create_dir_all(&orphan_src).expect("mkdir orphan");
    fs::write(orphan_src.join("keep.txt"), "do-not-delete").expect("write");

    // Mock degraded buck2-agent returning 500 DEGRADED_PRESERVED on /v1/reconcile.
    let agent_router = Router::new().route(
        "/v1/reconcile",
        post(|| async {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(AgentErrorResponse {
                    code: "DEGRADED_PRESERVED".to_owned(),
                    message: "agent degraded".to_owned(),
                }),
            )
        }),
    );
    let agent_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind agent");
    let agent_addr = agent_listener.local_addr().expect("agent addr");
    let agent_handle = tokio::spawn(async move {
        let _ = axum::serve(agent_listener, agent_router).await;
    });

    // Mock WS server: accept Register, send a Task, confirm NO Ack arrives (worker is Degraded!).
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind ws");
    let ws_addr = ws_listener.local_addr().expect("ws addr");
    let (reg_tx, reg_rx) = tokio::sync::oneshot::channel::<()>();
    let ack_outcomes = Arc::new(AsyncMutex::new(Vec::<bool>::new()));
    let ack_outcomes_bg = Arc::clone(&ack_outcomes);
    let ws_handle = tokio::spawn(async move {
        let (stream, _) = ws_listener.accept().await.expect("accept");
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("handshake");
        let _ = ws.next().await; // Register
        let _ = reg_tx.send(());

        let task_msg = WsMessage::Task {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: "worker-deg-cli-1".to_owned(),
            environment_id: "env-deg-cli-1".to_owned(),
            task_id: "task-should-reject".to_owned(),
            attempt_id: "att-should-reject".to_owned(),
            lease_id: "lease-should-reject".to_owned(),
            targets: vec!["//smoke:ok".to_owned()],
            source: None,
        };
        let _ = ws
            .send(TungMessage::Text(
                serde_json::to_string(&task_msg).expect("json").into(),
            ))
            .await;

        while let Some(Ok(frame)) = ws.next().await {
            if let TungMessage::Text(t) = frame
                && let Ok(WsMessage::Ack { accepted, .. }) = serde_json::from_str::<WsMessage>(&t)
            {
                ack_outcomes_bg.lock().await.push(accepted);
            }
        }
    });

    let mut child = Command::new(env!("CARGO_BIN_EXE_orion-worker"))
        .arg("run")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env(
            "ORION_WORKER_SERVER_WS_URL",
            format!("ws://{ws_addr}/v1/workers"),
        )
        .env("ORION_WORKER_ID", "worker-deg-cli-1")
        .env("ORION_WORKER_ENVIRONMENT_ID", "env-deg-cli-1")
        .env("ORION_WORKER_HOSTNAME", "worker-deg-host-1")
        .env("ORION_WORKER_WORK_ROOT", &work_root)
        .env("ORION_WORKER_CACHE_ROOT", &cache_root)
        .env("ORION_WORKER_WORKSPACE_BACKEND", "libra")
        .env("ORION_WORKER_EXECUTOR", "buck2")
        .env(
            "ORION_WORKER_BUCK2_AGENT_URL",
            format!("http://{agent_addr}/"),
        )
        .env("ORION_WORKER_LOCAL_SIGNING", "1")
        .env("ORION_WORKER_JWT_HMAC_SECRET_FILE", &secret_file)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn degraded worker");

    tokio::time::timeout(Duration::from_secs(5), reg_rx)
        .await
        .expect("worker registered")
        .expect("reg oneshot");
    tokio::time::sleep(Duration::from_millis(350)).await;

    let acks = ack_outcomes.lock().await.clone();
    assert!(
        !acks.is_empty() && acks.iter().all(|&accepted| !accepted),
        "degraded worker MUST reject new tasks with Ack(accepted=false), got {acks:?}"
    );
    assert!(
        work_root
            .join("attempts/orphan-keep-cli/src/keep.txt")
            .exists(),
        "orphan workspace MUST be preserved on unconfirmed startup reconcile"
    );
    assert!(
        work_root
            .join("auth/.worker_dirty_workspaces.json")
            .exists(),
        ".worker_dirty_workspaces.json MUST be persisted"
    );

    send_sigterm(child.id());
    assert!(
        wait_until_async(Duration::from_secs(8), || {
            child.try_wait().expect("try_wait").is_some()
        })
        .await
    );
    let status = child.wait().expect("wait");
    assert!(status.success());

    ws_handle.abort();
    agent_handle.abort();
}

#[test]
fn cli_rejects_unknown_subcommand_and_missing_required_flags() {
    let bin = env!("CARGO_BIN_EXE_orion-worker");
    for args in [
        &[][..],
        &["unknown-cmd"],
        &["run", "--bogus"],
        &["buck2-agent"],
        &["buck2-agent", "--listen", "127.0.0.1:8080"],
        &["buck2-agent", "--state-root", "/tmp/x"],
    ] {
        let out = Command::new(bin).args(args).output().expect("run cli");
        assert!(
            !out.status.success(),
            "args {args:?} must fail with non-zero exit code"
        );
    }

    let help = Command::new(bin).arg("--help").output().expect("help");
    assert!(help.status.success());
}

struct BackpressureCancelExecutor;

#[async_trait::async_trait]
impl BuildExecutor for BackpressureCancelExecutor {
    async fn execute(
        &self,
        _request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        let chunks = [
            "unrecognized raw line 1\n".to_owned(),
            "malformed \x00 line 2\n".to_owned(),
            format!("OVERSIZED_{}\n", "Z".repeat(20_000)),
            "unrecognized raw line 4 after cancel\n".to_owned(),
        ];
        for (idx, chunk) in chunks.into_iter().enumerate() {
            if idx == 1 {
                // Trigger cancellation while the capacity-1 downstream channel is completely full!
                cancel.cancel();
            }
            let _ = event_tx.send(ExecutionEvent::OutputChunk(chunk)).await;
        }
        Ok(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: false,
        })
    }
}

#[tokio::test]
async fn target_parsing_executor_retains_output_under_backpressure_during_cancel() {
    let executor = TargetParsingExecutor::new(Arc::new(BackpressureCancelExecutor));
    let (tx, mut rx) = mpsc::channel(1);
    let cancel = CancellationToken::new();

    let exec_handle = tokio::spawn(async move {
        executor
            .execute(
                ExecutionRequest {
                    attempt_id: "att-bp-cancel".to_owned(),
                    attempt_iso: "iso-bp-cancel".to_owned(),
                    workdir: PathBuf::from("/tmp"),
                    targets: vec!["//app:bp".to_owned()],
                    timeout: Duration::from_secs(5),
                },
                tx,
                cancel,
            )
            .await
    });

    // Delay reading briefly so the capacity-1 channel is definitely full when cancel fires, then
    // drain slowly and assert EVERY unrecognized/malformed/oversized chunk was retained verbatim!
    tokio::time::sleep(Duration::from_millis(80)).await;
    let mut received_chunks = Vec::new();
    let mut final_statuses = Vec::new();
    while let Some(ev) = rx.recv().await {
        tokio::time::sleep(Duration::from_millis(10)).await;
        match ev {
            ExecutionEvent::OutputChunk(c) => received_chunks.push(c),
            ExecutionEvent::TargetProgress(u) => final_statuses.push((u.target_path, u.status)),
        }
    }

    let outcome = exec_handle.await.expect("join").expect("cancelled outcome");
    assert!(outcome.cancelled);
    assert_eq!(
        received_chunks.len(),
        4,
        "all 4 output chunks must be preserved verbatim under backpressure during cancel"
    );
    assert!(received_chunks[0].contains("unrecognized raw line 1"));
    assert!(received_chunks[1].contains("malformed \x00 line 2"));
    assert!(received_chunks[2].starts_with("OVERSIZED_"));
    assert!(received_chunks[2].len() > 20_000);
    assert!(received_chunks[3].contains("unrecognized raw line 4 after cancel"));
    assert!(final_statuses.contains(&("//app:bp".to_owned(), "running".to_owned())));
    assert!(final_statuses.contains(&("//app:bp".to_owned(), "failed".to_owned())));
}

#[tokio::test]
async fn cli_buck2_agent_sigterm_exits_promptly_with_stalled_exec_request_body() {
    use tokio::io::AsyncWriteExt;

    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("agent-state");
    let port = reserve_free_port();
    let listen = format!("127.0.0.1:{port}");

    let mut child = Command::new(env!("CARGO_BIN_EXE_orion-worker"))
        .args([
            "buck2-agent",
            "--listen",
            &listen,
            "--state-root",
            state_root.to_str().expect("utf8"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn buck2-agent");

    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let health_url = format!("http://{listen}/health");
    let ready_deadline = Instant::now() + Duration::from_secs(5);
    let mut ready = false;
    while Instant::now() < ready_deadline {
        if let Ok(resp) = client.get(&health_url).send().await
            && resp.status().is_success()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(ready, "buck2-agent /health did not become ready");

    // Open a raw TCP connection and send HTTP headers with Content-Length: 4096 but only a tiny
    // partial body, holding the socket open so the middleware body reader would stall forever
    // without shutdown-aware + bounded body/server teardown!
    let mut stalled_conn = tokio::net::TcpStream::connect(&listen)
        .await
        .expect("connect raw tcp");
    stalled_conn
        .write_all(
            b"POST /v1/exec HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 4096\r\n\r\n{\"exec_id\":\"stalled-body",
        )
        .await
        .expect("write partial request");
    stalled_conn.flush().await.expect("flush");
    tokio::time::sleep(Duration::from_millis(60)).await;

    // Send SIGTERM while the stalled request socket remains open!
    send_sigterm(child.id());

    let exited = wait_until_async(Duration::from_secs(5), || {
        child.try_wait().expect("try_wait").is_some()
    })
    .await;
    assert!(
        exited,
        "buck2-agent MUST exit promptly on SIGTERM even with a stalled /v1/exec request body"
    );
    let status = child.wait().expect("wait");
    assert!(status.success(), "expected exit 0, got {status:?}");
    drop(stalled_conn);

    // Instance lock must be released cleanly after SIGTERM exit.
    let restarted =
        Buck2Agent::start(Buck2AgentConfig::new(state_root)).expect("lock released cleanly");
    drop(restarted);
}

#[tokio::test]
async fn agent_shutdown_state_retains_signal_for_late_subscriber_after_admission_check() {
    use orion_worker::shutdown::AgentShutdownState;

    // Simulate a request that passed `is_shutting_down()` and was paused before
    // `subscribe_shutdown()`, while zero receivers exist when `mark_shutting_down()` fires!
    let state = AgentShutdownState::new();
    assert!(!state.is_shutting_down());
    state.mark_shutting_down();
    assert!(state.is_shutting_down());

    // Late subscriber MUST immediately observe `true` (via `send_replace`, never lost).
    let mut rx = state.subscribe_shutdown();
    tokio::time::timeout(Duration::from_millis(50), rx.wait_for(|v| *v))
        .await
        .expect("late subscriber must observe retained shutdown signal immediately")
        .expect("watch open");
}

#[tokio::test]
async fn drain_agent_on_shutdown_persists_degraded_when_grace_expires() {
    use orion_worker::executor::buck2_agent::{
        AGENT_DEGRADED_FILE, AgentDegradedRecord, AgentExecRequest,
    };
    use orion_worker::shutdown::{AgentShutdownState, drain_agent_on_shutdown};

    let tmp = TempDir::new().expect("tempdir");
    let state_root = tmp.path().join("agent-state");
    let workdir = tmp.path().join("work");
    fs::create_dir_all(&workdir).expect("mkdir workdir");

    // Stub ignores SIGTERM so cancellation requires the full `cancel_sigterm_grace` (4s),
    // exceeding our short shutdown drain grace (150ms)!
    let stub = write_executable_script(
        tmp.path(),
        "ignore-term-buck2.sh",
        r#"#!/usr/bin/env bash
trap '' TERM
echo "IGNORING_TERM_READY"
sleep 60
"#,
    );

    let mut cfg = Buck2AgentConfig::new(state_root.clone());
    cfg.buck2_bin = stub;
    cfg.cancel_sigterm_grace = Duration::from_secs(4);
    cfg.cancel_total_timeout = Duration::from_secs(6);
    let agent = Buck2Agent::start(cfg).expect("start agent");

    let rec = agent
        .reconcile(ReconcileRequest {
            worker_boot_seq: 1,
            session_id: "sess-drain-timeout".to_owned(),
            reconcile_seq: 1,
        })
        .await
        .expect("reconcile clean");

    let mut rx = agent
        .start_exec(AgentExecRequest {
            exec_id: "exec-unsettled-1".to_owned(),
            attempt_iso: "iso-unsettled-1".to_owned(),
            cwd: workdir,
            targets: vec!["//app:slow".to_owned()],
            session_id: Some(rec.session_id),
            agent_epoch: Some(rec.agent_epoch),
        })
        .await
        .expect("start exec");

    // Wait until stub is definitely running and trapping SIGTERM.
    let ready = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = rx.recv().await {
            if matches!(
                ev,
                orion_worker::executor::buck2_agent::AgentExecEvent::Stdout { ref data }
                    if data.contains("IGNORING_TERM_READY")
            ) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(ready, "stub did not reach IGNORING_TERM_READY");

    let state = AgentShutdownState::new();
    state.track_exec_id("exec-unsettled-1".to_owned()).await;

    // Drain grace (150ms) expires well before 4s SIGTERM grace -> MUST return `false` AND
    // synchronously persist `.agent_degraded.json` on disk BEFORE returning!
    let settled_clean =
        drain_agent_on_shutdown(Arc::clone(&agent), state, Duration::from_millis(150)).await;
    assert!(
        !settled_clean,
        "drain_agent_on_shutdown must report false when grace expires with unresolved exec"
    );

    let degraded_path = state_root.join(AGENT_DEGRADED_FILE);
    assert!(
        degraded_path.exists(),
        ".agent_degraded.json MUST be synchronously persisted before drain returns"
    );
    let raw = fs::read_to_string(&degraded_path).expect("read .agent_degraded.json");
    let parsed: AgentDegradedRecord =
        serde_json::from_str(&raw).expect("parse persisted AgentDegradedRecord");
    assert_eq!(parsed.schema_version, 1);
    assert!(
        parsed.reason.contains("exec-unsettled-1"),
        "degraded reason must identify unresolved exec: {}",
        parsed.reason
    );

    // Cleanly stop the test stub via agent cancel before dropping agent.
    let _ = agent.cancel_exec("exec-unsettled-1").await;
    drop(rx);
    drop(agent);
}

#[tokio::test]
async fn drain_agent_on_shutdown_merges_existing_degraded_preserved_paths() {
    use orion_worker::executor::buck2_agent::{
        AGENT_DEGRADED_FILE, AgentDegradedRecord, INFLIGHT_EXECS_DIR,
    };
    use orion_worker::shutdown::{AgentShutdownState, drain_agent_on_shutdown};

    // Case A: Existing valid `.agent_degraded.json` with an external preserved path outside
    // `state_root` MUST be merged (never erased!) when shutdown drain persists new failure.
    {
        let tmp = TempDir::new().expect("tempdir");
        let state_root = tmp.path().join("agent-state");
        fs::create_dir_all(&state_root).expect("mkdir state_root");
        let external_path = "/attempts/ext-1/src/buck-out/iso-ext-1".to_owned();
        let prior = AgentDegradedRecord {
            schema_version: 1,
            reason: "prior cleanup failure".to_owned(),
            preserved_paths: vec![external_path.clone()],
            recorded_at_utc: "2026-11-23T00:00:00Z".to_owned(),
        };
        let degraded_path = state_root.join(AGENT_DEGRADED_FILE);
        fs::write(
            &degraded_path,
            serde_json::to_vec_pretty(&prior).expect("json"),
        )
        .expect("write prior degraded");

        let agent = Buck2Agent::start(Buck2AgentConfig::new(state_root.clone()))
            .expect("start degraded agent");
        // Put a lingering marker in `.inflight_execs` so shutdown drain sees an unresolved exec.
        let inflight_dir = state_root.join(INFLIGHT_EXECS_DIR);
        fs::create_dir_all(&inflight_dir).expect("mkdir inflight");
        fs::write(inflight_dir.join("exec-merge-1.json"), "{}").expect("write marker");

        let state = AgentShutdownState::new();
        let clean =
            drain_agent_on_shutdown(Arc::clone(&agent), state, Duration::from_millis(80)).await;
        assert!(!clean);

        let merged: AgentDegradedRecord = serde_json::from_str(
            &fs::read_to_string(&degraded_path).expect("read merged degraded"),
        )
        .expect("parse merged degraded");
        assert!(
            merged.preserved_paths.contains(&external_path),
            "prior external preserved path must NEVER be erased: {:?}",
            merged.preserved_paths
        );
        assert!(
            merged.reason.contains("prior cleanup failure"),
            "prior reason must be preserved: {}",
            merged.reason
        );
        assert!(
            merged.reason.contains("exec-merge-1"),
            "new unresolved exec must be recorded: {}",
            merged.reason
        );
        drop(agent);
    }

    // Case B: Corrupt existing `.agent_degraded.json` MUST be preserved untouched fail-closed.
    {
        let tmp = TempDir::new().expect("tempdir");
        let state_root = tmp.path().join("agent-state");
        let agent =
            Buck2Agent::start(Buck2AgentConfig::new(state_root.clone())).expect("start agent");
        let degraded_path = state_root.join(AGENT_DEGRADED_FILE);
        fs::write(&degraded_path, "CORRUPT_PRIOR_EVIDENCE").expect("write corrupt");
        let inflight_dir = state_root.join(INFLIGHT_EXECS_DIR);
        fs::create_dir_all(&inflight_dir).expect("mkdir inflight");
        fs::write(inflight_dir.join("exec-corrupt-1.json"), "{}").expect("write marker");

        let state = AgentShutdownState::new();
        let clean =
            drain_agent_on_shutdown(Arc::clone(&agent), state, Duration::from_millis(80)).await;
        assert!(!clean);
        assert_eq!(
            fs::read_to_string(&degraded_path).expect("read"),
            "CORRUPT_PRIOR_EVIDENCE",
            "corrupt degraded evidence must be preserved untouched fail-closed"
        );
        drop(agent);
    }
}

#[tokio::test]
async fn drain_agent_on_shutdown_fails_closed_on_unreadable_inflight_dir() {
    use orion_worker::executor::buck2_agent::{
        AGENT_DEGRADED_FILE, AgentDegradedRecord, INFLIGHT_EXECS_DIR,
    };
    use orion_worker::shutdown::{AgentShutdownState, drain_agent_on_shutdown};

    // Case A: Directory open failure (chmod 0000 on `.inflight_execs`) MUST return `false` and
    // persist `.agent_degraded.json` rather than treating the directory as empty!
    {
        let tmp = TempDir::new().expect("tempdir");
        let state_root = tmp.path().join("agent-state");
        let agent =
            Buck2Agent::start(Buck2AgentConfig::new(state_root.clone())).expect("start agent");
        let inflight_dir = state_root.join(INFLIGHT_EXECS_DIR);
        fs::create_dir_all(&inflight_dir).expect("mkdir inflight");
        fs::set_permissions(&inflight_dir, fs::Permissions::from_mode(0o000)).expect("chmod 0000");

        let state = AgentShutdownState::new();
        let clean =
            drain_agent_on_shutdown(Arc::clone(&agent), state, Duration::from_millis(100)).await;

        // Restore permissions before assertions/teardown so TempDir cleans cleanly.
        let _ = fs::set_permissions(&inflight_dir, fs::Permissions::from_mode(0o700));
        assert!(
            !clean,
            "unreadable .inflight_execs dir must fail closed (never treated as empty)"
        );
        let degraded: AgentDegradedRecord = serde_json::from_str(
            &fs::read_to_string(state_root.join(AGENT_DEGRADED_FILE)).expect("read degraded"),
        )
        .expect("parse degraded");
        assert!(
            degraded.reason.contains("failed reading inflight dir"),
            "expected scan failure in degraded reason, got: {}",
            degraded.reason
        );
        drop(agent);
    }

    // Case B: Non-directory file at `.inflight_execs` (`ENOTDIR`) MUST fail closed and persist
    // `.agent_degraded.json`.
    {
        let tmp = TempDir::new().expect("tempdir");
        let state_root = tmp.path().join("agent-state");
        let agent =
            Buck2Agent::start(Buck2AgentConfig::new(state_root.clone())).expect("start agent");
        let inflight_path = state_root.join(INFLIGHT_EXECS_DIR);
        if inflight_path.is_dir() {
            fs::remove_dir_all(&inflight_path).expect("rm dir");
        }
        fs::write(&inflight_path, "not-a-directory").expect("write regular file");

        let state = AgentShutdownState::new();
        let clean =
            drain_agent_on_shutdown(Arc::clone(&agent), state, Duration::from_millis(100)).await;
        assert!(!clean, "ENOTDIR on .inflight_execs must fail closed");
        assert!(state_root.join(AGENT_DEGRADED_FILE).exists());
        drop(agent);
    }
}
