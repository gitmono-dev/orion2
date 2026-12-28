use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use chrono::Utc;
use orion_contracts::{
    JwtClaims, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, TaskCancelResponse, TaskCreateRequest,
    TaskCreateResponse, TaskGetResponse, TaskSourceRef, WsMessage,
};
use orion_test_support::{InfraSession, S3Connect, encode_test_jwt};
use orion_worker::{
    AbortReason, CleanupStatus, CoordinatorError, CoordinatorEvent, CoordinatorStateSnapshot,
    CredentialProvider, FrameSink, IncomingFrame, LeaseBoundEmitter, ReconnectBackoff,
    ServerErrorCode, TargetStatusUpdate, TaskAssignment, TaskCoordinator, TaskExecutionOutcome,
    TaskRunner, WorkerConfig, WsClient, WsError,
};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Notify, mpsc, watch};

// ---------------------------------------------------------------------------
// Mock FrameSink & TaskRunner helpers for deterministic non-ignored tests
// ---------------------------------------------------------------------------

struct MockSink {
    sent: Mutex<Vec<WsMessage>>,
    closed: AtomicBool,
    close_order: Option<Arc<Mutex<Vec<&'static str>>>>,
    notify: Notify,
}

impl MockSink {
    fn new(close_order: Option<Arc<Mutex<Vec<&'static str>>>>) -> Arc<Self> {
        Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
            close_order,
            notify: Notify::new(),
        })
    }

    async fn sent_messages(&self) -> Vec<WsMessage> {
        self.sent.lock().await.clone()
    }

    async fn wait_for_count(&self, min_count: usize) -> Vec<WsMessage> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = self.sent.lock().await.clone();
            if snapshot.len() >= min_count {
                return snapshot;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {min_count} mock messages; saw {}",
                snapshot.len()
            );
            let _ = tokio::time::timeout(Duration::from_millis(50), self.notify.notified()).await;
        }
    }
}

#[async_trait]
impl FrameSink for MockSink {
    async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(WsError::FencedForRenewal);
        }
        msg.validate().map_err(|_| WsError::Protocol("invalid"))?;
        self.sent.lock().await.push(msg);
        self.notify.notify_one();
        Ok(())
    }

    fn close_session(&self) {
        if !self.closed.swap(true, Ordering::AcqRel)
            && let Some(order) = &self.close_order
            && let Ok(mut guard) = order.try_lock()
        {
            guard.push("close_ws");
        }
    }

    fn is_fenced(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

fn sample_task(
    worker_id: &str,
    environment_id: &str,
    task_id: &str,
    attempt_id: &str,
    lease_id: &str,
) -> WsMessage {
    WsMessage::Task {
        operation: Default::default(),
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: worker_id.to_owned(),
        environment_id: environment_id.to_owned(),
        task_id: task_id.to_owned(),
        attempt_id: attempt_id.to_owned(),
        lease_id: lease_id.to_owned(),
        targets: vec!["//app:server".to_owned()],
        source: Some(TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            cl_link: Some("cl01".to_owned()),
            ref_name: Some("refs/heads/main".to_owned()),
            head_revision: Some(1),
        }),
    }
}

struct GateRunner {
    started: Notify,
    release_run: Notify,
    cleanup_started: Notify,
    release_cleanup: Option<Arc<Notify>>,
    cleanup_status: Mutex<CleanupStatus>,
    abort_reasons: Mutex<Vec<Option<AbortReason>>>,
    post_abort_emit_fenced: AtomicBool,
    order_log: Option<Arc<Mutex<Vec<&'static str>>>>,
    emit_output_on_start: bool,
    emit_target_on_finish: bool,
}

impl GateRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: Notify::new(),
            release_run: Notify::new(),
            cleanup_started: Notify::new(),
            release_cleanup: None,
            cleanup_status: Mutex::new(CleanupStatus::Clean),
            abort_reasons: Mutex::new(Vec::new()),
            post_abort_emit_fenced: AtomicBool::new(false),
            order_log: None,
            emit_output_on_start: true,
            emit_target_on_finish: false,
        })
    }
}

#[async_trait]
impl TaskRunner for GateRunner {
    async fn run(
        &self,
        _assignment: TaskAssignment,
        emitter: LeaseBoundEmitter,
        mut cancel_rx: watch::Receiver<Option<AbortReason>>,
    ) -> TaskExecutionOutcome {
        if self.emit_output_on_start {
            let _ = emitter.emit_output("chunk-1\n".to_owned()).await;
        }
        self.started.notify_one();

        tokio::select! {
            biased;
            _ = async {
                let _ = cancel_rx.wait_for(|r| r.is_some()).await;
            } => {
                // Attempt to emit output and target_status after abort: both MUST be fenced!
                let out_res = emitter.emit_output("late-after-abort\n".to_owned()).await;
                let tgt_res = emitter
                    .emit_target_status(TargetStatusUpdate {
                        target_path: "//app:server".to_owned(),
                        target_package: "app".to_owned(),
                        target_name: "server".to_owned(),
                        target_configuration: "cfg".to_owned(),
                        category: "build".to_owned(),
                        identifier: "late".to_owned(),
                        action: "compile".to_owned(),
                        status: "success".to_owned(),
                    })
                    .await;
                if matches!(out_res, Err(CoordinatorError::Fenced))
                    && matches!(tgt_res, Err(CoordinatorError::Fenced))
                {
                    self.post_abort_emit_fenced.store(true, Ordering::Release);
                }
                TaskExecutionOutcome {
                    success: false,
                    exit_code: None,
                }
            }
            _ = self.release_run.notified() => {
                let _ = emitter.emit_output("chunk-2\n".to_owned()).await;
                if self.emit_target_on_finish {
                    let _ = emitter
                        .emit_target_status(TargetStatusUpdate {
                            target_path: "//app:server".to_owned(),
                            target_package: "app".to_owned(),
                            target_name: "server".to_owned(),
                            target_configuration: "cfg".to_owned(),
                            category: "build".to_owned(),
                            identifier: "id-1".to_owned(),
                            action: "compile".to_owned(),
                            status: "success".to_owned(),
                        })
                        .await;
                }
                TaskExecutionOutcome {
                    success: true,
                    exit_code: Some(0),
                }
            }
        }
    }

    async fn cleanup(
        &self,
        _assignment: &TaskAssignment,
        abort_reason: Option<AbortReason>,
    ) -> CleanupStatus {
        if let Some(order) = &self.order_log {
            order.lock().await.push("cleanup_start");
        }
        self.abort_reasons.lock().await.push(abort_reason);
        self.cleanup_started.notify_one();
        if let Some(gate) = &self.release_cleanup {
            gate.notified().await;
        }
        if let Some(order) = &self.order_log {
            order.lock().await.push("cleanup_end");
        }
        self.cleanup_status.lock().await.clone()
    }
}

