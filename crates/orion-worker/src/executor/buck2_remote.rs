use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::Client;
use reqwest::redirect::Policy;
use tokio::sync::{Mutex as AsyncMutex, mpsc};
use url::Url;
use uuid::Uuid;

use crate::executor::buck2_agent::{
    AgentErrorResponse, AgentExecEvent, AgentExecRequest, CancelExecResponse, ReconcileRequest,
    ReconcileResponse, validate_attempt_iso, validate_exec_id, validate_worker_target,
};
use crate::executor::chunker::{ChunkAccumulator, OutputChunkerConfig};
use crate::executor::{
    BuildExecutor, ExecError, ExecutionEvent, ExecutionOutcome, ExecutionRequest,
};
use crate::libra::CancellationToken;

/// Default connect timeout for internal `buck2-agent` HTTP calls.
pub const DEFAULT_REMOTE_AGENT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Default timeout for `POST /v1/reconcile`.
pub const DEFAULT_REMOTE_AGENT_RECONCILE_TIMEOUT: Duration = Duration::from_secs(20);

/// Default timeout for `POST /v1/exec/{exec_id}/cancel`. This must exceed the agent's default
/// handshake, process-group cancellation, and settlement budget so the client does not time out
/// before the agent can return a definitive cleanup result.
pub const DEFAULT_REMOTE_AGENT_CANCEL_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum size of a single NDJSON line accepted from `buck2-agent` (`256 KiB`).
pub const DEFAULT_MAX_NDJSON_LINE_BYTES: usize = 256 * 1024;

/// Maximum size of a bounded JSON/error response body from `buck2-agent` (`64 KiB`).
pub const DEFAULT_MAX_AGENT_RESPONSE_BYTES: usize = 64 * 1024;

/// Configuration for [`RemoteBuck2Executor`].
#[derive(Debug, Clone)]
pub struct RemoteBuck2Config {
    pub agent_base_url: Url,
    pub worker_boot_seq: u64,
    pub session_id: String,
    pub connect_timeout: Duration,
    pub reconcile_timeout: Duration,
    pub cancel_timeout: Duration,
    pub chunker_config: OutputChunkerConfig,
    pub max_ndjson_line_bytes: usize,
    pub max_response_bytes: usize,
}

