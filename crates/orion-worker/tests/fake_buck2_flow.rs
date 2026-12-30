use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::Router;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use chrono::Utc;
use futures_util::StreamExt;
use orion_contracts::{
    JwtClaims, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, SseEvent, TargetStatusListResponse,
    TaskCreateRequest, TaskCreateResponse, TaskGetResponse, TaskSourceRef, WsMessage,
};
use orion_test_support::{InfraSession, S3Connect, encode_test_jwt};
use orion_worker::{
    BuildExecutor, CancellationToken, CoordinatorEvent, CoordinatorStateSnapshot,
    CredentialProvider, ExecError, ExecutionEvent, ExecutionOutcome, ExecutionRequest,
    ExecutorKind, ExecutorTaskRunner, FakeBuck2Config, FakeBuck2Executor, FrameSink, IncomingFrame,
    ReconnectBackoff, ScorpioWorkspaceProvider, TaskCoordinator, TaskRunner, WorkerConfig,
    WorkspaceBackend, WorkspaceBackendRunner, WorkspaceManager, WsClient, WsError,
    create_fake_executor_if_explicit,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify, mpsc, watch};
use url::Url;

const OUTER_TEST_TIMEOUT: Duration = Duration::from_secs(60);

fn sample_task(
    worker_id: &str,
    env_id: &str,
    task_id: &str,
    attempt_id: &str,
    lease_id: &str,
    targets: Vec<String>,
    source: Option<TaskSourceRef>,
) -> WsMessage {
    WsMessage::Task {
        operation: Default::default(),
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: worker_id.to_owned(),
        environment_id: env_id.to_owned(),
        task_id: task_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_id: lease_id.to_owned(),
        targets,
        source,
    }
}

fn sample_source() -> TaskSourceRef {
    TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: None,
    }
}

#[derive(Default)]
struct RecordingSink {
    sent: Mutex<Vec<WsMessage>>,
    notify: Notify,
}

impl RecordingSink {
    async fn messages(&self) -> Vec<WsMessage> {
        self.sent.lock().await.clone()
    }

    async fn wait_until<F>(&self, mut pred: F) -> Vec<WsMessage>
    where
        F: FnMut(&[WsMessage]) -> bool,
    {
        let deadline = tokio::time::Instant::now() + OUTER_TEST_TIMEOUT;
        loop {
            let snapshot = self.sent.lock().await.clone();
            if pred(&snapshot) {
                return snapshot;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for expected frame; sent={snapshot:?}"
            );
            let _ = tokio::time::timeout(Duration::from_millis(50), self.notify.notified()).await;
        }
    }
}

#[async_trait]
impl FrameSink for RecordingSink {
    async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
        self.sent.lock().await.push(msg);
        self.notify.notify_waiters();
        Ok(())
    }
}

/// Fault-injecting `BuildExecutor` that emits one output chunk and then returns a caller-selected
/// [`ExecError`] (`UnconfirmedStop` or `CleanupFailedDegraded`).
struct FaultyExecutor {
    error_to_return: ExecError,
}

#[async_trait]
impl BuildExecutor for FaultyExecutor {
    async fn execute(
        &self,
        request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        _cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        let _ = event_tx
            .send(ExecutionEvent::OutputChunk(format!(
                "[faulty-exec] attempt={} starting\n",
                request.attempt_id
            )))
            .await;
        Err(self.error_to_return.clone())
    }
}

#[derive(Clone)]
struct MockScorpioState {
    mount_root: PathBuf,
    destroy_calls: Arc<AtomicUsize>,
    created_ids: Arc<Mutex<Vec<String>>>,
}

