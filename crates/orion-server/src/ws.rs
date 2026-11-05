use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::future::{Either, select};
use futures_util::lock::Mutex;
use futures_util::{SinkExt, StreamExt};
use orion_contracts::ids::validate_id;
use orion_contracts::{ErrorEnvelope, JwtClaims, WsMessage, decode_ws_message};
use orion_db::{ClaimResult, RegisterSession};
use tokio::sync::mpsc::{Permit, Receiver, Sender};

use crate::cursor::ensure_log_cursor;
use crate::http::{ApiError, AppState, authorize_with_policy};

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

const WORKER_OUTBOUND_CAPACITY: usize = 256;
const WS_PROTOCOL_PING_INTERVAL: Duration = Duration::from_secs(5);
const WS_PROTOCOL_PONG_TIMEOUT: Duration = Duration::from_secs(10);

type DispatchLock = Arc<Mutex<()>>;

#[derive(Clone)]
struct WorkerConnection {
    session_id: String,
    sender: Sender<WsMessage>,
    close: tokio::sync::watch::Sender<()>,
    dispatch: DispatchLock,
}

impl WorkerConnection {
    fn try_reserve(&self) -> orion_contracts::Result<Permit<'_, WsMessage>> {
        self.sender.try_reserve().map_err(|_| {
            self.close.send_replace(());
            ErrorEnvelope::new(
                ErrorEnvelope::UNAVAILABLE,
                "worker outbound channel is not available",
            )
        })
    }
}

struct WorkerReceiver {
    messages: Receiver<WsMessage>,
    closed: tokio::sync::watch::Receiver<()>,
}

#[derive(Clone, Default)]
pub(crate) struct WorkerRegistry {
    connections: Arc<Mutex<HashMap<(String, String), WorkerConnection>>>,
    dispatch_locks: Arc<Mutex<HashMap<(String, String), DispatchLock>>>,
}

impl WorkerRegistry {
    async fn connect(
        &self,
        environment_id: String,
        worker_id: String,
        session_id: String,
    ) -> WorkerReceiver {
        let (sender, messages) = tokio::sync::mpsc::channel(WORKER_OUTBOUND_CAPACITY);
        let (close, closed) = tokio::sync::watch::channel(());
        let key = (environment_id, worker_id);
        let dispatch = self
            .dispatch_locks
            .lock()
            .await
            .entry(key.clone())
            .or_default()
            .clone();
        let connection = WorkerConnection {
            session_id,
            sender,
            close,
            dispatch,
        };
        self.connections.lock().await.insert(key, connection);
        WorkerReceiver { messages, closed }
    }

    async fn get(&self, environment_id: &str, worker_id: &str) -> Option<WorkerConnection> {
        self.connections
            .lock()
            .await
            .get(&(environment_id.to_owned(), worker_id.to_owned()))
            .cloned()
    }

    async fn worker_ids(&self, environment_id: &str) -> Vec<String> {
        self.connections
            .lock()
            .await
            .keys()
            .filter(|(environment, _)| environment == environment_id)
            .map(|(_, worker_id)| worker_id.clone())
            .collect()
    }

    async fn remove(&self, session_id: &str) -> bool {
        let mut connections = self.connections.lock().await;
        let key = connections
            .iter()
            .find(|(_, connection)| connection.session_id == session_id)
            .map(|(key, _)| key.clone());
        if let Some(key) = key {
            connections.remove(&key);
            true
        } else {
            false
        }
    }
}

pub(crate) async fn workers(
    State(state): State<AppState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let (claims, _) = authorize_with_policy(
        &state,
        &headers,
        "runner.connect",
        state.runner_jwt_policy(),
    )?;
    Ok(upgrade.on_upgrade(move |socket| run_session(state, claims, socket)))
}

async fn run_session(state: AppState, claims: JwtClaims, socket: WebSocket) {
    let shutdown = state.shutdown().clone();
    tokio::select! {
        _ = shutdown.cancelled() => {}
        _ = run_session_inner(state, claims, socket) => {}
    }
}