impl RemoteBuck2Config {
    pub fn new(agent_base_url: Url, worker_boot_seq: u64) -> Self {
        Self {
            agent_base_url,
            worker_boot_seq,
            session_id: Uuid::new_v4().to_string(),
            connect_timeout: DEFAULT_REMOTE_AGENT_CONNECT_TIMEOUT,
            reconcile_timeout: DEFAULT_REMOTE_AGENT_RECONCILE_TIMEOUT,
            cancel_timeout: DEFAULT_REMOTE_AGENT_CANCEL_TIMEOUT,
            chunker_config: OutputChunkerConfig::default(),
            max_ndjson_line_bytes: DEFAULT_MAX_NDJSON_LINE_BYTES,
            max_response_bytes: DEFAULT_MAX_AGENT_RESPONSE_BYTES,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReconciledGeneration {
    worker_boot_seq: u64,
    session_id: String,
    agent_epoch: u64,
    reconcile_seq: u64,
}

/// Sequence-monotone reconciliation state guard.
///
/// Even in addition to serializing `reconcile_startup()` via `reconcile_mutex`, every state
/// transition is strictly gated by `reconcile_seq >= last_applied_seq` so a delayed older response
/// can NEVER overwrite a newer epoch or repopulate a generation cleared by a newer failure.
#[derive(Debug, Default)]
struct GenerationState {
    active: Option<ReconciledGeneration>,
    last_applied_seq: u64,
}

impl GenerationState {
    fn begin_reconcile(&mut self, reconcile_seq: u64) {
        if reconcile_seq >= self.last_applied_seq {
            self.last_applied_seq = reconcile_seq;
            self.active = None;
        }
    }

    fn apply_success(&mut self, gen_record: ReconciledGeneration) -> bool {
        if gen_record.reconcile_seq < self.last_applied_seq {
            return false;
        }
        self.last_applied_seq = gen_record.reconcile_seq;
        self.active = Some(gen_record);
        true
    }

    fn apply_failure(&mut self, reconcile_seq: u64) {
        if reconcile_seq >= self.last_applied_seq {
            self.last_applied_seq = reconcile_seq;
            self.active = None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DownstreamState {
    Open,
    Stalled,
    Closed,
}

/// Remote `buck2-agent` HTTP+NDJSON [`BuildExecutor`] client.
///
/// Enforces:
/// - No HTTP redirects (`Policy::none()`), bounded JSON/NDJSON line lengths,
/// - Serialized, sequence-monotone `POST /v1/reconcile` with stable unique `session_id` (UUID) +
///   strictly increasing `reconcile_seq`, saving `agent_epoch` ONLY on `200 clean`,
/// - Attaching `(session_id, agent_epoch)` on every `POST /v1/exec` (fail-closed on `409`),
/// - Bounded, cancellation- & deadline-aware streaming through [`ChunkAccumulator`] (`<= 8 KiB`,
///   `<= 250ms`, `64 MiB` cap + non-deadlocking drain even when downstream receiver is stalled),
/// - `cleanup_ok == false` -> [`ExecError::CleanupFailedDegraded`] (NEVER `success = true`),
/// - Cancel, timeout, or premature NDJSON EOF/stream error before `Exit` -> immediately calls
///   `POST /v1/exec/{exec_id}/cancel` (taking strict priority over output flushing) and returns
///   [`ExecError::UnconfirmedStop`] unless `/cancel` confirms `200` with `cleanup_ok == true`.
#[derive(Debug)]
pub struct RemoteBuck2Executor {
    base_url: Url,
    client: Client,
    session_id: String,
    default_boot_seq: u64,
    next_reconcile_seq: AtomicU64,
    reconcile_mutex: Arc<AsyncMutex<()>>,
    reconcile_timeout: Duration,
    cancel_timeout: Duration,
    chunker_config: OutputChunkerConfig,
    max_ndjson_line_bytes: usize,
    max_response_bytes: usize,
    generation: Arc<AsyncMutex<GenerationState>>,
}

impl RemoteBuck2Executor {
    pub fn new(config: RemoteBuck2Config) -> Result<Self, ExecError> {
        let base_url = validate_agent_base_url(&config.agent_base_url)?;
        if let Err(err) = orion_contracts::ids::validate_id("session_id", &config.session_id) {
            return Err(ExecError::InvalidRequest {
                reason: format!("invalid remote executor session_id: {}", err.error.message),
            });
        }
        let chunker_config = config
            .chunker_config
            .validated()
            .map_err(|reason| ExecError::InvalidRequest { reason })?;
        if config.max_ndjson_line_bytes < 1024 {
            return Err(ExecError::InvalidRequest {
                reason: "max_ndjson_line_bytes must be >= 1024".to_owned(),
            });
        }
        if config.max_response_bytes < 1024 {
            return Err(ExecError::InvalidRequest {
                reason: "max_response_bytes must be >= 1024".to_owned(),
            });
        }

        let client = Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .connect_timeout(config.connect_timeout)
            .build()
            .map_err(|err| ExecError::Degraded {
                reason: format!("failed building buck2-agent HTTP client: {err}"),
            })?;

        Ok(Self {
            base_url,
            client,
            session_id: config.session_id,
            default_boot_seq: config.worker_boot_seq,
            next_reconcile_seq: AtomicU64::new(1),
            reconcile_mutex: Arc::new(AsyncMutex::new(())),
            reconcile_timeout: config.reconcile_timeout,
            cancel_timeout: config.cancel_timeout,
            chunker_config,
            max_ndjson_line_bytes: config.max_ndjson_line_bytes,
            max_response_bytes: config.max_response_bytes,
            generation: Arc::new(AsyncMutex::new(GenerationState::default())),
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub async fn current_agent_epoch(&self) -> Option<u64> {
        self.generation
            .lock()
            .await
            .active
            .as_ref()
            .map(|g| g.agent_epoch)
    }

    /// Calls `POST /v1/reconcile { worker_boot_seq, session_id, reconcile_seq }` using this
    /// executor's stable UUID `session_id` and strictly monotonically increasing `reconcile_seq`.
    ///
    /// Serialized via `reconcile_mutex` and sequence-gated inside `GenerationState` so overlapping
    /// calls can NEVER publish an obsolete epoch or undo a newer failure, and concurrent
    /// `execute()` calls cannot use a stale generation while reconciliation is in flight.
    pub async fn reconcile_startup(
        &self,
        worker_boot_seq: u64,
    ) -> Result<ReconcileResponse, ExecError> {
        if worker_boot_seq == 0 {
            return Err(ExecError::InvalidRequest {
                reason: "worker_boot_seq must be >= 1".to_owned(),
            });
        }
        let _reconcile_guard = self.reconcile_mutex.lock().await;
        let reconcile_seq = self.next_reconcile_seq.fetch_add(1, Ordering::AcqRel);
        self.generation.lock().await.begin_reconcile(reconcile_seq);

        let url = self.endpoint_url("v1/reconcile")?;
        let req_body = ReconcileRequest {
            worker_boot_seq,
            session_id: self.session_id.clone(),
            reconcile_seq,
        };

        let deadline = Instant::now() + self.reconcile_timeout;
        let send_wait = deadline.saturating_duration_since(Instant::now());
        let resp =
            match tokio::time::timeout(send_wait, self.client.post(url).json(&req_body).send())
                .await
            {
                Ok(Ok(resp)) => resp,
                Ok(Err(err)) => {
                    self.generation.lock().await.apply_failure(reconcile_seq);
                    return Err(ExecError::Degraded {
                        reason: format!("POST /v1/reconcile transport error: {err}"),
                    });
                }
                Err(_) => {
                    self.generation.lock().await.apply_failure(reconcile_seq);
                    return Err(ExecError::Degraded {
                        reason: format!(
                            "POST /v1/reconcile timed out after {:?}",
                            self.reconcile_timeout
                        ),
                    });
                }
            };

        let status = resp.status();
        let body_wait = deadline.saturating_duration_since(Instant::now());
        let body = match read_bounded_body(resp, self.max_response_bytes, body_wait).await {
            Ok(body) => body,
            Err(reason) => {
                self.generation.lock().await.apply_failure(reconcile_seq);
                return Err(ExecError::Degraded {
                    reason: format!("POST /v1/reconcile body error: {reason}"),
                });
            }
        };

        if status != reqwest::StatusCode::OK {
            self.generation.lock().await.apply_failure(reconcile_seq);
            let detail = summarize_agent_error(&body);
            return Err(ExecError::Degraded {
                reason: format!(
                    "POST /v1/reconcile rejected with HTTP {}: {}",
                    status.as_u16(),
                    detail
                ),
            });
        }

        let parsed: ReconcileResponse = match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(err) => {
                self.generation.lock().await.apply_failure(reconcile_seq);
                return Err(ExecError::Degraded {
                    reason: format!("POST /v1/reconcile returned invalid JSON: {err}"),
                });
            }
        };

        if parsed.status != "clean"
            || parsed.worker_boot_seq != worker_boot_seq
            || parsed.session_id != self.session_id
            || parsed.reconcile_seq != reconcile_seq
            || parsed.agent_epoch == 0
        {
            self.generation.lock().await.apply_failure(reconcile_seq);
            return Err(ExecError::Degraded {
                reason: format!(
                    "POST /v1/reconcile returned unexpected response fields: status='{}', boot_seq={}, session='{}', reconcile_seq={}, epoch={}",
                    parsed.status,
                    parsed.worker_boot_seq,
                    parsed.session_id,
                    parsed.reconcile_seq,
                    parsed.agent_epoch
                ),
            });
        }

        let applied = self
            .generation
            .lock()
            .await
            .apply_success(ReconciledGeneration {
                worker_boot_seq,
                session_id: self.session_id.clone(),
                agent_epoch: parsed.agent_epoch,
                reconcile_seq,
            });
        if !applied {
            return Err(ExecError::Degraded {
                reason: format!(
                    "POST /v1/reconcile response seq={reconcile_seq} superseded by newer reconciliation"
                ),
            });
        }
        Ok(parsed)
    }

    async fn cancel_remote_exec(&self, exec_id: &str) -> Result<CancelExecResponse, String> {
        let path = format!("v1/exec/{exec_id}/cancel");
        let url = self.endpoint_url(&path).map_err(|e| e.to_string())?;
        let deadline = Instant::now() + self.cancel_timeout;
        let send_wait = deadline.saturating_duration_since(Instant::now());
        let resp = tokio::time::timeout(send_wait, self.client.post(url).send())
            .await
            .map_err(|_| {
                format!(
                    "POST /v1/exec/{exec_id}/cancel timed out after {:?}",
                    self.cancel_timeout
                )
            })?
            .map_err(|err| format!("POST /v1/exec/{exec_id}/cancel transport error: {err}"))?;

        let status = resp.status();
        let body_wait = deadline.saturating_duration_since(Instant::now());
        let body = read_bounded_body(resp, self.max_response_bytes, body_wait).await?;
        if status != reqwest::StatusCode::OK {
            return Err(format!(
                "POST /v1/exec/{exec_id}/cancel failed with HTTP {}: {}",
                status.as_u16(),
                summarize_agent_error(&body)
            ));
        }

        let parsed: CancelExecResponse = serde_json::from_slice(&body)
            .map_err(|err| format!("invalid /cancel JSON response: {err}"))?;
        if parsed.exec_id != exec_id {
            return Err(format!(
                "/cancel returned mismatched exec_id '{}' for expected '{exec_id}'",
                parsed.exec_id
            ));
        }
        if !parsed.cleanup_ok {
            return Err(format!(
                "/cancel returned cleanup_ok=false for exec '{exec_id}'"
            ));
        }
        Ok(parsed)
    }

    fn endpoint_url(&self, rel: &str) -> Result<Url, ExecError> {
        self.base_url
            .join(rel)
            .map_err(|err| ExecError::InvalidRequest {
                reason: format!("failed constructing buck2-agent endpoint '{rel}': {err}"),
            })
    }
}

#[async_trait]
impl BuildExecutor for RemoteBuck2Executor {
    async fn reconcile_startup(&self) -> Result<(), ExecError> {
        self.reconcile_startup(self.default_boot_seq)
            .await
            .map(|_| ())
    }

    async fn execute(
        &self,
        request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        // 1. Validate request inputs locally BEFORE sending anything to the agent.
        validate_exec_id(&request.attempt_id).map_err(|err| ExecError::InvalidRequest {
            reason: err.to_string(),
        })?;
        validate_attempt_iso(&request.attempt_iso).map_err(|err| ExecError::InvalidRequest {
            reason: err.to_string(),
        })?;
        if request.targets.is_empty() {
            return Err(ExecError::InvalidRequest {
                reason: "targets must not be empty".to_owned(),
            });
        }
        for t in &request.targets {
            validate_worker_target(t).map_err(|err| ExecError::InvalidRequest {
                reason: err.to_string(),
            })?;
        }
        if !request.workdir.is_absolute() {
            return Err(ExecError::InvalidRequest {
                reason: format!("workdir must be absolute: {}", request.workdir.display()),
            });
        }
        if request.timeout.is_zero() {
            return Err(ExecError::InvalidRequest {
                reason: "execution timeout must be > 0".to_owned(),
            });
        }

        // 2. Require a reconciled `(session_id, agent_epoch)` generation fence.
        let generation = {
            let guard = self.generation.lock().await;
            guard.active.clone().ok_or_else(|| ExecError::Degraded {
                reason: "remote buck2 executor has not completed reconcile_startup".to_owned(),
            })?
        };

        if cancel.is_cancelled() {
            return Ok(ExecutionOutcome {
                success: false,
                exit_code: None,
                cancelled: true,
                timed_out: false,
            });
        }

        let exec_id = request.attempt_id.clone();
        let exec_url = self.endpoint_url("v1/exec")?;
        let agent_req = AgentExecRequest {
            operation: request.operation,
            compile_scope: request.compile_scope,
            exec_id: exec_id.clone(),
            attempt_iso: request.attempt_iso.clone(),
            cwd: request.workdir.clone(),
            targets: request.targets.clone(),
            session_id: Some(generation.session_id.clone()),
            agent_epoch: Some(generation.agent_epoch),
        };

        let deadline = Instant::now() + request.timeout;

        // 3. Send `POST /v1/exec` (if cancelled/timed-out/dropped mid-send, fail-closed via
        //    `/cancel` so we never leave an orphaned remote build!).
        let send_fut = self.client.post(exec_url).json(&agent_req).send();
        let resp = tokio::select! {
            res = send_fut => match res {
                Ok(resp) => resp,
                Err(err) => {
                    // Request may or may not have reached agent; confirm stop via `/cancel`.
                    match self.cancel_remote_exec(&exec_id).await {
                        Ok(_) => {
                            return Err(ExecError::ConfirmedFailure {
                                reason: format!("POST /v1/exec transport error (confirmed stopped via /cancel): {err}"),
                            });
                        }
                        Err(cancel_err) => {
                            return Err(ExecError::UnconfirmedStop {
                                reason: format!(
                                    "POST /v1/exec transport error ({err}) and /cancel failed ({cancel_err})"
                                ),
                            });
                        }
                    }
                }
            },
            _ = cancel.cancelled() => {
                return match self.cancel_remote_exec(&exec_id).await {
                    Ok(_) => Ok(ExecutionOutcome {
                        success: false,
                        exit_code: None,
                        cancelled: true,
                        timed_out: false,
                    }),
                    Err(cancel_err) => Err(ExecError::UnconfirmedStop {
                        reason: format!("cancelled during POST /v1/exec send and /cancel failed: {cancel_err}"),
                    }),
                };
            }
            _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                return match self.cancel_remote_exec(&exec_id).await {
                    Ok(_) => Ok(ExecutionOutcome {
                        success: false,
                        exit_code: None,
                        cancelled: true,
                        timed_out: true,
                    }),
                    Err(cancel_err) => Err(ExecError::UnconfirmedStop {
                        reason: format!("timed out during POST /v1/exec send and /cancel failed: {cancel_err}"),
                    }),
                };
            }
        };

        let status = resp.status();
        if status != reqwest::StatusCode::OK {
            let body = read_bounded_body(resp, self.max_response_bytes, Duration::from_secs(5))
                .await
                .unwrap_or_default();
            let detail = summarize_agent_error(&body);
            if status == reqwest::StatusCode::BAD_REQUEST {
                return Err(ExecError::InvalidRequest {
                    reason: format!("buck2-agent rejected request (HTTP 400): {detail}"),
                });
            }
            // `409 STALE_WORKER_SESSION`, `409 RECONCILE_IN_PROGRESS`, `503 AGENT_DEGRADED`,
            // `3xx` redirects, and `5xx` all fail closed preserving the shared workspace!
            return Err(ExecError::Degraded {
                reason: format!(
                    "buck2-agent refused /v1/exec with HTTP {}: {}",
                    status.as_u16(),
                    detail
                ),
            });
        }

        // 4. Stream NDJSON events through `ChunkAccumulator` until terminal `AgentExecEvent::Exit`,
        //    cancellation, timeout, or stream error/premature EOF.
        let mut acc = ChunkAccumulator::new(self.chunker_config)
            .map_err(|reason| ExecError::InvalidRequest { reason })?;
        let mut stream = resp.bytes_stream();
        let mut line_buf: Vec<u8> = Vec::with_capacity(4096);
        let mut downstream = DownstreamState::Open;
        let delivery_wait = self.chunker_config.flush_interval;

        let abort_trigger: AbortTrigger = 'stream: loop {
            if cancel.is_cancelled() {
                break 'stream AbortTrigger::Cancelled;
            }
            let now = Instant::now();
            if now >= deadline {
                break 'stream AbortTrigger::TimedOut;
            }
            let remaining = deadline.saturating_duration_since(now);
            let next_flush = acc.next_flush_delay();

            let maybe_chunk = match next_flush {
                Some(flush_wait) => {
                    let wait = flush_wait.min(remaining);
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break 'stream AbortTrigger::Cancelled,
                        item = stream.next() => item,
                        _ = tokio::time::sleep(wait) => {
                            if Instant::now() >= deadline {
                                break 'stream AbortTrigger::TimedOut;
                            }
                            let chunks = acc.flush();
                            if let Err(trig) = emit_output_chunks_bounded(
                                &event_tx,
                                &mut downstream,
                                delivery_wait,
                                chunks,
                                &cancel,
                                deadline,
                            ).await {
                                break 'stream trig;
                            }
                            continue 'stream;
                        }
                    }
                }
                None => {
                    tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break 'stream AbortTrigger::Cancelled,
                        item = stream.next() => item,
                        _ = tokio::time::sleep(remaining) => break 'stream AbortTrigger::TimedOut,
                    }
                }
            };

            let bytes = match maybe_chunk {
                Some(Ok(b)) => b,
                Some(Err(err)) => {
                    break 'stream AbortTrigger::BrokenStream(format!(
                        "NDJSON stream read error: {err}"
                    ));
                }
                None => {
                    // Check if a trailing final line without '\n' arrived right before EOF.
                    if !line_buf.is_empty() {
                        match handle_ndjson_line(
                            &line_buf,
                            &mut acc,
                            &event_tx,
                            &mut downstream,
                            delivery_wait,
                            &cancel,
                            deadline,
                        )
                        .await
                        {
                            Ok(Some(terminal)) => return terminal,
                            Ok(None) => {}
                            Err(trig) => break 'stream trig,
                        }
                        line_buf.clear();
                    }
                    break 'stream AbortTrigger::BrokenStream(
                        "NDJSON stream reached premature EOF before terminal exit event".to_owned(),
                    );
                }
            };

            let mut slice = &bytes[..];
            while !slice.is_empty() {
                if let Some(nl_pos) = slice.iter().position(|&b| b == b'\n') {
                    if line_buf.len().saturating_add(nl_pos) > self.max_ndjson_line_bytes {
                        break 'stream AbortTrigger::BrokenStream(format!(
                            "NDJSON line exceeded limit of {} bytes",
                            self.max_ndjson_line_bytes
                        ));
                    }
                    line_buf.extend_from_slice(&slice[..nl_pos]);
                    slice = &slice[nl_pos + 1..];

                    match handle_ndjson_line(
                        &line_buf,
                        &mut acc,
                        &event_tx,
                        &mut downstream,
                        delivery_wait,
                        &cancel,
                        deadline,
                    )
                    .await
                    {
                        Ok(Some(terminal)) => return terminal,
                        Ok(None) => {}
                        Err(trig) => {
                            line_buf.clear();
                            break 'stream trig;
                        }
                    }
                    line_buf.clear();
                } else {
                    if line_buf.len().saturating_add(slice.len()) > self.max_ndjson_line_bytes {
                        break 'stream AbortTrigger::BrokenStream(format!(
                            "NDJSON line exceeded limit of {} bytes",
                            self.max_ndjson_line_bytes
                        ));
                    }
                    line_buf.extend_from_slice(slice);
                    break;
                }
            }
        };

        // Drop the HTTP response stream before issuing `/cancel`.
        drop(stream);
        self.handle_abort_trigger(
            &exec_id,
            abort_trigger,
            &mut acc,
            &event_tx,
            &mut downstream,
        )
        .await
    }
}