// ---------------------------------------------------------------------------
// 7 Non-ignored deterministic unit / mock lifecycle tests (WK-04 VER #1 & #2)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cancel_and_stale_lease_drop_old_frames() {
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink1 = MockSink::new(None);

    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink1) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");

    // 1. Start task-1 with lease-1.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-1"),
    ))))
    .await
    .expect("send task-1");
    runner.started.notified().await;

    // 2. Non-matching Cancel (wrong lease_id) MUST be ignored; task-1 keeps running.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        WsMessage::Cancel {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: "worker-01".to_owned(),
            task_id: "task-1".to_owned(),
            attempt_id: "att-1".to_owned(),
            lease_id: "lease-other".to_owned(),
        },
    ))))
    .await
    .expect("send mismatched cancel");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(runner.abort_reasons.lock().await.is_empty());

    // 3. Matching Cancel (lease-1) MUST abort immediately, fence post-abort emissions, and NOT send Complete.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        WsMessage::Cancel {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: "worker-01".to_owned(),
            task_id: "task-1".to_owned(),
            attempt_id: "att-1".to_owned(),
            lease_id: "lease-1".to_owned(),
        },
    ))))
    .await
    .expect("send matching cancel");
    runner.cleanup_started.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert!(runner.post_abort_emit_fenced.load(Ordering::Acquire));
    assert_eq!(
        *runner.abort_reasons.lock().await,
        vec![Some(AbortReason::Cancelled)]
    );
    let sent1 = sink1.sent_messages().await;
    assert!(
        !sent1
            .iter()
            .any(|m| matches!(m, WsMessage::Complete { .. })),
        "cancelled attempt must NOT emit Complete: {sent1:?}"
    );
    assert!(
        !sent1.iter().any(
            |m| matches!(m, WsMessage::Output { chunk, .. } if chunk.contains("late-after-abort"))
        ),
        "post-cancel output must be dropped"
    );

    // 4. Start task-2 with lease-2, then send plaintext `stale_lease`: aborts immediately, drops old frames,
    // and reconnect does not replay old lease-2 frames.
    runner
        .post_abort_emit_fenced
        .store(false, Ordering::Release);
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-2", "att-2", "lease-2"),
    ))))
    .await
    .expect("send task-2");
    runner.started.notified().await;

    tx.send(CoordinatorEvent::Frame(IncomingFrame::ServerError(
        ServerErrorCode::StaleLease,
    )))
    .await
    .expect("send stale_lease");
    runner.cleanup_started.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert!(runner.post_abort_emit_fenced.load(Ordering::Acquire));
    assert_eq!(
        *runner.abort_reasons.lock().await,
        vec![Some(AbortReason::Cancelled), Some(AbortReason::StaleLease)]
    );

    let sink2 = MockSink::new(None);
    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink2) as Arc<dyn FrameSink>,
    })
    .await
    .expect("reconnect sink2");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        sink2.sent_messages().await.is_empty(),
        "reconnected session must never receive stale frames from lease-2"
    );

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
async fn task_admission_checks_identity_busy_and_degraded() {
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink = MockSink::new(None);

    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");

    // 1. Wrong worker_id -> Ack(accepted=false)
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-other", "env-01", "task-bad-w", "att-bw", "lease-bw"),
    ))))
    .await
    .expect("bad worker");
    // 2. Wrong environment_id -> Ack(accepted=false)
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-other", "task-bad-e", "att-be", "lease-be"),
    ))))
    .await
    .expect("bad env");
    let msgs = sink.wait_for_count(2).await;
    assert!(matches!(
        &msgs[0],
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-bw"
    ));
    assert!(matches!(
        &msgs[1],
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-be"
    ));

    // 3. Valid task while Idle -> Ack(accepted=true); exact duplicate redelivery of the same
    // active lease (as `orion-server` sends on Heartbeat) is ignored without NACK;
    // a DIFFERENT task while Busy -> Ack(accepted=false).
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-1"),
    ))))
    .await
    .expect("task-1");
    runner.started.notified().await;

    // Exact duplicate redelivery of the running lease must NOT emit Ack(accepted=false).
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-1"),
    ))))
    .await
    .expect("duplicate task-1");

    // Mutated payload with same lease_id (different targets) must NOT be silently dropped;
    // it MUST be explicitly rejected with Ack(accepted=false).
    let mut mutated_task_1 = sample_task("worker-01", "env-01", "task-1", "att-1", "lease-1");
    if let WsMessage::Task { targets, .. } = &mut mutated_task_1 {
        *targets = vec!["//app:mutated".to_owned()];
    }
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        mutated_task_1,
    ))))
    .await
    .expect("mutated task-1");

    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-2", "att-2", "lease-2"),
    ))))
    .await
    .expect("task-2 while busy");
    let msgs = sink.wait_for_count(6).await;
    assert!(msgs.iter().any(|m| matches!(
        m,
        WsMessage::Ack { lease_id, accepted: true, .. } if lease_id == "lease-1"
    )));
    assert_eq!(
        msgs.iter()
            .filter(|m| matches!(
                m,
                WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-1"
            ))
            .count(),
        1,
        "only the mutated payload for lease-1 should be rejected; exact duplicate is ignored"
    );
    assert!(msgs.iter().any(|m| matches!(
        m,
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-2"
    )));

    // 4. Mark cleanup failure -> transitions to Degraded; task-3 gets Ack(accepted=false).
    *runner.cleanup_status.lock().await = CleanupStatus::FailedDegraded {
        reason: "disk cleanup failed".to_owned(),
    };
    runner.release_run.notify_one();
    runner.cleanup_started.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-3", "att-3", "lease-3"),
    ))))
    .await
    .expect("task-3 while degraded");
    let msgs = sink.wait_for_count(9).await;
    assert!(msgs.iter().any(|m| matches!(
        m,
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-3"
    )));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert!(coord.is_degraded());
}

#[tokio::test]
async fn emitter_enforces_monotonic_sequence_non_empty_chunk_and_lease_binding() {
    let sink = MockSink::new(None);
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-01".to_owned(),
        environment_id: "env-01".to_owned(),
        task_id: "task-01".to_owned(),
        attempt_id: "att-01".to_owned(),
        lease_id: "lease-01".to_owned(),
        targets: vec!["//app:server".to_owned()],
        source: None,
    };
    let emitter = LeaseBoundEmitter::new(
        &assignment,
        Arc::clone(&sink) as Arc<dyn FrameSink>,
        Arc::new(AtomicBool::new(false)),
    );

    assert_eq!(
        emitter.emit_output(String::new()).await,
        Err(CoordinatorError::EmptyChunk)
    );
    assert_eq!(
        emitter
            .emit_output_with_sequence(0, "zero".to_owned())
            .await,
        Err(CoordinatorError::NonMonotonicSequence {
            expected: 1,
            actual: 0
        })
    );
    assert_eq!(
        emitter
            .emit_output_with_sequence(2, "skip".to_owned())
            .await,
        Err(CoordinatorError::NonMonotonicSequence {
            expected: 1,
            actual: 2
        })
    );

    assert_eq!(emitter.emit_output("line-1\n".to_owned()).await, Ok(1));
    assert_eq!(
        emitter.emit_output_with_sequence(1, "dup".to_owned()).await,
        Err(CoordinatorError::NonMonotonicSequence {
            expected: 2,
            actual: 1
        })
    );
    assert_eq!(
        emitter
            .emit_output_with_sequence(2, "line-2\n".to_owned())
            .await,
        Ok(())
    );
    emitter
        .emit_target_status(TargetStatusUpdate {
            target_path: "//app:server".to_owned(),
            target_package: "app".to_owned(),
            target_name: "server".to_owned(),
            target_configuration: "cfg".to_owned(),
            category: "build".to_owned(),
            identifier: "id-1".to_owned(),
            action: "compile".to_owned(),
            status: "running".to_owned(),
        })
        .await
        .expect("target status");

    let sent = sink.sent_messages().await;
    assert_eq!(sent.len(), 3);
    assert!(matches!(
        &sent[0],
        WsMessage::Output { lease_id, sequence: 1, chunk, .. } if lease_id == "lease-01" && chunk == "line-1\n"
    ));
    assert!(matches!(
        &sent[1],
        WsMessage::Output { lease_id, sequence: 2, chunk, .. } if lease_id == "lease-01" && chunk == "line-2\n"
    ));
    assert!(matches!(
        &sent[2],
        WsMessage::TargetStatus { lease_id, status, .. } if lease_id == "lease-01" && status == "running"
    ));
}

#[tokio::test]
async fn ws_disconnect_aborts_active_task_and_drops_old_frames_on_reconnect() {
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink1 = MockSink::new(None);

    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink1) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-1"),
    ))))
    .await
    .expect("task-1");
    runner.started.notified().await;

    tx.send(CoordinatorEvent::Disconnected {
        reason: "transport_error",
    })
    .await
    .expect("disconnect");
    runner.cleanup_started.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    assert!(runner.post_abort_emit_fenced.load(Ordering::Acquire));
    assert_eq!(
        *runner.abort_reasons.lock().await,
        vec![Some(AbortReason::Disconnected)]
    );

    // Reconnect and verify ZERO lease-1 frames leak onto sink2, while new task-2 succeeds.
    let sink2 = MockSink::new(None);
    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink2) as Arc<dyn FrameSink>,
    })
    .await
    .expect("reconnect");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-2", "att-2", "lease-2"),
    ))))
    .await
    .expect("task-2");
    runner.started.notified().await;
    runner.release_run.notify_one();

    let sent2 = sink2.wait_for_count(4).await;
    assert!(
        !sent2.iter().any(|m| match m {
            WsMessage::Ack { lease_id, .. }
            | WsMessage::Output { lease_id, .. }
            | WsMessage::TargetStatus { lease_id, .. }
            | WsMessage::Complete { lease_id, .. } => lease_id == "lease-1",
            _ => false,
        }),
        "old lease-1 frames leaked onto reconnected sink2: {sent2:?}"
    );
    assert!(sent2.iter().any(|m| matches!(
        m,
        WsMessage::Complete { lease_id, success: true, .. } if lease_id == "lease-2"
    )));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
