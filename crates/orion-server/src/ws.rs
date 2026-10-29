use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use futures_util::StreamExt;
use orion_contracts::ids::validate_id;
use orion_contracts::{JwtClaims, WsMessage, decode_ws_message};
use orion_db::RegisterSession;

use crate::http::{ApiError, AppState, authorize_with_policy};

static NEXT_REQUEST_ID: AtomicU64 = AtomicU64::new(1);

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
    let result = state
        .db()
        .register_session(RegisterSession {
            environment_id,
            worker_id: worker_id.clone(),
            hostname,
            credential_id: worker_id,
            request_id,
            actor: claims.sub,
        })
        .await;
    if let Err(err) = result {
        let _ = socket
            .send(Message::Text(err.code().to_owned().into()))
            .await;
        return;
    }

    while let Some(message) = socket.next().await {
        match message {
            Ok(Message::Ping(payload)) => {
                if socket.send(Message::Pong(payload)).await.is_err() {
                    break;
                }
            }
            Ok(Message::Close(_)) | Err(_) => break,
            _ => {}
        }
    }
}

fn next_request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    format!("req-ws-{nanos}-{sequence}")
}