async fn spawn_mock_scorpio(state: MockScorpioState) -> (Url, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route(
            "/health",
            get(|| async { (StatusCode::OK, r#"{"status":"ok"}"#) }),
        )
        .route(
            "/v3/workspaces",
            get(|| async { (StatusCode::OK, "[]") }).post(
                |State(st): State<MockScorpioState>, body: String| async move {
                    let parsed: serde_json::Value =
                        serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
                    let view_id = parsed["target"]["view_id"]
                        .as_str()
                        .unwrap_or("sha256:0")
                        .to_owned();
                    let idx = st.created_ids.lock().await.len() + 1;
                    let ws_id = format!("ws-scorpio-{idx}");
                    let mountpoint = st.mount_root.join(&ws_id).join("mount");
                    let _ = std::fs::create_dir_all(&mountpoint);
                    st.created_ids.lock().await.push(ws_id.clone());
                    let resp = json!({
                        "workspace_id": ws_id,
                        "generation": "gen-1",
                        "snapshot_id": view_id,
                        "mountpoint": mountpoint.to_string_lossy(),
                        "mount_state": "mounted",
                        "metadata_ready": true,
                        "hydration_state": "complete",
                        "dirty_state": "clean",
                        "lease_state": "granted_locally",
                        "local_pin_state": "complete_snapshot",
                        "last_error": null
                    });
                    (StatusCode::CREATED, resp.to_string()).into_response()
                },
            ),
        )
        .route(
            "/v3/workspaces/{id}/destroy",
            post(
                |State(st): State<MockScorpioState>, AxumPath(_id): AxumPath<String>| async move {
                    st.destroy_calls.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(state);

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind mock scorpio");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (
        Url::parse(&format!("http://{addr}")).expect("scorpio url"),
        handle,
    )
}

#[test]
fn fake_executor_requires_explicit_fake_kind_and_forbids_silent_fallback() {
    // Production default (`ExecutorKind::Buck2`) MUST be rejected — zero silent fallback.
    let err = create_fake_executor_if_explicit(ExecutorKind::Buck2, FakeBuck2Config::default())
        .expect_err("Buck2 executor kind must never silently fall back to FakeBuck2Executor");
    assert!(matches!(err, ExecError::InvalidRequest { .. }));
    assert!(err.to_string().contains("ORION_WORKER_EXECUTOR=fake"));

    let ok = create_fake_executor_if_explicit(ExecutorKind::Fake, FakeBuck2Config::default())
        .expect("explicit ExecutorKind::Fake succeeds");
    let _ = ok;
}

#[tokio::test]
async fn fake_executor_emits_deterministic_targets_and_non_empty_chunks_for_success_and_failure() {
    let executor = FakeBuck2Executor::from_executor_kind(
        ExecutorKind::Fake,
        FakeBuck2Config {
            step_delay: Duration::ZERO,
            chunks_per_target: 2,
            fail_target_suffix: Some(":fail".to_owned()),
        },
    )
    .expect("fake executor");
    // Default reconcile_startup must succeed.
    executor.reconcile_startup().await.expect("reconcile ok");

    // 1. Success targets.
    let (tx, mut rx) = mpsc::channel(16);
    let outcome = executor
        .execute(
            ExecutionRequest {
                operation: Default::default(),
                compile_scope: None,
                attempt_id: "att-ok".to_owned(),
                attempt_iso: "att-ok".to_owned(),
                workdir: PathBuf::from("/tmp/ws"),
                targets: vec!["//smoke:ok".to_owned(), "//lib:core".to_owned()],
                timeout: Duration::from_secs(5),
            },
            tx,
            CancellationToken::new(),
        )
        .await
        .expect("execute ok");
    assert_eq!(
        outcome,
        ExecutionOutcome {
            success: true,
            exit_code: Some(0),
            cancelled: false,
            timed_out: false,
        }
    );

    let mut statuses = Vec::new();
    let mut chunks = Vec::new();
    while let Some(ev) = rx.recv().await {
        match ev {
            ExecutionEvent::TargetProgress(u) => statuses.push((u.target_path, u.status)),
            ExecutionEvent::OutputChunk(c) => {
                assert!(!c.is_empty(), "output chunk must be non-empty");
                chunks.push(c);
            }
        }
    }
    assert_eq!(
        statuses,
        vec![
            ("//smoke:ok".to_owned(), "running".to_owned()),
            ("//smoke:ok".to_owned(), "success".to_owned()),
            ("//lib:core".to_owned(), "running".to_owned()),
            ("//lib:core".to_owned(), "success".to_owned()),
        ]
    );
    assert_eq!(chunks.len(), 4);

    // 2. Deterministic failure target (`:fail`).
    let (tx2, mut rx2) = mpsc::channel(16);
    let fail_outcome = executor
        .execute(
            ExecutionRequest {
                operation: Default::default(),
                compile_scope: None,
                attempt_id: "att-fail".to_owned(),
                attempt_iso: "att-fail".to_owned(),
                workdir: PathBuf::from("/tmp/ws"),
                targets: vec!["//smoke:fail".to_owned()],
                timeout: Duration::from_secs(5),
            },
            tx2,
            CancellationToken::new(),
        )
        .await
        .expect("execute fail");
    assert_eq!(
        fail_outcome,
        ExecutionOutcome {
            success: false,
            exit_code: Some(1),
            cancelled: false,
            timed_out: false,
        }
    );
    let mut saw_failed_status = false;
    while let Some(ev) = rx2.recv().await {
        if let ExecutionEvent::TargetProgress(u) = ev
            && u.status == "failed"
        {
            saw_failed_status = true;
        }
    }
    assert!(saw_failed_status);
}

#[tokio::test]
async fn fake_executor_stops_within_50ms_on_cancel_and_timeout_with_cancelled_true() {
    let executor = FakeBuck2Executor::from_executor_kind(
        ExecutorKind::Fake,
        FakeBuck2Config {
            step_delay: Duration::from_millis(200),
            chunks_per_target: 10,
            fail_target_suffix: Some(":fail".to_owned()),
        },
    )
    .expect("fake executor");

    // 1. CancellationToken stops output within <= 50ms and returns cancelled = true.
    let (tx, mut rx) = mpsc::channel(16);
    let cancel = CancellationToken::new();
    let cancel_trigger = cancel.clone();
    let exec_clone = executor.clone();
    let handle = tokio::spawn(async move {
        exec_clone
            .execute(
                ExecutionRequest {
                    operation: Default::default(),
                    compile_scope: None,
                    attempt_id: "att-cancel".to_owned(),
                    attempt_iso: "att-cancel".to_owned(),
                    workdir: PathBuf::from("/tmp/ws"),
                    targets: vec!["//smoke:slow".to_owned()],
                    timeout: Duration::from_secs(10),
                },
                tx,
                cancel,
            )
            .await
    });
    // Wait for initial TargetProgress("running") then cancel.
    let first = tokio::time::timeout(Duration::from_secs(1), rx.recv())
        .await
        .expect("initial event")
        .expect("some event");
    assert!(matches!(first, ExecutionEvent::TargetProgress(_)));

    let cancel_started = std::time::Instant::now();
    cancel_trigger.cancel();
    let outcome = handle
        .await
        .expect("join")
        .expect("cancelled outcome is Ok");
    let stop_elapsed = cancel_started.elapsed();
    assert!(
        stop_elapsed <= Duration::from_millis(50),
        "FakeBuck2Executor must stop within <= 50ms on cancel, took {stop_elapsed:?}"
    );
    assert!(outcome.cancelled);
    assert!(!outcome.success);
    assert!(!outcome.timed_out);
    assert!(rx.recv().await.is_none(), "no further output after cancel");

    // 2. Timeout stops within <= 50ms of deadline and returns cancelled = true, timed_out = true.
    let (tx2, mut rx2) = mpsc::channel(16);
    let timeout_budget = Duration::from_millis(40);
    let started = std::time::Instant::now();
    let timeout_outcome = executor
        .execute(
            ExecutionRequest {
                operation: Default::default(),
                compile_scope: None,
                attempt_id: "att-timeout".to_owned(),
                attempt_iso: "att-timeout".to_owned(),
                workdir: PathBuf::from("/tmp/ws"),
                targets: vec!["//smoke:slow".to_owned()],
                timeout: timeout_budget,
            },
            tx2,
            CancellationToken::new(),
        )
        .await
        .expect("timeout outcome is Ok");
    let elapsed = started.elapsed();
    assert!(
        elapsed <= timeout_budget + Duration::from_millis(50),
        "FakeBuck2Executor must stop within <= 50ms of timeout, took {elapsed:?}"
    );
    assert!(timeout_outcome.cancelled);
    assert!(timeout_outcome.timed_out);
    assert!(!timeout_outcome.success);
    // Drain any initial event sent before timeout; stream must already be closed.
    while rx2.try_recv().is_ok() {}
    assert!(rx2.recv().await.is_none());
}

#[tokio::test]
async fn coordinator_normal_and_confirmed_cancel_cleanup_workspace_and_return_idle() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws_mgr = Arc::new(
        WorkspaceManager::new(
            tmp.path().join("work"),
            tmp.path().join("cache"),
            WorkspaceBackend::Libra,
        )
        .expect("ws_mgr"),
    );
    let executor = Arc::new(
        FakeBuck2Executor::from_executor_kind(
            ExecutorKind::Fake,
            FakeBuck2Config {
                step_delay: Duration::from_millis(20),
                chunks_per_target: 3,
                fail_target_suffix: Some(":fail".to_owned()),
            },
        )
        .expect("fake executor"),
    );
    let runner = Arc::new(ExecutorTaskRunner::new(
        executor,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(5),
    ));
    let mut coord = TaskCoordinator::new("worker-01", "env-01", runner as Arc<dyn TaskRunner>);
    let sink = Arc::new(RecordingSink::default());
    let (tx, rx) = mpsc::channel(32);
    let coord_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");

    // 1. Normal build completes, cleans workspace with agent_stop_confirmed=true, returns Idle.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-norm-1",
            "att-norm-1",
            "lease-norm-1",
            vec!["//smoke:ok".to_owned()],
            None,
        ),
    ))))
    .await
    .expect("task 1");

    let msgs = sink
        .wait_until(|m| {
            m.iter().any(
                |f| matches!(f, WsMessage::Complete { task_id, .. } if task_id == "task-norm-1"),
            )
        })
        .await;
    assert!(msgs.iter().any(|f| matches!(
        f,
        WsMessage::Complete {
            task_id,
            success: true,
            exit_code: Some(0),
            ..
        } if task_id == "task-norm-1"
    )));
    // Wait briefly for cleanup to finish removing attempt dir.
    let attempt_dir_1 = ws_mgr.attempts_root().join("att-norm-1");
    let deadline = tokio::time::Instant::now() + OUTER_TEST_TIMEOUT;
    while attempt_dir_1.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !attempt_dir_1.exists(),
        "normal completion must delete attempt dir"
    );
    assert!(!ws_mgr.is_degraded());

    // 2. Cancelled build stops cleanly (agent_stop_confirmed=true), cleans workspace, no Complete.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-cancel-2",
            "att-cancel-2",
            "lease-cancel-2",
            vec!["//smoke:slow".to_owned()],
            None,
        ),
    ))))
    .await
    .expect("task 2");
    sink.wait_until(|m| {
        m.iter().any(|f| {
            matches!(
                f,
                WsMessage::Ack {
                    task_id,
                    accepted: true,
                    ..
                } if task_id == "task-cancel-2"
            )
        })
    })
    .await;
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        WsMessage::Cancel {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: "worker-01".to_owned(),
            task_id: "task-cancel-2".to_owned(),
            attempt_id: "att-cancel-2".to_owned(),
            lease_id: "lease-cancel-2".to_owned(),
        },
    ))))
    .await
    .expect("cancel 2");

    let attempt_dir_2 = ws_mgr.attempts_root().join("att-cancel-2");
    let deadline2 = tokio::time::Instant::now() + OUTER_TEST_TIMEOUT;
    while attempt_dir_2.exists() && tokio::time::Instant::now() < deadline2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = coord_handle.await.expect("join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
    assert!(!attempt_dir_2.exists());
    assert!(!ws_mgr.is_degraded());
    let final_msgs = sink.messages().await;
    assert!(!final_msgs.iter().any(|f| matches!(
        f,
        WsMessage::Complete { task_id, .. } if task_id == "task-cancel-2"
    )));
}