enum AbortTrigger {
    Cancelled,
    TimedOut,
    BrokenStream(String),
}

impl RemoteBuck2Executor {
    async fn handle_abort_trigger(
        &self,
        exec_id: &str,
        trigger: AbortTrigger,
        acc: &mut ChunkAccumulator,
        event_tx: &mpsc::Sender<ExecutionEvent>,
        downstream: &mut DownstreamState,
    ) -> Result<ExecutionOutcome, ExecError> {
        // Stop confirmation via `/cancel` takes strict priority over flushing output so a stalled
        // downstream event receiver can NEVER block cancelling or stopping the remote build!
        let cancel_result = self.cancel_remote_exec(exec_id).await;

        // Best-effort non-blocking flush of any remaining buffered output chunks.
        let remaining = acc.flush();
        try_emit_output_chunks_nonblocking(event_tx, downstream, remaining);

        match cancel_result {
            Ok(_) => match trigger {
                AbortTrigger::Cancelled => Ok(ExecutionOutcome {
                    success: false,
                    exit_code: None,
                    cancelled: true,
                    timed_out: false,
                }),
                AbortTrigger::TimedOut => Ok(ExecutionOutcome {
                    success: false,
                    exit_code: None,
                    cancelled: true,
                    timed_out: true,
                }),
                AbortTrigger::BrokenStream(reason) => Err(ExecError::ConfirmedFailure {
                    reason: format!("{reason} (confirmed stopped & cleaned via /cancel)"),
                }),
            },
            Err(cancel_err) => {
                let trigger_desc = match trigger {
                    AbortTrigger::Cancelled => "cancellation".to_owned(),
                    AbortTrigger::TimedOut => "execution timeout".to_owned(),
                    AbortTrigger::BrokenStream(r) => r,
                };
                Err(ExecError::UnconfirmedStop {
                    reason: format!(
                        "{trigger_desc}; /cancel failed to confirm stop/cleanup: {cancel_err}"
                    ),
                })
            }
        }
    }
}