async fn auth_expired_closes_old_ws_cleans_up_before_accepting_new_lease() {
    let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let cleanup_gate = Arc::new(Notify::new());
    let runner = Arc::new(GateRunner {
        started: Notify::new(),
        release_run: Notify::new(),
        cleanup_started: Notify::new(),
        release_cleanup: Some(Arc::clone(&cleanup_gate)),
        cleanup_status: Mutex::new(CleanupStatus::Clean),
        abort_reasons: Mutex::new(Vec::new()),
        post_abort_emit_fenced: AtomicBool::new(false),
        order_log: Some(Arc::clone(&order)),
        emit_output_on_start: true,
        emit_target_on_finish: false,
    });

    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink1 = MockSink::new(Some(Arc::clone(&order)));

    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink1) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-1"),
    ))))
    .await
    .expect("task-1");
    runner.started.notified().await;

    // Trigger AuthExpired while busy.
    tx.send(CoordinatorEvent::AuthExpired)
        .await
        .expect("auth expired");
    runner.cleanup_started.notified().await;

    // Old WS MUST already be closed BEFORE cleanup started!
    assert!(sink1.closed.load(Ordering::Acquire));
    {
        let log = order.lock().await;
        assert_eq!(&log[..2], &["close_ws", "cleanup_start"]);
    }

    // Reconnect and push task-early WHILE cleanup is still blocked: MUST be rejected (`accepted=false`).
    let sink2 = MockSink::new(None);
    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink2) as Arc<dyn FrameSink>,
    })
    .await
    .expect("reconnect sink2");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-early", "att-e", "lease-early"),
    ))))
    .await
    .expect("task-early during cleanup");
    let early_msgs = sink2.wait_for_count(1).await;
    assert!(matches!(
        &early_msgs[0],
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-early"
    ));

    // Release cleanup -> returns to Idle -> task-after is accepted (`accepted=true`) and completes!
    cleanup_gate.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;

    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-after", "att-a", "lease-after"),
    ))))
    .await
    .expect("task-after");
    runner.started.notified().await;
    runner.release_run.notify_one();

    let after_msgs = sink2.wait_for_count(5).await;
    assert!(after_msgs.iter().any(|m| matches!(
        m,
        WsMessage::Ack { lease_id, accepted: true, .. } if lease_id == "lease-after"
    )));
    assert!(after_msgs.iter().any(|m| matches!(
        m,
        WsMessage::Complete { lease_id, success: true, .. } if lease_id == "lease-after"
    )));

    // Release cleanup gate for task-after's normal-completion cleanup before shutting down.
    cleanup_gate.notify_one();
    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
async fn auth_expired_cleanup_failure_transitions_to_degraded_and_rejects_tasks() {
    let runner = GateRunner::new();
    *runner.cleanup_status.lock().await = CleanupStatus::FailedDegraded {
        reason: "unconfirmed stop on auth expiry".to_owned(),
    };
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink1 = MockSink::new(None);

    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink1) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-1"),
    ))))
    .await
    .expect("task-1");
    runner.started.notified().await;

    tx.send(CoordinatorEvent::AuthExpired)
        .await
        .expect("auth expired");
    runner.cleanup_started.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    let sink2 = MockSink::new(None);
    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink2) as Arc<dyn FrameSink>,
    })
    .await
    .expect("reconnect");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-2", "att-2", "lease-2"),
    ))))
    .await
    .expect("task-2");
    let msgs = sink2.wait_for_count(1).await;
    assert!(matches!(
        &msgs[0],
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-2"
    ));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert!(coord.is_degraded());
}

#[tokio::test]
async fn happy_path_task_ack_output_target_status_complete() {
    let runner = Arc::new(GateRunner {
        started: Notify::new(),
        release_run: Notify::new(),
        cleanup_started: Notify::new(),
        release_cleanup: None,
        cleanup_status: Mutex::new(CleanupStatus::Clean),
        abort_reasons: Mutex::new(Vec::new()),
        post_abort_emit_fenced: AtomicBool::new(false),
        order_log: None,
        emit_output_on_start: true,
        emit_target_on_finish: true,
    });
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink = MockSink::new(None);

    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-ok", "att-ok", "lease-ok"),
    ))))
    .await
    .expect("task");
    runner.started.notified().await;
    runner.release_run.notify_one();

    let sent = sink.wait_for_count(5).await;
    assert!(matches!(
        &sent[0],
        WsMessage::Ack { lease_id, accepted: true, .. } if lease_id == "lease-ok"
    ));
    assert!(matches!(
        &sent[1],
        WsMessage::Output { lease_id, sequence: 1, .. } if lease_id == "lease-ok"
    ));
    assert!(matches!(
        &sent[2],
        WsMessage::Output { lease_id, sequence: 2, .. } if lease_id == "lease-ok"
    ));
    assert!(matches!(
        &sent[3],
        WsMessage::TargetStatus { lease_id, status, .. } if lease_id == "lease-ok" && status == "success"
    ));
    assert!(matches!(
        &sent[4],
        WsMessage::Complete { lease_id, success: true, exit_code: Some(0), .. } if lease_id == "lease-ok"
    ));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
async fn aborted_lease_is_discarded_and_rejected_after_reconnect() {
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink1 = MockSink::new(None);
    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink1) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-aborted"),
    ))))
    .await
    .expect("task-1");
    runner.started.notified().await;

    // Supersede the connection directly (without prior Disconnected) to verify active lease abort
    // AND old-sink closure even if a disconnect event was dropped on queue saturation.
    let sink2 = MockSink::new(None);
    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink2) as Arc<dyn FrameSink>,
    })
    .await
    .expect("superseded connect");
    runner.cleanup_started.notified().await;
    assert!(sink1.closed.load(Ordering::Acquire));
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Replaying the aborted lease after reconnect MUST be rejected with Ack(accepted=false).
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-aborted"),
    ))))
    .await
    .expect("replay aborted lease");
    let msgs = sink2.wait_for_count(1).await;
    assert!(matches!(
        &msgs[0],
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-aborted"
    ));

    // A brand-new lease is accepted and completes cleanly.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-2", "att-2", "lease-fresh"),
    ))))
    .await
    .expect("fresh task");
    runner.started.notified().await;
    runner.release_run.notify_one();

    let msgs = sink2.wait_for_count(5).await;
    assert!(msgs.iter().any(|m| matches!(
        m,
        WsMessage::Complete { lease_id, success: true, .. } if lease_id == "lease-fresh"
    )));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

struct UncooperativeRunner {
    started: Notify,
    cleanup_reasons: Mutex<Vec<Option<AbortReason>>>,
    cleanup_done: Notify,
}

#[async_trait]
impl TaskRunner for UncooperativeRunner {
    async fn run(
        &self,
        _assignment: TaskAssignment,
        _emitter: LeaseBoundEmitter,
        _cancel_rx: watch::Receiver<Option<AbortReason>>,
    ) -> TaskExecutionOutcome {
        self.started.notify_one();
        // Deliberately ignore cancel_rx forever to prove TaskCoordinator forcibly aborts it.
        std::future::pending::<TaskExecutionOutcome>().await
    }

    async fn cleanup(
        &self,
        _assignment: &TaskAssignment,
        abort_reason: Option<AbortReason>,
    ) -> CleanupStatus {
        self.cleanup_reasons.lock().await.push(abort_reason);
        self.cleanup_done.notify_one();
        CleanupStatus::Clean
    }
}

#[tokio::test]
async fn uncooperative_runner_is_force_aborted_on_cancel_and_cleanup_runs() {
    let runner = Arc::new(UncooperativeRunner {
        started: Notify::new(),
        cleanup_reasons: Mutex::new(Vec::new()),
        cleanup_done: Notify::new(),
    });
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    )
    .with_abort_grace_period(Duration::from_millis(40));
    let (tx, rx) = mpsc::channel(32);
    let sink = MockSink::new(None);
    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-hang", "att-h", "lease-h"),
    ))))
    .await
    .expect("task-hang");
    runner.started.notified().await;

    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        WsMessage::Cancel {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: "worker-01".to_owned(),
            task_id: "task-hang".to_owned(),
            attempt_id: "att-h".to_owned(),
            lease_id: "lease-h".to_owned(),
        },
    ))))
    .await
    .expect("cancel");

    tokio::time::timeout(Duration::from_secs(2), runner.cleanup_done.notified())
        .await
        .expect("cleanup must run promptly after force-abort");
    assert_eq!(
        *runner.cleanup_reasons.lock().await,
        vec![Some(AbortReason::Cancelled)]
    );

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
    let sent = sink.sent_messages().await;
    assert!(!sent.iter().any(|m| matches!(m, WsMessage::Complete { .. })));
}