async fn assert_local_workspace_error_preserves_and_degrades(err: ExecError, attempt_id: &str) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let ws_mgr = Arc::new(
        WorkspaceManager::new(
            tmp.path().join("work"),
            tmp.path().join("cache"),
            WorkspaceBackend::Libra,
        )
        .expect("ws_mgr"),
    );
    let executor = Arc::new(FaultyExecutor {
        error_to_return: err,
    });
    let runner = Arc::new(ExecutorTaskRunner::new(
        executor,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(5),
    ));
    let mut coord = TaskCoordinator::new("worker-01", "env-01", runner as Arc<dyn TaskRunner>);
    let sink = Arc::new(RecordingSink::default());
    let (tx, rx) = mpsc::channel(32);
    let coord_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-deg-1",
            attempt_id,
            "lease-deg-1",
            vec!["//smoke:ok".to_owned()],
            None,
        ),
    ))))
    .await
    .expect("task 1");

    // Must report failure (`Complete(success=false)`), NEVER `Complete(success=true)`.
    let msgs = sink
        .wait_until(|m| {
            m.iter().any(
                |f| matches!(f, WsMessage::Complete { task_id, .. } if task_id == "task-deg-1"),
            )
        })
        .await;
    assert!(msgs.iter().any(|f| matches!(
        f,
        WsMessage::Complete {
            task_id,
            success: false,
            exit_code: None,
            ..
        } if task_id == "task-deg-1"
    )));
    assert!(
        !msgs
            .iter()
            .any(|f| matches!(f, WsMessage::Complete { success: true, .. }))
    );

    // Wait for dirty marker persistence (proves cleanup ran with confirmed=false).
    let dirty_path = ws_mgr.dirty_workspaces_path();
    let deadline = tokio::time::Instant::now() + OUTER_TEST_TIMEOUT;
    while !dirty_path.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        dirty_path.exists(),
        "dirty marker must be persisted on workspace preservation"
    );
    assert!(
        ws_mgr.attempts_root().join(attempt_id).exists(),
        "shared attempt workspace must be preserved on disk"
    );
    assert!(ws_mgr.is_degraded());

    // Subsequent task MUST be rejected with Ack(accepted=false) because coordinator is Degraded.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-after-deg",
            "att-after-deg",
            "lease-after-deg",
            vec!["//smoke:ok".to_owned()],
            None,
        ),
    ))))
    .await
    .expect("task 2");
    let msgs2 = sink
        .wait_until(|m| {
            m.iter().any(|f| {
                matches!(
                    f,
                    WsMessage::Ack {
                        task_id,
                        accepted: false,
                        ..
                    } if task_id == "task-after-deg"
                )
            })
        })
        .await;
    assert!(msgs2.iter().any(|f| matches!(
        f,
        WsMessage::Ack {
            task_id,
            accepted: false,
            ..
        } if task_id == "task-after-deg"
    )));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = coord_handle.await.expect("join");
    assert!(matches!(
        coord.state_snapshot(),
        CoordinatorStateSnapshot::Degraded { .. }
    ));
}

#[tokio::test]
async fn unconfirmed_stop_preserves_workspace_manager_refuses_success_complete_and_degrades() {
    assert_local_workspace_error_preserves_and_degrades(
        ExecError::UnconfirmedStop {
            reason: "buck2-agent lost connection before ESRCH confirmation".to_owned(),
        },
        "att-local-unconfirmed",
    )
    .await;
}

#[tokio::test]
async fn cleanup_failed_degraded_preserves_workspace_manager_refuses_success_complete_and_degrades()
{
    assert_local_workspace_error_preserves_and_degrades(
        ExecError::CleanupFailedDegraded {
            reason: "buck2-agent failed removing buck-out/<iso>".to_owned(),
        },
        "att-local-cleanup-failed",
    )
    .await;
}

async fn assert_scorpio_error_preserves_skips_destroy_and_degrades(
    err: ExecError,
    attempt_id: &str,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_root = tmp.path().join("scorpio-store");
    let mount_root = store_root.join("workspaces-v3");
    std::fs::create_dir_all(&mount_root).expect("mount_root");

    let mock_state = MockScorpioState {
        mount_root: mount_root.clone(),
        destroy_calls: Arc::new(AtomicUsize::new(0)),
        created_ids: Arc::new(Mutex::new(Vec::new())),
    };
    let (scorpio_url, scorpio_server) = spawn_mock_scorpio(mock_state.clone()).await;

    let ws_mgr = Arc::new(
        WorkspaceManager::new(
            tmp.path().join("work"),
            tmp.path().join("cache"),
            WorkspaceBackend::ScorpioFs,
        )
        .expect("ws_mgr"),
    );
    let backend = WorkspaceBackendRunner::scorpio(
        ScorpioWorkspaceProvider::new(scorpio_url, store_root).expect("provider"),
        Arc::clone(&ws_mgr),
    )
    .expect("bind scorpio backend");
    let provider = Arc::clone(backend.scorpio_provider().expect("scorpio provider"));
    let executor = Arc::new(FaultyExecutor {
        error_to_return: err,
    });
    let runner = Arc::new(ExecutorTaskRunner::new(
        executor,
        backend,
        Duration::from_secs(5),
    ));
    let mut coord = TaskCoordinator::new("worker-01", "env-01", runner as Arc<dyn TaskRunner>);
    let sink = Arc::new(RecordingSink::default());
    let (tx, rx) = mpsc::channel(32);
    let coord_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-scorpio-deg-1",
            attempt_id,
            "lease-scorpio-deg-1",
            vec!["//smoke:ok".to_owned()],
            Some(sample_source()),
        ),
    ))))
    .await
    .expect("task 1");

    // Must report failure (`Complete(success=false)`), NEVER `Complete(success=true)`.
    let msgs = sink
        .wait_until(|m| {
            m.iter().any(|f| {
                matches!(f, WsMessage::Complete { task_id, .. } if task_id == "task-scorpio-deg-1")
            })
        })
        .await;
    assert!(msgs.iter().any(|f| matches!(
        f,
        WsMessage::Complete {
            task_id,
            success: false,
            exit_code: None,
            ..
        } if task_id == "task-scorpio-deg-1"
    )));
    assert!(
        !msgs
            .iter()
            .any(|f| matches!(f, WsMessage::Complete { success: true, .. }))
    );

    // Wait for dirty marker persistence (proves release_workspace(_, false) executed).
    let dirty_path = ws_mgr.dirty_workspaces_path();
    let deadline = tokio::time::Instant::now() + OUTER_TEST_TIMEOUT;
    while !dirty_path.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        dirty_path.exists(),
        "scorpio dirty marker must be persisted"
    );
    assert_eq!(
        mock_state.destroy_calls.load(Ordering::SeqCst),
        0,
        "scorpiofs /destroy MUST NOT be called when stop/clean is unconfirmed"
    );
    let created_ids = mock_state.created_ids.lock().await.clone();
    assert_eq!(created_ids.len(), 1);
    assert!(
        mount_root.join(&created_ids[0]).exists(),
        "scorpiofs workspace mount directory must remain preserved"
    );
    assert!(provider.is_degraded());

    // Subsequent task MUST be rejected with Ack(accepted=false) because coordinator is Degraded.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-scorpio-after",
            "att-scorpio-after",
            "lease-scorpio-after",
            vec!["//smoke:ok".to_owned()],
            Some(sample_source()),
        ),
    ))))
    .await
    .expect("task 2");
    sink.wait_until(|m| {
        m.iter().any(|f| {
            matches!(
                f,
                WsMessage::Ack {
                    task_id,
                    accepted: false,
                    ..
                } if task_id == "task-scorpio-after"
            )
        })
    })
    .await;

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = coord_handle.await.expect("join");
    assert!(matches!(
        coord.state_snapshot(),
        CoordinatorStateSnapshot::Degraded { .. }
    ));

    scorpio_server.abort();
}

