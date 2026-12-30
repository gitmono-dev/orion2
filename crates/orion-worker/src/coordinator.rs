use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use orion_contracts::{ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, TaskSourceRef, WsMessage};
use thiserror::Error;
use tokio::sync::{Mutex, MutexGuard, mpsc, watch};
use tokio::task::JoinHandle;

use crate::config::WorkspaceBackend;
use crate::executor::{
    BuildExecutor, DEFAULT_EXEC_EVENT_CHANNEL_CAPACITY, ExecutionEvent, ExecutionRequest,
};
use crate::libra::CancellationToken;
use crate::scorpio::{ProvisionedScorpioWorkspace, ScorpioError, ScorpioWorkspaceProvider};
use crate::workspace::{AttemptWorkspace, WorkspaceError, WorkspaceManager, derive_attempt_iso};
use crate::ws::{
    IncomingFrame, ManagedWsEvent, ServerErrorCode, SessionTermination, TaggedManagedWsHandle,
    WsError, WsOutboundHandle,
};

pub const COORDINATOR_EVENT_CHANNEL_CAPACITY: usize = 256;
pub const DEFAULT_ABORT_GRACE_PERIOD: Duration = Duration::from_secs(5);
pub const DEFAULT_OUTBOUND_SEND_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum CoordinatorError {
    #[error("output chunk must not be empty")]
    EmptyChunk,
    #[error("output sequence must be strictly monotonic >= 1 (expected {expected}, got {actual})")]
    NonMonotonicSequence { expected: u64, actual: u64 },
    #[error("frame lease_id does not match active attempt lease")]
    LeaseMismatch,
    #[error("attempt emitter is fenced or aborted")]
    Fenced,
    #[error("outbound transport closed")]
    TransportClosed,
    #[error("invalid outbound frame: {0}")]
    InvalidFrame(&'static str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskAssignment {
    pub operation: orion_contracts::TaskOperation,
    pub worker_id: String,
    pub environment_id: String,
    pub task_id: String,
    pub attempt_id: String,
    pub lease_id: String,
    pub targets: Vec<String>,
    pub source: Option<TaskSourceRef>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetStatusUpdate {
    pub target_path: String,
    pub target_package: String,
    pub target_name: String,
    pub target_configuration: String,
    pub category: String,
    pub identifier: String,
    pub action: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskExecutionOutcome {
    pub success: bool,
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortReason {
    Cancelled,
    StaleLease,
    Disconnected,
    AuthExpired,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupStatus {
    Clean,
    FailedDegraded { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoordinatorStateSnapshot {
    Idle,
    Busy {
        task_id: String,
        attempt_id: String,
        lease_id: String,
    },
    CleaningUp {
        task_id: String,
        attempt_id: String,
        lease_id: String,
    },
    Degraded {
        reason: String,
    },
}

/// Abstract outbound WS frame sink implemented by `WsOutboundHandle` and in-memory test harnesses.
#[async_trait]
pub trait FrameSink: Send + Sync {
    async fn send_message(&self, msg: WsMessage) -> Result<(), WsError>;

    /// Sends a frame and waits until the underlying transport confirms the frame has been
    /// written/flushed to the socket (defaults to `send_message` for in-memory mock sinks).
    async fn send_message_flushed(&self, msg: WsMessage) -> Result<(), WsError> {
        self.send_message(msg).await
    }

    /// Marks and closes the underlying session so the live WebSocket I/O loop shuts down and
    /// reconnect/recovery proceeds promptly.
    fn close_session(&self) {}

    /// Permanently fences an aborted/discarded `lease_id` on this sink so frames already queued
    /// for transmission are dropped before hitting the wire.
    fn fence_lease(&self, _lease_id: &str) {}

    fn is_fenced(&self) -> bool {
        false
    }
}

#[async_trait]
impl FrameSink for WsOutboundHandle {
    async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
        WsOutboundHandle::send_message(self, msg).await
    }

    async fn send_message_flushed(&self, msg: WsMessage) -> Result<(), WsError> {
        WsOutboundHandle::send_message_flushed(self, msg).await
    }

    fn close_session(&self) {
        WsOutboundHandle::close_session(self);
    }

    fn fence_lease(&self, lease_id: &str) {
        WsOutboundHandle::fence_lease(self, lease_id);
    }

    fn is_fenced(&self) -> bool {
        WsOutboundHandle::is_fenced(self)
    }
}

async fn wait_watch_true(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

/// Lease-bound frame emitter shared with the active `TaskRunner`.
/// Enforces strict monotonic `sequence >= 1`, rejects empty chunks, binds every business frame to
/// the active `lease_id`, serializes outbound frames with completion via a single lock, and
/// immediately cancels/rejects in-flight and future emissions once aborted or fenced.
#[derive(Clone)]
pub struct LeaseBoundEmitter {
    worker_id: String,
    task_id: String,
    attempt_id: String,
    lease_id: String,
    sink: Arc<dyn FrameSink>,
    aborted: Arc<AtomicBool>,
    abort_tx: Arc<watch::Sender<bool>>,
    send_state: Arc<Mutex<u64>>,
}

impl LeaseBoundEmitter {
    pub fn new(
        assignment: &TaskAssignment,
        sink: Arc<dyn FrameSink>,
        aborted: Arc<AtomicBool>,
    ) -> Self {
        let initial = aborted.load(Ordering::Acquire);
        let (abort_tx, _rx) = watch::channel(initial);
        Self {
            worker_id: assignment.worker_id.clone(),
            task_id: assignment.task_id.clone(),
            attempt_id: assignment.attempt_id.clone(),
            lease_id: assignment.lease_id.clone(),
            sink,
            aborted,
            abort_tx: Arc::new(abort_tx),
            send_state: Arc::new(Mutex::new(1)),
        }
    }

    pub fn lease_id(&self) -> &str {
        &self.lease_id
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire) || self.sink.is_fenced()
    }

    pub fn abort(&self) {
        self.aborted.store(true, Ordering::Release);
        self.abort_tx.send_replace(true);
    }

    async fn lock_send_barrier(&self) -> MutexGuard<'_, u64> {
        self.send_state.lock().await
    }

    /// Allocates the next strictly monotonic sequence (`>= 1`) and sends `WsMessage::Output`.
    pub async fn emit_output(&self, chunk: String) -> Result<u64, CoordinatorError> {
        if chunk.is_empty() {
            return Err(CoordinatorError::EmptyChunk);
        }
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        let mut abort_rx = self.abort_tx.subscribe();
        let mut seq_guard = tokio::select! {
            biased;
            _ = wait_watch_true(&mut abort_rx) => return Err(CoordinatorError::Fenced),
            guard = self.send_state.lock() => guard,
        };
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        let seq = *seq_guard;
        let msg = WsMessage::Output {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: self.worker_id.clone(),
            task_id: self.task_id.clone(),
            attempt_id: self.attempt_id.clone(),
            lease_id: self.lease_id.clone(),
            sequence: seq,
            chunk,
        };
        msg.validate()
            .map_err(|_| CoordinatorError::InvalidFrame("output frame validation failed"))?;
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        tokio::select! {
            biased;
            _ = wait_watch_true(&mut abort_rx) => return Err(CoordinatorError::Fenced),
            res = self.sink.send_message(msg) => res.map_err(map_ws_err)?,
        }
        *seq_guard = seq.saturating_add(1);
        Ok(seq)
    }

    /// Sends `WsMessage::Output` with an explicit caller-provided sequence, enforcing strict
    /// monotonicity (`sequence == expected >= 1`) and non-empty `chunk`.
    pub async fn emit_output_with_sequence(
        &self,
        sequence: u64,
        chunk: String,
    ) -> Result<(), CoordinatorError> {
        if chunk.is_empty() {
            return Err(CoordinatorError::EmptyChunk);
        }
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        let mut abort_rx = self.abort_tx.subscribe();
        let mut seq_guard = tokio::select! {
            biased;
            _ = wait_watch_true(&mut abort_rx) => return Err(CoordinatorError::Fenced),
            guard = self.send_state.lock() => guard,
        };
        let expected = *seq_guard;
        if sequence == 0 || sequence != expected {
            return Err(CoordinatorError::NonMonotonicSequence {
                expected,
                actual: sequence,
            });
        }
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        let msg = WsMessage::Output {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: self.worker_id.clone(),
            task_id: self.task_id.clone(),
            attempt_id: self.attempt_id.clone(),
            lease_id: self.lease_id.clone(),
            sequence,
            chunk,
        };
        msg.validate()
            .map_err(|_| CoordinatorError::InvalidFrame("output frame validation failed"))?;
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        tokio::select! {
            biased;
            _ = wait_watch_true(&mut abort_rx) => return Err(CoordinatorError::Fenced),
            res = self.sink.send_message(msg) => res.map_err(map_ws_err)?,
        }
        *seq_guard = sequence.saturating_add(1);
        Ok(())
    }

    /// Sends `WsMessage::TargetStatus` locked to the active `lease_id`.
    pub async fn emit_target_status(
        &self,
        update: TargetStatusUpdate,
    ) -> Result<(), CoordinatorError> {
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        let mut abort_rx = self.abort_tx.subscribe();
        let _seq_guard = tokio::select! {
            biased;
            _ = wait_watch_true(&mut abort_rx) => return Err(CoordinatorError::Fenced),
            guard = self.send_state.lock() => guard,
        };
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        let msg = WsMessage::TargetStatus {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: self.worker_id.clone(),
            task_id: self.task_id.clone(),
            attempt_id: self.attempt_id.clone(),
            lease_id: self.lease_id.clone(),
            target_path: update.target_path,
            target_package: update.target_package,
            target_name: update.target_name,
            target_configuration: update.target_configuration,
            category: update.category,
            identifier: update.identifier,
            action: update.action,
            status: update.status,
        };
        msg.validate()
            .map_err(|_| CoordinatorError::InvalidFrame("target_status frame validation failed"))?;
        if self.is_aborted() {
            return Err(CoordinatorError::Fenced);
        }
        tokio::select! {
            biased;
            _ = wait_watch_true(&mut abort_rx) => Err(CoordinatorError::Fenced),
            res = self.sink.send_message(msg) => res.map_err(map_ws_err),
        }
    }
}

fn map_ws_err(err: WsError) -> CoordinatorError {
    match err {
        WsError::FencedForRenewal => CoordinatorError::Fenced,
        WsError::Protocol(msg) => CoordinatorError::InvalidFrame(msg),
        _ => CoordinatorError::TransportClosed,
    }
}

#[async_trait]
pub trait TaskRunner: Send + Sync {
    async fn run(
        &self,
        assignment: TaskAssignment,
        emitter: LeaseBoundEmitter,
        cancel_rx: watch::Receiver<Option<AbortReason>>,
    ) -> TaskExecutionOutcome;

    async fn cleanup(
        &self,
        assignment: &TaskAssignment,
        abort_reason: Option<AbortReason>,
    ) -> CleanupStatus;
}

pub enum CoordinatorEvent {
    Connected { sink: Arc<dyn FrameSink> },
    Frame(IncomingFrame),
    AuthExpired,
    Disconnected { reason: &'static str },
    Shutdown,
}

struct RunningTask {
    assignment: TaskAssignment,
    sink: Arc<dyn FrameSink>,
    emitter: LeaseBoundEmitter,
    cancel_tx: watch::Sender<Option<AbortReason>>,
    handle: JoinHandle<TaskExecutionOutcome>,
}

struct CleaningOutcome {
    status: CleanupStatus,
    completed_assignment: Option<TaskAssignment>,
    session_seq: u64,
}

struct CleaningTask {
    assignment: TaskAssignment,
    sink: Arc<dyn FrameSink>,
    cancel_complete_tx: Option<watch::Sender<bool>>,
    handle: JoinHandle<CleaningOutcome>,
}

enum InternalState {
    Idle,
    Running(RunningTask),
    CleaningUp(CleaningTask),
    Degraded { reason: String },
}

struct StampedEvent {
    generation: Option<u64>,
    event: CoordinatorEvent,
}

enum EventSource {
    Unstamped(mpsc::Receiver<CoordinatorEvent>),
    Stamped {
        events: mpsc::Receiver<StampedEvent>,
        control: Option<mpsc::Receiver<StampedEvent>>,
    },
}

impl EventSource {
    fn try_recv_control(&mut self) -> Option<StampedEvent> {
        let EventSource::Stamped { control, .. } = self else {
            return None;
        };
        let ctrl_rx = control.as_mut()?;
        match ctrl_rx.try_recv() {
            Ok(ev) => Some(ev),
            Err(mpsc::error::TryRecvError::Disconnected) => {
                *control = None;
                None
            }
            Err(mpsc::error::TryRecvError::Empty) => None,
        }
    }

    async fn recv_next(&mut self) -> Option<StampedEvent> {
        match self {
            EventSource::Unstamped(rx) => rx.recv().await.map(|event| StampedEvent {
                generation: None,
                event,
            }),
            EventSource::Stamped { events, control } => {
                if let Some(ctrl_rx) = control.as_mut() {
                    tokio::select! {
                        biased;
                        maybe_ctrl = ctrl_rx.recv() => {
                            if let Some(ev) = maybe_ctrl {
                                return Some(ev);
                            }
                            *control = None;
                            events.recv().await
                        }
                        maybe_ev = events.recv() => maybe_ev,
                    }
                } else {
                    events.recv().await
                }
            }
        }
    }
}

pub struct TaskCoordinator {
    worker_id: String,
    environment_id: String,
    runner: Arc<dyn TaskRunner>,
    state: InternalState,
    current_sink: Option<Arc<dyn FrameSink>>,
    session_seq: u64,
    min_live_generation: u64,
    last_completed_assignment: Option<TaskAssignment>,
    /// Permanent set of all terminal (aborted or completed) `lease_id`s seen in this coordinator
    /// instance — zero eviction, so no discarded or mutated terminal lease can ever be re-accepted.
    terminal_leases: HashSet<String>,
    deferred_events: VecDeque<StampedEvent>,
    abort_grace_period: Duration,
    outbound_send_timeout: Duration,
}

impl TaskCoordinator {
    pub fn new(
        worker_id: impl Into<String>,
        environment_id: impl Into<String>,
        runner: Arc<dyn TaskRunner>,
    ) -> Self {
        Self {
            worker_id: worker_id.into(),
            environment_id: environment_id.into(),
            runner,
            state: InternalState::Idle,
            current_sink: None,
            session_seq: 0,
            min_live_generation: 0,
            last_completed_assignment: None,
            terminal_leases: HashSet::new(),
            deferred_events: VecDeque::new(),
            abort_grace_period: DEFAULT_ABORT_GRACE_PERIOD,
            outbound_send_timeout: DEFAULT_OUTBOUND_SEND_TIMEOUT,
        }
    }

    pub fn with_abort_grace_period(mut self, grace: Duration) -> Self {
        self.abort_grace_period = grace;
        self
    }

    pub fn with_outbound_send_timeout(mut self, timeout: Duration) -> Self {
        self.outbound_send_timeout = timeout;
        self
    }

    pub fn mark_degraded(&mut self, reason: impl Into<String>) {
        self.state = InternalState::Degraded {
            reason: reason.into(),
        };
    }

    pub fn is_degraded(&self) -> bool {
        matches!(self.state, InternalState::Degraded { .. })
    }

    pub fn state_snapshot(&self) -> CoordinatorStateSnapshot {
        match &self.state {
            InternalState::Idle => CoordinatorStateSnapshot::Idle,
            InternalState::Running(active) => CoordinatorStateSnapshot::Busy {
                task_id: active.assignment.task_id.clone(),
                attempt_id: active.assignment.attempt_id.clone(),
                lease_id: active.assignment.lease_id.clone(),
            },
            InternalState::CleaningUp(cleaning) => CoordinatorStateSnapshot::CleaningUp {
                task_id: cleaning.assignment.task_id.clone(),
                attempt_id: cleaning.assignment.attempt_id.clone(),
                lease_id: cleaning.assignment.lease_id.clone(),
            },
            InternalState::Degraded { reason } => CoordinatorStateSnapshot::Degraded {
                reason: reason.clone(),
            },
        }
    }

    /// Drives the coordinator directly from a `TaggedManagedWsHandle` until `shutdown_rx` becomes
    /// `true` or the managed event stream closes. Every queued event carries its exact session
    /// generation as an indivisible tuple on a single channel so even if a `Connected` notification
    /// was dropped on queue saturation, frames from a newer session trigger promotion of that
    /// session BEFORE delivery, and stale events from superseded generations are strictly discarded.
    pub async fn run_managed(
        &mut self,
        mut managed: TaggedManagedWsHandle,
        mut shutdown_rx: watch::Receiver<bool>,
    ) {
        self.min_live_generation = 0;
        let (tx, rx) = mpsc::channel::<StampedEvent>(COORDINATOR_EVENT_CHANNEL_CAPACITY);
        // Dedicated priority control channel ensures Shutdown / AuthExpired / Disconnected bypass
        // any saturated frame backlog in `tx` immediately.
        let (ctrl_tx, ctrl_rx) = mpsc::channel::<StampedEvent>(16);
        let mut session_rx = managed.subscribe_session();
        let term_rx = managed.subscribe_termination();
        let bridge_handle = tokio::spawn(async move {
            struct BridgeState {
                delivered_generation: u64,
                closed_generation: u64,
                delivered_request_id: Option<String>,
                session_is_connected: bool,
                peeked: Option<(u64, ManagedWsEvent)>,
                pending_session: Option<crate::ws::ActiveManagedSession>,
            }

            impl BridgeState {
                fn discard_dead_events(
                    &mut self,
                    managed: &mut TaggedManagedWsHandle,
                    up_to_gen: u64,
                ) {
                    if let Some((g, _)) = &self.peeked
                        && *g <= up_to_gen
                    {
                        self.peeked = None;
                    }
                    if self.peeked.is_some() {
                        return;
                    }
                    while let Ok((g, ev)) = managed.try_recv_with_generation() {
                        if g > up_to_gen {
                            self.peeked = Some((g, ev));
                            break;
                        }
                    }
                }

                async fn emit_termination(
                    &mut self,
                    dead_gen: u64,
                    term_rx: &watch::Receiver<Option<(u64, SessionTermination)>>,
                    managed: &mut TaggedManagedWsHandle,
                    ctrl_tx: &mpsc::Sender<StampedEvent>,
                    fallback_reason: &'static str,
                ) -> bool {
                    if !self.session_is_connected && self.closed_generation >= dead_gen {
                        return true;
                    }
                    self.session_is_connected = false;
                    self.closed_generation = self.closed_generation.max(dead_gen);
                    self.discard_dead_events(managed, self.closed_generation);
                    let event = match *term_rx.borrow() {
                        Some((g, SessionTermination::AuthExpired)) if g == dead_gen => {
                            CoordinatorEvent::AuthExpired
                        }
                        Some((g, SessionTermination::Disconnected(reason))) if g == dead_gen => {
                            CoordinatorEvent::Disconnected { reason }
                        }
                        _ => CoordinatorEvent::Disconnected {
                            reason: fallback_reason,
                        },
                    };
                    ctrl_tx
                        .send(StampedEvent {
                            generation: Some(dead_gen),
                            event,
                        })
                        .await
                        .is_ok()
                }

                #[allow(clippy::too_many_arguments)]
                async fn deliver_connected(
                    &mut self,
                    generation: u64,
                    request_id: String,
                    outbound: WsOutboundHandle,
                    session_rx: &mut watch::Receiver<Option<crate::ws::ActiveManagedSession>>,
                    term_rx: &watch::Receiver<Option<(u64, SessionTermination)>>,
                    managed: &mut TaggedManagedWsHandle,
                    tx: &mpsc::Sender<StampedEvent>,
                    ctrl_tx: &mpsc::Sender<StampedEvent>,
                ) -> bool {
                    if generation <= self.closed_generation {
                        return true;
                    }
                    if generation == self.delivered_generation
                        && self.delivered_request_id.as_deref() == Some(request_id.as_str())
                    {
                        return true;
                    }
                    // Check upfront whether this session has already closed/been superseded so a
                    // saturated `tx` cannot delay publishing its termination on `ctrl_tx`.
                    let current = session_rx.borrow().clone();
                    match current {
                        None => {
                            outbound.close_session();
                            return self
                                .emit_termination(
                                    generation,
                                    term_rx,
                                    managed,
                                    ctrl_tx,
                                    "session_closed_under_saturation",
                                )
                                .await;
                        }
                        Some(ref s) if s.generation > generation => {
                            outbound.close_session();
                            self.pending_session = Some(s.clone());
                            return self
                                .emit_termination(
                                    generation,
                                    term_rx,
                                    managed,
                                    ctrl_tx,
                                    "session_superseded",
                                )
                                .await;
                        }
                        _ => {}
                    }
                    let sink: Arc<dyn FrameSink> = Arc::new(outbound);
                    loop {
                        tokio::select! {
                            biased;
                            res = session_rx.changed() => {
                                if res.is_err() {
                                    return false;
                                }
                                let maybe_cur = session_rx.borrow().clone();
                                match maybe_cur {
                                    None => {
                                        sink.close_session();
                                        return self
                                            .emit_termination(
                                                generation,
                                                term_rx,
                                                managed,
                                                ctrl_tx,
                                                "session_closed_under_saturation",
                                            )
                                            .await;
                                    }
                                    Some(s) if s.generation > generation => {
                                        sink.close_session();
                                        self.pending_session = Some(s);
                                        return self
                                            .emit_termination(
                                                generation,
                                                term_rx,
                                                managed,
                                                ctrl_tx,
                                                "session_superseded",
                                            )
                                            .await;
                                    }
                                    _ => {}
                                }
                            }
                            res = tx.reserve() => {
                                let Ok(permit) = res else {
                                    return false;
                                };
                                self.delivered_generation = generation;
                                self.delivered_request_id = Some(request_id);
                                self.session_is_connected = true;
                                permit.send(StampedEvent {
                                    generation: Some(generation),
                                    event: CoordinatorEvent::Connected { sink },
                                });
                                return true;
                            }
                        }
                    }
                }

                #[allow(clippy::too_many_arguments)]
                async fn forward_tagged_event(
                    &mut self,
                    ev_gen: u64,
                    ev: ManagedWsEvent,
                    session_rx: &mut watch::Receiver<Option<crate::ws::ActiveManagedSession>>,
                    term_rx: &watch::Receiver<Option<(u64, SessionTermination)>>,
                    managed: &mut TaggedManagedWsHandle,
                    tx: &mpsc::Sender<StampedEvent>,
                    ctrl_tx: &mpsc::Sender<StampedEvent>,
                ) -> bool {
                    if ev_gen <= self.closed_generation || ev_gen < self.delivered_generation {
                        return true;
                    }
                    match ev {
                        ManagedWsEvent::Connected {
                            outbound,
                            request_id,
                            ..
                        } => {
                            self.deliver_connected(
                                ev_gen, request_id, outbound, session_rx, term_rx, managed, tx,
                                ctrl_tx,
                            )
                            .await
                        }
                        ManagedWsEvent::Frame(frame) => {
                            if ev_gen > self.delivered_generation {
                                let maybe_cur = session_rx.borrow().clone();
                                let Some(cur) = maybe_cur else {
                                    return true;
                                };
                                if cur.generation != ev_gen {
                                    return true;
                                }
                                if !self
                                    .deliver_connected(
                                        cur.generation,
                                        cur.request_id,
                                        cur.outbound,
                                        session_rx,
                                        term_rx,
                                        managed,
                                        tx,
                                        ctrl_tx,
                                    )
                                    .await
                                {
                                    return false;
                                }
                                // If `deliver_connected` was preempted because `ev_gen` closed
                                // while waiting for `tx` capacity, drop this dead-generation frame.
                                if ev_gen <= self.closed_generation {
                                    return true;
                                }
                            }
                            if let IncomingFrame::ServerError(code) = &frame
                                && code.should_reconnect_with_backoff()
                            {
                                return self
                                    .emit_termination(
                                        ev_gen,
                                        term_rx,
                                        managed,
                                        ctrl_tx,
                                        code.as_str(),
                                    )
                                    .await;
                            }
                            // Strictly FIFO for `Task`, `Cancel`, and `StaleLease` on the single
                            // ordered frame channel; if `tx` is full AND the session terminates
                            // mid-send, immediately preempt the stale send and emit termination
                            // on `ctrl_tx`.
                            loop {
                                tokio::select! {
                                    biased;
                                    res = session_rx.changed() => {
                                        if res.is_err() {
                                            return false;
                                        }
                                        let maybe_cur = session_rx.borrow().clone();
                                        let dead = match maybe_cur {
                                            None => true,
                                            Some(ref s) if s.generation > ev_gen => {
                                                self.pending_session = Some(s.clone());
                                                true
                                            }
                                            _ => false,
                                        };
                                        if dead && self.session_is_connected {
                                            let dead_gen = self.delivered_generation;
                                            return self
                                                .emit_termination(
                                                    dead_gen,
                                                    term_rx,
                                                    managed,
                                                    ctrl_tx,
                                                    "session_closed_under_saturation",
                                                )
                                                .await;
                                        }
                                    }
                                    res = tx.reserve() => {
                                        let Ok(permit) = res else {
                                            return false;
                                        };
                                        permit.send(StampedEvent {
                                            generation: Some(ev_gen),
                                            event: CoordinatorEvent::Frame(frame),
                                        });
                                        return true;
                                    }
                                }
                            }
                        }
                        ManagedWsEvent::AuthExpired => {
                            if ev_gen > self.delivered_generation {
                                return true;
                            }
                            self.session_is_connected = false;
                            self.closed_generation = self.closed_generation.max(ev_gen);
                            self.discard_dead_events(managed, self.closed_generation);
                            ctrl_tx
                                .send(StampedEvent {
                                    generation: Some(ev_gen),
                                    event: CoordinatorEvent::AuthExpired,
                                })
                                .await
                                .is_ok()
                        }
                        ManagedWsEvent::Disconnected { reason } => {
                            if ev_gen > self.delivered_generation {
                                return true;
                            }
                            self.session_is_connected = false;
                            self.closed_generation = self.closed_generation.max(ev_gen);
                            self.discard_dead_events(managed, self.closed_generation);
                            ctrl_tx
                                .send(StampedEvent {
                                    generation: Some(ev_gen),
                                    event: CoordinatorEvent::Disconnected { reason },
                                })
                                .await
                                .is_ok()
                        }
                    }
                }
            }

            let mut state = BridgeState {
                delivered_generation: 0,
                closed_generation: 0,
                delivered_request_id: None,
                session_is_connected: false,
                peeked: None,
                pending_session: None,
            };

            loop {
                if *shutdown_rx.borrow() {
                    let _ = ctrl_tx
                        .send(StampedEvent {
                            generation: None,
                            event: CoordinatorEvent::Shutdown,
                        })
                        .await;
                    managed.shutdown();
                    return;
                }

                if let Some(session) = state.pending_session.take() {
                    if session.generation > state.delivered_generation
                        && session.generation > state.closed_generation
                        && !state
                            .deliver_connected(
                                session.generation,
                                session.request_id,
                                session.outbound,
                                &mut session_rx,
                                &term_rx,
                                &mut managed,
                                &tx,
                                &ctrl_tx,
                            )
                            .await
                    {
                        return;
                    }
                    continue;
                }

                // Always process session termination / promotion BEFORE queued frame backlogs so
                // disconnect or AuthExpired under saturation is never delayed behind stale frames.
                if let Some((ev_gen, ev)) = state.peeked.take() {
                    if !state
                        .forward_tagged_event(
                            ev_gen,
                            ev,
                            &mut session_rx,
                            &term_rx,
                            &mut managed,
                            &tx,
                            &ctrl_tx,
                        )
                        .await
                    {
                        return;
                    }
                    continue;
                }

                tokio::select! {
                    biased;
                    _ = shutdown_rx.changed() => {
                        if *shutdown_rx.borrow() {
                            let _ = ctrl_tx
                                .send(StampedEvent {
                                    generation: None,
                                    event: CoordinatorEvent::Shutdown,
                                })
                                .await;
                            managed.shutdown();
                            return;
                        }
                    }
                    res = session_rx.changed() => {
                        if res.is_err() {
                            return;
                        }
                        let maybe_session = session_rx.borrow().clone();
                        match maybe_session {
                            None if state.session_is_connected => {
                                let dead_gen = state.delivered_generation;
                                if !state
                                    .emit_termination(
                                        dead_gen,
                                        &term_rx,
                                        &mut managed,
                                        &ctrl_tx,
                                        "session_closed_under_saturation",
                                    )
                                    .await
                                {
                                    return;
                                }
                            }
                            Some(session)
                                if session.generation > state.delivered_generation
                                    && state.delivered_request_id.as_deref()
                                        != Some(session.request_id.as_str()) =>
                            {
                                if state.session_is_connected {
                                    let dead_gen = state.delivered_generation;
                                    if !state
                                        .emit_termination(
                                            dead_gen,
                                            &term_rx,
                                            &mut managed,
                                            &ctrl_tx,
                                            "session_superseded",
                                        )
                                        .await
                                    {
                                        return;
                                    }
                                } else {
                                    state.closed_generation = state
                                        .closed_generation
                                        .max(session.generation.saturating_sub(1));
                                    state.discard_dead_events(
                                        &mut managed,
                                        state.closed_generation,
                                    );
                                }
                                if !state
                                    .deliver_connected(
                                        session.generation,
                                        session.request_id,
                                        session.outbound,
                                        &mut session_rx,
                                        &term_rx,
                                        &mut managed,
                                        &tx,
                                        &ctrl_tx,
                                    )
                                    .await
                                {
                                    return;
                                }
                            }
                            _ => {}
                        }
                    }
                    maybe_ev = managed.recv_with_generation() => {
                        match maybe_ev {
                            Some((ev_gen, ev)) => {
                                if !state
                                    .forward_tagged_event(
                                        ev_gen,
                                        ev,
                                        &mut session_rx,
                                        &term_rx,
                                        &mut managed,
                                        &tx,
                                        &ctrl_tx,
                                    )
                                    .await
                                {
                                    return;
                                }
                            }
                            None => return,
                        }
                    }
                }
            }
        });

        self.run_events_inner(EventSource::Stamped {
            events: rx,
            control: Some(ctrl_rx),
        })
        .await;
        bridge_handle.abort();
    }

    /// Runs the single-concurrency coordinator event loop until `Shutdown` or channel close.
    pub async fn run_events(&mut self, events: mpsc::Receiver<CoordinatorEvent>) {
        self.run_events_inner(EventSource::Unstamped(events)).await;
    }

    async fn run_events_inner(&mut self, mut source: EventSource) {
        loop {
            if let Some(ctrl_ev) = source.try_recv_control() {
                if self.handle_event(ctrl_ev, &mut source).await {
                    break;
                }
                continue;
            }
            if let Some(deferred) = self.deferred_events.pop_front() {
                if self.handle_event(deferred, &mut source).await {
                    break;
                }
                continue;
            }

            match &mut self.state {
                InternalState::Idle | InternalState::Degraded { .. } => {
                    let Some(ev) = source.recv_next().await else {
                        break;
                    };
                    if self.handle_event(ev, &mut source).await {
                        break;
                    }
                }
                InternalState::Running(active) => {
                    tokio::select! {
                        biased;
                        maybe_ev = source.recv_next() => {
                            let Some(ev) = maybe_ev else {
                                self.abort_and_finish_running(AbortReason::Disconnected).await;
                                break;
                            };
                            if self.handle_event(ev, &mut source).await {
                                break;
                            }
                        }
                        join_res = &mut active.handle => {
                            let outcome = match join_res {
                                Ok(outcome) => outcome,
                                Err(_) => TaskExecutionOutcome {
                                    success: false,
                                    exit_code: None,
                                },
                            };
                            self.finish_normal_completion(outcome);
                        }
                    }
                }
                InternalState::CleaningUp(cleaning) => {
                    tokio::select! {
                        biased;
                        join_res = &mut cleaning.handle => {
                            let outcome = match join_res {
                                Ok(outcome) => outcome,
                                Err(_) => CleaningOutcome {
                                    status: CleanupStatus::FailedDegraded {
                                        reason: "cleanup task panicked or was cancelled".to_owned(),
                                    },
                                    completed_assignment: None,
                                    session_seq: 0,
                                },
                            };
                            self.finish_cleanup(outcome);
                        }
                        maybe_ev = source.recv_next() => {
                            let Some(ev) = maybe_ev else {
                                self.interrupt_pending_complete();
                                self.await_pending_cleanup().await;
                                break;
                            };
                            if self.handle_event(ev, &mut source).await {
                                break;
                            }
                        }
                    }
                }
            }
        }
        // Always interrupt any stalled Complete and drain any in-flight cleanup before exiting.
        self.interrupt_pending_complete();
        self.await_pending_cleanup().await;
    }

    fn discard_if_stale(&self, stamped: &StampedEvent) -> bool {
        if let Some(g) = stamped.generation
            && g < self.min_live_generation
        {
            if let CoordinatorEvent::Connected { sink } = &stamped.event {
                sink.close_session();
            }
            return true;
        }
        false
    }

    fn advance_min_live_generation(&mut self, min_gen: u64, source: &mut EventSource) {
        if min_gen <= self.min_live_generation {
            return;
        }
        self.min_live_generation = min_gen;
        self.deferred_events.retain(|queued| {
            let stale = matches!(queued.generation, Some(g) if g < self.min_live_generation);
            if stale && let CoordinatorEvent::Connected { sink } = &queued.event {
                sink.close_session();
            }
            !stale
        });
        // Eagerly discard any dead-generation frames already buffered in `events` so a saturated
        // queue frees capacity immediately for the successor session's `Connected` notification.
        if let EventSource::Stamped { events, .. } = source {
            while let Ok(queued) = events.try_recv() {
                if self.discard_if_stale(&queued) {
                    continue;
                }
                self.deferred_events.push_back(queued);
                break;
            }
        }
    }

    fn interrupt_pending_complete(&self) {
        if let InternalState::CleaningUp(cleaning) = &self.state {
            cleaning.sink.fence_lease(&cleaning.assignment.lease_id);
            if let Some(cancel_tx) = &cleaning.cancel_complete_tx {
                cancel_tx.send_replace(true);
            }
        }
    }

    /// Returns `true` if the coordinator loop should terminate (`Shutdown`).
    async fn handle_event(&mut self, stamped: StampedEvent, source: &mut EventSource) -> bool {
        if self.discard_if_stale(&stamped) {
            return false;
        }
        let StampedEvent { generation, event } = stamped;
        match event {
            CoordinatorEvent::Connected { sink } => {
                if let Some(g) = generation {
                    self.advance_min_live_generation(g, source);
                }
                // New WS session: advance `session_seq` and clear same-connection heartbeat replay
                // cache so neither reconnect nor an in-flight cleanup from an older session can
                // bypass `terminal_leases` rejection on the new session.
                self.session_seq = self.session_seq.saturating_add(1);
                self.last_completed_assignment = None;
                // If a new WS session replaces an earlier one while a task is still running
                // (e.g. a prior Disconnected notification was dropped on queue saturation),
                // close the superseded sink and abort the stale lease immediately.
                if matches!(self.state, InternalState::Running(_)) {
                    if let Some(old_sink) = self.current_sink.take() {
                        old_sink.close_session();
                    }
                    self.start_abort_to_cleanup(AbortReason::Disconnected);
                } else {
                    self.interrupt_pending_complete();
                }
                self.current_sink = Some(sink);
                false
            }
            CoordinatorEvent::Frame(IncomingFrame::Message(msg)) => {
                match *msg {
                    WsMessage::Task {
                        worker_id,
                        environment_id,
                        task_id,
                        attempt_id,
                        lease_id,
                        targets,
                        operation,
                        source: task_source,
                        ..
                    } => {
                        let assignment = TaskAssignment {
                            worker_id,
                            environment_id,
                            task_id,
                            attempt_id,
                            lease_id,
                            targets,
                            operation,
                            source: task_source,
                        };
                        self.handle_task_assignment(assignment, source).await;
                    }
                    WsMessage::Cancel {
                        worker_id,
                        task_id,
                        attempt_id,
                        lease_id,
                        ..
                    } => {
                        self.handle_cancel(&worker_id, &task_id, &attempt_id, &lease_id);
                    }
                    _ => {}
                }
                false
            }
            CoordinatorEvent::Frame(IncomingFrame::ServerError(ServerErrorCode::StaleLease)) => {
                if matches!(self.state, InternalState::Running(_)) {
                    self.start_abort_to_cleanup(AbortReason::StaleLease);
                } else {
                    self.interrupt_pending_complete();
                }
                false
            }
            CoordinatorEvent::Frame(IncomingFrame::ServerError(code))
                if code.should_reconnect_with_backoff() =>
            {
                if let Some(g) = generation {
                    self.advance_min_live_generation(g.saturating_add(1), source);
                }
                self.session_seq = self.session_seq.saturating_add(1);
                self.last_completed_assignment = None;
                if let Some(old_sink) = self.current_sink.take() {
                    old_sink.close_session();
                }
                if matches!(self.state, InternalState::Running(_)) {
                    self.start_abort_to_cleanup(AbortReason::Disconnected);
                } else {
                    self.interrupt_pending_complete();
                }
                false
            }
            CoordinatorEvent::Frame(IncomingFrame::ServerError(_)) => false,
            CoordinatorEvent::Disconnected { .. } => {
                if let Some(g) = generation {
                    self.advance_min_live_generation(g.saturating_add(1), source);
                }
                self.session_seq = self.session_seq.saturating_add(1);
                self.last_completed_assignment = None;
                if let Some(old_sink) = self.current_sink.take() {
                    old_sink.close_session();
                }
                if matches!(self.state, InternalState::Running(_)) {
                    self.start_abort_to_cleanup(AbortReason::Disconnected);
                } else {
                    self.interrupt_pending_complete();
                }
                false
            }
            CoordinatorEvent::AuthExpired => {
                // Close old WS FIRST before aborting/cleaning up active attempt;
                // stay in CleaningUp until cleanup completes so no new lease can be accepted early.
                if let Some(g) = generation {
                    self.advance_min_live_generation(g.saturating_add(1), source);
                }
                self.session_seq = self.session_seq.saturating_add(1);
                self.last_completed_assignment = None;
                if let Some(old_sink) = self.current_sink.take() {
                    old_sink.close_session();
                }
                if matches!(self.state, InternalState::Running(_)) {
                    self.start_abort_to_cleanup(AbortReason::AuthExpired);
                } else {
                    self.interrupt_pending_complete();
                }
                false
            }
            CoordinatorEvent::Shutdown => {
                if let Some(old_sink) = self.current_sink.take() {
                    old_sink.close_session();
                }
                if matches!(self.state, InternalState::Running(_)) {
                    self.abort_and_finish_running(AbortReason::Shutdown).await;
                } else {
                    self.interrupt_pending_complete();
                }
                self.await_pending_cleanup().await;
                true
            }
        }
    }

    fn is_lifecycle_interrupt(&self, ev: &CoordinatorEvent, lease_id: &str) -> bool {
        match ev {
            CoordinatorEvent::Shutdown
            | CoordinatorEvent::AuthExpired
            | CoordinatorEvent::Disconnected { .. }
            | CoordinatorEvent::Connected { .. } => true,
            CoordinatorEvent::Frame(IncomingFrame::ServerError(ServerErrorCode::StaleLease)) => {
                true
            }
            CoordinatorEvent::Frame(IncomingFrame::ServerError(c))
                if c.should_reconnect_with_backoff() =>
            {
                true
            }
            CoordinatorEvent::Frame(IncomingFrame::Message(msg)) => matches!(
                msg.as_ref(),
                WsMessage::Cancel { lease_id: lid, .. }
                    if lid == lease_id
                        || matches!(
                            &self.state,
                            InternalState::Running(active) if active.assignment.lease_id == *lid
                        )
            ),
            _ => false,
        }
    }

    fn is_session_terminating(ev: &CoordinatorEvent) -> bool {
        matches!(
            ev,
            CoordinatorEvent::Shutdown
                | CoordinatorEvent::AuthExpired
                | CoordinatorEvent::Disconnected { .. }
                | CoordinatorEvent::Connected { .. }
        ) || matches!(
            ev,
            CoordinatorEvent::Frame(IncomingFrame::ServerError(c))
                if c.should_reconnect_with_backoff()
        )
    }

    fn push_deferred_event(&mut self, stamped: StampedEvent, lease_id: &str) -> bool {
        if self.discard_if_stale(&stamped) {
            return false;
        }
        let interrupts = self.is_lifecycle_interrupt(&stamped.event, lease_id);
        if Self::is_session_terminating(&stamped.event) {
            // Drop lower-priority stale Task frames queued from the closing/superseded session.
            self.deferred_events.retain(|queued| {
                !matches!(
                    &queued.event,
                    CoordinatorEvent::Frame(IncomingFrame::Message(msg))
                        if matches!(msg.as_ref(), WsMessage::Task { .. })
                )
            });
            while self.deferred_events.len() >= COORDINATOR_EVENT_CHANNEL_CAPACITY {
                self.deferred_events.pop_back();
            }
            self.deferred_events.push_front(stamped);
        } else if interrupts {
            // Preserve strict FIFO ordering for in-session `StaleLease` and `Cancel` behind any
            // earlier deferred `Task`s so a `StaleLease` can never overtake an earlier `Task`.
            self.deferred_events.push_back(stamped);
        } else if self.deferred_events.len() < COORDINATOR_EVENT_CHANNEL_CAPACITY {
            self.deferred_events.push_back(stamped);
        }
        interrupts
    }

    async fn handle_task_assignment(
        &mut self,
        assignment: TaskAssignment,
        source: &mut EventSource,
    ) {
        let Some(sink) = self.current_sink.clone() else {
            return;
        };
        let identity_matches = assignment.worker_id == self.worker_id
            && assignment.environment_id == self.environment_id;

        // `orion-server` calls `try_dispatch` on every `Heartbeat` and may re-deliver the exact
        // active or just-completed assignment while `Complete` is still in flight. Require a full
        // field-for-field `TaskAssignment` match (including `targets` and `source`) so any mutated
        // payload falls through and is explicitly rejected with `Ack(accepted=false)`.
        if identity_matches
            && (matches!(&self.state, InternalState::Running(active) if active.assignment == assignment)
                || self.last_completed_assignment.as_ref() == Some(&assignment))
        {
            return;
        }

        let lease_is_terminal = self.terminal_leases.contains(&assignment.lease_id);
        let can_accept =
            identity_matches && !lease_is_terminal && matches!(self.state, InternalState::Idle);

        // If an interrupting lifecycle event is already queued in `deferred_events` (including a
        // later in-session `StaleLease` or matching `Cancel`), do not enter a potentially blocking
        // Ack send or run the invalidated lease before handling it.
        if self
            .deferred_events
            .iter()
            .any(|ev| self.is_lifecycle_interrupt(&ev.event, &assignment.lease_id))
        {
            if can_accept {
                self.terminal_leases.insert(assignment.lease_id.clone());
            }
            return;
        }

        let ack = WsMessage::Ack {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: self.worker_id.clone(),
            task_id: assignment.task_id.clone(),
            attempt_id: assignment.attempt_id.clone(),
            lease_id: assignment.lease_id.clone(),
            accepted: can_accept,
        };

        // Never let a blocked/full outbound sink stall lifecycle events (Cancel, StaleLease,
        // Disconnected, AuthExpired, Shutdown, or Connected). Race the Ack send against both
        // incoming lifecycle events and `outbound_send_timeout`. Session-terminating events jump
        // to the front; in-session `StaleLease` and `Cancel` preserve strict FIFO order at the back.
        let ack_sent = {
            let send_fut = sink.send_message(ack);
            tokio::pin!(send_fut);
            let timeout_fut = tokio::time::sleep(self.outbound_send_timeout);
            tokio::pin!(timeout_fut);
            loop {
                tokio::select! {
                    biased;
                    res = &mut send_fut => break res.is_ok(),
                    _ = &mut timeout_fut => break false,
                    maybe_ev = source.recv_next() => {
                        let Some(ev) = maybe_ev else {
                            self.push_deferred_event(
                                StampedEvent {
                                    generation: None,
                                    event: CoordinatorEvent::Shutdown,
                                },
                                &assignment.lease_id,
                            );
                            break false;
                        };
                        let interrupts_ack = self.push_deferred_event(ev, &assignment.lease_id);
                        if interrupts_ack {
                            if can_accept {
                                self.terminal_leases.insert(assignment.lease_id.clone());
                            }
                            break false;
                        }
                    }
                }
            }
        };

        if !ack_sent || !can_accept {
            return;
        }

        let aborted = Arc::new(AtomicBool::new(false));
        let emitter = LeaseBoundEmitter::new(&assignment, Arc::clone(&sink), aborted);
        let (cancel_tx, cancel_rx) = watch::channel(None);
        let runner = Arc::clone(&self.runner);
        let run_assignment = assignment.clone();
        let run_emitter = emitter.clone();
        let handle =
            tokio::spawn(async move { runner.run(run_assignment, run_emitter, cancel_rx).await });

        self.state = InternalState::Running(RunningTask {
            assignment,
            sink,
            emitter,
            cancel_tx,
            handle,
        });
    }

    fn handle_cancel(&mut self, worker_id: &str, task_id: &str, attempt_id: &str, lease_id: &str) {
        let matches_active = matches!(
            &self.state,
            InternalState::Running(active)
                if active.assignment.lease_id == lease_id
                    && active.assignment.task_id == task_id
                    && active.assignment.attempt_id == attempt_id
                    && active.assignment.worker_id == worker_id
        );
        if matches_active {
            self.start_abort_to_cleanup(AbortReason::Cancelled);
            return;
        }
        if let InternalState::CleaningUp(cleaning) = &self.state
            && cleaning.assignment.lease_id == lease_id
            && cleaning.assignment.task_id == task_id
            && cleaning.assignment.attempt_id == attempt_id
            && cleaning.assignment.worker_id == worker_id
        {
            self.interrupt_pending_complete();
        }
    }

    /// Transitions synchronously into `CleaningUp` so sending `Complete` can NEVER block the
    /// coordinator event loop. Inside the spawned cleanup task, fences emitter clones, acquires
    /// the send barrier before transmitting `Complete`, and races `Complete` against both lifecycle
    /// interruption (`cancel_complete_rx`) and `outbound_send_timeout`. Only when `Complete`
    /// actually succeeds is `last_completed_assignment` recorded; if `Complete` fails or times out,
    /// the stalled session is closed so the server can recover the attempt and cleanup receives
    /// `Some(AbortReason::Disconnected)`.
    fn finish_normal_completion(&mut self, outcome: TaskExecutionOutcome) {
        let prev = std::mem::replace(&mut self.state, InternalState::Idle);
        let InternalState::Running(active) = prev else {
            self.state = prev;
            return;
        };

        // Mark lease terminal immediately so mutated/stale redeliveries can never re-run it.
        // Do NOT set `last_completed_assignment` until `Complete` is actually sent cleanly!
        self.terminal_leases
            .insert(active.assignment.lease_id.clone());

        let was_aborted = active.emitter.is_aborted();
        active.emitter.abort();

        let (cancel_complete_tx, mut cancel_complete_rx) = watch::channel(false);
        let runner = Arc::clone(&self.runner);
        let cleanup_assignment = active.assignment.clone();
        let sink = Arc::clone(&active.sink);
        let emitter = active.emitter;
        let send_timeout = self.outbound_send_timeout;
        let completion_session_seq = self.session_seq;

        let handle = tokio::spawn(async move {
            // Drain any in-flight `emit_output`/`emit_target_status` critical section BEFORE `Complete`.
            let _send_guard = emitter.lock_send_barrier().await;
            let mut complete_sent = false;
            let mut transport_failed = false;

            if !was_aborted && !*cancel_complete_rx.borrow() {
                let complete = WsMessage::Complete {
                    namespace: ORION_V1_NAMESPACE.to_owned(),
                    version: ORION_V1_SCHEMA_VERSION,
                    worker_id: cleanup_assignment.worker_id.clone(),
                    task_id: cleanup_assignment.task_id.clone(),
                    attempt_id: cleanup_assignment.attempt_id.clone(),
                    lease_id: cleanup_assignment.lease_id.clone(),
                    success: outcome.success,
                    exit_code: outcome.exit_code,
                };
                tokio::select! {
                    biased;
                    _ = wait_watch_true(&mut cancel_complete_rx) => {}
                    _ = tokio::time::sleep(send_timeout) => {
                        transport_failed = true;
                    }
                    res = sink.send_message_flushed(complete) => {
                        if res.is_ok() {
                            complete_sent = true;
                        } else {
                            transport_failed = true;
                        }
                    }
                }
            }
            drop(_send_guard);

            if transport_failed {
                sink.fence_lease(&cleanup_assignment.lease_id);
                sink.close_session();
            }

            let cleanup_abort = if transport_failed {
                Some(AbortReason::Disconnected)
            } else {
                None
            };
            let status = runner.cleanup(&cleanup_assignment, cleanup_abort).await;
            CleaningOutcome {
                status,
                completed_assignment: complete_sent.then_some(cleanup_assignment),
                session_seq: completion_session_seq,
            }
        });

        self.state = InternalState::CleaningUp(CleaningTask {
            assignment: active.assignment,
            sink: active.sink,
            cancel_complete_tx: Some(cancel_complete_tx),
            handle,
        });
    }

    /// Aborts the running task immediately, fences its `lease_id` on both emitter and outbound
    /// sink (dropping any frames already queued for the socket), permanently records the lease as
    /// terminal, enforces a bounded grace period before forcibly aborting uncooperative runner
    /// tasks, and enters `CleaningUp` without sending `Complete`.
    fn start_abort_to_cleanup(&mut self, reason: AbortReason) {
        let prev = std::mem::replace(&mut self.state, InternalState::Idle);
        let InternalState::Running(active) = prev else {
            self.state = prev;
            return;
        };
        if matches!(reason, AbortReason::AuthExpired | AbortReason::Disconnected) {
            active.sink.close_session();
        }
        active.sink.fence_lease(&active.assignment.lease_id);
        self.terminal_leases
            .insert(active.assignment.lease_id.clone());
        active.emitter.abort();
        active.cancel_tx.send_replace(Some(reason));

        let runner = Arc::clone(&self.runner);
        let cleanup_assignment = active.assignment.clone();
        let mut run_handle = active.handle;
        let abort_grace = self.abort_grace_period;
        let handle = tokio::spawn(async move {
            if tokio::time::timeout(abort_grace, &mut run_handle)
                .await
                .is_err()
            {
                run_handle.abort();
                let _ = run_handle.await;
            }
            let status = runner.cleanup(&cleanup_assignment, Some(reason)).await;
            CleaningOutcome {
                status,
                completed_assignment: None,
                session_seq: 0,
            }
        });
        self.state = InternalState::CleaningUp(CleaningTask {
            assignment: active.assignment,
            sink: active.sink,
            cancel_complete_tx: None,
            handle,
        });
    }

    async fn abort_and_finish_running(&mut self, reason: AbortReason) {
        self.start_abort_to_cleanup(reason);
        self.await_pending_cleanup().await;
    }

    async fn await_pending_cleanup(&mut self) {
        let prev = std::mem::replace(&mut self.state, InternalState::Idle);
        let InternalState::CleaningUp(cleaning) = prev else {
            self.state = prev;
            return;
        };
        let outcome = match cleaning.handle.await {
            Ok(outcome) => outcome,
            Err(_) => CleaningOutcome {
                status: CleanupStatus::FailedDegraded {
                    reason: "cleanup task panicked or was cancelled".to_owned(),
                },
                completed_assignment: None,
                session_seq: 0,
            },
        };
        self.finish_cleanup(outcome);
    }

    fn finish_cleanup(&mut self, outcome: CleaningOutcome) {
        if let Some(completed) = outcome.completed_assignment
            && outcome.session_seq == self.session_seq
        {
            self.last_completed_assignment = Some(completed);
        }
        match outcome.status {
            CleanupStatus::Clean => {
                self.state = InternalState::Idle;
            }
            CleanupStatus::FailedDegraded { reason } => {
                self.state = InternalState::Degraded { reason };
            }
        }
    }
}

/// Workspace backend controlled by [`ExecutorTaskRunner`].
///
/// Uses checked constructors (`local` / `scorpio`) so a `ScorpioWorkspaceProvider` can NEVER be
/// paired with a mismatched `work_root` or a non-`ScorpioFs` [`WorkspaceManager`].
#[derive(Clone)]
pub struct WorkspaceBackendRunner {
    inner: WorkspaceBackendRunnerInner,
}

#[derive(Clone)]
enum WorkspaceBackendRunnerInner {
    /// Local attempt workspace managed directly by [`WorkspaceManager`] (e.g. `libra` or fake).
    Local(Arc<WorkspaceManager>),
    /// 1:1 exclusive `scorpiofs` FUSE workspace managed by [`ScorpioWorkspaceProvider`], bound at
    /// construction time to its exact `WorkspaceBackend::ScorpioFs` [`WorkspaceManager`] so
    /// blocked-POST aborts persist `.worker_dirty_workspaces.json` to the exact same recovery
    /// store without waiting on `scorpiofs`'s `control_lock`.
    Scorpio {
        provider: Arc<ScorpioWorkspaceProvider>,
        workspace_manager: Arc<WorkspaceManager>,
    },
}

impl WorkspaceBackendRunner {
    /// Creates a local workspace backend runner backed by [`WorkspaceManager`].
    pub fn local(workspace_manager: Arc<WorkspaceManager>) -> Self {
        Self {
            inner: WorkspaceBackendRunnerInner::Local(workspace_manager),
        }
    }

    /// Creates a `scorpiofs` workspace backend runner, enforcing that `workspace_manager` uses
    /// [`WorkspaceBackend::ScorpioFs`] and binding `provider` directly to `workspace_manager`'s
    /// durable dirty-marker store (`with_workspace_manager`) at construction time.
    pub fn scorpio(
        provider: ScorpioWorkspaceProvider,
        workspace_manager: Arc<WorkspaceManager>,
    ) -> Result<Self, ScorpioError> {
        if workspace_manager.backend() != WorkspaceBackend::ScorpioFs {
            return Err(ScorpioError::InvalidInput {
                reason: format!(
                    "WorkspaceBackendRunner::scorpio requires WorkspaceBackend::ScorpioFs manager, got {:?}",
                    workspace_manager.backend()
                ),
            });
        }
        let bound_provider =
            Arc::new(provider.with_workspace_manager(Arc::clone(&workspace_manager))?);
        Ok(Self {
            inner: WorkspaceBackendRunnerInner::Scorpio {
                provider: bound_provider,
                workspace_manager,
            },
        })
    }

    /// Returns the bound [`ScorpioWorkspaceProvider`] if this is a Scorpio backend.
    pub fn scorpio_provider(&self) -> Option<&Arc<ScorpioWorkspaceProvider>> {
        match &self.inner {
            WorkspaceBackendRunnerInner::Scorpio { provider, .. } => Some(provider),
            WorkspaceBackendRunnerInner::Local(_) => None,
        }
    }
}

const PREPARE_ABORT_CLEANUP_WAIT: Duration = Duration::from_secs(5);

enum AttemptCleanupState {
    NotPrepared,
    AlreadyDegraded {
        reason: String,
    },
    PreparingLocal {
        attempt_id: String,
        aborted_by_cleanup: Arc<AtomicBool>,
        done_rx: watch::Receiver<Option<Result<AttemptWorkspace, String>>>,
    },
    PreparingScorpio {
        attempt_id: String,
        aborted_by_cleanup: Arc<AtomicBool>,
        done_rx: watch::Receiver<Option<Result<ProvisionedScorpioWorkspace, String>>>,
    },
    Local {
        workspace: AttemptWorkspace,
        stop_and_clean_confirmed: bool,
        degrade_reason: Option<String>,
    },
    Scorpio {
        workspace: ProvisionedScorpioWorkspace,
        stop_and_clean_confirmed: bool,
        degrade_reason: Option<String>,
    },
}

/// Production [`TaskRunner`] wiring [`BuildExecutor`] with either [`WorkspaceManager`] or
/// [`ScorpioWorkspaceProvider`] inside [`TaskCoordinator`].
///
/// Enforces the fail-closed stop/cleanup contract:
/// - Passes `agent_stop_and_clean_confirmed = true` ONLY when the executor confirmed stop & clean
///   (normal completion, confirmed cancellation/timeout, or confirmed pre-exec/request failure).
/// - On [`crate::executor::ExecError::UnconfirmedStop`],
///   [`crate::executor::ExecError::CleanupFailedDegraded`],
///   [`crate::executor::ExecError::Degraded`], or forced task abort before stop confirmation:
///   refuses `Complete(success = true)` (returns `success: false, exit_code: None`), skips
///   deleting the shared workspace (`confirmed = false` / zero `scorpiofs` `/destroy`), persists
///   `.worker_dirty_workspaces.json`, and returns [`CleanupStatus::FailedDegraded`] so
///   [`TaskCoordinator`] transitions immediately into `Degraded`.
pub struct ExecutorTaskRunner {
    executor: Arc<dyn BuildExecutor>,
    workspace_backend: WorkspaceBackendRunner,
    build_timeout: Duration,
    event_channel_capacity: usize,
    prepare_abort_cleanup_wait: Duration,
    active_attempts: Arc<Mutex<HashMap<String, AttemptCleanupState>>>,
}

impl ExecutorTaskRunner {
    pub fn new(
        executor: Arc<dyn BuildExecutor>,
        workspace_backend: WorkspaceBackendRunner,
        build_timeout: Duration,
    ) -> Self {
        Self {
            executor,
            workspace_backend,
            build_timeout,
            event_channel_capacity: DEFAULT_EXEC_EVENT_CHANNEL_CAPACITY,
            prepare_abort_cleanup_wait: PREPARE_ABORT_CLEANUP_WAIT,
            active_attempts: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_event_channel_capacity(mut self, capacity: usize) -> Self {
        self.event_channel_capacity = capacity.max(1);
        self
    }

    pub fn with_prepare_abort_cleanup_wait(mut self, wait: Duration) -> Self {
        self.prepare_abort_cleanup_wait = wait;
        self
    }

    async fn emit_diagnostic_output(emitter: &LeaseBoundEmitter, message: &str, timeout: Duration) {
        let mut text = format!("orion-worker: {message}\n");
        if text.len() > 2048 {
            let mut cut = 2040;
            while cut > 0 && !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push_str("...\n");
        }
        eprintln!("{}", text.trim_end());
        let _ = tokio::time::timeout(timeout, emitter.emit_output(text)).await;
    }

    async fn record_attempt_state(&self, attempt_id: &str, state: AttemptCleanupState) {
        self.active_attempts
            .lock()
            .await
            .insert(attempt_id.to_owned(), state);
    }

    async fn mark_attempt_confirmed(&self, attempt_id: &str) {
        let mut guard = self.active_attempts.lock().await;
        match guard.get_mut(attempt_id) {
            Some(AttemptCleanupState::Local {
                stop_and_clean_confirmed,
                ..
            })
            | Some(AttemptCleanupState::Scorpio {
                stop_and_clean_confirmed,
                ..
            }) => {
                *stop_and_clean_confirmed = true;
            }
            _ => {}
        }
    }

    async fn mark_attempt_unconfirmed(&self, attempt_id: &str, reason: String) {
        let mut guard = self.active_attempts.lock().await;
        match guard.get_mut(attempt_id) {
            Some(AttemptCleanupState::Local {
                stop_and_clean_confirmed,
                degrade_reason,
                ..
            })
            | Some(AttemptCleanupState::Scorpio {
                stop_and_clean_confirmed,
                degrade_reason,
                ..
            }) => {
                *stop_and_clean_confirmed = false;
                *degrade_reason = Some(reason);
            }
            _ => {
                guard.insert(
                    attempt_id.to_owned(),
                    AttemptCleanupState::AlreadyDegraded { reason },
                );
            }
        }
    }

    /// Immediately persists the durable `.worker_dirty_workspaces.json` record and marks the
    /// underlying workspace backend degraded BEFORE waiting on any outbound frame delivery or
    /// `Complete` transmission, eliminating any crash window on a stalled outbound sink.
    ///
    /// Crucially keeps the unconfirmed attempt entry in `active_attempts` throughout the await so
    /// even if `run` is forcibly aborted mid-preservation by `abort_grace_period`, `cleanup`
    /// STILL observes `stop_and_clean_confirmed == false`, persists the dirty record, and returns
    /// `CleanupStatus::FailedDegraded`.
    async fn preserve_and_degrade_immediately(&self, attempt_id: &str, exec_reason: String) {
        enum PreserveTarget {
            Local(String),
            Scorpio(String),
            AlreadyDegraded(String),
            None,
        }

        let target = {
            let mut guard = self.active_attempts.lock().await;
            match guard.get_mut(attempt_id) {
                Some(AttemptCleanupState::Local {
                    workspace,
                    stop_and_clean_confirmed,
                    degrade_reason,
                }) => {
                    *stop_and_clean_confirmed = false;
                    *degrade_reason = Some(exec_reason.clone());
                    PreserveTarget::Local(workspace.attempt_id.clone())
                }
                Some(AttemptCleanupState::Scorpio {
                    workspace,
                    stop_and_clean_confirmed,
                    degrade_reason,
                }) => {
                    *stop_and_clean_confirmed = false;
                    *degrade_reason = Some(exec_reason.clone());
                    PreserveTarget::Scorpio(workspace.workspace_id.clone())
                }
                Some(AttemptCleanupState::AlreadyDegraded { reason }) => {
                    PreserveTarget::AlreadyDegraded(reason.clone())
                }
                None
                | Some(AttemptCleanupState::NotPrepared)
                | Some(AttemptCleanupState::PreparingLocal { .. })
                | Some(AttemptCleanupState::PreparingScorpio { .. }) => {
                    guard.insert(
                        attempt_id.to_owned(),
                        AttemptCleanupState::AlreadyDegraded {
                            reason: exec_reason.clone(),
                        },
                    );
                    PreserveTarget::None
                }
            }
        };

        let final_reason = match target {
            PreserveTarget::Local(id) => {
                if let WorkspaceBackendRunnerInner::Local(ws_mgr) = &self.workspace_backend.inner {
                    let ws_mgr = Arc::clone(ws_mgr);
                    let reason_clone = exec_reason.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        ws_mgr.cleanup_attempt_for_executor(&id, false, Some(&reason_clone))
                    })
                    .await;
                    match res {
                        Ok(Err(err)) => format!("{exec_reason}; {err}"),
                        Ok(Ok(())) => exec_reason,
                        Err(join_err) => {
                            format!("{exec_reason}; preservation task failed: {join_err}")
                        }
                    }
                } else {
                    exec_reason
                }
            }
            PreserveTarget::Scorpio(ws_id) => {
                if let WorkspaceBackendRunnerInner::Scorpio { provider, .. } =
                    &self.workspace_backend.inner
                {
                    match provider.release_workspace(&ws_id, false).await {
                        Err(err) => format!("{exec_reason}; {err}"),
                        Ok(()) => exec_reason,
                    }
                } else {
                    exec_reason
                }
            }
            PreserveTarget::AlreadyDegraded(reason) => reason,
            PreserveTarget::None => exec_reason,
        };

        self.active_attempts.lock().await.insert(
            attempt_id.to_owned(),
            AttemptCleanupState::AlreadyDegraded {
                reason: final_reason,
            },
        );
    }
}

#[async_trait]
impl TaskRunner for ExecutorTaskRunner {
    async fn run(
        &self,
        assignment: TaskAssignment,
        emitter: LeaseBoundEmitter,
        mut cancel_rx: watch::Receiver<Option<AbortReason>>,
    ) -> TaskExecutionOutcome {
        if cancel_rx.borrow().is_some() {
            self.record_attempt_state(&assignment.attempt_id, AttemptCleanupState::NotPrepared)
                .await;
            return TaskExecutionOutcome {
                success: false,
                exit_code: None,
            };
        }

        // 1. Provision the attempt workspace for the configured backend.
        //    Always record `PreparingLocal` / `PreparingScorpio` in `active_attempts` BEFORE
        //    awaiting so an `abort_grace_period` abort mid-preparation can NEVER fall through to
        //    `None -> CleanupStatus::Clean` with an orphaned directory or untracked Scorpio create.
        let (workdir, attempt_iso) = match &self.workspace_backend.inner {
            WorkspaceBackendRunnerInner::Local(ws_mgr) => {
                let ws_mgr_spawn = Arc::clone(ws_mgr);
                let attempt_id_spawn = assignment.attempt_id.clone();
                let aborted_flag = Arc::new(AtomicBool::new(false));
                let aborted_flag_spawn = Arc::clone(&aborted_flag);
                let (done_tx, mut done_rx) =
                    watch::channel::<Option<Result<AttemptWorkspace, String>>>(None);
                self.record_attempt_state(
                    &assignment.attempt_id,
                    AttemptCleanupState::PreparingLocal {
                        attempt_id: assignment.attempt_id.clone(),
                        aborted_by_cleanup: aborted_flag,
                        done_rx: done_rx.clone(),
                    },
                )
                .await;

                tokio::spawn(async move {
                    let ws_for_prep = Arc::clone(&ws_mgr_spawn);
                    let id_for_prep = attempt_id_spawn.clone();
                    let res = tokio::task::spawn_blocking(move || {
                        ws_for_prep.prepare_attempt(&id_for_prep)
                    })
                    .await;
                    let mapped = match res {
                        Ok(Ok(ws)) => {
                            if aborted_flag_spawn.load(Ordering::Acquire) {
                                // Cleanup already timed out and degraded the coordinator: persist
                                // dirty record for the late-created attempt dir fail-closed.
                                let ws_for_deg = Arc::clone(&ws_mgr_spawn);
                                let id_for_deg = ws.attempt_id.clone();
                                let _ = tokio::task::spawn_blocking(move || {
                                    ws_for_deg.cleanup_attempt_for_executor(
                                        &id_for_deg,
                                        false,
                                        Some("late_local_prepare_after_abort_timeout"),
                                    )
                                })
                                .await;
                            }
                            Ok(ws)
                        }
                        Ok(Err(WorkspaceError::Degraded { reason })) => {
                            Err(format!("DEGRADED:{reason}"))
                        }
                        Ok(Err(err)) => Err(err.to_string()),
                        Err(join_err) => Err(format!(
                            "DEGRADED:workspace preparation task failed: {join_err}"
                        )),
                    };
                    let _ = done_tx.send(Some(mapped));
                });

                let prep = done_rx
                    .wait_for(|v| v.is_some())
                    .await
                    .ok()
                    .and_then(|v| v.clone());
                match prep {
                    Some(Ok(ws)) => {
                        let workdir = ws.src_dir.clone();
                        let iso = ws.attempt_iso.clone();
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::Local {
                                workspace: ws,
                                // Safe until executor actually starts; flipped to false right
                                // before invoking `executor.execute(...)`.
                                stop_and_clean_confirmed: true,
                                degrade_reason: None,
                            },
                        )
                        .await;
                        (workdir, iso)
                    }
                    Some(Err(err_msg)) if err_msg.starts_with("DEGRADED:") => {
                        let reason = err_msg
                            .strip_prefix("DEGRADED:")
                            .unwrap_or(&err_msg)
                            .to_owned();
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::AlreadyDegraded {
                                reason: reason.clone(),
                            },
                        )
                        .await;
                        Self::emit_diagnostic_output(
                            &emitter,
                            &format!("workspace preparation degraded: {reason}"),
                            Duration::from_millis(25),
                        )
                        .await;
                        return TaskExecutionOutcome {
                            success: false,
                            exit_code: None,
                        };
                    }
                    Some(Err(err_msg)) => {
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::NotPrepared,
                        )
                        .await;
                        Self::emit_diagnostic_output(
                            &emitter,
                            &format!("workspace preparation failed: {err_msg}"),
                            Duration::from_millis(250),
                        )
                        .await;
                        return TaskExecutionOutcome {
                            success: false,
                            exit_code: None,
                        };
                    }
                    None => {
                        let reason = "workspace preparation channel closed unexpectedly".to_owned();
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::AlreadyDegraded {
                                reason: reason.clone(),
                            },
                        )
                        .await;
                        Self::emit_diagnostic_output(
                            &emitter,
                            &format!("workspace preparation degraded: {reason}"),
                            Duration::from_millis(25),
                        )
                        .await;
                        return TaskExecutionOutcome {
                            success: false,
                            exit_code: None,
                        };
                    }
                }
            }
            WorkspaceBackendRunnerInner::Scorpio { provider, .. } => {
                let iso = match derive_attempt_iso(&assignment.attempt_id) {
                    Ok(iso) => iso,
                    Err(err) => {
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::NotPrepared,
                        )
                        .await;
                        Self::emit_diagnostic_output(
                            &emitter,
                            &format!("invalid attempt isolation id: {err}"),
                            Duration::from_millis(250),
                        )
                        .await;
                        return TaskExecutionOutcome {
                            success: false,
                            exit_code: None,
                        };
                    }
                };
                let aborted_flag = Arc::new(AtomicBool::new(false));
                let aborted_flag_spawn = Arc::clone(&aborted_flag);
                let (done_tx, mut done_rx) =
                    watch::channel::<Option<Result<ProvisionedScorpioWorkspace, String>>>(None);
                self.record_attempt_state(
                    &assignment.attempt_id,
                    AttemptCleanupState::PreparingScorpio {
                        attempt_id: assignment.attempt_id.clone(),
                        aborted_by_cleanup: aborted_flag,
                        done_rx: done_rx.clone(),
                    },
                )
                .await;

                // Spawn `create_workspace` in an independent task so aborting `run` NEVER cancels
                // the HTTP POST mid-flight (leaving an untracked remote creation without
                // reconciliation or degradation).
                let provider_owned = Arc::clone(provider);
                let source_owned = assignment.source.clone();
                tokio::spawn(async move {
                    let res = provider_owned.create_workspace(source_owned.as_ref()).await;
                    let mapped = match res {
                        Ok(ws) => {
                            if aborted_flag_spawn.load(Ordering::Acquire) {
                                // Cleanup already timed out and degraded the coordinator: persist
                                // dirty record & degrade provider for this late-created workspace.
                                let _ = provider_owned
                                    .release_workspace(&ws.workspace_id, false)
                                    .await;
                            }
                            Ok(ws)
                        }
                        Err(ScorpioError::Degraded { reason }) => Err(format!("DEGRADED:{reason}")),
                        Err(err) => {
                            if let Some(reason) = provider_owned.degraded_reason() {
                                Err(format!("DEGRADED:{reason}"))
                            } else {
                                Err(err.to_string())
                            }
                        }
                    };
                    let _ = done_tx.send(Some(mapped));
                });

                let created = done_rx
                    .wait_for(|v| v.is_some())
                    .await
                    .ok()
                    .and_then(|v| v.clone());
                match created {
                    Some(Ok(ws)) => {
                        let workdir = ws.mountpoint.clone();
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::Scorpio {
                                workspace: ws,
                                stop_and_clean_confirmed: true,
                                degrade_reason: None,
                            },
                        )
                        .await;
                        (workdir, iso)
                    }
                    Some(Err(err_msg)) if err_msg.starts_with("DEGRADED:") => {
                        let reason = err_msg
                            .strip_prefix("DEGRADED:")
                            .unwrap_or(&err_msg)
                            .to_owned();
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::AlreadyDegraded {
                                reason: reason.clone(),
                            },
                        )
                        .await;
                        Self::emit_diagnostic_output(
                            &emitter,
                            &format!("scorpiofs workspace degraded: {reason}"),
                            Duration::from_millis(25),
                        )
                        .await;
                        return TaskExecutionOutcome {
                            success: false,
                            exit_code: None,
                        };
                    }
                    Some(Err(err_msg)) => {
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::NotPrepared,
                        )
                        .await;
                        Self::emit_diagnostic_output(
                            &emitter,
                            &format!("scorpiofs workspace preparation failed: {err_msg}"),
                            Duration::from_millis(250),
                        )
                        .await;
                        return TaskExecutionOutcome {
                            success: false,
                            exit_code: None,
                        };
                    }
                    None => {
                        let reason =
                            "scorpiofs create_workspace channel closed unexpectedly".to_owned();
                        self.record_attempt_state(
                            &assignment.attempt_id,
                            AttemptCleanupState::AlreadyDegraded {
                                reason: reason.clone(),
                            },
                        )
                        .await;
                        Self::emit_diagnostic_output(
                            &emitter,
                            &format!("scorpiofs workspace degraded: {reason}"),
                            Duration::from_millis(25),
                        )
                        .await;
                        return TaskExecutionOutcome {
                            success: false,
                            exit_code: None,
                        };
                    }
                }
            }
        };

        // If cancelled while preparing workspace (before executor started), keep
        // `stop_and_clean_confirmed = true` so the unused workspace is cleaned cleanly.
        if cancel_rx.borrow().is_some() {
            return TaskExecutionOutcome {
                success: false,
                exit_code: None,
            };
        }

        // 2. Fail-closed BEFORE starting execution: if the coordinator forcibly aborts this task
        //    before `executor.execute` confirms stop, `cleanup` MUST preserve the workspace.
        self.mark_attempt_unconfirmed(
            &assignment.attempt_id,
            "executor_aborted_before_stop_confirmation".to_owned(),
        )
        .await;

        let exec_cancel = CancellationToken::new();
        let cancel_bridge = {
            let token = exec_cancel.clone();
            tokio::spawn(async move {
                if cancel_rx.wait_for(|r| r.is_some()).await.is_ok() {
                    token.cancel();
                }
            })
        };

        let (event_tx, mut event_rx) = mpsc::channel::<ExecutionEvent>(self.event_channel_capacity);
        let forwarder = {
            let emitter = emitter.clone();
            tokio::spawn(async move {
                while let Some(ev) = event_rx.recv().await {
                    if emitter.is_aborted() {
                        // Drain remaining buffered events without blocking the cancelling executor.
                        continue;
                    }
                    let res = match ev {
                        ExecutionEvent::TargetProgress(update) => {
                            emitter.emit_target_status(update).await
                        }
                        ExecutionEvent::OutputChunk(chunk) => {
                            emitter.emit_output(chunk).await.map(|_| ())
                        }
                    };
                    if res.is_err() {
                        // Continue draining so the executor never stalls on a full channel.
                        continue;
                    }
                }
            })
        };

        let req = ExecutionRequest {
            compile_scope: crate::executor::compile_scope::for_assignment(
                &assignment.environment_id,
                assignment.source.as_ref(),
            ),
            attempt_id: assignment.attempt_id.clone(),
            attempt_iso,
            workdir,
            operation: assignment.operation,
            targets: assignment.targets.clone(),
            timeout: self.build_timeout,
        };

        let exec_res = self
            .executor
            .execute(req, event_tx, exec_cancel.clone())
            .await;

        cancel_bridge.abort();

        match exec_res {
            Ok(outcome) => {
                // `event_tx` has been dropped by `execute`; wait for the forwarder to flush all
                // emitted TargetStatus/Output frames into `emitter` BEFORE returning so `Complete`
                // is ordered strictly after the final output/status frame.
                let _ = forwarder.await;
                self.mark_attempt_confirmed(&assignment.attempt_id).await;
                TaskExecutionOutcome {
                    success: outcome.success && !outcome.cancelled,
                    exit_code: if outcome.cancelled {
                        None
                    } else {
                        outcome.exit_code
                    },
                }
            }
            Err(err) if err.requires_workspace_preservation_and_degrade() => {
                // Persist `.worker_dirty_workspaces.json` and degrade the workspace backend
                // IMMEDIATELY before touching a potentially stalled outbound forwarder or letting
                // the coordinator attempt to send `Complete(success=false)`.
                let reason = format!("{}: {}", err.dirty_reason_tag(), err);
                self.preserve_and_degrade_immediately(&assignment.attempt_id, reason.clone())
                    .await;
                let mut forwarder = forwarder;
                if tokio::time::timeout(Duration::from_millis(25), &mut forwarder)
                    .await
                    .is_err()
                {
                    forwarder.abort();
                }
                Self::emit_diagnostic_output(
                    &emitter,
                    &format!("execution degraded: {reason}"),
                    Duration::from_millis(25),
                )
                .await;
                TaskExecutionOutcome {
                    success: false,
                    exit_code: None,
                }
            }
            Err(err) => {
                // `InvalidRequest` or `ConfirmedFailure`: process is confirmed stopped.
                let _ = forwarder.await;
                self.mark_attempt_confirmed(&assignment.attempt_id).await;
                Self::emit_diagnostic_output(
                    &emitter,
                    &format!("execution failed: {err}"),
                    Duration::from_millis(250),
                )
                .await;
                TaskExecutionOutcome {
                    success: false,
                    exit_code: None,
                }
            }
        }
    }

    async fn cleanup(
        &self,
        assignment: &TaskAssignment,
        _abort_reason: Option<AbortReason>,
    ) -> CleanupStatus {
        let state = self
            .active_attempts
            .lock()
            .await
            .remove(&assignment.attempt_id);

        match state {
            None | Some(AttemptCleanupState::NotPrepared) => match &self.workspace_backend.inner {
                WorkspaceBackendRunnerInner::Local(ws_mgr) => {
                    if let Some(reason) = ws_mgr.degraded_reason() {
                        CleanupStatus::FailedDegraded { reason }
                    } else {
                        CleanupStatus::Clean
                    }
                }
                WorkspaceBackendRunnerInner::Scorpio {
                    provider,
                    workspace_manager,
                } => {
                    if let Some(reason) = provider
                        .degraded_reason()
                        .or_else(|| workspace_manager.degraded_reason())
                    {
                        CleanupStatus::FailedDegraded { reason }
                    } else {
                        CleanupStatus::Clean
                    }
                }
            },
            Some(AttemptCleanupState::AlreadyDegraded { reason }) => {
                CleanupStatus::FailedDegraded { reason }
            }
            Some(AttemptCleanupState::PreparingLocal {
                attempt_id,
                aborted_by_cleanup,
                mut done_rx,
            }) => {
                let WorkspaceBackendRunnerInner::Local(ws_mgr) = &self.workspace_backend.inner
                else {
                    return CleanupStatus::FailedDegraded {
                        reason: "workspace backend mismatch during aborted local prepare"
                            .to_owned(),
                    };
                };
                let ws_mgr = Arc::clone(ws_mgr);
                let waited = tokio::time::timeout(
                    self.prepare_abort_cleanup_wait,
                    done_rx.wait_for(|v| v.is_some()),
                )
                .await
                .ok()
                .and_then(|res| res.ok().map(|guard| guard.clone()));
                match waited {
                    Some(Some(Ok(_))) => {
                        // Prepare finished and executor never started: delete cleanly.
                        let id = attempt_id.clone();
                        match tokio::task::spawn_blocking(move || {
                            ws_mgr.cleanup_attempt_for_executor(&id, true, None)
                        })
                        .await
                        {
                            Ok(Ok(())) => CleanupStatus::Clean,
                            Ok(Err(err)) => CleanupStatus::FailedDegraded {
                                reason: err.to_string(),
                            },
                            Err(join_err) => CleanupStatus::FailedDegraded {
                                reason: format!(
                                    "aborted local prepare cleanup task failed: {join_err}"
                                ),
                            },
                        }
                    }
                    Some(Some(Err(err_msg))) if err_msg.starts_with("DEGRADED:") => {
                        CleanupStatus::FailedDegraded {
                            reason: err_msg
                                .strip_prefix("DEGRADED:")
                                .unwrap_or(&err_msg)
                                .to_owned(),
                        }
                    }
                    Some(Some(Err(_))) => {
                        if let Some(reason) = ws_mgr.degraded_reason() {
                            CleanupStatus::FailedDegraded { reason }
                        } else {
                            CleanupStatus::Clean
                        }
                    }
                    Some(None) => CleanupStatus::FailedDegraded {
                        reason: "local prepare outcome unavailable after abort".to_owned(),
                    },
                    None => {
                        // Prepare still blocked after grace wait: signal background prepare task
                        // to persist dirty marker if it later succeeds, persist dirty marker now,
                        // and fail closed into Degraded immediately.
                        aborted_by_cleanup.store(true, Ordering::Release);
                        let id = attempt_id.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            ws_mgr.cleanup_attempt_for_executor(
                                &id,
                                false,
                                Some("aborted_during_local_prepare"),
                            )
                        })
                        .await;
                        CleanupStatus::FailedDegraded {
                            reason: format!(
                                "aborted while preparing local attempt '{attempt_id}'; timed out waiting for prepare"
                            ),
                        }
                    }
                }
            }
            Some(AttemptCleanupState::PreparingScorpio {
                attempt_id,
                aborted_by_cleanup,
                mut done_rx,
            }) => {
                let WorkspaceBackendRunnerInner::Scorpio {
                    provider,
                    workspace_manager,
                } = &self.workspace_backend.inner
                else {
                    return CleanupStatus::FailedDegraded {
                        reason: "workspace backend mismatch during aborted scorpio prepare"
                            .to_owned(),
                    };
                };
                let waited = tokio::time::timeout(
                    self.prepare_abort_cleanup_wait,
                    done_rx.wait_for(|v| v.is_some()),
                )
                .await
                .ok()
                .and_then(|res| res.ok().map(|guard| guard.clone()));
                match waited {
                    Some(Some(Ok(ws))) => {
                        // `create_workspace` finished and executor never started: destroy
                        // cleanly under exclusive `control_lock` (or degrade if destroy fails).
                        match provider.release_workspace(&ws.workspace_id, true).await {
                            Ok(()) => CleanupStatus::Clean,
                            Err(err) => CleanupStatus::FailedDegraded {
                                reason: err.to_string(),
                            },
                        }
                    }
                    Some(Some(Err(err_msg))) if err_msg.starts_with("DEGRADED:") => {
                        CleanupStatus::FailedDegraded {
                            reason: err_msg
                                .strip_prefix("DEGRADED:")
                                .unwrap_or(&err_msg)
                                .to_owned(),
                        }
                    }
                    Some(Some(Err(_))) => {
                        if let Some(reason) = provider
                            .degraded_reason()
                            .or_else(|| workspace_manager.degraded_reason())
                        {
                            CleanupStatus::FailedDegraded { reason }
                        } else {
                            CleanupStatus::Clean
                        }
                    }
                    Some(None) => CleanupStatus::FailedDegraded {
                        reason: "scorpiofs create outcome unavailable after abort".to_owned(),
                    },
                    None => {
                        // `create_workspace` is still in flight (holding `provider.control_lock`):
                        // set `aborted_by_cleanup` AND immediately persist the durable `"scorpiofs"`
                        // dirty record directly via `workspace_manager` (which uses
                        // `.worker_recovery.lock`, NEVER waiting on `control_lock`!) BEFORE
                        // returning `FailedDegraded`, guaranteeing restart durability even if the
                        // worker restarts while the remote POST is still blocked!
                        aborted_by_cleanup.store(true, Ordering::Release);
                        let ws_mgr = Arc::clone(workspace_manager);
                        let id = attempt_id.clone();
                        let persist_res = tokio::task::spawn_blocking(move || {
                            ws_mgr.cleanup_attempt_for_executor(
                                &id,
                                false,
                                Some("aborted_scorpio_create_in_flight"),
                            )
                        })
                        .await;
                        let detail = match persist_res {
                            Ok(Err(err)) => format!(" ({err})"),
                            Ok(Ok(())) => String::new(),
                            Err(join_err) => format!(" (persist join error: {join_err})"),
                        };
                        CleanupStatus::FailedDegraded {
                            reason: format!(
                                "aborted while scorpiofs create_workspace for '{attempt_id}' was still in flight{detail}"
                            ),
                        }
                    }
                }
            }
            Some(AttemptCleanupState::Local {
                workspace,
                stop_and_clean_confirmed,
                degrade_reason,
            }) => {
                let WorkspaceBackendRunnerInner::Local(ws_mgr) = &self.workspace_backend.inner
                else {
                    return CleanupStatus::FailedDegraded {
                        reason: "workspace backend mismatch during local cleanup".to_owned(),
                    };
                };
                let ws_mgr = Arc::clone(ws_mgr);
                let attempt_id = workspace.attempt_id;
                let reason_owned = degrade_reason.clone();
                let res = tokio::task::spawn_blocking(move || {
                    ws_mgr.cleanup_attempt_for_executor(
                        &attempt_id,
                        stop_and_clean_confirmed,
                        reason_owned.as_deref(),
                    )
                })
                .await;
                match res {
                    Ok(Ok(())) => CleanupStatus::Clean,
                    Ok(Err(err)) => CleanupStatus::FailedDegraded {
                        reason: err.to_string(),
                    },
                    Err(join_err) => CleanupStatus::FailedDegraded {
                        reason: format!("workspace cleanup task failed: {join_err}"),
                    },
                }
            }
            Some(AttemptCleanupState::Scorpio {
                workspace,
                stop_and_clean_confirmed,
                degrade_reason,
            }) => {
                let WorkspaceBackendRunnerInner::Scorpio { provider, .. } =
                    &self.workspace_backend.inner
                else {
                    return CleanupStatus::FailedDegraded {
                        reason: "workspace backend mismatch during scorpiofs cleanup".to_owned(),
                    };
                };
                match provider
                    .release_workspace(&workspace.workspace_id, stop_and_clean_confirmed)
                    .await
                {
                    Ok(()) => CleanupStatus::Clean,
                    Err(err) => {
                        let reason = match degrade_reason {
                            Some(exec_reason) => format!("{exec_reason}; {err}"),
                            None => err.to_string(),
                        };
                        CleanupStatus::FailedDegraded { reason }
                    }
                }
            }
        }
    }
}