struct BlockingSink {
    entered_send: Notify,
    release_send: Notify,
    sent: Mutex<Vec<WsMessage>>,
}

#[async_trait]
impl FrameSink for BlockingSink {
    async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
        self.entered_send.notify_one();
        self.release_send.notified().await;
        self.sent.lock().await.push(msg);
        Ok(())
    }
}

#[tokio::test]
async fn blocked_outbound_send_is_fenced_immediately_on_abort() {
    let sink = Arc::new(BlockingSink {
        entered_send: Notify::new(),
        release_send: Notify::new(),
        sent: Mutex::new(Vec::new()),
    });
    let assignment = TaskAssignment {
        operation: Default::default(),
        worker_id: "worker-01".to_owned(),
        environment_id: "env-01".to_owned(),
        task_id: "task-blk".to_owned(),
        attempt_id: "att-blk".to_owned(),
        lease_id: "lease-blk".to_owned(),
        targets: vec!["//app:server".to_owned()],
        source: None,
    };
    let emitter = LeaseBoundEmitter::new(
        &assignment,
        Arc::clone(&sink) as Arc<dyn FrameSink>,
        Arc::new(AtomicBool::new(false)),
    );
    let emitter_bg = emitter.clone();
    let send_task =
        tokio::spawn(async move { emitter_bg.emit_output("blocked\n".to_owned()).await });

    sink.entered_send.notified().await;
    // Abort while `sink.send_message` is still blocked: emit_output MUST return Fenced immediately!
    emitter.abort();
    let res = tokio::time::timeout(Duration::from_secs(1), send_task)
        .await
        .expect("abort must unblock in-flight emit_output immediately")
        .expect("join");
    assert_eq!(res, Err(CoordinatorError::Fenced));
    assert!(sink.sent.lock().await.is_empty());
}

#[tokio::test]
async fn mutated_completed_assignment_is_rejected_after_returning_to_idle() {
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink = MockSink::new(None);
    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-done", "att-d", "lease-done"),
    ))))
    .await
    .expect("task-done");
    runner.started.notified().await;
    runner.release_run.notify_one();
    runner.cleanup_started.notified().await;
    let _ = sink.wait_for_count(4).await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    // 1. Exact duplicate heartbeat replay of just-completed assignment is silently ignored.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-done", "att-d", "lease-done"),
    ))))
    .await
    .expect("exact replay");

    // 2. Mutated payload with the same completed lease_id MUST be rejected with Ack(accepted=false).
    let mut mutated = sample_task("worker-01", "env-01", "task-done", "att-d", "lease-done");
    if let WsMessage::Task { targets, .. } = &mut mutated {
        *targets = vec!["//app:mutated-after-complete".to_owned()];
    }
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        mutated,
    ))))
    .await
    .expect("mutated completed replay");

    let msgs = sink.wait_for_count(5).await;
    assert!(matches!(
        msgs.last(),
        Some(WsMessage::Ack { lease_id, accepted: false, .. }) if lease_id == "lease-done"
    ));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
async fn blocked_ack_and_blocked_complete_do_not_stall_lifecycle_events() {
    // Part 1: Blocked Ack is interrupted immediately by Shutdown without waiting for sink.
    let blocking_sink = Arc::new(BlockingSink {
        entered_send: Notify::new(),
        release_send: Notify::new(),
        sent: Mutex::new(Vec::new()),
    });
    let runner1 = GateRunner::new();
    let mut coord1 = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner1) as Arc<dyn TaskRunner>,
    )
    .with_outbound_send_timeout(Duration::from_secs(30));
    let (tx1, rx1) = mpsc::channel(32);
    let h1 = tokio::spawn(async move {
        coord1.run_events(rx1).await;
        coord1
    });

    tx1.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&blocking_sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx1.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-blk-ack", "att-ba", "lease-ba"),
    ))))
    .await
    .expect("task");
    blocking_sink.entered_send.notified().await;

    // Shutdown arrives while Ack is blocked on a 30s timeout: must exit promptly (< 1s)!
    tx1.send(CoordinatorEvent::Shutdown)
        .await
        .expect("shutdown");
    let coord1 = tokio::time::timeout(Duration::from_secs(1), h1)
        .await
        .expect("blocked Ack must not stall Shutdown")
        .expect("join");
    assert_eq!(coord1.state_snapshot(), CoordinatorStateSnapshot::Idle);

    // Part 2: Blocked Complete does not stall Shutdown and still runs cleanup promptly.
    struct BlockOnlyCompleteSink {
        entered_complete: Notify,
        release_complete: Notify,
        sent: Mutex<Vec<WsMessage>>,
    }
    #[async_trait]
    impl FrameSink for BlockOnlyCompleteSink {
        async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
            if matches!(msg, WsMessage::Complete { .. }) {
                self.entered_complete.notify_one();
                self.release_complete.notified().await;
            }
            self.sent.lock().await.push(msg);
            Ok(())
        }
    }

    let complete_sink = Arc::new(BlockOnlyCompleteSink {
        entered_complete: Notify::new(),
        release_complete: Notify::new(),
        sent: Mutex::new(Vec::new()),
    });
    let runner2 = GateRunner::new();
    let mut coord2 = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner2) as Arc<dyn TaskRunner>,
    )
    .with_outbound_send_timeout(Duration::from_secs(30));
    let (tx2, rx2) = mpsc::channel(32);
    let h2 = tokio::spawn(async move {
        coord2.run_events(rx2).await;
        coord2
    });

    tx2.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&complete_sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx2.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-blk-cmp", "att-bc", "lease-bc"),
    ))))
    .await
    .expect("task");
    runner2.started.notified().await;
    runner2.release_run.notify_one();
    complete_sink.entered_complete.notified().await;

    // Shutdown interrupts the blocked Complete immediately and runs cleanup cleanly!
    tx2.send(CoordinatorEvent::Shutdown)
        .await
        .expect("shutdown");
    let coord2 = tokio::time::timeout(Duration::from_secs(1), h2)
        .await
        .expect("blocked Complete must not stall Shutdown")
        .expect("join");
    assert_eq!(coord2.state_snapshot(), CoordinatorStateSnapshot::Idle);
    assert_eq!(*runner2.abort_reasons.lock().await, vec![None]);
}