#[tokio::test]
async fn unconfirmed_stop_preserves_scorpio_workspace_skips_destroy_refuses_success_complete_and_degrades()
 {
    assert_scorpio_error_preserves_skips_destroy_and_degrades(
        ExecError::UnconfirmedStop {
            reason: "agent unreachable during cancel".to_owned(),
        },
        "att-scorpio-unconfirmed",
    )
    .await;
}

#[tokio::test]
async fn cleanup_failed_degraded_preserves_scorpio_workspace_skips_destroy_refuses_success_complete_and_degrades()
 {
    assert_scorpio_error_preserves_skips_destroy_and_degrades(
        ExecError::CleanupFailedDegraded {
            reason: "agent exited 0 but state_root cleanup failed".to_owned(),
        },
        "att-scorpio-cleanup-failed",
    )
    .await;
}

#[tokio::test]
async fn stalled_outbound_sink_still_persists_dirty_record_and_degrades_immediately() {
    struct StalledOutputAndCompleteSink {
        output_entered: AtomicBool,
        entered_output: Notify,
        release_all: Notify,
        sent: Mutex<Vec<WsMessage>>,
    }

    #[async_trait]
    impl FrameSink for StalledOutputAndCompleteSink {
        async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
            match &msg {
                WsMessage::Output { .. } => {
                    self.output_entered.store(true, Ordering::SeqCst);
                    self.entered_output.notify_waiters();
                    self.release_all.notified().await;
                }
                WsMessage::Complete { .. } => {
                    self.release_all.notified().await;
                }
                _ => {}
            }
            self.sent.lock().await.push(msg);
            Ok(())
        }
    }

    /// Waits until the forwarder is genuinely blocked inside `FrameSink::send_message(Output)`
    /// before returning `ExecError::UnconfirmedStop`, proving preservation and degradation do not
    /// block on a stalled forwarder or stalled `Complete`.
    struct SyncedFaultyExecutor {
        sink: Arc<StalledOutputAndCompleteSink>,
    }

    #[async_trait]
    impl BuildExecutor for SyncedFaultyExecutor {
        async fn execute(
            &self,
            request: ExecutionRequest,
            event_tx: mpsc::Sender<ExecutionEvent>,
            _cancel: CancellationToken,
        ) -> Result<ExecutionOutcome, ExecError> {
            let notified = self.sink.entered_output.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let _ = event_tx
                .send(ExecutionEvent::OutputChunk(format!(
                    "[synced-faulty] attempt={} stalled chunk\n",
                    request.attempt_id
                )))
                .await;
            if !self.sink.output_entered.load(Ordering::SeqCst) {
                notified.await;
            }
            Err(ExecError::UnconfirmedStop {
                reason: "agent lost during stalled outbound sink".to_owned(),
            })
        }
    }

    let tmp = tempfile::tempdir().expect("tempdir");
    let ws_mgr = Arc::new(
        WorkspaceManager::new(
            tmp.path().join("work"),
            tmp.path().join("cache"),
            WorkspaceBackend::Libra,
        )
        .expect("ws_mgr"),
    );
    let sink = Arc::new(StalledOutputAndCompleteSink {
        output_entered: AtomicBool::new(false),
        entered_output: Notify::new(),
        release_all: Notify::new(),
        sent: Mutex::new(Vec::new()),
    });
    let executor = Arc::new(SyncedFaultyExecutor {
        sink: Arc::clone(&sink),
    });
    let runner = Arc::new(ExecutorTaskRunner::new(
        executor,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(5),
    ));
    let mut coord = TaskCoordinator::new("worker-01", "env-01", runner as Arc<dyn TaskRunner>)
        .with_outbound_send_timeout(Duration::from_secs(30));
    let (tx, rx) = mpsc::channel(32);
    let coord_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-stalled-1",
            "att-stalled-1",
            "lease-stalled-1",
            vec!["//smoke:ok".to_owned()],
            None,
        ),
    ))))
    .await
    .expect("task 1");

    // Outbound sink is permanently stalled on Output & Complete (30s outbound_send_timeout):
    // durable dirty marker and workspace degradation MUST still land on disk well below that
    // 30s timeout WITHOUT waiting for the stalled sink (5s accommodates slow CI fsync latency).
    let dirty_path = ws_mgr.dirty_workspaces_path();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !dirty_path.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        sink.output_entered.load(Ordering::SeqCst),
        "forwarder must have genuinely entered blocked Output send before preservation"
    );
    assert!(
        dirty_path.exists(),
        "dirty marker must be persisted immediately even while outbound sink is stalled"
    );
    assert!(ws_mgr.is_degraded());
    assert!(ws_mgr.attempts_root().join("att-stalled-1").exists());

    // Shutdown cleanly interrupts the stalled Complete and leaves coordinator Degraded.
    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    sink.release_all.notify_waiters();
    let coord = tokio::time::timeout(OUTER_TEST_TIMEOUT, coord_handle)
        .await
        .expect("coord shutdown")
        .expect("join");
    assert!(matches!(
        coord.state_snapshot(),
        CoordinatorStateSnapshot::Degraded { .. }
    ));
}