async fn handle_ndjson_line(
    raw_line: &[u8],
    acc: &mut ChunkAccumulator,
    event_tx: &mpsc::Sender<ExecutionEvent>,
    downstream: &mut DownstreamState,
    delivery_wait: Duration,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<Option<Result<ExecutionOutcome, ExecError>>, AbortTrigger> {
    let trimmed = trim_ascii_whitespace(raw_line);
    if trimmed.is_empty() {
        return Ok(None);
    }
    let ev: AgentExecEvent = serde_json::from_slice(trimmed).map_err(|err| {
        AbortTrigger::BrokenStream(format!("malformed NDJSON event from buck2-agent: {err}"))
    })?;
    match ev {
        AgentExecEvent::Stdout { data } | AgentExecEvent::Stderr { data } => {
            let chunks = acc.push_str(&data);
            emit_output_chunks_bounded(
                event_tx,
                downstream,
                delivery_wait,
                chunks,
                cancel,
                deadline,
            )
            .await?;
            Ok(None)
        }
        AgentExecEvent::Exit {
            success,
            exit_code,
            cleanup_ok,
            cleanup_error,
        } => {
            let tail = acc.flush();
            let _ = emit_output_chunks_bounded(
                event_tx,
                downstream,
                delivery_wait,
                tail,
                cancel,
                deadline,
            )
            .await;
            if !cleanup_ok {
                let reason = cleanup_error
                    .unwrap_or_else(|| "buck2-agent reported cleanup_ok=false on exit".to_owned());
                return Ok(Some(Err(ExecError::CleanupFailedDegraded { reason })));
            }
            Ok(Some(Ok(ExecutionOutcome {
                success,
                exit_code,
                cancelled: false,
                timed_out: false,
            })))
        }
    }
}

async fn emit_output_chunks_bounded(
    event_tx: &mpsc::Sender<ExecutionEvent>,
    downstream: &mut DownstreamState,
    delivery_wait: Duration,
    chunks: Vec<String>,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Result<(), AbortTrigger> {
    if *downstream == DownstreamState::Closed {
        return Ok(());
    }
    for chunk in chunks {
        if chunk.is_empty() {
            continue;
        }
        if cancel.is_cancelled() {
            return Err(AbortTrigger::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(AbortTrigger::TimedOut);
        }
        match event_tx.try_send(ExecutionEvent::OutputChunk(chunk)) {
            Ok(()) => {
                *downstream = DownstreamState::Open;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                *downstream = DownstreamState::Closed;
                return Ok(());
            }
            Err(mpsc::error::TrySendError::Full(ev)) => {
                if *downstream == DownstreamState::Stalled {
                    continue;
                }
                let remaining = deadline.saturating_duration_since(now);
                let wait = delivery_wait.min(remaining);
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(AbortTrigger::Cancelled),
                    res = tokio::time::timeout(wait, event_tx.send(ev)) => {
                        match res {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) => {
                                *downstream = DownstreamState::Closed;
                                return Ok(());
                            }
                            Err(_) => {
                                if Instant::now() >= deadline {
                                    return Err(AbortTrigger::TimedOut);
                                }
                                *downstream = DownstreamState::Stalled;
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn try_emit_output_chunks_nonblocking(
    event_tx: &mpsc::Sender<ExecutionEvent>,
    downstream: &mut DownstreamState,
    chunks: Vec<String>,
) {
    if *downstream == DownstreamState::Closed {
        return;
    }
    for chunk in chunks {
        if chunk.is_empty() {
            continue;
        }
        match event_tx.try_send(ExecutionEvent::OutputChunk(chunk)) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Closed(_)) => {
                *downstream = DownstreamState::Closed;
                return;
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                *downstream = DownstreamState::Stalled;
            }
        }
    }
}

async fn read_bounded_body(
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
            return Err("timed out reading buck2-agent response body".to_owned());
        }
        let next = tokio::time::timeout(remaining, stream.next())
            .await
            .map_err(|_| "timed out reading buck2-agent response body".to_owned())?;
        match next {
            Some(Ok(chunk)) => {
                if out.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(format!(
                        "buck2-agent response body exceeded limit of {max_bytes} bytes"
                    ));
                }
                out.extend_from_slice(&chunk);
            }
            Some(Err(err)) => return Err(format!("response stream error: {err}")),
            None => return Ok(out),
        }
    }
}

fn summarize_agent_error(body: &[u8]) -> String {
    if let Ok(env) = serde_json::from_slice::<AgentErrorResponse>(body) {
        return format!("{}: {}", env.code, env.message);
    }
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "<empty body>".to_owned()
    } else if trimmed.len() > 256 {
        let mut end = 256;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    } else {
        trimmed.to_owned()
    }
}

fn trim_ascii_whitespace(bytes: &[u8]) -> &[u8] {
    let start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|b| !b.is_ascii_whitespace())
        .map_or(start, |i| i + 1);
    &bytes[start..end]
}

fn validate_agent_base_url(url: &Url) -> Result<Url, ExecError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(ExecError::InvalidRequest {
            reason: format!(
                "buck2-agent URL must use http or https scheme, got '{}'",
                url.scheme()
            ),
        });
    }
    if url.host_str().is_none() {
        return Err(ExecError::InvalidRequest {
            reason: "buck2-agent URL must contain a host".to_owned(),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ExecError::InvalidRequest {
            reason: "buck2-agent URL must not contain embedded credentials".to_owned(),
        });
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ExecError::InvalidRequest {
            reason: "buck2-agent URL must not contain query or fragment".to_owned(),
        });
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(ExecError::InvalidRequest {
            reason: format!(
                "buck2-agent URL must point to origin root '/', got path '{}'",
                url.path()
            ),
        });
    }
    let mut normalized = url.clone();
    normalized.set_path("/");
    Ok(normalized)
}