async fn run_session_inner(state: AppState, claims: JwtClaims, mut socket: WebSocket) {
    let first = tokio::time::timeout(Duration::from_secs(5), socket.next()).await;
    let Some(Ok(Message::Text(text))) = first.ok().flatten() else {
        return;
    };
    let Ok(value) = serde_json::from_str(&text) else {
        return;
    };
    let Ok(WsMessage::Register {
        worker_id,
        hostname,
        environment_id,
        ..
    }) = decode_ws_message(&value)
    else {
        return;
    };
    if worker_id != claims.sub || environment_id != claims.environment_id {
        let _ = socket
            .send(Message::Text("invalid_jwt".to_owned().into()))
            .await;
        return;
    }
    let request_id = next_request_id();
    if validate_id("request_id", &request_id).is_err() {
        return;
    }
    let session_id = match state
        .db()
        .register_session(RegisterSession {
            environment_id: environment_id.clone(),
            worker_id: worker_id.clone(),
            hostname,
            credential_id: worker_id.clone(),
            request_id,
            actor: claims.sub,
        })
        .await
    {
        Ok(session_id) => session_id,
        Err(err) => {
            let _ = socket
                .send(Message::Text(err.code().to_owned().into()))
                .await;
            return;
        }
    };

    let mut tasks = state
        .workers()
        .connect(
            environment_id.clone(),
            worker_id.clone(),
            session_id.clone(),
        )
        .await;
    run_connection(&state, &environment_id, &worker_id, socket, &mut tasks).await;
    if state.workers().remove(&session_id).await {
        let _ = disconnect_session(&state, &environment_id, &worker_id, &session_id).await;
    }
}

async fn disconnect_session(
    state: &AppState,
    environment_id: &str,
    worker_id: &str,
    session_id: &str,
) -> orion_contracts::Result<()> {
    let mut txn = state.db().begin().await?;
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT session_id FROM worker_sessions
         WHERE environment_id = $1 AND worker_id = $2 AND session_id = $3
           AND status = 'connected'
         FOR UPDATE",
    )
    .bind(environment_id)
    .bind(worker_id)
    .bind(session_id)
    .fetch_optional(&mut *txn)
    .await
    .map_err(|_| ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "persistence operation failed"))?;
    if existing.is_none() {
        return Ok(());
    }
    let now = orion_db::Clock::now(&orion_db::SystemClock);
    if let Err(err) = state
        .db()
        .disconnect_in_txn(&mut txn, environment_id, worker_id, now)
        .await
    {
        if err.code() == ErrorEnvelope::NOT_FOUND {
            return Ok(());
        }
        return Err(err);
    }
    txn.commit()
        .await
        .map_err(|_| ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "persistence operation failed"))
}

