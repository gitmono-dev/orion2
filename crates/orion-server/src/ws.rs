use std::collections::HashMap;
use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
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
const WS_CANCEL_DELIVERY_TIMEOUT: Duration = Duration::from_millis(50);
const WS_PROTOCOL_PING_INTERVAL: Duration = Duration::from_secs(5);
const WS_PROTOCOL_PONG_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_LOCK_COUNT: usize = 256;
// Bound new in-flight or unresolved registrations without limiting live workers.
// Existing live workers may still become pending when they disconnect.
const SESSION_PENDING_LIMIT: usize = 4096;
const SESSION_OPERATION_TIMEOUT: Duration = Duration::from_secs(2);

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

#[derive(Clone)]
enum WorkerEntry {
    Active(WorkerConnection),
    // A session may have committed even if the client or commit future was cancelled.
    Pending(Option<String>),
}

#[derive(Default)]
struct WorkerEntries {
    entries: HashMap<(String, String), WorkerEntry>,
    pending: usize,
}

#[derive(Clone)]
pub(crate) struct WorkerRegistry {
    connections: Arc<Mutex<WorkerEntries>>,
    dispatch_locks: Arc<Mutex<HashMap<(String, String), DispatchLock>>>,
    session_locks: Arc<[tokio::sync::Mutex<()>; SESSION_LOCK_COUNT]>,
    session_hash: RandomState,
    reclaim_cursor: Arc<AtomicU64>,
}

impl Default for WorkerRegistry {
    fn default() -> Self {
        Self {
            connections: Arc::default(),
            dispatch_locks: Arc::default(),
            session_locks: Arc::new(std::array::from_fn(|_| tokio::sync::Mutex::new(()))),
            session_hash: RandomState::new(),
            reclaim_cursor: Arc::default(),
        }
    }
}

impl WorkerRegistry {
    fn session_lock(&self, environment_id: &str, worker_id: &str) -> &tokio::sync::Mutex<()> {
        let hash = self.session_hash.hash_one((environment_id, worker_id));
        &self.session_locks[hash as usize % SESSION_LOCK_COUNT]
    }

    async fn reserve(
        &self,
        environment_id: &str,
        worker_id: &str,
    ) -> orion_contracts::Result<Option<String>> {
        let key = (environment_id.to_owned(), worker_id.to_owned());
        let mut connections = self.connections.lock().await;
        match connections.entries.get(&key) {
            Some(WorkerEntry::Active(_)) => Err(ErrorEnvelope::new(
                ErrorEnvelope::CONFLICT,
                "worker already has a connected session in this environment",
            )),
            Some(WorkerEntry::Pending(session_id)) => Ok(session_id.clone()),
            None if connections.pending >= SESSION_PENDING_LIMIT => Err(session_unavailable()),
            None => {
                connections.entries.insert(key, WorkerEntry::Pending(None));
                connections.pending += 1;
                Ok(None)
            }
        }
    }

    async fn set_pending(&self, environment_id: &str, worker_id: &str, session_id: String) {
        let mut connections = self.connections.lock().await;
        let entry = connections
            .entries
            .get_mut(&(environment_id.to_owned(), worker_id.to_owned()))
            .expect("reserved worker session");
        debug_assert!(matches!(entry, WorkerEntry::Pending(_)));
        *entry = WorkerEntry::Pending(Some(session_id));
    }

    async fn clear_empty_reservation(&self, environment_id: &str, worker_id: &str) {
        let key = (environment_id.to_owned(), worker_id.to_owned());
        let mut connections = self.connections.lock().await;
        if matches!(
            connections.entries.get(&key),
            Some(WorkerEntry::Pending(None))
        ) {
            connections.entries.remove(&key);
            connections.pending -= 1;
        }
    }

    async fn full_pending_candidate(&self) -> Option<(String, String, Option<String>)> {
        let connections = self.connections.lock().await;
        if connections.pending < SESSION_PENDING_LIMIT {
            return None;
        }
        let index =
            self.reclaim_cursor.fetch_add(1, Ordering::Relaxed) as usize % connections.pending;
        connections
            .entries
            .iter()
            .filter(|(_, entry)| matches!(entry, WorkerEntry::Pending(_)))
            .nth(index)
            .and_then(|((environment, worker), entry)| match entry {
                WorkerEntry::Pending(session_id) => {
                    Some((environment.clone(), worker.clone(), session_id.clone()))
                }
                WorkerEntry::Active(_) => None,
            })
    }