#[tokio::test]
async fn abort_during_scorpio_create_workspace_never_orphans_remote_workspace() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_root = tmp.path().join("scorpio-store");
    let mount_root = store_root.join("workspaces-v3");
    std::fs::create_dir_all(&mount_root).expect("mount_root");

    let create_entered = Arc::new(Notify::new());
    let release_create = Arc::new(Notify::new());
    let destroy_calls = Arc::new(AtomicUsize::new(0));
    let remote_inventory = Arc::new(Mutex::new(Vec::<String>::new()));

    let app = Router::new()
        .route(
            "/v3/workspaces",
            get(|| async { (StatusCode::OK, "[]") }).post({
                let mount_root = mount_root.clone();
                let create_entered = Arc::clone(&create_entered);
                let release_create = Arc::clone(&release_create);
                let remote_inventory = Arc::clone(&remote_inventory);
                move |body: String| {
                    let mount_root = mount_root.clone();
                    let create_entered = Arc::clone(&create_entered);
                    let release_create = Arc::clone(&release_create);
                    let remote_inventory = Arc::clone(&remote_inventory);
                    async move {
                        create_entered.notify_waiters();
                        release_create.notified().await;
                        let parsed: serde_json::Value =
                            serde_json::from_str(&body).unwrap_or(serde_json::Value::Null);
                        let view_id = parsed["target"]["view_id"]
                            .as_str()
                            .unwrap_or("sha256:0")
                            .to_owned();
                        let ws_id = "ws-scorpio-aborted-prep".to_owned();
                        let mountpoint = mount_root.join(&ws_id).join("mount");
                        let _ = std::fs::create_dir_all(&mountpoint);
                        remote_inventory.lock().await.push(ws_id.clone());
                        let resp = json!({
                            "workspace_id": ws_id,
                            "generation": "gen-1",
                            "snapshot_id": view_id,
                            "mountpoint": mountpoint.to_string_lossy(),
                            "mount_state": "mounted",
                            "metadata_ready": true,
                            "hydration_state": "complete",
                            "dirty_state": "clean",
                            "lease_state": "granted_locally",
                            "local_pin_state": "complete_snapshot",
                            "last_error": null
                        });
                        (StatusCode::CREATED, resp.to_string()).into_response()
                    }
                }
            }),
        )
        .route(
            "/v3/workspaces/{id}/destroy",
            post({
                let destroy_calls = Arc::clone(&destroy_calls);
                let remote_inventory = Arc::clone(&remote_inventory);
                move |AxumPath(id): AxumPath<String>| {
                    let destroy_calls = Arc::clone(&destroy_calls);
                    let remote_inventory = Arc::clone(&remote_inventory);
                    async move {
                        destroy_calls.fetch_add(1, Ordering::SeqCst);
                        remote_inventory.lock().await.retain(|x| x != &id);
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let scorpio_url = Url::parse(&format!("http://{addr}")).expect("url");

    let ws_mgr = Arc::new(
        WorkspaceManager::new(
            tmp.path().join("work"),
            tmp.path().join("cache"),
            WorkspaceBackend::ScorpioFs,
        )
        .expect("ws_mgr"),
    );
    // Reject pairing a ScorpioWorkspaceProvider with a non-ScorpioFs WorkspaceManager!
    let wrong_backend_mgr = Arc::new(
        WorkspaceManager::new(
            tmp.path().join("work-wrong"),
            tmp.path().join("cache-wrong"),
            WorkspaceBackend::Libra,
        )
        .expect("wrong mgr"),
    );
    let mismatch_err = WorkspaceBackendRunner::scorpio(
        ScorpioWorkspaceProvider::new(scorpio_url.clone(), store_root.clone()).expect("provider"),
        wrong_backend_mgr,
    )
    .err()
    .expect("mismatched Libra manager must be rejected by WorkspaceBackendRunner::scorpio");
    assert!(matches!(
        mismatch_err,
        orion_worker::ScorpioError::InvalidInput { .. }
    ));

    let backend = WorkspaceBackendRunner::scorpio(
        ScorpioWorkspaceProvider::new(scorpio_url.clone(), store_root.clone()).expect("provider"),
        Arc::clone(&ws_mgr),
    )
    .expect("bind scorpio backend");
    let executor = Arc::new(
        FakeBuck2Executor::from_executor_kind(ExecutorKind::Fake, FakeBuck2Config::default())
            .expect("fake executor"),
    );
    let runner = Arc::new(ExecutorTaskRunner::new(
        executor,
        backend,
        Duration::from_secs(5),
    ));
    // Very short abort grace period so `run` is forcibly aborted while `create_workspace` is in flight!
    let mut coord = TaskCoordinator::new("worker-01", "env-01", runner as Arc<dyn TaskRunner>)
        .with_abort_grace_period(Duration::from_millis(20));
    let sink = Arc::new(RecordingSink::default());
    let (tx, rx) = mpsc::channel(32);
    let coord_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-abort-prep",
            "att-abort-prep",
            "lease-abort-prep",
            vec!["//smoke:ok".to_owned()],
            Some(sample_source()),
        ),
    ))))
    .await
    .expect("task");

    // Wait until `POST /v3/workspaces` is in flight, then cancel so `abort_grace_period` aborts `run`.
    create_entered.notified().await;
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        WsMessage::Cancel {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: "worker-01".to_owned(),
            task_id: "task-abort-prep".to_owned(),
            attempt_id: "att-abort-prep".to_owned(),
            lease_id: "lease-abort-prep".to_owned(),
        },
    ))))
    .await
    .expect("cancel");

    // Wait past `abort_grace_period` (20ms) so `run_handle.abort()` has fired and `cleanup` is
    // awaiting `PreparingScorpio`, then let `POST /v3/workspaces` complete.
    tokio::time::sleep(Duration::from_millis(80)).await;
    release_create.notify_waiters();

    // Wait for cleanup to destroy the newly created unused workspace (zero remote orphans!).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    while destroy_calls.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        destroy_calls.load(Ordering::SeqCst),
        1,
        "aborted create_workspace must NOT leave an uncleaned remote workspace orphan"
    );
    assert!(
        remote_inventory.lock().await.is_empty(),
        "remote scorpiofs inventory must be empty after cleanup destroys aborted workspace"
    );

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = tokio::time::timeout(Duration::from_secs(60), coord_handle)
        .await
        .expect("shutdown")
        .expect("join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);

    // Part 2: Blocked POST exceeding `prepare_abort_cleanup_wait` MUST persist durable
    // `"scorpiofs"` `.worker_dirty_workspaces.json` BEFORE `cleanup` returns `FailedDegraded`
    // (while `POST /v3/workspaces` is STILL blocked!), surviving a simulated worker restart.
    let ws_mgr2 = Arc::new(
        WorkspaceManager::new(
            tmp.path().join("work2"),
            tmp.path().join("cache2"),
            WorkspaceBackend::ScorpioFs,
        )
        .expect("ws_mgr2"),
    );
    let backend2 = WorkspaceBackendRunner::scorpio(
        ScorpioWorkspaceProvider::new(scorpio_url.clone(), store_root.clone()).expect("provider2"),
        Arc::clone(&ws_mgr2),
    )
    .expect("bind scorpio backend2");
    let executor2 = Arc::new(
        FakeBuck2Executor::from_executor_kind(ExecutorKind::Fake, FakeBuck2Config::default())
            .expect("fake executor2"),
    );
    let runner2 = Arc::new(
        ExecutorTaskRunner::new(executor2, backend2, Duration::from_secs(5))
            .with_prepare_abort_cleanup_wait(Duration::from_millis(50)),
    );
    let mut coord2 = TaskCoordinator::new("worker-01", "env-01", runner2 as Arc<dyn TaskRunner>)
        .with_abort_grace_period(Duration::from_millis(20));
    let sink2 = Arc::new(RecordingSink::default());
    let (tx2, rx2) = mpsc::channel(32);
    let coord_handle2 = tokio::spawn(async move {
        coord2.run_events(rx2).await;
        coord2
    });

    tx2.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink2) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected2");
    tx2.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task(
            "worker-01",
            "env-01",
            "task-abort-blocked-post",
            "att-abort-blocked-post",
            "lease-abort-blocked-post",
            vec!["//smoke:ok".to_owned()],
            Some(sample_source()),
        ),
    ))))
    .await
    .expect("task2");

    create_entered.notified().await;
    tx2.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        WsMessage::Cancel {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: "worker-01".to_owned(),
            task_id: "task-abort-blocked-post".to_owned(),
            attempt_id: "att-abort-blocked-post".to_owned(),
            lease_id: "lease-abort-blocked-post".to_owned(),
        },
    ))))
    .await
    .expect("cancel2");

    // DO NOT release `release_create`: while POST is STILL blocked, cleanup times out after 50ms,
    // persists `.worker_dirty_workspaces.json` immediately, and degrades coordinator2.
    let dirty_path2 = ws_mgr2.dirty_workspaces_path();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(60);
    while !dirty_path2.exists() && tokio::time::Instant::now() < deadline2 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        dirty_path2.exists(),
        "dirty marker must be durably persisted BEFORE blocked Scorpio POST finishes"
    );
    tx2.send(CoordinatorEvent::Shutdown)
        .await
        .expect("shutdown2");
    let coord2 = tokio::time::timeout(Duration::from_secs(60), coord_handle2)
        .await
        .expect("shutdown2")
        .expect("join2");
    assert!(matches!(
        coord2.state_snapshot(),
        CoordinatorStateSnapshot::Degraded { .. }
    ));

    // Simulate a fresh worker restart against the same work2 root: `reconcile_startup(true, None)`
    // MUST stay Degraded because of the durable `"scorpiofs"` dirty record!
    let restarted_ws_mgr = Arc::new(
        WorkspaceManager::new(
            tmp.path().join("work2"),
            tmp.path().join("cache2"),
            WorkspaceBackend::ScorpioFs,
        )
        .expect("restarted ws_mgr"),
    );
    let restarted_provider = ScorpioWorkspaceProvider::new(scorpio_url, store_root)
        .expect("restarted provider")
        .with_workspace_manager(restarted_ws_mgr)
        .expect("bind restarted ws_mgr");
    let rec_err = restarted_provider
        .reconcile_startup(true, None)
        .await
        .expect_err(
            "restarted provider must remain Degraded from persisted scorpiofs dirty marker",
        );
    assert!(
        matches!(rec_err, orion_worker::ScorpioError::Degraded { .. }),
        "expected Degraded on restart, got: {rec_err:?}"
    );

    release_create.notify_waiters();
    server.abort();
}

