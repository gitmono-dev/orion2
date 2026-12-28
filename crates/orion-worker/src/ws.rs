use std::collections::HashSet;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, WsMessage, decode_ws_message};
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue, StatusCode};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config};
use url::Url;
use uuid::Uuid;

use crate::auth::{ActiveCredential, AuthError, CredentialProvider};
use crate::config::{WorkerConfig, is_internal_ip};
use crate::tls::{TlsError, build_client_tls_config};

pub const MAX_WS_FRAME_BYTES: usize = 64 * 1024;
pub const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024;
pub const REGISTER_SEND_TIMEOUT: Duration = Duration::from_secs(5);
pub const RENEWAL_CLOSE_TIMEOUT: Duration = Duration::from_millis(25);
pub const OUTBOUND_CHANNEL_CAPACITY: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerErrorCode {
    InvalidJwt,
    Conflict,
    StaleLease,
    Unavailable,
    NotFound,
    InvalidRequest,
}

impl ServerErrorCode {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "invalid_jwt" => Some(Self::InvalidJwt),
            "conflict" => Some(Self::Conflict),
            "stale_lease" => Some(Self::StaleLease),
            "unavailable" => Some(Self::Unavailable),
            "not_found" => Some(Self::NotFound),
            "invalid_request" => Some(Self::InvalidRequest),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidJwt => "invalid_jwt",
            Self::Conflict => "conflict",
            Self::StaleLease => "stale_lease",
            Self::Unavailable => "unavailable",
            Self::NotFound => "not_found",
            Self::InvalidRequest => "invalid_request",
        }
    }

    pub fn should_reconnect_with_backoff(self) -> bool {
        matches!(self, Self::Conflict | Self::Unavailable | Self::InvalidJwt)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IncomingFrame {
    ServerError(ServerErrorCode),
    Message(Box<WsMessage>),
}

/// Decodes a text frame from `orion-server`: checks exact 6 plaintext error codes first,
/// then parses JSON through `orion_contracts::decode_ws_message`.
pub fn decode_server_text_frame(text: &str) -> Result<IncomingFrame, WsError> {
    if let Some(code) = ServerErrorCode::parse(text) {
        return Ok(IncomingFrame::ServerError(code));
    }
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|_| WsError::Protocol("invalid JSON text frame"))?;
    let msg = decode_ws_message(&value)
        .map_err(|_| WsError::Protocol("invalid orion.v1 WsMessage frame"))?;
    Ok(IncomingFrame::Message(Box::new(msg)))
}