    async fn is_pending(
        &self,
        environment_id: &str,
        worker_id: &str,
        expected: &Option<String>,
    ) -> bool {
        matches!(
            self.connections.lock().await.entries.get(&(environment_id.to_owned(), worker_id.to_owned())),
            Some(WorkerEntry::Pending(session_id)) if session_id == expected
        )
    }

    async fn mark_pending(&self, environment_id: &str, worker_id: &str, session_id: &str) -> bool {
        let mut connections = self.connections.lock().await;
        let Some(entry) = connections
            .entries
            .get_mut(&(environment_id.to_owned(), worker_id.to_owned()))
        else {
            return false;
        };
        if matches!(entry, WorkerEntry::Active(connection) if connection.session_id == session_id) {
            *entry = WorkerEntry::Pending(Some(session_id.to_owned()));
            connections.pending += 1;
            true
        } else {
            false
        }
    }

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
        let mut connections = self.connections.lock().await;
        if matches!(
            connections
                .entries
                .insert(key, WorkerEntry::Active(connection)),
            Some(WorkerEntry::Pending(_))
        ) {
            connections.pending -= 1;
        }
        WorkerReceiver { messages, closed }
    }

    async fn get(&self, environment_id: &str, worker_id: &str) -> Option<WorkerConnection> {
        match self
            .connections
            .lock()
            .await
            .entries
            .get(&(environment_id.to_owned(), worker_id.to_owned()))
        {
            Some(WorkerEntry::Active(connection)) => Some(connection.clone()),
            _ => None,
        }
    }

    pub(crate) async fn connected_worker_ids(
        &self,
        environment_id: &str,
    ) -> std::collections::HashSet<String> {
        self.connections
            .lock()
            .await
            .entries
            .iter()
            .filter(|((environment, _), entry)| {
                environment == environment_id && matches!(entry, WorkerEntry::Active(_))
            })
            .map(|((_, worker_id), _)| worker_id.clone())
            .collect()
    }

    async fn worker_ids(&self, environment_id: &str) -> Vec<String> {
        self.connections
            .lock()
            .await
            .entries
            .iter()
            .filter(|((environment, _), entry)| {
                environment == environment_id && matches!(entry, WorkerEntry::Active(_))
            })
            .map(|((_, worker_id), _)| worker_id.clone())
            .collect()
    }

    async fn remove(&self, session_id: &str) -> bool {
        let mut connections = self.connections.lock().await;
        let key = connections
            .entries
            .iter()
            .find(|(_, entry)| match entry {
                WorkerEntry::Active(connection) => connection.session_id == session_id,
                WorkerEntry::Pending(Some(pending)) => pending == session_id,
                WorkerEntry::Pending(None) => false,
            })
            .map(|(key, _)| key.clone());
        if let Some(key) = key {
            if matches!(
                connections.entries.remove(&key),
                Some(WorkerEntry::Pending(_))
            ) {
                connections.pending -= 1;
            }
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
    let mut response = upgrade.on_upgrade(move |socket| run_session(state, claims, socket));
    response.headers_mut().insert(
        "x-orion-session-refresh",
        axum::http::HeaderValue::from_static("1"),
    );
    Ok(response)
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
    let (session_id, mut tasks) = match register_worker(
        &state,
        RegisterSession {
            environment_id: environment_id.clone(),
            worker_id: worker_id.clone(),
            hostname,
            credential_id: worker_id.clone(),
            request_id,
            actor: claims.sub,
        },
    )
    .await
    {
        Ok(session) => session,
        Err(err) => {
            let _ = socket
                .send(Message::Text(err.code().to_owned().into()))
                .await;
            return;
        }
    };

    run_connection(
        &state,
        &environment_id,
        &worker_id,
        socket,
        &mut tasks,
        claims.exp,
    )
    .await;
    drop(tasks);
    if state
        .workers()
        .mark_pending(&environment_id, &worker_id, &session_id)
        .await
    {
        let lock = state.workers().session_lock(&environment_id, &worker_id);
        if let Ok(_guard) = tokio::time::timeout(SESSION_OPERATION_TIMEOUT, lock.lock()).await
            && matches!(
                tokio::time::timeout(
                    SESSION_OPERATION_TIMEOUT,
                    disconnect_session(&state, &environment_id, &worker_id, &session_id),
                )
                .await,
                Ok(Ok(()))
            )
        {
            state.workers().remove(&session_id).await;
        }
    }
}

fn session_unavailable() -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "worker session unavailable")
}