#[cfg(test)]
mod tests {
    use super::{GenerationState, ReconciledGeneration};

    #[test]
    fn generation_state_rejects_delayed_older_success_after_newer_success_or_failure() {
        let mut st = GenerationState::default();

        // Sequence 1 succeeds (epoch 10), then sequence 2 succeeds (epoch 20).
        st.begin_reconcile(1);
        assert!(st.apply_success(ReconciledGeneration {
            worker_boot_seq: 1,
            session_id: "sess-a".to_owned(),
            agent_epoch: 10,
            reconcile_seq: 1,
        }));
        st.begin_reconcile(2);
        assert_eq!(
            st.active, None,
            "starting newer reconcile clears prior active generation"
        );
        assert!(st.apply_success(ReconciledGeneration {
            worker_boot_seq: 1,
            session_id: "sess-a".to_owned(),
            agent_epoch: 20,
            reconcile_seq: 2,
        }));

        // Delayed older success (seq 1) MUST be ignored and MUST NOT revert epoch 20 -> 10.
        assert!(!st.apply_success(ReconciledGeneration {
            worker_boot_seq: 1,
            session_id: "sess-a".to_owned(),
            agent_epoch: 10,
            reconcile_seq: 1,
        }));
        assert_eq!(st.active.as_ref().map(|g| g.agent_epoch), Some(20));

        // Newer failure (seq 3) clears active generation; delayed older success (seq 2) MUST NOT
        // repopulate it!
        st.begin_reconcile(3);
        st.apply_failure(3);
        assert_eq!(st.active, None);
        assert!(!st.apply_success(ReconciledGeneration {
            worker_boot_seq: 1,
            session_id: "sess-a".to_owned(),
            agent_epoch: 20,
            reconcile_seq: 2,
        }));
        assert_eq!(st.active, None);

        // Older failure (seq 1) after newer success (seq 4) MUST NOT clear seq 4!
        st.begin_reconcile(4);
        assert!(st.apply_success(ReconciledGeneration {
            worker_boot_seq: 2,
            session_id: "sess-a".to_owned(),
            agent_epoch: 40,
            reconcile_seq: 4,
        }));
        st.apply_failure(1);
        assert_eq!(st.active.as_ref().map(|g| g.agent_epoch), Some(40));
    }
}