// ---------------------------------------------------------------------------
// Real orion-server + PG + RustFS SSE Last-Event-ID replay integration test
// ---------------------------------------------------------------------------

const TEST_ISSUER: &str = "https://orion.worker.test/issuer";
const TEST_AUDIENCE: &str = "orion.v1.server";

static REAL_SERVER_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static NEXT_TEST_ID: AtomicUsize = AtomicUsize::new(1);

fn unique(prefix: &str) -> String {
    let n = NEXT_TEST_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("wk08{prefix}{n:04}{nanos}")
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let h = Sha256::digest(key);
        k[..32].copy_from_slice(&h);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut res = [0u8; 32];
    res.copy_from_slice(&out);
    res
}

async fn seed_readiness_sentinel(s3: &S3Connect) {
    let body: &[u8] = b"orion2 readiness\n";
    let payload_hash = hex::encode(Sha256::digest(body));
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let region = "us-east-1";
    let service = "s3";

    let endpoint = s3.endpoint().trim_end_matches('/');
    let host = endpoint
        .strip_prefix("http://")
        .or_else(|| endpoint.strip_prefix("https://"))
        .expect("endpoint scheme");
    let canonical_uri = format!("/{}/.readiness/sentinel", s3.bucket());
    let canonical_headers =
        format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request =
        format!("PUT\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", s3.secret()).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}",
        s3.access_key_id()
    );

    let client = reqwest::Client::new();
    let url = format!("{endpoint}{canonical_uri}");
    let resp = client
        .put(&url)
        .header("host", host)
        .header("x-amz-content-sha256", &payload_hash)
        .header("x-amz-date", &amz_date)
        .header("authorization", authorization)
        .body(body.to_vec())
        .send()
        .await
        .expect("put readiness sentinel");
    assert!(
        resp.status().is_success(),
        "failed to seed .readiness/sentinel: status={}",
        resp.status()
    );
}

struct SpawnedServer {
    child: Child,
    addr: SocketAddr,
    jwt_secret: String,
    _secrets_dir: tempfile::TempDir,
}