#[tokio::test]
async fn deferred_stale_lease_does_not_overtake_earlier_deferred_task_during_blocked_ack() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct BlockFirstAckSink {
        block_first: AtomicBool,
        entered_first: Notify,
        release_first: Notify,
        sent: Mutex<Vec<WsMessage>>,
    }
    #[async_trait]
    impl FrameSink for BlockFirstAckSink {
        async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
            if self.block_first.swap(false, Ordering::SeqCst) {
                self.entered_first.notify_one();
                self.release_first.notified().await;
            }
            self.sent.lock().await.push(msg);
            Ok(())
        }
    }

    let sink = Arc::new(BlockFirstAckSink {
        block_first: AtomicBool::new(true),
        entered_first: Notify::new(),
        release_first: Notify::new(),
        sent: Mutex::new(Vec::new()),
    });
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    )
    .with_outbound_send_timeout(Duration::from_secs(30));
    let (tx, rx) = mpsc::channel(32);
    let h = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");

    // 1. Task-1 blocks in Ack.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-1", "att-1", "lease-1"),
    ))))
    .await
    .expect("task-1");
    sink.entered_first.notified().await;

    // 2. While Task-1 Ack is blocked, Task-2 arrives followed by StaleLease, then Task-3 after it.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-2", "att-2", "lease-2"),
    ))))
    .await
    .expect("task-2");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::ServerError(
        ServerErrorCode::StaleLease,
    )))
    .await
    .expect("stale_lease");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-3", "att-3", "lease-3"),
    ))))
    .await
    .expect("task-3");

    // StaleLease interrupts Task-1 Ack, invalidates Task-2 (must NOT run without the StaleLease
    // that followed it), and then Task-3 (which arrived AFTER StaleLease) executes normally.
    tokio::time::timeout(Duration::from_secs(2), runner.started.notified())
        .await
        .expect("task-3 must start promptly");
    runner.release_run.notify_one();

    // Wait for Task-3 Complete, then shut down.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if sink
            .sent
            .lock()
            .await
            .iter()
            .any(|m| matches!(m, WsMessage::Complete { task_id, .. } if task_id == "task-3"))
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for task-3 Complete"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = tokio::time::timeout(Duration::from_secs(2), h)
        .await
        .expect("shutdown")
        .expect("join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);

    // Strictly ONLY task-3 was accepted and completed; neither task-1 nor task-2 could run past StaleLease.
    let sent = sink.sent.lock().await;
    let accepted_tasks: Vec<&str> = sent
        .iter()
        .filter_map(|m| match m {
            WsMessage::Ack {
                task_id,
                accepted: true,
                ..
            } => Some(task_id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        accepted_tasks,
        vec!["task-3"],
        "task-2 must never run without the StaleLease that followed it; sent={sent:?}"
    );
    assert_eq!(
        *runner.abort_reasons.lock().await,
        vec![None],
        "only task-3 should have executed and cleaned up"
    );
}

#[tokio::test]
async fn discarded_aborted_leases_never_evict_even_beyond_1024_aborts() {
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink = MockSink::new(None);
    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });
    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");

    // Abort 1030 distinct leases (all fast via StaleLease -> immediate abort & cleanup).
    for i in 0..1030usize {
        let lid = format!("lease-ev-{i}");
        let tid = format!("task-ev-{i}");
        let aid = format!("att-ev-{i}");
        loop {
            let before = sink.sent_messages().await.len();
            tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
                sample_task("worker-01", "env-01", &tid, &aid, &lid),
            ))))
            .await
            .expect("task");
            let msgs = sink.wait_for_count(before + 1).await;
            if matches!(
                msgs.get(before),
                Some(WsMessage::Ack { lease_id, accepted: true, .. }) if *lease_id == lid
            ) {
                break;
            }
            tokio::task::yield_now().await;
        }
        runner.started.notified().await;
        tx.send(CoordinatorEvent::Frame(IncomingFrame::ServerError(
            ServerErrorCode::StaleLease,
        )))
        .await
        .expect("stale");
        runner.cleanup_started.notified().await;
    }
    // Wait until the final cleanup returns coordinator to Idle.
    let mut settled = false;
    for _ in 0..50 {
        let before = sink.sent_messages().await.len();
        tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
            sample_task("worker-01", "env-01", "task-ev-0", "att-ev-0", "lease-ev-0"),
        ))))
        .await
        .expect("replay lease-ev-0");
        let msgs = sink.wait_for_count(before + 1).await;
        assert!(matches!(
            msgs.get(before),
            Some(WsMessage::Ack { lease_id, accepted: false, .. }) if lease_id == "lease-ev-0"
        ));
        // Prove coordinator is actually Idle (not still CleaningUp) by accepting a fresh lease!
        let before2 = sink.sent_messages().await.len();
        tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
            sample_task("worker-01", "env-01", "task-probe", "att-p", "lease-probe"),
        ))))
        .await
        .expect("probe fresh");
        let msgs2 = sink.wait_for_count(before2 + 1).await;
        if matches!(
            msgs2.get(before2),
            Some(WsMessage::Ack { lease_id, accepted: true, .. }) if lease_id == "lease-probe"
        ) {
            runner.started.notified().await;
            runner.release_run.notify_one();
            runner.cleanup_started.notified().await;
            settled = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(settled, "coordinator must accept fresh lease once Idle");
    // Re-check lease-ev-0 one more time while definitively Idle after probe completes.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let before = sink.sent_messages().await.len();
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-ev-0", "att-ev-0", "lease-ev-0"),
    ))))
    .await
    .expect("replay lease-ev-0 idle");
    let msgs = sink.wait_for_count(before + 1).await;
    assert!(matches!(
        msgs.get(before),
        Some(WsMessage::Ack { lease_id, accepted: false, .. }) if lease_id == "lease-ev-0"
    ));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
async fn failed_or_timed_out_complete_closes_session_and_rejects_replay() {
    struct FailCompleteSink {
        closed: AtomicBool,
        sent: Mutex<Vec<WsMessage>>,
    }
    #[async_trait]
    impl FrameSink for FailCompleteSink {
        async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
            if matches!(msg, WsMessage::Complete { .. }) {
                return Err(WsError::Closed);
            }
            self.sent.lock().await.push(msg);
            Ok(())
        }
        fn close_session(&self) {
            self.closed.store(true, Ordering::Release);
        }
    }

    let failing_sink = Arc::new(FailCompleteSink {
        closed: AtomicBool::new(false),
        sent: Mutex::new(Vec::new()),
    });
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(32);
    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&failing_sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-fc", "att-fc", "lease-fc"),
    ))))
    .await
    .expect("task");
    runner.started.notified().await;
    runner.release_run.notify_one();
    runner.cleanup_started.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Complete failed -> stalled session MUST be closed and cleanup receives Disconnected!
    assert!(failing_sink.closed.load(Ordering::Acquire));
    assert_eq!(
        *runner.abort_reasons.lock().await,
        vec![Some(AbortReason::Disconnected)]
    );

    // On a new connected sink, an exact replay of lease-fc MUST NOT be silently ignored
    // (because Complete was never delivered); it MUST be explicitly rejected with Ack(accepted=false)!
    let sink2 = MockSink::new(None);
    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink2) as Arc<dyn FrameSink>,
    })
    .await
    .expect("reconnect");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-fc", "att-fc", "lease-fc"),
    ))))
    .await
    .expect("replay failed-complete task");
    let msgs = sink2.wait_for_count(1).await;
    assert!(matches!(
        &msgs[0],
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-fc"
    ));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
async fn real_ws_close_session_closes_socket_and_flushed_send_verifies_write() {
    use futures_util::StreamExt;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (peer_closed_tx, peer_closed_rx) = tokio::sync::oneshot::channel::<bool>();
    let (received_tx, mut received_rx) = mpsc::unbounded_channel::<String>();

    let server_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut ws = accept_async(stream).await.expect("ws accept");
        let mut saw_close_or_eof = false;
        while let Some(frame) = ws.next().await {
            match frame {
                Ok(Message::Text(txt)) => {
                    let _ = received_tx.send(txt.to_string());
                }
                Ok(Message::Close(_)) | Err(_) => {
                    saw_close_or_eof = true;
                    break;
                }
                _ => {}
            }
        }
        if !saw_close_or_eof {
            saw_close_or_eof = true;
        }
        let _ = peer_closed_tx.send(saw_close_or_eof);
    });

    let tok_dir = tempfile::tempdir().expect("tok dir");
    let tok_file = tok_dir.path().join("worker.jwt");
    let token = issue_jwt(
        "0123456789abcdef0123456789abcdef",
        "worker-ws01",
        "env-ws01",
        "runner.connect",
        120,
    );
    std::fs::write(&tok_file, format!("{token}\n")).expect("write token");
    let cfg = worker_config_with_token_file(addr, "worker-ws01", "env-ws01", &tok_file, 10);
    let creds = CredentialProvider::from_config(&cfg).expect("creds");
    let client = WsClient::from_config(&cfg, creds).expect("ws client");

    let mut session = client.connect_once().await.expect("connect_once");
    // Drain Register frame on server side.
    let reg = tokio::time::timeout(Duration::from_secs(2), received_rx.recv())
        .await
        .expect("reg timeout")
        .expect("reg frame");
    assert!(reg.contains("\"type\":\"register\""));

    // 1. `send_message_flushed` confirms socket write on live connection.
    let complete_ok = WsMessage::Complete {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: "worker-ws01".to_owned(),
        task_id: "task-1".to_owned(),
        attempt_id: "att-1".to_owned(),
        lease_id: "lease-ok".to_owned(),
        success: true,
        exit_code: Some(0),
    };
    FrameSink::send_message_flushed(&session.outbound, complete_ok)
        .await
        .expect("flushed send must succeed on live socket");
    let got_cmp = tokio::time::timeout(Duration::from_secs(2), received_rx.recv())
        .await
        .expect("cmp timeout")
        .expect("cmp frame");
    assert!(got_cmp.contains("\"lease_id\":\"lease-ok\""));

    // 2. Fencing a lease rejects flushed send with FencedForRenewal.
    FrameSink::fence_lease(&session.outbound, "lease-fenced");
    let complete_fenced = WsMessage::Complete {
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        worker_id: "worker-ws01".to_owned(),
        task_id: "task-2".to_owned(),
        attempt_id: "att-2".to_owned(),
        lease_id: "lease-fenced".to_owned(),
        success: true,
        exit_code: Some(0),
    };
    let fence_res = FrameSink::send_message_flushed(&session.outbound, complete_fenced).await;
    assert!(matches!(fence_res, Err(WsError::FencedForRenewal)));

    // 3. `FrameSink::close_session` on real `WsOutboundHandle` actually closes the live socket!
    FrameSink::close_session(&session.outbound);
    tokio::time::timeout(Duration::from_secs(2), session.wait_closed())
        .await
        .expect("close_session must terminate run_ws_io_loop promptly");
    let peer_saw_close = tokio::time::timeout(Duration::from_secs(2), peer_closed_rx)
        .await
        .expect("peer close timeout")
        .expect("peer close channel");
    assert!(peer_saw_close, "peer must observe WebSocket close/EOF");
    server_task.await.expect("server join");
}