async fn register_worker(
    state: &AppState,
    request: RegisterSession,
) -> orion_contracts::Result<(String, WorkerReceiver)> {
    let environment_id = request.environment_id.clone();
    let worker_id = request.worker_id.clone();
    reclaim_one_pending(state).await;
    let lock = state.workers().session_lock(&environment_id, &worker_id);
    let _guard = tokio::time::timeout(SESSION_OPERATION_TIMEOUT, lock.lock())
        .await
        .map_err(|_| session_unavailable())?;
    let pending = state.workers().reserve(&environment_id, &worker_id).await?;
    if let Some(previous) = pending {
        match tokio::time::timeout(
            SESSION_OPERATION_TIMEOUT,
            disconnect_session(state, &environment_id, &worker_id, &previous),
        )
        .await
        {
            Ok(Ok(())) => {}
            _ => return Err(session_unavailable()),
        }
        // Keep the old marker until replacement registration has a new ID.
    }
    let result = tokio::time::timeout(SESSION_OPERATION_TIMEOUT, async {
        let mut txn = state.db().begin().await?;
        lock_session_transaction(&mut txn, &environment_id, &worker_id).await?;
        let session_id = state
            .db()
            .register_session_in_txn(&mut txn, request)
            .await?;
        state
            .workers()
            .set_pending(&environment_id, &worker_id, session_id.clone())
            .await;
        txn.commit().await.map_err(|_| session_unavailable())?;
        let receiver = state
            .workers()
            .connect(
                environment_id.clone(),
                worker_id.clone(),
                session_id.clone(),
            )
            .await;
        Ok((session_id, receiver))
    })
    .await
    .unwrap_or_else(|_| Err(session_unavailable()));
    if result.is_err() {
        state
            .workers()
            .clear_empty_reservation(&environment_id, &worker_id)
            .await;
    }
    result
}

async fn reclaim_one_pending(state: &AppState) {
    let Some((environment_id, worker_id, pending)) = state.workers().full_pending_candidate().await
    else {
        return;
    };
    let Ok(_guard) = state
        .workers()
        .session_lock(&environment_id, &worker_id)
        .try_lock()
    else {
        return;
    };
    if !state
        .workers()
        .is_pending(&environment_id, &worker_id, &pending)
        .await
    {
        return;
    }
    if let Some(session_id) = pending {
        if matches!(
            tokio::time::timeout(
                SESSION_OPERATION_TIMEOUT,
                disconnect_session(state, &environment_id, &worker_id, &session_id),
            )
            .await,
            Ok(Ok(()))
        ) {
            state.workers().remove(&session_id).await;
        }
    } else {
        state
            .workers()
            .clear_empty_reservation(&environment_id, &worker_id)
            .await;
    }
}

async fn lock_session_transaction(
    txn: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    environment_id: &str,
    worker_id: &str,
) -> orion_contracts::Result<()> {
    // The lock outlives a timed-out client future until its database transaction
    // actually commits or rolls back. Hash collisions only serialize operations.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), hashtext($2))")
        .bind(environment_id)
        .bind(worker_id)
        .execute(&mut **txn)
        .await
        .map_err(|_| session_unavailable())?;
    Ok(())
}