impl Drop for SpawnedServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn resolve_server_binary() -> PathBuf {
    if let Ok(explicit) = std::env::var("ORION_SERVER_BIN")
        && !explicit.trim().is_empty()
    {
        return PathBuf::from(explicit);
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root");
    let candidate = workspace_root.join("target/debug/orion-server");
    assert!(
        candidate.is_file(),
        "expected orion-server binary at {} (or set ORION_SERVER_BIN)",
        candidate.display()
    );
    candidate
}

async fn spawn_real_orion_server() -> SpawnedServer {
    let session = InfraSession::from_env().expect("InfraSession::from_env");
    let s3 = session.s3_connect().expect("s3_connect");
    seed_readiness_sentinel(&s3).await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind free port");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);

    let secrets_dir = tempfile::tempdir().expect("secrets dir");
    let db_file = secrets_dir.path().join("db_url");
    let jwt_file = secrets_dir.path().join("jwt_secret");
    let s3_key_file = secrets_dir.path().join("s3_key");
    let s3_sec_file = secrets_dir.path().join("s3_secret");

    let db_url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let jwt_secret = session.jwt_hmac_secret().to_owned();
    std::fs::write(&db_file, format!("{db_url}\n")).expect("write db url");
    std::fs::write(&jwt_file, format!("{jwt_secret}\n")).expect("write jwt secret");
    std::fs::write(&s3_key_file, format!("{}\n", s3.access_key_id())).expect("write s3 key");
    std::fs::write(&s3_sec_file, format!("{}\n", s3.secret())).expect("write s3 secret");

    let bin = resolve_server_binary();
    let child = Command::new(bin)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("ORION_LISTEN", addr.to_string())
        .env("ORION_S3_ENDPOINT", s3.endpoint())
        .env("ORION_S3_BUCKET", s3.bucket())
        .env("ORION_JWT_ISSUER", TEST_ISSUER)
        .env("ORION_JWT_AUDIENCE", TEST_AUDIENCE)
        .env("ORION_JWT_CURRENT_KEY_ID", "k1")
        .env("ORION_LOCK_KEY", unique("lock"))
        .env("ORION_DATABASE_URL_FILE", &db_file)
        .env("ORION_JWT_HMAC_SECRET_FILE", &jwt_file)
        .env("ORION_S3_ACCESS_KEY_ID_FILE", &s3_key_file)
        .env("ORION_S3_SECRET_ACCESS_KEY_FILE", &s3_sec_file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn orion-server");

    let client = reqwest::Client::new();
    let health_url = format!("http://{addr}/v1/health");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut healthy = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(resp) = client.get(&health_url).send().await
            && resp.status().is_success()
        {
            healthy = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        healthy,
        "orion-server did not become healthy at {health_url}"
    );

    SpawnedServer {
        child,
        addr,
        jwt_secret,
        _secrets_dir: secrets_dir,
    }
}

fn issue_jwt(secret: &str, sub: &str, env: &str, scope: &str, ttl_secs: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64;
    let claims = JwtClaims {
        iss: TEST_ISSUER.to_owned(),
        aud: vec![TEST_AUDIENCE.to_owned()],
        sub: sub.to_owned(),
        environment_id: env.to_owned(),
        scope: scope.to_owned(),
        exp: now + ttl_secs,
        nbf: now - 1,
        jti: unique("jti"),
    };
    encode_test_jwt(secret, &claims).expect("encode jwt")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSseFrame {
    id: Option<u64>,
    event: Option<String>,
    data: String,
}

fn parse_sse_frames(body: &str) -> Vec<ParsedSseFrame> {
    let normalized = body.replace("\r\n", "\n");
    let mut frames = Vec::new();
    for block in normalized.split("\n\n") {
        let trimmed = block.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut id = None;
        let mut event = None;
        let mut data_lines = Vec::new();
        for line in trimmed.lines() {
            if let Some(rest) = line.strip_prefix("id:") {
                id = rest.trim().parse::<u64>().ok();
            } else if let Some(rest) = line.strip_prefix("event:") {
                event = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim_start().to_owned());
            }
        }
        if id.is_some() || event.is_some() || !data_lines.is_empty() {
            frames.push(ParsedSseFrame {
                id,
                event,
                data: data_lines.join("\n"),
            });
        }
    }
    frames
}

/// Wraps [`FakeBuck2Executor`] so the real-server test can deterministically pause execution after
/// `pause_after_chunks` output chunks have been forwarded, perform live SSE streaming and
/// `Last-Event-ID` reconnection BEFORE `Complete`, and then resume to completion.
struct GatedFakeExecutor {
    inner: FakeBuck2Executor,
    pause_after_chunks: usize,
    paused_notify: Arc<Notify>,
    resume_notify: Arc<Notify>,
}

#[async_trait]
impl BuildExecutor for GatedFakeExecutor {
    async fn execute(
        &self,
        request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        let (inner_tx, mut inner_rx) = mpsc::channel(32);
        let pause_at = self.pause_after_chunks;
        let paused = Arc::clone(&self.paused_notify);
        let resume = Arc::clone(&self.resume_notify);
        let gate_forward = tokio::spawn(async move {
            let mut seen_chunks = 0usize;
            while let Some(ev) = inner_rx.recv().await {
                let is_chunk = matches!(ev, ExecutionEvent::OutputChunk(_));
                if event_tx.send(ev).await.is_err() {
                    break;
                }
                if is_chunk {
                    seen_chunks += 1;
                    if seen_chunks == pause_at {
                        paused.notify_waiters();
                        resume.notified().await;
                    }
                }
            }
        });

        let res = self.inner.execute(request, inner_tx, cancel).await;
        let _ = gate_forward.await;
        res
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn fake_buck2_real_server_sse_replay() {
    let _guard = REAL_SERVER_LOCK.lock().await;
    let server = spawn_real_orion_server().await;
    let client = reqwest::Client::new();

    let env = unique("envfake");
    let worker_id = unique("worker");
    let write_token = issue_jwt(&server.jwt_secret, "service01", &env, "task.write", 120);
    let read_token = issue_jwt(&server.jwt_secret, "service01", &env, "task.read", 120);
    let log_read_token = issue_jwt(&server.jwt_secret, "service01", &env, "log.read", 120);
    let worker_token = issue_jwt(&server.jwt_secret, &worker_id, &env, "runner.connect", 120);

    let tmp = tempfile::tempdir().expect("tempdir");
    let tok_file = tmp.path().join("worker.jwt");
    std::fs::write(&tok_file, format!("{worker_token}\n")).expect("write jwt");

    let work_root = tmp.path().join("work");
    let cache_root = tmp.path().join("cache");
    let scorpio_root = tmp.path().join("scorpio");
    let vars: BTreeMap<String, String> = [
        (
            "ORION_WORKER_SERVER_WS_URL",
            format!("ws://{}/v1/workers", server.addr),
        ),
        ("ORION_WORKER_ID", worker_id.clone()),
        ("ORION_WORKER_ENVIRONMENT_ID", env.clone()),
        ("ORION_WORKER_HOSTNAME", "worker-fake-host".to_owned()),
        ("ORION_WORKER_WORK_ROOT", work_root.display().to_string()),
        ("ORION_WORKER_CACHE_ROOT", cache_root.display().to_string()),
        (
            "ORION_WORKER_SCORPIO_STORE_ROOT",
            scorpio_root.display().to_string(),
        ),
        ("ORION_WORKER_WORKSPACE_BACKEND", "libra".to_owned()),
        ("ORION_WORKER_EXECUTOR", "fake".to_owned()),
        ("ORION_WORKER_JWT_FILE", tok_file.display().to_string()),
        ("ORION_JWT_ISSUER", TEST_ISSUER.to_owned()),
        ("ORION_JWT_AUDIENCE", TEST_AUDIENCE.to_owned()),
        ("ORION_WORKER_HEARTBEAT_INTERVAL_SECS", "1".to_owned()),
        ("ORION_WORKER_RENEWAL_MARGIN_SECS", "10".to_owned()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();

    let cfg = WorkerConfig::from_env_map(&vars).expect("worker config");
    assert_eq!(cfg.executor, ExecutorKind::Fake);

    let creds = CredentialProvider::from_config(&cfg).expect("creds");
    let ws_client = WsClient::from_config(&cfg, creds).expect("ws client");
    let managed = ws_client.start_managed_tagged(ReconnectBackoff::new(
        Duration::from_millis(50),
        Duration::from_millis(200),
    ));

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&cfg.work_root, &cfg.cache_root, cfg.workspace_backend)
            .expect("ws_mgr"),
    );
    let inner_executor = FakeBuck2Executor::from_worker_config(
        &cfg,
        FakeBuck2Config {
            step_delay: Duration::from_millis(10),
            chunks_per_target: 3,
            fail_target_suffix: Some(":fail".to_owned()),
        },
    )
    .expect("fake executor");
    let paused_notify = Arc::new(Notify::new());
    let resume_notify = Arc::new(Notify::new());
    let executor = Arc::new(GatedFakeExecutor {
        inner: inner_executor,
        pause_after_chunks: 2,
        paused_notify: Arc::clone(&paused_notify),
        resume_notify: Arc::clone(&resume_notify),
    });
    let runner = Arc::new(ExecutorTaskRunner::new(
        executor,
        WorkspaceBackendRunner::local(Arc::clone(&ws_mgr)),
        Duration::from_secs(cfg.limits.build_timeout_secs),
    ));

    let mut coord = TaskCoordinator::new(&worker_id, &env, runner as Arc<dyn TaskRunner>);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let coord_handle = tokio::spawn(async move {
        coord.run_managed(managed, shutdown_rx).await;
        coord
    });

    // Submit a 2-target task -> 2 * 3 = 6 deterministic log chunks + TargetStatus updates.
    let create_req = TaskCreateRequest {
        operation: Default::default(),
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        environment_id: env.clone(),
        targets: vec!["//smoke:ok".to_owned(), "//app:server".to_owned()],
        source: Some(sample_source()),
    };
    let create_resp = client
        .post(format!("http://{}/v1/tasks", server.addr))
        .bearer_auth(&write_token)
        .header("x-request-id", unique("req"))
        .header("idempotency-key", unique("idem"))
        .json(&create_req)
        .send()
        .await
        .expect("POST /v1/tasks");
    assert_eq!(create_resp.status(), 200);
    let created: TaskCreateResponse = create_resp.json().await.expect("create dto");

    // 1. Wait until the gated FakeBuck2Executor has emitted the first 2 chunks and paused
    //    BEFORE Complete, then open live SSE stream #1 and read sequences 1..=2 while running.
    tokio::time::timeout(OUTER_TEST_TIMEOUT, paused_notify.notified())
        .await
        .expect("executor should reach pause gate after chunk 2");

    let live_sse_resp = client
        .get(format!(
            "http://{}/v1/attempts/{}/logs",
            server.addr, created.attempt_id
        ))
        .bearer_auth(&log_read_token)
        .header("x-request-id", unique("req"))
        .send()
        .await
        .expect("GET live SSE #1");
    assert_eq!(live_sse_resp.status(), 200);
    let mut stream = live_sse_resp.bytes_stream();
    let mut live_buf = String::new();
    let mut first_two: Vec<(u64, String)> = Vec::new();
    let live_deadline = tokio::time::Instant::now() + OUTER_TEST_TIMEOUT;
    while first_two.len() < 2 {
        let remaining = live_deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for first 2 live SSE chunks; buf={live_buf:?}"
        );
        let chunk = tokio::time::timeout(remaining, stream.next())
            .await
            .expect("live SSE chunk timeout")
            .expect("live SSE stream ended early")
            .expect("live SSE bytes");
        live_buf.push_str(&String::from_utf8_lossy(&chunk));
        first_two = parse_sse_frames(&live_buf)
            .into_iter()
            .filter_map(|f| {
                let parsed: SseEvent = serde_json::from_str(&f.data).ok()?;
                match parsed {
                    SseEvent::LogChunk { sequence, data, .. } => Some((sequence, data)),
                    _ => None,
                }
            })
            .collect();
    }
    assert_eq!(
        first_two.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        vec![1, 2]
    );
    // Confirm the task is STILL running (Complete has NOT been sent yet) and disconnect stream #1.
    let mid_task: TaskGetResponse = client
        .get(format!(
            "http://{}/v1/tasks/{}",
            server.addr, created.task_id
        ))
        .bearer_auth(&read_token)
        .header("x-request-id", unique("req"))
        .send()
        .await
        .expect("GET mid task")
        .json()
        .await
        .expect("mid task dto");
    assert_eq!(
        mid_task.status, "running",
        "live SSE #1 must observe sequences 1..=2 BEFORE Complete"
    );
    drop(stream);

    // 2. Open live SSE stream #2 with `Last-Event-ID: 2` BEFORE releasing Complete, then release
    //    the executor gate so sequences 3..=6 and LogComplete arrive on the resumed live stream!
    let resumed_sse_resp = client
        .get(format!(
            "http://{}/v1/attempts/{}/logs",
            server.addr, created.attempt_id
        ))
        .bearer_auth(&log_read_token)
        .header("x-request-id", unique("req"))
        .header("last-event-id", "2")
        .send()
        .await
        .expect("GET resumed live SSE #2");
    assert_eq!(resumed_sse_resp.status(), 200);

    resume_notify.notify_waiters();

    let resumed_body = tokio::time::timeout(OUTER_TEST_TIMEOUT, resumed_sse_resp.text())
        .await
        .expect("resumed SSE stream should close after LogComplete")
        .expect("resumed SSE body");
    let resumed_frames = parse_sse_frames(&resumed_body);
    let resumed_outputs: Vec<(u64, String)> = resumed_frames
        .iter()
        .filter_map(|f| {
            let parsed: SseEvent = serde_json::from_str(&f.data).ok()?;
            match parsed {
                SseEvent::LogChunk { sequence, data, .. } => Some((sequence, data)),
                _ => None,
            }
        })
        .collect();
    assert_eq!(
        resumed_outputs.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        vec![3, 4, 5, 6],
        "live SSE Last-Event-ID=2 replay must deliver strictly sequences 3..=6 without duplicates; got={resumed_outputs:?}"
    );
    assert!(
        resumed_frames.iter().any(|f| matches!(
            serde_json::from_str::<SseEvent>(&f.data),
            Ok(SseEvent::LogComplete { .. })
        )),
        "resumed live SSE stream must terminate with LogComplete"
    );

    // 3. Wait for task to reach `"succeeded"` and verify persisted `TargetStatus` rows via HTTP.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let mut final_task = None;
    while tokio::time::Instant::now() < deadline {
        let resp = client
            .get(format!(
                "http://{}/v1/tasks/{}",
                server.addr, created.task_id
            ))
            .bearer_auth(&read_token)
            .header("x-request-id", unique("req"))
            .send()
            .await
            .expect("GET /v1/tasks/{id}");
        assert_eq!(resp.status(), 200);
        let dto: TaskGetResponse = resp.json().await.expect("get dto");
        if dto.status == "succeeded" {
            final_task = Some(dto);
            break;
        }
        assert_ne!(
            dto.status, "failed",
            "expected fake buck2 task to succeed, got failed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let final_task = final_task.expect("task did not reach succeeded within timeout");
    assert_eq!(final_task.attempt_id, created.attempt_id);

    let targets_resp = client
        .get(format!(
            "http://{}/v1/attempts/{}/targets",
            server.addr, created.attempt_id
        ))
        .bearer_auth(&read_token)
        .header("x-request-id", unique("req"))
        .send()
        .await
        .expect("GET /v1/attempts/{id}/targets");
    assert_eq!(targets_resp.status(), 200);
    let target_list: TargetStatusListResponse = targets_resp.json().await.expect("target list dto");
    let target_map: BTreeMap<String, String> = target_list
        .items
        .into_iter()
        .map(|item| (item.target_path, item.status))
        .collect();
    assert_eq!(
        target_map.get("//smoke:ok").map(String::as_str),
        Some("success"),
        "server must persist TargetStatus for //smoke:ok; got {target_map:?}"
    );
    assert_eq!(
        target_map.get("//app:server").map(String::as_str),
        Some("success"),
        "server must persist TargetStatus for //app:server; got {target_map:?}"
    );

    // 4. Confirm workspace attempt directory was cleanly removed and coordinator returns Idle.
    let attempt_dir = ws_mgr.attempts_root().join(&created.attempt_id);
    let clean_deadline = tokio::time::Instant::now() + OUTER_TEST_TIMEOUT;
    while attempt_dir.exists() && tokio::time::Instant::now() < clean_deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        !attempt_dir.exists(),
        "attempt workspace dir {} must be removed after completion",
        attempt_dir.display()
    );
    assert!(!ws_mgr.is_degraded());

    shutdown_tx.send_replace(true);
    let coord = coord_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
    let _ = AtomicBool::new(false);
}