#[tokio::test]
async fn reconnect_during_cleanup_does_not_restore_completion_replay_cache() {
    let cleanup_gate = Arc::new(Notify::new());
    let runner = Arc::new(GateRunner {
        started: Notify::new(),
        release_run: Notify::new(),
        cleanup_started: Notify::new(),
        release_cleanup: Some(Arc::clone(&cleanup_gate)),
        cleanup_status: Mutex::new(CleanupStatus::Clean),
        abort_reasons: Mutex::new(Vec::new()),
        post_abort_emit_fenced: AtomicBool::new(false),
        order_log: None,
        emit_output_on_start: true,
        emit_target_on_finish: false,
    });
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (tx, rx) = mpsc::channel(64);
    let sink1 = MockSink::new(None);
    let loop_handle = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink1) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-rc", "att-rc", "lease-rc"),
    ))))
    .await
    .expect("task-rc");
    runner.started.notified().await;
    runner.release_run.notify_one();
    // Wait for Complete to flush and cleanup to start (held open on cleanup_gate).
    let _ = sink1.wait_for_count(4).await;
    runner.cleanup_started.notified().await;

    // Disconnect and reconnect on sink2 WHILE cleanup from session 1 is still running!
    tx.send(CoordinatorEvent::Disconnected {
        reason: "transport_error",
    })
    .await
    .expect("disconnect");
    let sink2 = MockSink::new(None);
    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&sink2) as Arc<dyn FrameSink>,
    })
    .await
    .expect("reconnect sink2");

    // Release cleanup from session 1: finish_cleanup MUST NOT restore last_completed_assignment
    // for session 2!
    cleanup_gate.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Exact replay of lease-rc on session 2 MUST be explicitly rejected with Ack(accepted=false).
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-rc", "att-rc", "lease-rc"),
    ))))
    .await
    .expect("replay lease-rc on sink2");
    let msgs = sink2.wait_for_count(1).await;
    assert!(matches!(
        &msgs[0],
        WsMessage::Ack { lease_id, accepted: false, .. } if lease_id == "lease-rc"
    ));

    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");
    let coord = loop_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
async fn run_managed_deduplicates_stale_lease_and_aborts_on_peer_disconnect() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let (completed_tx, completed_rx) = tokio::sync::oneshot::channel::<String>();
    let completed_tx = Arc::new(Mutex::new(Some(completed_tx)));
    let task2_ready = Arc::new(Notify::new());
    let task2_ready_srv = Arc::clone(&task2_ready);

    let server_task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut ws = accept_async(stream).await.expect("ws accept");
        // Wait for Register.
        let _ = ws.next().await;

        // 1. Send task-1, wait for Ack(accepted=true), then send a SINGLE `stale_lease`.
        let t1 = serde_json::to_string(&sample_task(
            "worker-rm01",
            "env-rm01",
            "task-rm1",
            "att-rm1",
            "lease-rm1",
        ))
        .expect("ser t1");
        ws.send(Message::Text(t1.into())).await.expect("send t1");
        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            if txt.contains("\"type\":\"ack\"") && txt.contains("\"lease-rm1\"") {
                break;
            }
        }
        ws.send(Message::Text("stale_lease".to_owned().into()))
            .await
            .expect("send stale_lease");

        // Wait until coordinator finishes cleaning up task-1, then send task-2 on the SAME socket.
        // If the duplicate queued `stale_lease` were forwarded, it would erroneously abort task-2!
        task2_ready_srv.notified().await;
        let t2 = serde_json::to_string(&sample_task(
            "worker-rm01",
            "env-rm01",
            "task-rm2",
            "att-rm2",
            "lease-rm2",
        ))
        .expect("ser t2");
        ws.send(Message::Text(t2.into())).await.expect("send t2");

        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            if txt.contains("\"type\":\"complete\"") && txt.contains("\"lease-rm2\"") {
                if let Some(tx) = completed_tx.lock().await.take() {
                    let _ = tx.send(txt.to_string());
                }
                break;
            }
        }

        // 2. Send task-3, wait for Ack, then abruptly drop the server socket to test disconnect abort.
        let t3 = serde_json::to_string(&sample_task(
            "worker-rm01",
            "env-rm01",
            "task-rm3",
            "att-rm3",
            "lease-rm3",
        ))
        .expect("ser t3");
        ws.send(Message::Text(t3.into())).await.expect("send t3");
        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            if txt.contains("\"type\":\"ack\"") && txt.contains("\"lease-rm3\"") {
                break;
            }
        }
        let _ = ws.close(None).await;
    });

    let tok_dir = tempfile::tempdir().expect("tok dir");
    let tok_file = tok_dir.path().join("worker.jwt");
    let token = issue_jwt(
        "0123456789abcdef0123456789abcdef",
        "worker-rm01",
        "env-rm01",
        "runner.connect",
        120,
    );
    std::fs::write(&tok_file, format!("{token}\n")).expect("write token");
    let cfg = worker_config_with_token_file(addr, "worker-rm01", "env-rm01", &tok_file, 10);
    let creds = CredentialProvider::from_config(&cfg).expect("creds");
    let client = WsClient::from_config(&cfg, creds).expect("ws client");
    let managed = client.start_managed_tagged(ReconnectBackoff::new(
        Duration::from_secs(5),
        Duration::from_secs(10),
    ));

    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-rm01",
        "env-rm01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    );
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let coord_handle = tokio::spawn(async move {
        coord.run_managed(managed, shutdown_rx).await;
        coord
    });

    // Task 1 starts -> aborted by StaleLease.
    runner.started.notified().await;
    runner.cleanup_started.notified().await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        *runner.abort_reasons.lock().await,
        vec![Some(AbortReason::StaleLease)]
    );

    // Task 2 starts -> must NOT be aborted by a duplicate StaleLease -> completes cleanly!
    task2_ready.notify_one();
    runner.started.notified().await;
    runner.release_run.notify_one();
    let cmp_json = tokio::time::timeout(Duration::from_secs(3), completed_rx)
        .await
        .expect("task-2 must complete without duplicate stale_lease abort")
        .expect("complete json");
    assert!(cmp_json.contains("\"success\":true"));
    runner.cleanup_started.notified().await;

    // Task 3 starts -> aborted immediately when server closes socket!
    runner.started.notified().await;
    tokio::time::timeout(Duration::from_secs(3), runner.cleanup_started.notified())
        .await
        .expect("task-3 must abort promptly on peer disconnect");
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        *runner.abort_reasons.lock().await,
        vec![
            Some(AbortReason::StaleLease),
            None,
            Some(AbortReason::Disconnected)
        ]
    );

    shutdown_tx.send_replace(true);
    let coord = coord_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
    server_task.await.expect("server join");
}