async fn run_connection(
    state: &AppState,
    environment_id: &str,
    worker_id: &str,
    socket: WebSocket,
    tasks: &mut WorkerReceiver,
) {
    let Ok(mut current_claim) = try_dispatch(state, environment_id, worker_id).await else {
        return;
    };
    let (mut outgoing, mut incoming) = socket.split();
    let mut ping_interval = tokio::time::interval(WS_PROTOCOL_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping_interval.tick().await;
    let mut awaiting_pong = false;
    let pong_timeout = tokio::time::sleep(WS_PROTOCOL_PONG_TIMEOUT);
    tokio::pin!(pong_timeout);
    loop {
        let event = tokio::select! {
            _ = tasks.closed.changed() => break,
            _ = ping_interval.tick(), if !awaiting_pong => {
                if outgoing.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
                awaiting_pong = true;
                pong_timeout.as_mut().reset(
                    tokio::time::Instant::now() + WS_PROTOCOL_PONG_TIMEOUT,
                );
                continue;
            }
            _ = &mut pong_timeout, if awaiting_pong => break,
            event = select(incoming.next(), Box::pin(tasks.messages.recv())) => event,
        };
        match event {
            Either::Left((frame, _)) => match frame {
                Some(Ok(Message::Text(text))) => {
                    let Ok(value) = serde_json::from_str(&text) else {
                        continue;
                    };
                    let Ok(message) = decode_ws_message(&value) else {
                        continue;
                    };
                    match message {
                        WsMessage::Heartbeat {
                            worker_id: heartbeat_worker,
                            ..
                        } => {
                            if heartbeat_worker != worker_id {
                                if !send_code(&mut outgoing, "invalid_jwt").await {
                                    break;
                                }
                                continue;
                            }
                            let now = orion_db::Clock::now(&orion_db::SystemClock);
                            if let Err(err) =
                                state.db().heartbeat(environment_id, worker_id, now).await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            if let Ok(next_claim) =
                                try_dispatch(state, environment_id, worker_id).await
                            {
                                current_claim = next_claim;
                            }
                        }
                        WsMessage::Ack {
                            worker_id: ack_worker,
                            task_id,
                            attempt_id,
                            lease_id,
                            accepted,
                            ..
                        } => {
                            if !claim_matches(
                                current_claim.as_ref(),
                                worker_id,
                                &ack_worker,
                                &task_id,
                                &attempt_id,
                                &lease_id,
                            ) {
                                if !send_code(&mut outgoing, ErrorEnvelope::STALE_LEASE).await {
                                    break;
                                }
                                continue;
                            }
                            let claim = current_claim.as_ref().expect("claim checked above");
                            let now = orion_db::Clock::now(&orion_db::SystemClock);
                            if let Err(err) = state
                                .db()
                                .require_active_lease(
                                    environment_id,
                                    worker_id,
                                    &lease_id,
                                    &attempt_id,
                                    now,
                                )
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            if let Err(err) = state
                                .db()
                                .ack_lease(environment_id, worker_id, &lease_id, accepted, now)
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            debug_assert_eq!(claim.lease_id, lease_id);
                            if !accepted {
                                current_claim = None;
                            }
                        }
                        WsMessage::TargetStatus {
                            worker_id: status_worker,
                            task_id,
                            attempt_id,
                            lease_id,
                            target_path,
                            target_package,
                            target_name,
                            target_configuration,
                            category,
                            identifier,
                            action,
                            status,
                            ..
                        } => {
                            if !claim_matches(
                                current_claim.as_ref(),
                                worker_id,
                                &status_worker,
                                &task_id,
                                &attempt_id,
                                &lease_id,
                            ) {
                                if !send_code(&mut outgoing, ErrorEnvelope::STALE_LEASE).await {
                                    break;
                                }
                                continue;
                            }
                            let now = orion_db::Clock::now(&orion_db::SystemClock);
                            if let Err(err) = state
                                .db()
                                .require_active_lease(
                                    environment_id,
                                    worker_id,
                                    &lease_id,
                                    &attempt_id,
                                    now,
                                )
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            if let Err(err) = state
                                .db()
                                .upsert_target_status(orion_db::UpsertTargetStatus {
                                    environment_id: environment_id.to_owned(),
                                    attempt_id,
                                    lease_id,
                                    worker_id: status_worker,
                                    target_path,
                                    target_package,
                                    target_name,
                                    target_configuration,
                                    category,
                                    identifier,
                                    action,
                                    status,
                                })
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                        }
                        WsMessage::Output {
                            worker_id: output_worker,
                            task_id,
                            attempt_id,
                            lease_id,
                            sequence,
                            chunk,
                            ..
                        } => {
                            if !claim_matches(
                                current_claim.as_ref(),
                                worker_id,
                                &output_worker,
                                &task_id,
                                &attempt_id,
                                &lease_id,
                            ) {
                                if !send_code(&mut outgoing, ErrorEnvelope::STALE_LEASE).await {
                                    break;
                                }
                                continue;
                            }
                            let now = orion_db::Clock::now(&orion_db::SystemClock);
                            if let Err(err) = state
                                .db()
                                .require_active_lease(
                                    environment_id,
                                    worker_id,
                                    &lease_id,
                                    &attempt_id,
                                    now,
                                )
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            if let Err(err) =
                                ensure_log_cursor(state.db(), environment_id, &attempt_id).await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            let logs = match state.logs() {
                                Ok(logs) => logs,
                                Err(err) => {
                                    if !send_code(&mut outgoing, err.code()).await {
                                        break;
                                    }
                                    continue;
                                }
                            };
                            if let Err(err) = logs
                                .append_chunk(orion_logs::AppendChunk {
                                    environment_id: environment_id.to_owned(),
                                    attempt_id,
                                    worker_id: output_worker,
                                    lease_id,
                                    sequence,
                                    chunk,
                                    now,
                                })
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                        }
                        WsMessage::Complete {
                            worker_id: complete_worker,
                            task_id,
                            attempt_id,
                            lease_id,
                            success,
                            exit_code,
                            ..
                        } => {
                            if !claim_matches(
                                current_claim.as_ref(),
                                worker_id,
                                &complete_worker,
                                &task_id,
                                &attempt_id,
                                &lease_id,
                            ) {
                                if !send_code(&mut outgoing, ErrorEnvelope::STALE_LEASE).await {
                                    break;
                                }
                                continue;
                            }
                            let now = orion_db::Clock::now(&orion_db::SystemClock);
                            if let Err(err) = state
                                .db()
                                .require_active_lease(
                                    environment_id,
                                    worker_id,
                                    &lease_id,
                                    &attempt_id,
                                    now,
                                )
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            let logs = match state.logs() {
                                Ok(logs) => logs,
                                Err(err) => {
                                    if !send_code(&mut outgoing, err.code()).await {
                                        break;
                                    }
                                    continue;
                                }
                            };
                            if let Err(err) = logs
                                .finalize_logs(orion_logs::FinalizeLogs {
                                    environment_id: environment_id.to_owned(),
                                    attempt_id: attempt_id.clone(),
                                    worker_id: complete_worker.clone(),
                                    lease_id: lease_id.clone(),
                                    now,
                                })
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            if let Err(err) = state
                                .db()
                                .complete_attempt(orion_db::CompleteAttempt {
                                    environment_id: environment_id.to_owned(),
                                    worker_id: complete_worker,
                                    lease_id,
                                    success,
                                    exit_code,
                                    request_id: next_request_id(),
                                    actor: worker_id.to_owned(),
                                    now,
                                })
                                .await
                            {
                                if !send_code(&mut outgoing, err.code()).await {
                                    break;
                                }
                                continue;
                            }
                            current_claim = None;
                        }
                        _ => {}
                    }
                }
                Some(Ok(Message::Ping(payload))) => {
                    if outgoing.send(Message::Pong(payload)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Pong(payload))) if payload.is_empty() => {
                    awaiting_pong = false;
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            },
            Either::Right((Some(task), _)) => {
                if let WsMessage::Task {
                    task_id,
                    attempt_id,
                    lease_id,
                    ..
                } = &task
                {
                    current_claim = Some(ClaimResult {
                        task_id: task_id.clone(),
                        attempt_id: attempt_id.clone(),
                        lease_id: lease_id.clone(),
                    });
                }
                let Ok(text) = serde_json::to_string(&task) else {
                    break;
                };
                if outgoing.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            Either::Right((None, _)) => break,
        }
    }
}

fn claim_matches(
    claim: Option<&ClaimResult>,
    session_worker: &str,
    frame_worker: &str,
    task_id: &str,
    attempt_id: &str,
    lease_id: &str,
) -> bool {
    claim.is_some_and(|claim| {
        session_worker == frame_worker
            && claim.task_id == task_id
            && claim.attempt_id == attempt_id
            && claim.lease_id == lease_id
    })
}

async fn send_code(
    outgoing: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    code: &str,
) -> bool {
    outgoing
        .send(Message::Text(code.to_owned().into()))
        .await
        .is_ok()
}

pub(crate) async fn try_dispatch(
    state: &AppState,
    environment_id: &str,
    worker_id: &str,
) -> orion_contracts::Result<Option<ClaimResult>> {
    let Some(connection) = state.workers().get(environment_id, worker_id).await else {
        return Ok(None);
    };
    let _dispatch = connection.dispatch.lock().await;
    let permit = connection.try_reserve()?;
    let now = orion_db::Clock::now(&orion_db::SystemClock);
    let claim = match state
        .db()
        .get_active_lease(environment_id, worker_id, now)
        .await
    {
        Ok(lease) => {
            let task_id = sqlx::query_scalar(
                "SELECT task_id FROM build_attempts
                 WHERE attempt_id = $1 AND environment_id = $2",
            )
            .bind(&lease.attempt_id)
            .bind(environment_id)
            .fetch_one(state.db().pool())
            .await
            .map_err(|_| {
                ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "persistence operation failed")
            })?;
            ClaimResult {
                attempt_id: lease.attempt_id,
                task_id,
                lease_id: lease.lease_id,
            }
        }
        Err(err) if err.code() == ErrorEnvelope::NOT_FOUND => {
            let Some(claim) = state
                .db()
                .claim_next_pending_attempt(environment_id, worker_id, now)
                .await?
            else {
                return Ok(None);
            };
            claim
        }
        Err(err) => return Err(err),
    };
    ensure_log_cursor(state.db(), environment_id, &claim.attempt_id).await?;
    let task = state.db().get_task(environment_id, &claim.task_id).await?;
    let message = WsMessage::Task {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.to_owned(),
        environment_id: environment_id.to_owned(),
        task_id: claim.task_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        lease_id: claim.lease_id.clone(),
        targets: task.request_targets,
    };
    permit.send(message);
    Ok(Some(claim))
}

pub(crate) async fn try_dispatch_environment(
    state: &AppState,
    environment_id: &str,
) -> orion_contracts::Result<()> {
    for worker_id in state.workers().worker_ids(environment_id).await {
        let _ = try_dispatch(state, environment_id, &worker_id).await?;
    }
    Ok(())
}

fn next_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    format!("req-ws-{nanos}-{sequence}")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use orion_contracts::{ErrorEnvelope, WsMessage};

    use super::{WORKER_OUTBOUND_CAPACITY, WorkerRegistry, disconnect_session};

    #[tokio::test]
    async fn prd22_slow_client_saturation_is_bounded_and_closes() {
        let registry = WorkerRegistry::default();
        let mut receiver = registry
            .connect(
                "env01".to_owned(),
                "worker01".to_owned(),
                "sess01".to_owned(),
            )
            .await;
        let connection = registry
            .get("env01", "worker01")
            .await
            .expect("worker connection");
        for _ in 0..WORKER_OUTBOUND_CAPACITY {
            connection
                .sender
                .try_send(WsMessage::Heartbeat {
                    namespace: "orion.v1".to_owned(),
                    version: 1,
                    worker_id: "worker01".to_owned(),
                })
                .expect("permit within outbound bound");
        }
        assert_eq!(receiver.messages.len(), WORKER_OUTBOUND_CAPACITY);
        assert_eq!(connection.sender.max_capacity(), WORKER_OUTBOUND_CAPACITY);
        for _ in 0..1000 {
            let error = connection.try_reserve().expect_err("full outbound channel");
            assert_eq!(error.code(), ErrorEnvelope::UNAVAILABLE);
        }
        tokio::time::timeout(Duration::from_secs(1), receiver.closed.changed())
            .await
            .expect("saturation did not close the worker")
            .expect("worker close signal");
        assert_eq!(receiver.messages.len(), WORKER_OUTBOUND_CAPACITY);
    }

    #[tokio::test]
    async fn dispatch_lock_survives_session_replacement_and_removal() {
        let registry = WorkerRegistry::default();
        let _first = registry
            .connect(
                "env01".to_owned(),
                "worker01".to_owned(),
                "sess01".to_owned(),
            )
            .await;
        let first = registry
            .get("env01", "worker01")
            .await
            .expect("first connection")
            .dispatch;
        assert!(registry.remove("sess01").await);
        let _second = registry
            .connect(
                "env01".to_owned(),
                "worker01".to_owned(),
                "sess02".to_owned(),
            )
            .await;
        let second = registry
            .get("env01", "worker01")
            .await
            .expect("replacement connection")
            .dispatch;
        assert!(Arc::ptr_eq(&first, &second));
    }

    #[tokio::test]
    async fn stale_session_cannot_remove_replacement() {
        let registry = WorkerRegistry::default();
        let _first = registry
            .connect(
                "env01".to_owned(),
                "worker01".to_owned(),
                "sess01".to_owned(),
            )
            .await;
        let _replacement = registry
            .connect(
                "env01".to_owned(),
                "worker01".to_owned(),
                "sess02".to_owned(),
            )
            .await;
        assert!(!registry.remove("sess01").await);
        assert!(registry.get("env01", "worker01").await.is_some());
        assert!(registry.remove("sess02").await);
    }

    #[tokio::test]
    #[ignore = "requires test infrastructure"]
    async fn stale_disconnect_does_not_disconnect_new_database_session() {
        let session = orion_test_support::InfraSession::from_env().expect("test infra");
        let url = session
            .postgres_connect_url()
            .expect("postgres url")
            .as_url();
        let state = crate::AppState::connect(&url, session.jwt_hmac_secret())
            .await
            .expect("app state");
        orion_db::migrate(state.db().pool()).await.expect("migrate");
        let environment_id = "env-disconnect-race";
        let first = state
            .db()
            .register_session(orion_db::RegisterSession {
                environment_id: environment_id.to_owned(),
                worker_id: "worker01".to_owned(),
                hostname: "worker-host01".to_owned(),
                credential_id: "worker01".to_owned(),
                request_id: "req-first01".to_owned(),
                actor: "worker01".to_owned(),
            })
            .await
            .expect("first session");
        let now = orion_db::Clock::now(&orion_db::SystemClock);
        state
            .db()
            .disconnect(environment_id, "worker01", now)
            .await
            .expect("disconnect first");
        let replacement = state
            .db()
            .register_session(orion_db::RegisterSession {
                environment_id: environment_id.to_owned(),
                worker_id: "worker01".to_owned(),
                hostname: "worker-host01".to_owned(),
                credential_id: "worker01".to_owned(),
                request_id: "req-second01".to_owned(),
                actor: "worker01".to_owned(),
            })
            .await
            .expect("replacement session");
        disconnect_session(&state, environment_id, "worker01", &first)
            .await
            .expect("stale disconnect is a no-op");
        let connected: String = sqlx::query_scalar(
            "SELECT session_id FROM worker_sessions
             WHERE environment_id = $1 AND worker_id = 'worker01' AND status = 'connected'",
        )
        .bind(environment_id)
        .fetch_one(state.db().pool())
        .await
        .expect("connected replacement");
        assert_eq!(connected, replacement);
    }
}