async fn disconnect_session(
    state: &AppState,
    environment_id: &str,
    worker_id: &str,
    session_id: &str,
) -> orion_contracts::Result<()> {
    let mut txn = state.db().begin().await?;
    lock_session_transaction(&mut txn, environment_id, worker_id).await?;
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

// Session control frames are never forwarded to event storage or task logs.
// Use exactly the upgrade policy (including key rotation, audience and scope).
fn refresh_expiry(
    state: &AppState,
    value: &serde_json::Value,
    worker_id: &str,
    environment_id: &str,
    current: i64,
) -> Option<i64> {
    let token = value.get("token")?.as_str()?;
    let mut headers = HeaderMap::new();
    headers.insert("x-request-id", next_request_id().parse().ok()?);
    headers.insert("authorization", format!("Bearer {token}").parse().ok()?);
    let (claims, _) =
        authorize_with_policy(state, &headers, "runner.connect", state.runner_jwt_policy()).ok()?;
    let now = orion_db::Clock::now(&orion_db::SystemClock).timestamp();
    (claims.sub == worker_id
        && claims.environment_id == environment_id
        && current > now
        && claims.exp > current)
        .then_some(claims.exp)
}

async fn run_connection(
    state: &AppState,
    environment_id: &str,
    worker_id: &str,
    socket: WebSocket,
    tasks: &mut WorkerReceiver,
    mut expires: i64,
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
        let now = orion_db::Clock::now(&orion_db::SystemClock).timestamp();
        if now >= expires {
            break;
        }
        let event = tokio::select! {
            _ = tasks.closed.changed() => break,
            _ = tokio::time::sleep(Duration::from_secs((expires - now) as u64)) => break,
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
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                        continue;
                    };
                    if value.get("type").and_then(|v| v.as_str()) == Some("credential_refresh") {
                        let Some(next) =
                            refresh_expiry(state, &value, worker_id, environment_id, expires)
                        else {
                            let _ = send_code(&mut outgoing, "invalid_jwt").await;
                            break;
                        };
                        expires = next;
                        let ack = serde_json::json!({"type":"credential_refreshed","exp":expires});
                        if outgoing
                            .send(Message::Text(ack.to_string().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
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
                            if accepted {
                                state.notify_ci_outbox();
                            } else {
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
                            state.notify_ci_outbox();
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
                match &task {
                    WsMessage::Task {
                        task_id,
                        attempt_id,
                        lease_id,
                        ..
                    } => {
                        current_claim = Some(ClaimResult {
                            task_id: task_id.clone(),
                            attempt_id: attempt_id.clone(),
                            lease_id: lease_id.clone(),
                        });
                    }
                    WsMessage::Cancel { lease_id, .. }
                        if current_claim
                            .as_ref()
                            .is_some_and(|claim| claim.lease_id == *lease_id) =>
                    {
                        current_claim = None;
                    }
                    _ => {}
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
    if !matches!(task.status.as_str(), "accepted" | "running") {
        return Ok(None);
    }
    // Re-verify active lease while holding `connection.dispatch` so a concurrently committed
    // `cancel_task` + `try_send_cancel` can never result in a revoked `Task` being enqueued after `Cancel`.
    let verify_now = orion_db::Clock::now(&orion_db::SystemClock);
    if let Err(err) = state
        .db()
        .require_active_lease(
            environment_id,
            worker_id,
            &claim.lease_id,
            &claim.attempt_id,
            verify_now,
        )
        .await
    {
        if err.code() == ErrorEnvelope::STALE_LEASE {
            return Ok(None);
        }
        return Err(err);
    }
    let message = WsMessage::Task {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: worker_id.to_owned(),
        environment_id: environment_id.to_owned(),
        task_id: claim.task_id.clone(),
        attempt_id: claim.attempt_id.clone(),
        lease_id: claim.lease_id.clone(),
        operation: task.operation,
        targets: task.request_targets,
        source: task.source,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CancelDelivery {
    Sent,
    WorkerDisconnected,
    ChannelClosed,
    TimedOut,
}

async fn deliver_cancel_bounded(
    workers: &WorkerRegistry,
    environment_id: &str,
    worker_id: &str,
    message: WsMessage,
) -> CancelDelivery {
    // Single end-to-end timeout bounds registry lookup, per-worker dispatch serialization,
    // and outbound channel enqueue so post-commit HTTP cancellation stays strictly bounded.
    match tokio::time::timeout(WS_CANCEL_DELIVERY_TIMEOUT, async {
        let Some(connection) = workers.get(environment_id, worker_id).await else {
            return CancelDelivery::WorkerDisconnected;
        };
        let _dispatch = connection.dispatch.lock().await;
        match connection.sender.try_send(message) {
            Ok(()) => CancelDelivery::Sent,
            Err(tokio::sync::mpsc::error::TrySendError::Full(message)) => {
                match connection.sender.send(message).await {
                    Ok(()) => CancelDelivery::Sent,
                    Err(_) => CancelDelivery::ChannelClosed,
                }
            }
            Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => CancelDelivery::ChannelClosed,
        }
    })
    .await
    {
        Ok(outcome) => outcome,
        Err(_) => CancelDelivery::TimedOut,
    }
}

fn write_warning_line(event: &serde_json::Value) {
    use std::io::Write;
    use std::sync::{OnceLock, mpsc};

    static WARN_TX: OnceLock<mpsc::SyncSender<Vec<u8>>> = OnceLock::new();
    let tx = WARN_TX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
        let _ = std::thread::Builder::new()
            .name("orion-ws-warn".to_owned())
            .spawn(move || {
                let mut stderr = std::io::stderr();
                while let Ok(line) = rx.recv() {
                    let _ = stderr.write_all(&line);
                }
            });
        tx
    });
    if let Ok(mut line) = serde_json::to_vec(event) {
        line.push(b'\n');
        let _ = tx.try_send(line);
    }
}

/// Best-effort post-commit WS `Cancel` push. Bounds the entire registry lookup, dispatch
/// lock acquisition, and outbound enqueue to `WS_CANCEL_DELIVERY_TIMEOUT` (50ms) and never
/// fails an already-committed DB cancellation.
pub(crate) async fn try_send_cancel(
    state: &AppState,
    environment_id: &str,
    task_id: &str,
    cancelled: &orion_db::CancelledLeaseInfo,
) -> CancelDelivery {
    let message = WsMessage::Cancel {
        namespace: "orion.v1".to_owned(),
        version: 1,
        worker_id: cancelled.worker_id.clone(),
        task_id: task_id.to_owned(),
        attempt_id: cancelled.attempt_id.clone(),
        lease_id: cancelled.lease_id.clone(),
    };
    let outcome = deliver_cancel_bounded(
        state.workers(),
        environment_id,
        &cancelled.worker_id,
        message,
    )
    .await;
    if outcome != CancelDelivery::Sent {
        let reason = match outcome {
            CancelDelivery::ChannelClosed => "channel_closed",
            CancelDelivery::WorkerDisconnected => "worker_disconnected",
            CancelDelivery::TimedOut => "delivery_timeout",
            CancelDelivery::Sent => "sent",
        };
        let warning = serde_json::json!({
            "event": "cancel.ws_delivery_skipped",
            "reason": reason,
            "task_id": task_id,
            "attempt_id": cancelled.attempt_id,
            "worker_id": cancelled.worker_id,
        });
        write_warning_line(&warning);
    }
    outcome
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

    use super::{
        SESSION_PENDING_LIMIT, WORKER_OUTBOUND_CAPACITY, WorkerRegistry, disconnect_session,
        register_worker,
    };

    #[tokio::test]
    async fn pending_sessions_are_bounded_and_not_dispatchable() {
        let registry = WorkerRegistry::default();
        let clone = registry.clone();
        assert!(std::ptr::eq(
            registry.session_lock("env01", "worker01"),
            clone.session_lock("env01", "worker01"),
        ));
        assert_eq!(registry.reserve("env01", "worker01").await.unwrap(), None);
        registry
            .set_pending("env01", "worker01", "sess01".to_owned())
            .await;
        let _first = registry
            .connect(
                "env01".to_owned(),
                "worker01".to_owned(),
                "sess01".to_owned(),
            )
            .await;
        assert_eq!(
            registry
                .reserve("env01", "worker01")
                .await
                .unwrap_err()
                .code(),
            ErrorEnvelope::CONFLICT
        );
        assert!(registry.mark_pending("env01", "worker01", "sess01").await);
        assert!(registry.get("env01", "worker01").await.is_none());
        assert!(registry.worker_ids("env01").await.is_empty());
        assert_eq!(
            registry
                .reserve("env01", "worker01")
                .await
                .unwrap()
                .as_deref(),
            Some("sess01")
        );
        let _replacement = registry
            .connect(
                "env01".to_owned(),
                "worker01".to_owned(),
                "sess02".to_owned(),
            )
            .await;
        assert!(!registry.mark_pending("env01", "worker01", "sess01").await);
        assert!(!registry.remove("sess01").await);
        assert!(registry.get("env01", "worker01").await.is_some());

        let limited = WorkerRegistry::default();
        let _live = limited
            .connect(
                "env01".to_owned(),
                "live".to_owned(),
                "sess-live".to_owned(),
            )
            .await;
        for index in 0..SESSION_PENDING_LIMIT {
            assert_eq!(
                limited
                    .reserve("env01", &format!("worker-{index}"))
                    .await
                    .unwrap(),
                None
            );
        }
        assert_eq!(
            limited.connections.lock().await.pending,
            SESSION_PENDING_LIMIT
        );
        assert!(limited.mark_pending("env01", "live", "sess-live").await);
        assert_eq!(
            limited.connections.lock().await.pending,
            SESSION_PENDING_LIMIT + 1
        );
        assert_eq!(
            limited
                .reserve("env01", "worker-extra")
                .await
                .unwrap_err()
                .code(),
            ErrorEnvelope::UNAVAILABLE
        );
        assert_eq!(limited.reserve("env01", "worker-0").await.unwrap(), None);
        assert_eq!(
            limited.reserve("env01", "live").await.unwrap().as_deref(),
            Some("sess-live")
        );
        limited.clear_empty_reservation("env01", "worker-0").await;
        assert!(limited.remove("sess-live").await);
        assert_eq!(
            limited.connections.lock().await.pending,
            SESSION_PENDING_LIMIT - 1
        );
        assert_eq!(
            limited.reserve("env01", "worker-extra").await.unwrap(),
            None
        );
        assert_eq!(
            limited.connections.lock().await.pending,
            SESSION_PENDING_LIMIT
        );
    }

    #[tokio::test]
    async fn live_sessions_do_not_consume_pending_admission() {
        let registry = WorkerRegistry::default();
        for index in 0..=SESSION_PENDING_LIMIT {
            let worker = format!("worker-{index}");
            registry.reserve("env01", &worker).await.unwrap();
            registry
                .set_pending("env01", &worker, format!("sess-{index}"))
                .await;
            let _receiver = registry
                .connect("env01".to_owned(), worker, format!("sess-{index}"))
                .await;
        }
        assert_eq!(registry.connections.lock().await.pending, 0);
        assert_eq!(
            registry.worker_ids("env01").await.len(),
            SESSION_PENDING_LIMIT + 1
        );
        assert_eq!(
            registry.reserve("env01", "worker-extra").await.unwrap(),
            None
        );
    }

    #[tokio::test]
    #[ignore = "requires test infrastructure"]
    async fn prd56_pending_capacity_recovers_after_database_cleanup_failure() {
        let session = orion_test_support::InfraSession::from_env().expect("test infra");
        let url = session
            .postgres_connect_url()
            .expect("postgres url")
            .as_url();
        let state = crate::AppState::connect(&url, session.jwt_hmac_secret())
            .await
            .expect("app state");
        orion_db::migrate(state.db().pool()).await.expect("migrate");
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("unix time")
            .as_nanos();
        let environment_id = format!("env-prd56-capacity-{suffix}");
        let trigger = format!("fail_cap_{suffix}");
        let test_state = state.clone();
        let test_environment = environment_id.clone();
        let test_trigger = trigger.clone();
        // Keep cleanup outside the task so a panic cannot leave a shared trigger behind.
        let result = tokio::spawn(async move {
            let pool = test_state.db().pool();
            sqlx::query("INSERT INTO environments (environment_id, created_at) VALUES ($1, now())")
                .bind(&test_environment).execute(pool).await.expect("fixture environment");
            let session_prefix = format!("sess-cap-{suffix}-");
            sqlx::query(
                "INSERT INTO worker_sessions
                 (session_id, environment_id, worker_id, hostname, credential_id, status, last_seen_at, connected_at)
                 SELECT $3 || n, $1, 'worker-' || n, 'host01', 'cred01', 'connected', now(), now()
                 FROM generate_series(0, $2::integer) n",
            ).bind(&test_environment).bind(SESSION_PENDING_LIMIT as i32).bind(&session_prefix)
                .execute(pool).await.expect("fixture sessions");
            let _live = test_state.workers().connect(test_environment.clone(), "worker-0".to_owned(), format!("{session_prefix}0")).await;
            for index in 1..=SESSION_PENDING_LIMIT {
                let worker = format!("worker-{index}");
                test_state.workers().reserve(&test_environment, &worker).await.expect("reserve fixture");
                test_state.workers().set_pending(&test_environment, &worker, format!("{session_prefix}{index}")).await;
            }
            let install = format!(
                "CREATE FUNCTION {test_trigger}() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN RAISE EXCEPTION 'injected cleanup failure'; END $$;
                 CREATE TRIGGER {test_trigger} BEFORE UPDATE OF status ON worker_sessions
                 FOR EACH ROW WHEN (OLD.environment_id = '{test_environment}' AND OLD.status = 'connected' AND NEW.status = 'disconnected')
                 EXECUTE FUNCTION {test_trigger}();"
            );
            sqlx::raw_sql(&install).execute(pool).await.expect("install cleanup fault");
            let request = || orion_db::RegisterSession {
                environment_id: test_environment.clone(),
                worker_id: "worker-extra".to_owned(),
                hostname: "host01".to_owned(),
                credential_id: "cred01".to_owned(),
                request_id: "req-capacity".to_owned(),
                actor: "worker-extra".to_owned(),
            };
            assert!(matches!(register_worker(&test_state, request()).await, Err(err) if err.code() == ErrorEnvelope::UNAVAILABLE));
            let drop_fault = format!("DROP TRIGGER {test_trigger} ON worker_sessions; DROP FUNCTION {test_trigger}();");
            sqlx::raw_sql(&drop_fault).execute(pool).await.expect("remove cleanup fault");
            let (_session_id, _receiver) = register_worker(&test_state, request()).await.expect("reclaim and register");
            let counts: (i64, i64) = sqlx::query_as(
                "SELECT count(*) FILTER (WHERE status = 'connected'), count(*) FILTER (WHERE status = 'disconnected')
                 FROM worker_sessions WHERE environment_id = $1",
            ).bind(&test_environment).fetch_one(pool).await.expect("fixture session counts");
            assert_eq!(counts, (SESSION_PENDING_LIMIT as i64 + 1, 1));
            assert!(test_state.workers().get(&test_environment, "worker-extra").await.is_some());
            assert!(test_state.workers().get(&test_environment, "worker-0").await.is_some());
            let live_status: String = sqlx::query_scalar("SELECT status FROM worker_sessions WHERE session_id = $1")
                .bind(format!("{session_prefix}0")).fetch_one(pool).await.expect("live session status");
            assert_eq!(live_status, "connected");
        }).await;
        let cleanup_trigger = format!(
            "DROP TRIGGER IF EXISTS {trigger} ON worker_sessions; DROP FUNCTION IF EXISTS {trigger}();"
        );
        sqlx::raw_sql(&cleanup_trigger)
            .execute(state.db().pool())
            .await
            .expect("cleanup test trigger");
        for table in ["audit_events", "worker_sessions", "environments"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE environment_id = $1"))
                .bind(&environment_id)
                .execute(state.db().pool())
                .await
                .expect("cleanup fixture rows");
        }
        state.db().pool().close().await;
        result.expect("capacity regression task");
    }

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
    async fn int08_cancel_delivery_is_bounded_when_worker_channel_is_full() {
        let registry = WorkerRegistry::default();
        let _receiver = registry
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
                .expect("fill outbound capacity");
        }
        let started = std::time::Instant::now();
        let outcome = super::deliver_cancel_bounded(
            &registry,
            "env01",
            "worker01",
            WsMessage::Cancel {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: "worker01".to_owned(),
                task_id: "task01".to_owned(),
                attempt_id: "att01".to_owned(),
                lease_id: "lease01".to_owned(),
            },
        )
        .await;
        assert_eq!(outcome, super::CancelDelivery::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "bounded cancel delivery must not stall HTTP handler"
        );

        // Also verify dispatch-lock contention is bounded by the same overall timeout.
        let _held_dispatch = connection.dispatch.lock().await;
        let started_lock = std::time::Instant::now();
        let outcome_lock = super::deliver_cancel_bounded(
            &registry,
            "env01",
            "worker01",
            WsMessage::Cancel {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: "worker01".to_owned(),
                task_id: "task01".to_owned(),
                attempt_id: "att01".to_owned(),
                lease_id: "lease01".to_owned(),
            },
        )
        .await;
        assert_eq!(outcome_lock, super::CancelDelivery::TimedOut);
        assert!(started_lock.elapsed() < Duration::from_secs(1));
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
