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
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

use crate::cursor::ensure_log_cursor;
use crate::http::{ApiError, AppState, authorize_with_policy};

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

type DispatchLock = Arc<Mutex<()>>;

#[derive(Clone)]
struct WorkerConnection {
    session_id: String,
    sender: UnboundedSender<WsMessage>,
    dispatch: DispatchLock,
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
    ) -> UnboundedReceiver<WsMessage> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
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
            dispatch,
        };
        self.connections.lock().await.insert(key, connection);
        receiver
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

    async fn remove(&self, session_id: &str) {
        self.connections
            .lock()
            .await
            .retain(|_, connection| connection.session_id != session_id);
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
        &orion_contracts::SERVER_RUNNER_JWT_POLICY,
    )?;
    Ok(upgrade.on_upgrade(move |socket| run_session(state, claims, socket)))
}

async fn run_session(state: AppState, claims: JwtClaims, mut socket: WebSocket) {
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
    state.workers().remove(&session_id).await;
}

async fn run_connection(
    state: &AppState,
    environment_id: &str,
    worker_id: &str,
    socket: WebSocket,
    tasks: &mut UnboundedReceiver<WsMessage>,
) {
    if try_dispatch(state, environment_id, worker_id)
        .await
        .is_err()
    {
        return;
    }
    let (mut outgoing, mut incoming) = socket.split();
    loop {
        match select(incoming.next(), Box::pin(tasks.recv())).await {
            Either::Left((frame, _)) => match frame {
                Some(Ok(Message::Text(text))) => {
                    let Ok(value) = serde_json::from_str(&text) else {
                        continue;
                    };
                    let Ok(WsMessage::Heartbeat {
                        worker_id: heartbeat_worker,
                        ..
                    }) = decode_ws_message(&value)
                    else {
                        continue;
                    };
                    if heartbeat_worker != worker_id {
                        if outgoing
                            .send(Message::Text("invalid_jwt".to_owned().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    let now = orion_db::Clock::now(&orion_db::SystemClock);
                    if let Err(err) = state.db().heartbeat(environment_id, worker_id, now).await {
                        if outgoing
                            .send(Message::Text(err.code().to_owned().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        continue;
                    }
                    let _ = try_dispatch(state, environment_id, worker_id).await;
                }
                Some(Ok(Message::Ping(payload))) => {
                    if outgoing.send(Message::Pong(payload)).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                _ => {}
            },
            Either::Right((Some(task), _)) => {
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

pub(crate) async fn try_dispatch(
    state: &AppState,
    environment_id: &str,
    worker_id: &str,
) -> orion_contracts::Result<()> {
    let Some(connection) = state.workers().get(environment_id, worker_id).await else {
        return Ok(());
    };
    let _dispatch = connection.dispatch.lock().await;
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
                return Ok(());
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
        task_id: claim.task_id,
        attempt_id: claim.attempt_id,
        lease_id: claim.lease_id,
        targets: task.request_targets,
    };
    connection.sender.send(message).map_err(|_| {
        ErrorEnvelope::new(
            ErrorEnvelope::UNAVAILABLE,
            "worker connection is not available",
        )
    })?;
    Ok(())
}

pub(crate) async fn try_dispatch_environment(
    state: &AppState,
    environment_id: &str,
) -> orion_contracts::Result<()> {
    for worker_id in state.workers().worker_ids(environment_id).await {
        try_dispatch(state, environment_id, &worker_id).await?;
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

    use super::WorkerRegistry;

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
        registry.remove("sess01").await;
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
}