#[derive(Debug, Error)]
pub enum WsError {
    #[error("credential error: {0}")]
    Auth(#[from] AuthError),
    #[error("tls configuration error: {0}")]
    Tls(#[from] TlsError),
    #[error("invalid websocket URL or request: {0}")]
    InvalidRequest(&'static str),
    #[error("plaintext ws:// resolved to non-internal IP address")]
    NonInternalPlaintextIp,
    #[error("failed to resolve or connect TCP transport")]
    Connect,
    #[error("websocket HTTP upgrade rejected with status {0}")]
    HttpRejected(StatusCode),
    #[error("websocket handshake failed")]
    Handshake,
    #[error("websocket register frame timed out or failed")]
    RegisterFailed,
    #[error("websocket protocol error: {0}")]
    Protocol(&'static str),
    #[error("websocket outbound business frames are fenced due to credential renewal")]
    FencedForRenewal,
    #[error("websocket connection closed")]
    Closed,
}

impl WsError {
    pub fn should_reconnect_with_backoff(&self) -> bool {
        match self {
            Self::HttpRejected(status) => {
                *status == StatusCode::UNAUTHORIZED || status.is_server_error()
            }
            Self::Auth(_)
            | Self::Connect
            | Self::Handshake
            | Self::RegisterFailed
            | Self::FencedForRenewal
            | Self::Closed => true,
            Self::Tls(_)
            | Self::InvalidRequest(_)
            | Self::NonInternalPlaintextIp
            | Self::Protocol(_) => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ReconnectBackoff {
    base: Duration,
    max: Duration,
    attempt: u32,
}

impl ReconnectBackoff {
    pub fn new(base: Duration, max: Duration) -> Self {
        let safe_base = if base.is_zero() {
            Duration::from_millis(50)
        } else {
            base
        };
        let safe_max = if max < safe_base { safe_base } else { max };
        Self {
            base: safe_base,
            max: safe_max,
            attempt: 0,
        }
    }

    pub fn default_worker() -> Self {
        Self::new(Duration::from_millis(200), Duration::from_secs(30))
    }

    pub fn reset(&mut self) {
        self.attempt = 0;
    }

    pub fn next_delay(&mut self) -> Duration {
        let jitter_byte = random_u8();
        self.next_delay_with_jitter_byte(jitter_byte)
    }

    /// Computes bounded exponential backoff with deterministic jitter byte in `0..=255`
    /// (adds 0%..=25% jitter while staying strictly within `base..=max`).
    pub fn next_delay_with_jitter_byte(&mut self, jitter_byte: u8) -> Duration {
        let exp = self.attempt.min(16);
        self.attempt = self.attempt.saturating_add(1);
        let mult = 1u32.checked_shl(exp).unwrap_or(u32::MAX);
        let raw = self.base.saturating_mul(mult).min(self.max);
        let jitter_nanos = (raw.as_nanos() / 4) * u128::from(jitter_byte) / 255;
        let jitter = Duration::from_nanos(u64::try_from(jitter_nanos).unwrap_or(u64::MAX));
        raw.saturating_add(jitter).min(self.max)
    }
}

fn random_u8() -> u8 {
    let mut byte = [0u8; 1];
    if getrandom::getrandom(&mut byte).is_ok() {
        byte[0]
    } else {
        128
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsSessionEvent {
    Frame(IncomingFrame),
    AuthExpired,
    Disconnected { reason: &'static str },
}

#[derive(Debug)]
pub enum ManagedWsEvent {
    Connected {
        outbound: WsOutboundHandle,
        request_id: String,
        credential_exp: i64,
        renewal_deadline: i64,
    },
    Frame(IncomingFrame),
    AuthExpired,
    Disconnected {
        reason: &'static str,
    },
}

#[derive(Debug, Clone)]
pub struct ActiveManagedSession {
    pub generation: u64,
    pub outbound: WsOutboundHandle,
    pub request_id: String,
    pub credential_exp: i64,
    pub renewal_deadline: i64,
}

pub struct ManagedWsHandle {
    pub events: mpsc::Receiver<ManagedWsEvent>,
    current_session_rx: watch::Receiver<Option<ActiveManagedSession>>,
    shutdown_tx: watch::Sender<bool>,
}

impl ManagedWsHandle {
    pub fn shutdown(&self) {
        self.shutdown_tx.send_replace(true);
    }

    /// Returns the latest active session handle, even if `events` was full during reconnect.
    pub fn current_session(&self) -> Option<ActiveManagedSession> {
        self.current_session_rx.borrow().clone()
    }

    /// Subscribes to non-droppable active session updates (generation increments on every connect).
    pub fn subscribe_session(&self) -> watch::Receiver<Option<ActiveManagedSession>> {
        self.current_session_rx.clone()
    }

    /// Waits until a connected session with `generation > after_generation` is active.
    pub async fn wait_for_session_after(
        &self,
        after_generation: u64,
    ) -> Option<ActiveManagedSession> {
        let mut rx = self.current_session_rx.clone();
        loop {
            if let Some(session) = rx.borrow().clone()
                && session.generation > after_generation
            {
                return Some(session);
            }
            if rx.changed().await.is_err() {
                return None;
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTermination {
    AuthExpired,
    Disconnected(&'static str),
}

/// Managed WS handle whose single event channel carries indivisible `(generation, ManagedWsEvent)`
/// pairs, making generation desynchronization structurally impossible.
pub struct TaggedManagedWsHandle {
    events: mpsc::Receiver<(u64, ManagedWsEvent)>,
    current_session_rx: watch::Receiver<Option<ActiveManagedSession>>,
    termination_rx: watch::Receiver<Option<(u64, SessionTermination)>>,
    shutdown_tx: watch::Sender<bool>,
}

impl TaggedManagedWsHandle {
    pub fn shutdown(&self) {
        self.shutdown_tx.send_replace(true);
    }

    pub async fn recv_with_generation(&mut self) -> Option<(u64, ManagedWsEvent)> {
        self.events.recv().await
    }

    pub fn try_recv_with_generation(
        &mut self,
    ) -> Result<(u64, ManagedWsEvent), mpsc::error::TryRecvError> {
        self.events.try_recv()
    }

    pub fn current_session(&self) -> Option<ActiveManagedSession> {
        self.current_session_rx.borrow().clone()
    }

    pub fn subscribe_session(&self) -> watch::Receiver<Option<ActiveManagedSession>> {
        self.current_session_rx.clone()
    }

    /// Subscribes to non-droppable `(generation, SessionTermination)` records updated strictly
    /// before `current_session_rx` transitions to `None`.
    pub fn subscribe_termination(&self) -> watch::Receiver<Option<(u64, SessionTermination)>> {
        self.termination_rx.clone()
    }
}

fn business_frame_lease_id(msg: &WsMessage) -> Option<&str> {
    match msg {
        WsMessage::Output { lease_id, .. }
        | WsMessage::TargetStatus { lease_id, .. }
        | WsMessage::Complete { lease_id, .. } => Some(lease_id.as_str()),
        _ => None,
    }
}

fn is_lease_in_fence(fenced_leases: &StdRwLock<HashSet<String>>, lease_id: &str) -> bool {
    fenced_leases
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains(lease_id)
}

struct OutboundCommand {
    msg: WsMessage,
    flushed_tx: Option<oneshot::Sender<Result<(), WsError>>>,
}

#[derive(Clone)]
pub struct WsOutboundHandle {
    tx: mpsc::Sender<OutboundCommand>,
    fenced: Arc<AtomicBool>,
    fenced_leases: Arc<StdRwLock<HashSet<String>>>,
    lease_fence_tx: watch::Sender<u64>,
    shutdown_tx: watch::Sender<bool>,
}

impl fmt::Debug for WsOutboundHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsOutboundHandle")
            .field("fenced", &self.fenced.load(Ordering::Acquire))
            .finish()
    }
}

impl WsOutboundHandle {
    pub fn is_fenced(&self) -> bool {
        self.fenced.load(Ordering::Acquire)
    }

    pub fn fence_session(&self) {
        self.fenced.store(true, Ordering::Release);
    }

    /// Fences all outbound business frames AND signals the live WebSocket I/O loop to close
    /// the underlying socket immediately so managed reconnect / server recovery proceeds.
    pub fn close_session(&self) {
        self.fenced.store(true, Ordering::Release);
        self.shutdown_tx.send_replace(true);
    }

    /// Permanently fences an aborted/discarded `lease_id` on this outbound transport so future
    /// sends, queued frames, AND any in-flight socket write for that lease are interrupted.
    pub fn fence_lease(&self, lease_id: &str) {
        self.fenced_leases
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(lease_id.to_owned());
        self.lease_fence_tx
            .send_modify(|seq| *seq = seq.saturating_add(1));
    }

    pub fn is_lease_fenced(&self, lease_id: &str) -> bool {
        is_lease_in_fence(&self.fenced_leases, lease_id)
    }

    fn check_send_preconditions(&self, msg: &WsMessage) -> Result<(), WsError> {
        if self.is_fenced() {
            return Err(WsError::FencedForRenewal);
        }
        if let Some(lid) = business_frame_lease_id(msg)
            && self.is_lease_fenced(lid)
        {
            return Err(WsError::FencedForRenewal);
        }
        msg.validate()
            .map_err(|_| WsError::Protocol("outbound WsMessage failed validation"))?;
        if self.is_fenced() {
            return Err(WsError::FencedForRenewal);
        }
        if let Some(lid) = business_frame_lease_id(msg)
            && self.is_lease_fenced(lid)
        {
            return Err(WsError::FencedForRenewal);
        }
        Ok(())
    }

    pub async fn send_message(&self, msg: WsMessage) -> Result<(), WsError> {
        self.check_send_preconditions(&msg)?;
        self.tx
            .send(OutboundCommand {
                msg,
                flushed_tx: None,
            })
            .await
            .map_err(|_| WsError::Closed)
    }

    /// Sends a message and awaits confirmation from the WebSocket I/O loop that the frame was
    /// actually written/flushed to the socket (not merely enqueued in the internal channel).
    pub async fn send_message_flushed(&self, msg: WsMessage) -> Result<(), WsError> {
        self.check_send_preconditions(&msg)?;
        let (flushed_tx, flushed_rx) = oneshot::channel();
        self.tx
            .send(OutboundCommand {
                msg,
                flushed_tx: Some(flushed_tx),
            })
            .await
            .map_err(|_| WsError::Closed)?;
        flushed_rx.await.unwrap_or(Err(WsError::Closed))
    }
}

pub struct ConnectedWsSession {
    pub outbound: WsOutboundHandle,
    pub events: mpsc::Receiver<WsSessionEvent>,
    pub request_id: String,
    pub credential_exp: i64,
    pub renewal_deadline: i64,
    shutdown_tx: watch::Sender<bool>,
    auth_expired_rx: watch::Receiver<bool>,
    fatal_error_rx: watch::Receiver<Option<ServerErrorCode>>,
    disconnect_reason_rx: watch::Receiver<Option<&'static str>>,
    io_done_rx: watch::Receiver<bool>,
}

impl ConnectedWsSession {
    pub fn close(&self) {
        self.shutdown_tx.send_replace(true);
    }

    pub async fn wait_closed(&mut self) {
        let _ = self.io_done_rx.wait_for(|done| *done).await;
    }

    pub fn is_auth_expired(&self) -> bool {
        *self.auth_expired_rx.borrow()
    }
}

#[derive(Clone)]
pub struct WsClient {
    server_ws_url: Url,
    worker_id: String,
    environment_id: String,
    hostname: String,
    heartbeat_interval: Duration,
    renewal_margin_secs: u64,
    tls_connector: Option<Connector>,
    credentials: CredentialProvider,
}

impl fmt::Debug for WsClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WsClient")
            .field("server_ws_url", &self.server_ws_url.as_str())
            .field("worker_id", &self.worker_id)
            .field("environment_id", &self.environment_id)
            .field("hostname", &self.hostname)
            .field("heartbeat_interval", &self.heartbeat_interval)
            .field("renewal_margin_secs", &self.renewal_margin_secs)
            .field("credentials", &self.credentials)
            .finish()
    }
}

async fn wait_watch_true(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

struct ManagedLoopChannels<T> {
    events: mpsc::Receiver<T>,
    current_session_rx: watch::Receiver<Option<ActiveManagedSession>>,
    termination_rx: watch::Receiver<Option<(u64, SessionTermination)>>,
    shutdown_tx: watch::Sender<bool>,
}

impl WsClient {
    pub fn from_config(
        config: &WorkerConfig,
        credentials: CredentialProvider,
    ) -> Result<Self, WsError> {
        let tls_connector = if config.server_ws_url.scheme() == "wss" {
            build_client_tls_config(config.ca_file.as_deref())?.map(Connector::Rustls)
        } else {
            Some(Connector::Plain)
        };
        Ok(Self {
            server_ws_url: config.server_ws_url.clone(),
            worker_id: config.worker_id.clone(),
            environment_id: config.environment_id.clone(),
            hostname: config.hostname.clone(),
            heartbeat_interval: Duration::from_secs(config.limits.heartbeat_interval_secs),
            renewal_margin_secs: config.limits.renewal_margin_secs,
            tls_connector,
            credentials,
        })
    }

    pub fn with_heartbeat_interval(mut self, interval: Duration) -> Self {
        self.heartbeat_interval = interval;
        self
    }

    pub fn with_renewal_margin_secs(mut self, margin_secs: u64) -> Self {
        self.renewal_margin_secs = margin_secs;
        self
    }

    pub fn credentials(&self) -> &CredentialProvider {
        &self.credentials
    }

    /// Spawns a managed reconnect loop that automatically reloads credentials and reconnects
    /// with bounded jittered exponential backoff upon HTTP 401/5xx, `conflict`, `unavailable`,
    /// `invalid_jwt`, transport disconnect, or `AuthExpired` (after closing the old socket).
    pub fn start_managed(&self, backoff: ReconnectBackoff) -> ManagedWsHandle {
        let ch = self.spawn_managed_loop(backoff, |_generation, ev| ev);
        ManagedWsHandle {
            events: ch.events,
            current_session_rx: ch.current_session_rx,
            shutdown_tx: ch.shutdown_tx,
        }
    }

    /// Spawns the same managed reconnect loop, emitting indivisible `(generation, ManagedWsEvent)`
    /// tuples on a single channel for generation-safe coordinator consumption.
    pub fn start_managed_tagged(&self, backoff: ReconnectBackoff) -> TaggedManagedWsHandle {
        let ch = self.spawn_managed_loop(backoff, |generation, ev| (generation, ev));
        TaggedManagedWsHandle {
            events: ch.events,
            current_session_rx: ch.current_session_rx,
            termination_rx: ch.termination_rx,
            shutdown_tx: ch.shutdown_tx,
        }
    }

    fn spawn_managed_loop<T, F>(&self, backoff: ReconnectBackoff, wrap: F) -> ManagedLoopChannels<T>
    where
        T: Send + 'static,
        F: Fn(u64, ManagedWsEvent) -> T + Send + Sync + 'static,
    {
        let client = self.clone();
        let (event_tx, event_rx) = mpsc::channel(OUTBOUND_CHANNEL_CAPACITY);
        let (current_session_tx, current_session_rx) =
            watch::channel::<Option<ActiveManagedSession>>(None);
        let (termination_tx, termination_rx) =
            watch::channel::<Option<(u64, SessionTermination)>>(None);
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        tokio::spawn(async move {
            let mut backoff = backoff;
            let mut generation: u64 = 0;
            loop {
                if *shutdown_rx.borrow() {
                    current_session_tx.send_replace(None);
                    return;
                }
                let session = match client.connect_once().await {
                    Ok(s) => s,
                    Err(err) => {
                        if !err.should_reconnect_with_backoff() {
                            current_session_tx.send_replace(None);
                            let _ = event_tx.try_send(wrap(
                                generation,
                                ManagedWsEvent::Disconnected {
                                    reason: "fatal_connect_error",
                                },
                            ));
                            return;
                        }
                        let delay = backoff.next_delay();
                        tokio::select! {
                            biased;
                            _ = shutdown_rx.changed() => {
                                current_session_tx.send_replace(None);
                                return;
                            }
                            _ = tokio::time::sleep(delay) => continue,
                        }
                    }
                };

                let ConnectedWsSession {
                    outbound,
                    mut events,
                    request_id,
                    credential_exp,
                    renewal_deadline,
                    shutdown_tx: session_close,
                    mut auth_expired_rx,
                    fatal_error_rx,
                    disconnect_reason_rx,
                    mut io_done_rx,
                } = session;

                generation = generation.saturating_add(1);
                current_session_tx.send_replace(Some(ActiveManagedSession {
                    generation,
                    outbound: outbound.clone(),
                    request_id: request_id.clone(),
                    credential_exp,
                    renewal_deadline,
                }));

                // Never allow a full managed event queue to block connection lifecycle or renewal;
                // callers can always obtain the newest handle via `current_session()` / `wait_for_session_after()`.
                let _ = event_tx.try_send(wrap(
                    generation,
                    ManagedWsEvent::Connected {
                        outbound,
                        request_id,
                        credential_exp,
                        renewal_deadline,
                    },
                ));

                let need_backoff;
                let mut healthy_frame_seen = false;
                loop {
                    tokio::select! {
                        biased;
                        _ = shutdown_rx.changed() => {
                            current_session_tx.send_replace(None);
                            session_close.send_replace(true);
                            wait_watch_true(&mut io_done_rx).await;
                            return;
                        }
                        _ = wait_watch_true(&mut auth_expired_rx) => {
                            backoff.reset();
                            wait_watch_true(&mut io_done_rx).await;
                            termination_tx.send_replace(Some((
                                generation,
                                SessionTermination::AuthExpired,
                            )));
                            let _ = event_tx.try_send(wrap(
                                generation,
                                ManagedWsEvent::AuthExpired,
                            ));
                            current_session_tx.send_replace(None);
                            need_backoff = false;
                            break;
                        }
                        _ = wait_watch_true(&mut io_done_rx) => {
                            if let Some(code) = *fatal_error_rx.borrow() {
                                termination_tx.send_replace(Some((
                                    generation,
                                    SessionTermination::Disconnected(code.as_str()),
                                )));
                                let _ = event_tx.try_send(wrap(
                                    generation,
                                    ManagedWsEvent::Frame(IncomingFrame::ServerError(code)),
                                ));
                            } else {
                                while let Ok(WsSessionEvent::Frame(frame)) = events.try_recv() {
                                    let _ = event_tx.try_send(wrap(
                                        generation,
                                        ManagedWsEvent::Frame(frame),
                                    ));
                                }
                                let reason = (*disconnect_reason_rx.borrow()).unwrap_or("closed");
                                termination_tx.send_replace(Some((
                                    generation,
                                    SessionTermination::Disconnected(reason),
                                )));
                                if let Some(reason) = *disconnect_reason_rx.borrow() {
                                    let _ = event_tx.try_send(wrap(
                                        generation,
                                        ManagedWsEvent::Disconnected { reason },
                                    ));
                                }
                            }
                            current_session_tx.send_replace(None);
                            need_backoff = true;
                            break;
                        }
                        maybe_ev = events.recv() => {
                            match maybe_ev {
                                Some(WsSessionEvent::Frame(frame)) => {
                                    let reconnect_code = match &frame {
                                        IncomingFrame::ServerError(code)
                                            if code.should_reconnect_with_backoff() =>
                                        {
                                            Some(*code)
                                        }
                                        _ => None,
                                    };
                                    if let Some(code) = reconnect_code {
                                        session_close.send_replace(true);
                                        wait_watch_true(&mut io_done_rx).await;
                                        termination_tx.send_replace(Some((
                                            generation,
                                            SessionTermination::Disconnected(code.as_str()),
                                        )));
                                        let _ = event_tx.try_send(wrap(
                                            generation,
                                            ManagedWsEvent::Frame(frame),
                                        ));
                                        current_session_tx.send_replace(None);
                                        need_backoff = true;
                                        break;
                                    }
                                    if !healthy_frame_seen {
                                        healthy_frame_seen = true;
                                        backoff.reset();
                                    }
                                    tokio::select! {
                                        biased;
                                        _ = shutdown_rx.changed() => {
                                            current_session_tx.send_replace(None);
                                            session_close.send_replace(true);
                                            wait_watch_true(&mut io_done_rx).await;
                                            return;
                                        }
                                        _ = wait_watch_true(&mut auth_expired_rx) => {
                                            backoff.reset();
                                            wait_watch_true(&mut io_done_rx).await;
                                            termination_tx.send_replace(Some((
                                                generation,
                                                SessionTermination::AuthExpired,
                                            )));
                                            let _ = event_tx.try_send(wrap(
                                                generation,
                                                ManagedWsEvent::AuthExpired,
                                            ));
                                            current_session_tx.send_replace(None);
                                            need_backoff = false;
                                            break;
                                        }
                                        _ = wait_watch_true(&mut io_done_rx) => {
                                            if let Some(code) = *fatal_error_rx.borrow() {
                                                termination_tx.send_replace(Some((
                                                    generation,
                                                    SessionTermination::Disconnected(code.as_str()),
                                                )));
                                                let _ = event_tx.try_send(wrap(
                                                    generation,
                                                    ManagedWsEvent::Frame(
                                                        IncomingFrame::ServerError(code),
                                                    ),
                                                ));
                                            } else {
                                                let reason = (*disconnect_reason_rx.borrow())
                                                    .unwrap_or("closed");
                                                termination_tx.send_replace(Some((
                                                    generation,
                                                    SessionTermination::Disconnected(reason),
                                                )));
                                                if let Some(reason) = *disconnect_reason_rx.borrow()
                                                {
                                                    let _ = event_tx.try_send(wrap(
                                                        generation,
                                                        ManagedWsEvent::Disconnected { reason },
                                                    ));
                                                }
                                            }
                                            current_session_tx.send_replace(None);
                                            need_backoff = true;
                                            break;
                                        }
                                        res = event_tx.send(wrap(
                                            generation,
                                            ManagedWsEvent::Frame(frame),
                                        )) => {
                                            if res.is_err() {
                                                current_session_tx.send_replace(None);
                                                session_close.send_replace(true);
                                                wait_watch_true(&mut io_done_rx).await;
                                                return;
                                            }
                                        }
                                    }
                                }
                                Some(WsSessionEvent::AuthExpired) => {
                                    backoff.reset();
                                    wait_watch_true(&mut io_done_rx).await;
                                    termination_tx.send_replace(Some((
                                        generation,
                                        SessionTermination::AuthExpired,
                                    )));
                                    let _ = event_tx.try_send(wrap(
                                        generation,
                                        ManagedWsEvent::AuthExpired,
                                    ));
                                    current_session_tx.send_replace(None);
                                    need_backoff = false;
                                    break;
                                }
                                Some(WsSessionEvent::Disconnected { reason }) => {
                                    wait_watch_true(&mut io_done_rx).await;
                                    termination_tx.send_replace(Some((
                                        generation,
                                        SessionTermination::Disconnected(reason),
                                    )));
                                    let _ = event_tx.try_send(wrap(
                                        generation,
                                        ManagedWsEvent::Disconnected { reason },
                                    ));
                                    current_session_tx.send_replace(None);
                                    need_backoff = true;
                                    break;
                                }
                                None => {
                                    wait_watch_true(&mut io_done_rx).await;
                                    termination_tx.send_replace(Some((
                                        generation,
                                        SessionTermination::Disconnected("event_stream_closed"),
                                    )));
                                    current_session_tx.send_replace(None);
                                    need_backoff = true;
                                    break;
                                }
                            }
                        }
                    }
                }

                if need_backoff {
                    let delay = backoff.next_delay();
                    tokio::select! {
                        biased;
                        _ = shutdown_rx.changed() => {
                            current_session_tx.send_replace(None);
                            return;
                        }
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
        });

        ManagedLoopChannels {
            events: event_rx,
            current_session_rx,
            termination_rx,
            shutdown_tx,
        }
    }

    /// Connects with bounded jittered exponential backoff, reloading credentials on each attempt.
    pub async fn connect_with_backoff(
        &self,
        backoff: &mut ReconnectBackoff,
        max_attempts: Option<u32>,
    ) -> Result<ConnectedWsSession, WsError> {
        let mut attempts = 0u32;
        loop {
            attempts = attempts.saturating_add(1);
            match self.connect_once().await {
                Ok(session) => {
                    backoff.reset();
                    return Ok(session);
                }
                Err(err) => {
                    let reached_limit = max_attempts.is_some_and(|limit| attempts >= limit);
                    if !err.should_reconnect_with_backoff() || reached_limit {
                        return Err(err);
                    }
                    let delay = backoff.next_delay();
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }

    /// Connects to `orion-server` `/v1/workers`, injects a fresh Bearer credential and `X-Request-Id`,
    /// enforces `<= 64 KiB` frame/message limits, bounds the entire connect/register flow by the
    /// credential's exact sub-second `renewal_deadline`, and spawns a non-blockable I/O + watchdog loop.
    pub async fn connect_once(&self) -> Result<ConnectedWsSession, WsError> {
        let cred = self.credentials.load_credential()?;
        self.connect_with_credential(cred).await
    }

    pub async fn connect_with_credential(
        &self,
        cred: ActiveCredential,
    ) -> Result<ConnectedWsSession, WsError> {
        let renewal_deadline = cred.renewal_deadline(self.renewal_margin_secs);
        let remaining = duration_until_unix_secs_exact(renewal_deadline);
        if remaining.is_zero() {
            return Err(WsError::FencedForRenewal);
        }
        let deadline_instant = tokio::time::Instant::now() + remaining;

        let request_id = format!("req-{}", Uuid::new_v4().simple());
        let tcp = tokio::time::timeout_at(deadline_instant, dial_checked_tcp(&self.server_ws_url))
            .await
            .map_err(|_| WsError::FencedForRenewal)??;

        let mut req = self
            .server_ws_url
            .as_str()
            .into_client_request()
            .map_err(|_| WsError::InvalidRequest("failed to construct WS upgrade request"))?;

        let auth_val = HeaderValue::from_str(&format!("Bearer {}", cred.token()))
            .map_err(|_| WsError::InvalidRequest("invalid authorization header value"))?;
        let req_id_val = HeaderValue::from_str(&request_id)
            .map_err(|_| WsError::InvalidRequest("invalid request id header value"))?;

        req.headers_mut()
            .insert(HeaderName::from_static("authorization"), auth_val);
        req.headers_mut()
            .insert(HeaderName::from_static("x-request-id"), req_id_val);

        let mut ws_config = WebSocketConfig::default();
        ws_config.max_message_size = Some(MAX_WS_MESSAGE_BYTES);
        ws_config.max_frame_size = Some(MAX_WS_FRAME_BYTES);

        let (mut socket, response) = tokio::time::timeout_at(
            deadline_instant,
            client_async_tls_with_config(req, tcp, Some(ws_config), self.tls_connector.clone()),
        )
        .await
        .map_err(|_| WsError::FencedForRenewal)?
        .map_err(|err| match err {
            tokio_tungstenite::tungstenite::Error::Http(resp) => {
                WsError::HttpRejected(resp.status())
            }
            _ => WsError::Handshake,
        })?;

        let register = WsMessage::Register {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: self.worker_id.clone(),
            hostname: self.hostname.clone(),
            environment_id: self.environment_id.clone(),
        };
        register
            .validate()
            .map_err(|_| WsError::Protocol("register frame failed validation"))?;
        let register_json = serde_json::to_string(&register)
            .map_err(|_| WsError::Protocol("failed to serialize register frame"))?;
        if register_json.len() > MAX_WS_MESSAGE_BYTES {
            return Err(WsError::Protocol("register frame exceeds 64 KiB"));
        }

        let reg_deadline =
            (tokio::time::Instant::now() + REGISTER_SEND_TIMEOUT).min(deadline_instant);
        tokio::time::timeout_at(
            reg_deadline,
            socket.send(Message::Text(register_json.into())),
        )
        .await
        .map_err(|_| {
            if tokio::time::Instant::now() >= deadline_instant {
                WsError::FencedForRenewal
            } else {
                WsError::RegisterFailed
            }
        })?
        .map_err(|_| WsError::RegisterFailed)?;

        let (outbound_tx, outbound_rx) =
            mpsc::channel::<OutboundCommand>(OUTBOUND_CHANNEL_CAPACITY);
        // Reserve 1 dedicated slot for AuthExpired so a full event queue can NEVER block delivery.
        let (event_tx, event_rx) = mpsc::channel::<WsSessionEvent>(OUTBOUND_CHANNEL_CAPACITY + 1);
        let auth_expired_permit = event_tx
            .clone()
            .try_reserve_owned()
            .map_err(|_| WsError::Closed)?;

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (deadline_tx, deadline_rx) = watch::channel(false);
        let (fatal_error_tx, fatal_error_rx) = watch::channel::<Option<ServerErrorCode>>(None);
        let (disconnect_reason_tx, disconnect_reason_rx) =
            watch::channel::<Option<&'static str>>(None);
        let (io_done_tx, io_done_rx) = watch::channel(false);
        let auth_expired_rx = deadline_rx.clone();
        let fenced = Arc::new(AtomicBool::new(false));
        let fenced_leases = Arc::new(StdRwLock::new(HashSet::new()));
        let (lease_fence_tx, lease_fence_rx) = watch::channel(0u64);

        // Dedicated watchdog task guarantees immediate fencing at exact sub-second deadline_instant
        // even if the I/O loop is inside a slow write or channel operation.
        let wd_fenced = Arc::clone(&fenced);
        let mut wd_shutdown = shutdown_rx.clone();
        let mut can_refresh = response
            .headers()
            .get("x-orion-session-refresh")
            .is_some_and(|v| v == "1");
        let credentials = self.credentials.clone();
        let margin = self.renewal_margin_secs;
        let (refresh_tx, refresh_rx) = mpsc::channel::<RefreshRequest>(1);
        tokio::spawn(async move {
            let mut deadline = deadline_instant;
            let mut exp = cred.exp;
            loop {
                // Never move the fence until the server confirms this particular
                // replacement. File reads, blocked writes and a lost ACK are bounded.
                tokio::select! {
                    biased;
                    _ = wd_shutdown.changed() => break,
                    _ = tokio::time::sleep_until(deadline) => {
                        wd_fenced.store(true, Ordering::Release);
                        deadline_tx.send_replace(true);
                        break;
                    }
                    result = refresh_session(&credentials, &refresh_tx, deadline, exp, margin), if can_refresh => {
                        if let Some((next_exp, next_deadline)) = result {
                            exp = next_exp;
                            deadline = next_deadline;
                        } else {
                            can_refresh = false;
                        }
                    }
                }
            }
        });

        let loop_worker_id = self.worker_id.clone();
        let loop_hb = self.heartbeat_interval;
        let loop_fenced = Arc::clone(&fenced);
        let loop_fenced_leases = Arc::clone(&fenced_leases);

        tokio::spawn(async move {
            run_ws_io_loop(
                socket,
                loop_worker_id,
                loop_hb,
                loop_fenced,
                loop_fenced_leases,
                lease_fence_rx,
                deadline_rx,
                outbound_rx,
                refresh_rx,
                event_tx,
                auth_expired_permit,
                fatal_error_tx,
                disconnect_reason_tx,
                shutdown_rx,
            )
            .await;
            io_done_tx.send_replace(true);
        });

        Ok(ConnectedWsSession {
            outbound: WsOutboundHandle {
                tx: outbound_tx,
                fenced,
                fenced_leases,
                lease_fence_tx,
                shutdown_tx: shutdown_tx.clone(),
            },
            events: event_rx,
            request_id,
            credential_exp: cred.exp,
            renewal_deadline,
            shutdown_tx,
            auth_expired_rx,
            fatal_error_rx,
            disconnect_reason_rx,
            io_done_rx,
        })
    }
}

async fn dial_checked_tcp(url: &Url) -> Result<TcpStream, WsError> {
    let host = url
        .host_str()
        .ok_or(WsError::InvalidRequest("missing WS host"))?;
    let port = url
        .port_or_known_default()
        .ok_or(WsError::InvalidRequest("missing WS port"))?;

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| WsError::Connect)?
        .collect();
    if addrs.is_empty() {
        return Err(WsError::Connect);
    }

    if url.scheme() == "ws" && addrs.iter().any(|addr| !is_internal_ip(addr.ip())) {
        return Err(WsError::NonInternalPlaintextIp);
    }

    for addr in addrs {
        if let Ok(stream) = TcpStream::connect(addr).await {
            return Ok(stream);
        }
    }
    Err(WsError::Connect)
}

enum SendOutcome {
    Sent,
    AuthExpired,
    Shutdown,
    LeaseFenced,
    Failed,
}

async fn send_socket_cancellable(
    socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    msg: Message,
    deadline_rx: &mut watch::Receiver<bool>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> SendOutcome {
    if *deadline_rx.borrow() {
        return SendOutcome::AuthExpired;
    }
    if *shutdown_rx.borrow() {
        return SendOutcome::Shutdown;
    }
    tokio::select! {
        biased;
        _ = deadline_rx.changed() => SendOutcome::AuthExpired,
        _ = shutdown_rx.changed() => SendOutcome::Shutdown,
        res = socket.send(msg) => {
            if res.is_ok() {
                SendOutcome::Sent
            } else {
                SendOutcome::Failed
            }
        }
    }
}

async fn send_socket_for_lease_cancellable(
    socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>,
    msg: Message,
    lease_id: Option<&str>,
    fenced_leases: &StdRwLock<HashSet<String>>,
    lease_fence_rx: &mut watch::Receiver<u64>,
    deadline_rx: &mut watch::Receiver<bool>,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> SendOutcome {
    if *deadline_rx.borrow() {
        return SendOutcome::AuthExpired;
    }
    if *shutdown_rx.borrow() {
        return SendOutcome::Shutdown;
    }
    if let Some(lid) = lease_id
        && is_lease_in_fence(fenced_leases, lid)
    {
        return SendOutcome::LeaseFenced;
    }
    let send_fut = socket.send(msg);
    tokio::pin!(send_fut);
    loop {
        tokio::select! {
            biased;
            _ = deadline_rx.changed() => return SendOutcome::AuthExpired,
            _ = shutdown_rx.changed() => return SendOutcome::Shutdown,
            res = lease_fence_rx.changed(), if lease_id.is_some() => {
                if res.is_ok()
                    && let Some(lid) = lease_id
                    && is_lease_in_fence(fenced_leases, lid)
                {
                    return SendOutcome::LeaseFenced;
                }
            }
            res = &mut send_fut => {
                return if res.is_ok() {
                    SendOutcome::Sent
                } else {
                    SendOutcome::Failed
                };
            }
        }
    }
}

type RefreshRequest = (ActiveCredential, oneshot::Sender<i64>);

async fn refresh_session(
    credentials: &CredentialProvider,
    sender: &mpsc::Sender<RefreshRequest>,
    deadline: tokio::time::Instant,
    exp: i64,
    margin: u64,
) -> Option<(i64, tokio::time::Instant)> {
    let lead = (deadline.saturating_duration_since(tokio::time::Instant::now()) / 2)
        .min(Duration::from_secs(30));
    tokio::time::sleep_until(deadline - lead).await;
    let credentials = credentials.clone();
    let credential = tokio::task::spawn_blocking(move || credentials.load_credential())
        .await
        .ok()?
        .ok()?;
    let next_exp = credential.exp;
    if next_exp <= exp {
        return None;
    }
    let renew = credential.renewal_deadline(margin);
    let (ack, reply) = oneshot::channel();
    sender.send((credential, ack)).await.ok()?;
    if reply.await.ok()? != next_exp {
        return None;
    }
    let next = tokio::time::Instant::now() + duration_until_unix_secs_exact(renew);
    (next > deadline).then_some((next_exp, next))
}

#[allow(clippy::too_many_arguments)]
async fn run_ws_io_loop(
    mut socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    worker_id: String,
    heartbeat_interval: Duration,
    fenced: Arc<AtomicBool>,
    fenced_leases: Arc<StdRwLock<HashSet<String>>>,
    mut lease_fence_rx: watch::Receiver<u64>,
    mut deadline_rx: watch::Receiver<bool>,
    mut outbound_rx: mpsc::Receiver<OutboundCommand>,
    mut refresh_rx: mpsc::Receiver<RefreshRequest>,
    event_tx: mpsc::Sender<WsSessionEvent>,
    auth_expired_permit: mpsc::OwnedPermit<WsSessionEvent>,
    fatal_error_tx: watch::Sender<Option<ServerErrorCode>>,
    disconnect_reason_tx: watch::Sender<Option<&'static str>>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut hb_ticker = tokio::time::interval(heartbeat_interval);
    hb_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    hb_ticker.tick().await;
    let mut outbound_closed = false;
    let mut refresh_reply: Option<oneshot::Sender<i64>> = None;
    let mut pending_event: Option<WsSessionEvent> = None;

    let close_for_auth_expired =
        |mut sock: WebSocketStream<MaybeTlsStream<TcpStream>>,
         f: Arc<AtomicBool>,
         permit: mpsc::OwnedPermit<WsSessionEvent>| async move {
            f.store(true, Ordering::Release);
            let _ = tokio::time::timeout(RENEWAL_CLOSE_TIMEOUT, sock.close(None)).await;
            drop(sock);
            permit.send(WsSessionEvent::AuthExpired);
        };

    let emit_disconnect = |reason: &'static str| {
        disconnect_reason_tx.send_replace(Some(reason));
        let _ = event_tx.try_send(WsSessionEvent::Disconnected { reason });
    };

    loop {
        if *deadline_rx.borrow() {
            close_for_auth_expired(socket, fenced, auth_expired_permit).await;
            return;
        }
        if *shutdown_rx.borrow() {
            fenced.store(true, Ordering::Release);
            let _ = tokio::time::timeout(RENEWAL_CLOSE_TIMEOUT, socket.close(None)).await;
            drop(socket);
            emit_disconnect("local_shutdown");
            return;
        }

        tokio::select! {
            biased;
            _ = deadline_rx.changed() => {
                close_for_auth_expired(socket, fenced, auth_expired_permit).await;
                return;
            }
            _ = shutdown_rx.changed() => {
                fenced.store(true, Ordering::Release);
                let _ = tokio::time::timeout(RENEWAL_CLOSE_TIMEOUT, socket.close(None)).await;
                drop(socket);
                emit_disconnect("local_shutdown");
                return;
            }
            Some((credential, ack)) = refresh_rx.recv(), if refresh_reply.is_none() => {
                let request = serde_json::json!({"type":"credential_refresh","token":credential.token()}).to_string();
                if request.len() > MAX_WS_MESSAGE_BYTES {
                    continue;
                }
                match send_socket_cancellable(&mut socket, Message::Text(request.into()), &mut deadline_rx, &mut shutdown_rx).await {
                    SendOutcome::Sent => refresh_reply = Some(ack),
                    SendOutcome::AuthExpired => {
                        close_for_auth_expired(socket, fenced, auth_expired_permit).await;
                        return;
                    }
                    _ => {
                        fenced.store(true, Ordering::Release);
                        emit_disconnect("refresh_send_failed");
                        return;
                    }
                }
            }
            permit_res = event_tx.reserve(), if pending_event.is_some() => {
                match permit_res {
                    Ok(permit) => {
                        if let Some(ev) = pending_event.take() {
                            permit.send(ev);
                        }
                    }
                    Err(_) => {
                        emit_disconnect("event_consumer_closed");
                        return;
                    }
                }
            }
            maybe_out = outbound_rx.recv(), if !outbound_closed => {
                let Some(cmd) = maybe_out else {
                    outbound_closed = true;
                    continue;
                };
                let OutboundCommand { msg, flushed_tx } = cmd;
                let notify_flush = |tx: Option<oneshot::Sender<Result<(), WsError>>>, res| {
                    if let Some(tx) = tx {
                        let _ = tx.send(res);
                    }
                };
                if fenced.load(Ordering::Acquire) {
                    notify_flush(flushed_tx, Err(WsError::FencedForRenewal));
                    continue;
                }
                if let Some(lid) = business_frame_lease_id(&msg)
                    && is_lease_in_fence(&fenced_leases, lid)
                {
                    notify_flush(flushed_tx, Err(WsError::FencedForRenewal));
                    continue;
                }
                let Ok(json) = serde_json::to_string(&msg) else {
                    notify_flush(flushed_tx, Err(WsError::Protocol("serialize_error")));
                    emit_disconnect("serialize_error");
                    return;
                };
                if json.len() > MAX_WS_MESSAGE_BYTES {
                    notify_flush(
                        flushed_tx,
                        Err(WsError::Protocol("outbound_frame_too_large")),
                    );
                    emit_disconnect("outbound_frame_too_large");
                    return;
                }
                let msg_lease = business_frame_lease_id(&msg).map(str::to_owned);
                match send_socket_for_lease_cancellable(
                    &mut socket,
                    Message::Text(json.into()),
                    msg_lease.as_deref(),
                    &fenced_leases,
                    &mut lease_fence_rx,
                    &mut deadline_rx,
                    &mut shutdown_rx,
                )
                .await
                {
                    SendOutcome::Sent => {
                        notify_flush(flushed_tx, Ok(()));
                    }
                    SendOutcome::AuthExpired => {
                        notify_flush(flushed_tx, Err(WsError::FencedForRenewal));
                        close_for_auth_expired(socket, fenced, auth_expired_permit).await;
                        return;
                    }
                    SendOutcome::LeaseFenced => {
                        // A lease was fenced while its frame was mid-write on the TCP stream;
                        // drop the socket immediately so neither the fenced frame completes nor
                        // partial WS framing corrupts the connection.
                        notify_flush(flushed_tx, Err(WsError::FencedForRenewal));
                        fenced.store(true, Ordering::Release);
                        drop(socket);
                        emit_disconnect("lease_fenced_mid_write");
                        return;
                    }
                    SendOutcome::Shutdown => {
                        notify_flush(flushed_tx, Err(WsError::Closed));
                        fenced.store(true, Ordering::Release);
                        let _ = tokio::time::timeout(RENEWAL_CLOSE_TIMEOUT, socket.close(None)).await;
                        emit_disconnect("local_shutdown");
                        return;
                    }
                    SendOutcome::Failed => {
                        notify_flush(flushed_tx, Err(WsError::Closed));
                        emit_disconnect("outbound_send_failed");
                        return;
                    }
                }
            }
            _ = hb_ticker.tick() => {
                if fenced.load(Ordering::Acquire) {
                    continue;
                }
                let hb = WsMessage::Heartbeat {
                    namespace: ORION_V1_NAMESPACE.to_owned(),
                    version: ORION_V1_SCHEMA_VERSION,
                    worker_id: worker_id.clone(),
                };
                if hb.validate().is_ok()
                    && let Ok(json) = serde_json::to_string(&hb)
                {
                    match send_socket_cancellable(&mut socket, Message::Text(json.into()), &mut deadline_rx, &mut shutdown_rx).await {
                        SendOutcome::Sent => {}
                        SendOutcome::AuthExpired => {
                            close_for_auth_expired(socket, fenced, auth_expired_permit).await;
                            return;
                        }
                        SendOutcome::Shutdown | SendOutcome::LeaseFenced => {
                            fenced.store(true, Ordering::Release);
                            let _ = tokio::time::timeout(RENEWAL_CLOSE_TIMEOUT, socket.close(None)).await;
                            emit_disconnect("local_shutdown");
                            return;
                        }
                        SendOutcome::Failed => {
                            emit_disconnect("heartbeat_send_failed");
                            return;
                        }
                    }
                }
            }
            maybe_in = socket.next() => {
                match maybe_in {
                    Some(Ok(Message::Text(text))) => {
                        if text.len() > MAX_WS_MESSAGE_BYTES {
                            emit_disconnect("inbound_frame_too_large");
                            return;
                        }
                        if refresh_reply.is_some()
                            && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
                            && value.get("type").and_then(|v| v.as_str()) == Some("credential_refreshed")
                            && let Some(exp) = value.get("exp").and_then(|v| v.as_i64())
                            && let Some(reply) = refresh_reply.take()
                        {
                            let _ = reply.send(exp);
                            continue;
                        }
                        match decode_server_text_frame(&text) {
                            Ok(IncomingFrame::ServerError(code)) if code.should_reconnect_with_backoff() => {
                                // Reconnect-fatal server errors (`conflict`, `unavailable`, `invalid_jwt`)
                                // must close the socket and wake the managed reconnect loop immediately,
                                // even when consumer event queues are completely saturated.
                                fenced.store(true, Ordering::Release);
                                fatal_error_tx.send_replace(Some(code));
                                let _ = event_tx.try_send(WsSessionEvent::Frame(
                                    IncomingFrame::ServerError(code),
                                ));
                                let _ = tokio::time::timeout(RENEWAL_CLOSE_TIMEOUT, socket.close(None)).await;
                                drop(socket);
                                return;
                            }
                            Ok(IncomingFrame::ServerError(ServerErrorCode::StaleLease)) => {
                                // Preserve strict wire FIFO order for `stale_lease` alongside
                                // `Task` / `Cancel` frames: never drop it on queue saturation.
                                // Adjacent duplicate `stale_lease` floods coalesce in `pending_event`
                                // so renewal deadlines are never prematurely closed; if a business
                                // message already occupies `pending_event`, fail closed immediately.
                                let stale_ev = WsSessionEvent::Frame(IncomingFrame::ServerError(
                                    ServerErrorCode::StaleLease,
                                ));
                                if let Some(pending) = &pending_event {
                                    if matches!(
                                        pending,
                                        WsSessionEvent::Frame(IncomingFrame::ServerError(
                                            ServerErrorCode::StaleLease
                                        ))
                                    ) {
                                        // Adjacent duplicate `stale_lease` already queued in exact order.
                                    } else {
                                        fenced.store(true, Ordering::Release);
                                        let _ = tokio::time::timeout(
                                            RENEWAL_CLOSE_TIMEOUT,
                                            socket.close(None),
                                        )
                                        .await;
                                        drop(socket);
                                        emit_disconnect("inbound_queue_overflow");
                                        return;
                                    }
                                } else {
                                    match event_tx.try_send(stale_ev) {
                                        Ok(()) => {}
                                        Err(mpsc::error::TrySendError::Full(ev)) => {
                                            pending_event = Some(ev);
                                        }
                                        Err(mpsc::error::TrySendError::Closed(_)) => {
                                            emit_disconnect("event_consumer_closed");
                                            return;
                                        }
                                    }
                                }
                            }
                            Ok(IncomingFrame::ServerError(code)) => {
                                // Other non-fatal server rejections (`not_found`, `invalid_request`)
                                // must never stall the socket reader from observing fatal errors or Close.
                                let _ = event_tx.try_send(WsSessionEvent::Frame(
                                    IncomingFrame::ServerError(code),
                                ));
                            }
                            Ok(frame @ IncomingFrame::Message(_)) => {
                                if pending_event.is_some() {
                                    // Both session queue and pending slot are saturated with unread business messages;
                                    // fail closed and reconnect cleanly instead of stalling fatal-error reads or leaking memory.
                                    fenced.store(true, Ordering::Release);
                                    let _ = tokio::time::timeout(RENEWAL_CLOSE_TIMEOUT, socket.close(None)).await;
                                    drop(socket);
                                    emit_disconnect("inbound_queue_overflow");
                                    return;
                                }
                                match event_tx.try_send(WsSessionEvent::Frame(frame)) {
                                    Ok(()) => {}
                                    Err(mpsc::error::TrySendError::Full(ev)) => {
                                        pending_event = Some(ev);
                                    }
                                    Err(mpsc::error::TrySendError::Closed(_)) => {
                                        emit_disconnect("event_consumer_closed");
                                        return;
                                    }
                                }
                            }
                            Err(_) => {
                                emit_disconnect("protocol_decode_error");
                                return;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        match send_socket_cancellable(&mut socket, Message::Pong(payload), &mut deadline_rx, &mut shutdown_rx).await {
                            SendOutcome::Sent => {}
                            SendOutcome::AuthExpired => {
                                close_for_auth_expired(socket, fenced, auth_expired_permit).await;
                                return;
                            }
                            SendOutcome::Shutdown | SendOutcome::LeaseFenced => {
                                fenced.store(true, Ordering::Release);
                                let _ = tokio::time::timeout(RENEWAL_CLOSE_TIMEOUT, socket.close(None)).await;
                                emit_disconnect("local_shutdown");
                                return;
                            }
                            SendOutcome::Failed => {
                                emit_disconnect("pong_send_failed");
                                return;
                            }
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => {
                        emit_disconnect("remote_closed");
                        return;
                    }
                    Some(Ok(Message::Binary(_))) | Some(Ok(Message::Frame(_))) => {
                        emit_disconnect("unexpected_binary_frame");
                        return;
                    }
                    Some(Err(_)) => {
                        emit_disconnect("transport_error");
                        return;
                    }
                }
            }
        }
    }
}

/// Computes exact sub-second duration remaining until `deadline_unix_secs` (never truncates `now` to whole seconds).
fn duration_until_unix_secs_exact(deadline_unix_secs: i64) -> Duration {
    let Ok(secs) = u64::try_from(deadline_unix_secs) else {
        return Duration::ZERO;
    };
    let Some(deadline_sys) = UNIX_EPOCH.checked_add(Duration::from_secs(secs)) else {
        return Duration::ZERO;
    };
    deadline_sys
        .duration_since(SystemTime::now())
        .unwrap_or(Duration::ZERO)
}