#[tokio::test]
async fn deferred_assignment_behind_blocked_ack_does_not_delay_shutdown() {
    let blocking_sink = Arc::new(BlockingSink {
        entered_send: Notify::new(),
        release_send: Notify::new(),
        sent: Mutex::new(Vec::new()),
    });
    let runner = GateRunner::new();
    let mut coord = TaskCoordinator::new(
        "worker-01",
        "env-01",
        Arc::clone(&runner) as Arc<dyn TaskRunner>,
    )
    .with_outbound_send_timeout(Duration::from_secs(30));
    let (tx, rx) = mpsc::channel(32);
    let h = tokio::spawn(async move {
        coord.run_events(rx).await;
        coord
    });

    tx.send(CoordinatorEvent::Connected {
        sink: Arc::clone(&blocking_sink) as Arc<dyn FrameSink>,
    })
    .await
    .expect("connected");
    // Task 1 blocks on Ack; Task 2 and Task 3 arrive behind it; THEN Shutdown arrives.
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-d1", "att-d1", "lease-d1"),
    ))))
    .await
    .expect("task 1");
    blocking_sink.entered_send.notified().await;

    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-d2", "att-d2", "lease-d2"),
    ))))
    .await
    .expect("task 2");
    tx.send(CoordinatorEvent::Frame(IncomingFrame::Message(Box::new(
        sample_task("worker-01", "env-01", "task-d3", "att-d3", "lease-d3"),
    ))))
    .await
    .expect("task 3");
    tx.send(CoordinatorEvent::Shutdown).await.expect("shutdown");

    // Shutdown MUST preempt deferred Task 2/3 immediately without waiting 30s!
    let coord = tokio::time::timeout(Duration::from_secs(1), h)
        .await
        .expect("deferred assignments must not delay Shutdown")
        .expect("join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

// ---------------------------------------------------------------------------
// Real `orion-server` + Postgres + RustFS ignored integration tests (WK-04 AC6)
// ---------------------------------------------------------------------------

static NEXT_TEST_ID: AtomicUsize = AtomicUsize::new(1);
static REAL_SERVER_LOCK: Mutex<()> = Mutex::const_new(());

const TEST_ISSUER: &str = "https://orion.worker.test/issuer";
const TEST_AUDIENCE: &str = "orion.v1.server";

fn unique(prefix: &str) -> String {
    let n = NEXT_TEST_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("wk04{prefix}{n:04}{nanos}")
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

fn resolve_server_binary() -> PathBuf {
    if let Ok(path) = std::env::var("ORION_SERVER_BIN") {
        let p = PathBuf::from(path);
        if p.is_file() {
            return p;
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_bin = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("target")
        .join("debug")
        .join("orion-server");
    if workspace_bin.is_file() {
        return workspace_bin;
    }
    panic!(
        "orion-server binary not found; set ORION_SERVER_BIN or run `cargo build -p orion-server --bin orion-server`"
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

async fn spawn_real_orion_server() -> SpawnedServer {
    let session = InfraSession::from_env().expect("test infra must be ready");
    let s3 = session.s3_connect().expect("s3 connect");
    seed_readiness_sentinel(&s3).await;

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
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

fn worker_config_with_token_file(
    addr: SocketAddr,
    worker_id: &str,
    env: &str,
    token_file: &std::path::Path,
    renewal_margin_secs: u64,
) -> WorkerConfig {
    let vars: std::collections::BTreeMap<String, String> = [
        (
            "ORION_WORKER_SERVER_WS_URL",
            format!("ws://{addr}/v1/workers"),
        ),
        ("ORION_WORKER_ID", worker_id.to_owned()),
        ("ORION_WORKER_ENVIRONMENT_ID", env.to_owned()),
        ("ORION_WORKER_HOSTNAME", "worker-host01".to_owned()),
        (
            "ORION_WORKER_JWT_FILE",
            token_file.to_string_lossy().into_owned(),
        ),
        ("ORION_JWT_ISSUER", TEST_ISSUER.to_owned()),
        ("ORION_JWT_AUDIENCE", TEST_AUDIENCE.to_owned()),
        ("ORION_WORKER_HEARTBEAT_INTERVAL_SECS", "1".to_owned()),
        (
            "ORION_WORKER_RENEWAL_MARGIN_SECS",
            renewal_margin_secs.to_string(),
        ),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    WorkerConfig::from_env_map(&vars).expect("worker config")
}

async fn create_task_http(
    client: &reqwest::Client,
    addr: SocketAddr,
    token: &str,
    env: &str,
    source: Option<TaskSourceRef>,
) -> TaskCreateResponse {
    let req = TaskCreateRequest {
        operation: Default::default(),
        namespace: ORION_V1_NAMESPACE.to_owned(),
        version: ORION_V1_SCHEMA_VERSION,
        environment_id: env.to_owned(),
        targets: vec!["//app:server".to_owned()],
        source,
    };
    let resp = client
        .post(format!("http://{addr}/v1/tasks"))
        .bearer_auth(token)
        .header("x-request-id", unique("req"))
        .header("idempotency-key", unique("idem"))
        .json(&req)
        .send()
        .await
        .expect("post task");
    assert_eq!(resp.status(), 200);
    resp.json::<TaskCreateResponse>().await.expect("create dto")
}

async fn get_task_http(
    client: &reqwest::Client,
    addr: SocketAddr,
    token: &str,
    task_id: &str,
) -> TaskGetResponse {
    let resp = client
        .get(format!("http://{addr}/v1/tasks/{task_id}"))
        .bearer_auth(token)
        .header("x-request-id", unique("req"))
        .send()
        .await
        .expect("get task");
    assert_eq!(resp.status(), 200);
    resp.json::<TaskGetResponse>().await.expect("get dto")
}

async fn wait_task_status(
    client: &reqwest::Client,
    addr: SocketAddr,
    read_token: &str,
    task_id: &str,
    expected: &str,
) -> TaskGetResponse {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let dto = get_task_http(client, addr, read_token, task_id).await;
        if dto.status == expected {
            return dto;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "task {task_id} stuck in '{}' waiting for '{expected}'",
            dto.status
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct RecordingRunner {
    seen_sources: Mutex<Vec<Option<TaskSourceRef>>>,
    started_tx: Option<mpsc::UnboundedSender<String>>,
    block_first_task: AtomicBool,
    emit_before_block: bool,
    abort_reasons: Mutex<Vec<Option<AbortReason>>>,
}

#[async_trait]
impl TaskRunner for RecordingRunner {
    async fn run(
        &self,
        assignment: TaskAssignment,
        emitter: LeaseBoundEmitter,
        mut cancel_rx: watch::Receiver<Option<AbortReason>>,
    ) -> TaskExecutionOutcome {
        self.seen_sources
            .lock()
            .await
            .push(assignment.source.clone());

        let will_block = self.block_first_task.swap(false, Ordering::AcqRel);
        if !will_block || self.emit_before_block {
            let _ = emitter
                .emit_output(format!("starting {}\n", assignment.task_id))
                .await;
            let _ = emitter
                .emit_target_status(TargetStatusUpdate {
                    target_path: "//app:server".to_owned(),
                    target_package: "app".to_owned(),
                    target_name: "server".to_owned(),
                    target_configuration: "cfg".to_owned(),
                    category: "build".to_owned(),
                    identifier: "compile-1".to_owned(),
                    action: "compile".to_owned(),
                    status: "running".to_owned(),
                })
                .await;
        }
        if let Some(tx) = &self.started_tx {
            let _ = tx.send(assignment.task_id.clone());
        }

        if will_block {
            let _ = cancel_rx.wait_for(|r| r.is_some()).await;
            return TaskExecutionOutcome {
                success: false,
                exit_code: None,
            };
        }

        let _ = emitter
            .emit_target_status(TargetStatusUpdate {
                target_path: "//app:server".to_owned(),
                target_package: "app".to_owned(),
                target_name: "server".to_owned(),
                target_configuration: "cfg".to_owned(),
                category: "build".to_owned(),
                identifier: "compile-1".to_owned(),
                action: "compile".to_owned(),
                status: "success".to_owned(),
            })
            .await;
        let _ = emitter.emit_output("build ok\n".to_owned()).await;
        TaskExecutionOutcome {
            success: true,
            exit_code: Some(0),
        }
    }

    async fn cleanup(
        &self,
        _assignment: &TaskAssignment,
        abort_reason: Option<AbortReason>,
    ) -> CleanupStatus {
        self.abort_reasons.lock().await.push(abort_reason);
        CleanupStatus::Clean
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn real_server_happy_path_task_lifecycle_and_source_delivery() {
    let _guard = REAL_SERVER_LOCK.lock().await;
    let server = spawn_real_orion_server().await;
    let client = reqwest::Client::new();

    let env = unique("envhappy");
    let worker_id = unique("worker");
    let write_token = issue_jwt(&server.jwt_secret, "service01", &env, "task.write", 120);
    let read_token = issue_jwt(&server.jwt_secret, "service01", &env, "task.read", 120);
    let worker_token = issue_jwt(&server.jwt_secret, &worker_id, &env, "runner.connect", 120);

    let tok_dir = tempfile::tempdir().expect("tok dir");
    let tok_file = tok_dir.path().join("worker.jwt");
    std::fs::write(&tok_file, format!("{worker_token}\n")).expect("write token");

    let cfg = worker_config_with_token_file(server.addr, &worker_id, &env, &tok_file, 10);
    let creds = CredentialProvider::from_config(&cfg).expect("creds");
    let ws_client = WsClient::from_config(&cfg, creds).expect("ws client");
    let managed = ws_client.start_managed_tagged(ReconnectBackoff::new(
        Duration::from_millis(50),
        Duration::from_millis(200),
    ));

    let runner = Arc::new(RecordingRunner {
        seen_sources: Mutex::new(Vec::new()),
        started_tx: None,
        block_first_task: AtomicBool::new(false),
        emit_before_block: true,
        abort_reasons: Mutex::new(Vec::new()),
    });
    let mut coord =
        TaskCoordinator::new(&worker_id, &env, Arc::clone(&runner) as Arc<dyn TaskRunner>);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let coord_handle = tokio::spawn(async move {
        coord.run_managed(managed, shutdown_rx).await;
        coord
    });

    let expected_source = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        cl_link: Some("cl-wk04".to_owned()),
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: Some(1),
    };
    let created = create_task_http(
        &client,
        server.addr,
        &write_token,
        &env,
        Some(expected_source.clone()),
    )
    .await;

    let fetched = wait_task_status(
        &client,
        server.addr,
        &read_token,
        &created.task_id,
        "succeeded",
    )
    .await;
    assert_eq!(fetched.source.as_ref(), Some(&expected_source));
    assert_eq!(
        *runner.seen_sources.lock().await,
        vec![Some(expected_source)]
    );
    assert_eq!(*runner.abort_reasons.lock().await, vec![None]);

    shutdown_tx.send_replace(true);
    let coord = coord_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn real_server_http_cancel_aborts_coordinator_without_complete() {
    let _guard = REAL_SERVER_LOCK.lock().await;
    let server = spawn_real_orion_server().await;
    let client = reqwest::Client::new();

    let env = unique("envcancel");
    let worker_id = unique("worker");
    let write_token = issue_jwt(&server.jwt_secret, "service01", &env, "task.write", 120);
    let read_token = issue_jwt(&server.jwt_secret, "service01", &env, "task.read", 120);
    let worker_token = issue_jwt(&server.jwt_secret, &worker_id, &env, "runner.connect", 120);

    let tok_dir = tempfile::tempdir().expect("tok dir");
    let tok_file = tok_dir.path().join("worker.jwt");
    std::fs::write(&tok_file, format!("{worker_token}\n")).expect("write token");

    let cfg = worker_config_with_token_file(server.addr, &worker_id, &env, &tok_file, 10);
    let creds = CredentialProvider::from_config(&cfg).expect("creds");
    let ws_client = WsClient::from_config(&cfg, creds).expect("ws client");
    let managed = ws_client.start_managed_tagged(ReconnectBackoff::new(
        Duration::from_millis(50),
        Duration::from_millis(200),
    ));

    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(RecordingRunner {
        seen_sources: Mutex::new(Vec::new()),
        started_tx: Some(started_tx),
        block_first_task: AtomicBool::new(true),
        emit_before_block: false,
        abort_reasons: Mutex::new(Vec::new()),
    });
    let mut coord =
        TaskCoordinator::new(&worker_id, &env, Arc::clone(&runner) as Arc<dyn TaskRunner>);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let coord_handle = tokio::spawn(async move {
        coord.run_managed(managed, shutdown_rx).await;
        coord
    });

    // Submit first task, wait for coordinator to start running it, then cancel via real HTTP API.
    let first = create_task_http(&client, server.addr, &write_token, &env, None).await;
    let started_id = tokio::time::timeout(Duration::from_secs(10), started_rx.recv())
        .await
        .expect("task start timeout")
        .expect("started task id");
    assert_eq!(started_id, first.task_id);
    wait_task_status(&client, server.addr, &read_token, &first.task_id, "running").await;

    let cancel_resp = client
        .post(format!(
            "http://{}/v1/tasks/{}/cancel",
            server.addr, first.task_id
        ))
        .bearer_auth(&write_token)
        .header("x-request-id", unique("req"))
        .send()
        .await
        .expect("post cancel");
    assert_eq!(cancel_resp.status(), 200);
    let cancel_dto = cancel_resp
        .json::<TaskCancelResponse>()
        .await
        .expect("cancel dto");
    assert_eq!(cancel_dto.status, "cancelled");

    // Wait for coordinator cleanup to record Cancelled abort reason.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if !runner.abort_reasons.lock().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(
        *runner.abort_reasons.lock().await,
        vec![Some(AbortReason::Cancelled)]
    );
    assert_eq!(
        get_task_http(&client, server.addr, &read_token, &first.task_id)
            .await
            .status,
        "cancelled"
    );

    // Worker recovers to Idle and completes a second task cleanly.
    let second = create_task_http(&client, server.addr, &write_token, &env, None).await;
    wait_task_status(
        &client,
        server.addr,
        &read_token,
        &second.task_id,
        "succeeded",
    )
    .await;

    shutdown_tx.send_replace(true);
    let coord = coord_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn real_server_auth_expired_reconnects_cleans_up_and_accepts_next_task() {
    let _guard = REAL_SERVER_LOCK.lock().await;
    let server = spawn_real_orion_server().await;
    let client = reqwest::Client::new();

    let env = unique("envauth");
    let worker_id = unique("worker");
    let write_token = issue_jwt(&server.jwt_secret, "service01", &env, "task.write", 120);
    let read_token = issue_jwt(&server.jwt_secret, "service01", &env, "task.read", 120);
    // Initial short-TTL token: exp = now + 4s, renewal_margin = 2s -> AuthExpired fires in ~2s!
    let short_token = issue_jwt(&server.jwt_secret, &worker_id, &env, "runner.connect", 4);

    let tok_dir = tempfile::tempdir().expect("tok dir");
    let tok_file = tok_dir.path().join("worker.jwt");
    std::fs::write(&tok_file, format!("{short_token}\n")).expect("write short token");

    let cfg = worker_config_with_token_file(server.addr, &worker_id, &env, &tok_file, 2);
    let creds = CredentialProvider::from_config(&cfg).expect("creds");
    let ws_client = WsClient::from_config(&cfg, creds).expect("ws client");
    let managed = ws_client.start_managed_tagged(ReconnectBackoff::new(
        Duration::from_millis(50),
        Duration::from_millis(200),
    ));

    let (started_tx, mut started_rx) = mpsc::unbounded_channel();
    let runner = Arc::new(RecordingRunner {
        seen_sources: Mutex::new(Vec::new()),
        started_tx: Some(started_tx),
        block_first_task: AtomicBool::new(true),
        emit_before_block: false,
        abort_reasons: Mutex::new(Vec::new()),
    });
    let mut coord =
        TaskCoordinator::new(&worker_id, &env, Arc::clone(&runner) as Arc<dyn TaskRunner>);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let coord_handle = tokio::spawn(async move {
        coord.run_managed(managed, shutdown_rx).await;
        coord
    });

    // Task 1 starts running with short-lived token.
    let first = create_task_http(&client, server.addr, &write_token, &env, None).await;
    let started_id = tokio::time::timeout(Duration::from_secs(10), started_rx.recv())
        .await
        .expect("task-1 start timeout")
        .expect("started task id");
    assert_eq!(started_id, first.task_id);

    // Keep the expired credential in place until cleanup is observed. A
    // replacement before the deadline renews the active session in place.
    // Wait for AuthExpired to abort task-1 and clean up.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        if !runner.abort_reasons.lock().await.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    {
        let reasons = runner.abort_reasons.lock().await;
        assert_eq!(
            *reasons,
            vec![Some(AbortReason::AuthExpired)],
            "expected AuthExpired cleanup and zero re-execution of aborted lease, saw {reasons:?}"
        );
    }
    assert_eq!(
        runner.seen_sources.lock().await.len(),
        1,
        "aborted task-1 lease must NOT be re-executed after reconnect"
    );

    // Only a new connection may now pick up the replacement credential.
    let fresh_token = issue_jwt(&server.jwt_secret, &worker_id, &env, "runner.connect", 120);
    let tmp_tok = tok_dir.path().join("worker.jwt.tmp");
    std::fs::write(&tmp_tok, format!("{fresh_token}\n")).expect("write fresh token");
    std::fs::rename(&tmp_tok, &tok_file).expect("atomic rename token");

    // Cancel task-1 via HTTP API to release its discarded lease on the server, then submit a
    // brand-new task-2 with a fresh lease and prove the reconnected worker completes it cleanly!
    let cancel_resp = client
        .post(format!(
            "http://{}/v1/tasks/{}/cancel",
            server.addr, first.task_id
        ))
        .bearer_auth(&write_token)
        .header("x-request-id", unique("req"))
        .send()
        .await
        .expect("cancel task-1 after auth expiry");
    assert_eq!(cancel_resp.status(), 200);

    let second = create_task_http(&client, server.addr, &write_token, &env, None).await;
    wait_task_status(
        &client,
        server.addr,
        &read_token,
        &second.task_id,
        "succeeded",
    )
    .await;
    assert_eq!(
        runner.seen_sources.lock().await.len(),
        2,
        "runner should have executed task-1 once and task-2 once"
    );

    shutdown_tx.send_replace(true);
    let coord = coord_handle.await.expect("coord join");
    assert_eq!(coord.state_snapshot(), CoordinatorStateSnapshot::Idle);
}
