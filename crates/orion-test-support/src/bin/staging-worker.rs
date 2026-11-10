use std::fs::File;
use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use orion_contracts::{WsMessage, decode_ws_message};
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderValue, StatusCode, Uri};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, client_async_tls_with_config};

type ClientSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_JWT_BYTES: usize = 16 * 1024;
const MAX_CA_BYTES: usize = 64 * 1024;
const MAX_HTTP_BYTES: usize = 64 * 1024;

struct Config {
    connect_addr: SocketAddr,
    server_name: String,
    http_url: Uri,
    ws_url: Uri,
    ca_file: PathBuf,
    jwt_fd: i32,
    worker_id: String,
    hostname: String,
    environment_id: String,
    request_id: String,
    reconnect_max: u32,
    reconnect_delay: Duration,
}

fn fail(message: &'static str) -> io::Error {
    io::Error::other(message)
}

fn required(name: &str) -> io::Result<String> {
    std::env::var(name).map_err(|_| fail("missing required staging configuration"))
}

impl Config {
    fn from_env() -> io::Result<Self> {
        let connect_addr = required("ORION_STAGING_CONNECT_ADDR")?
            .parse::<SocketAddr>()
            .map_err(|_| fail("staging connect address is invalid"))?;
        let IpAddr::V4(ip) = connect_addr.ip() else {
            return Err(fail("staging connect address must be IPv4"));
        };
        if connect_addr.port() == 0
            || !(ip.is_private() || ip.is_loopback())
            || ip.is_unspecified()
            || ip.is_multicast()
        {
            return Err(fail("staging connect address is not approved"));
        }
        let server_name = required("ORION_STAGING_SERVER_NAME")?;
        if !matches!(
            ServerName::try_from(server_name.clone()),
            Ok(ServerName::DnsName(_))
        ) {
            return Err(fail("staging TLS server name must be DNS"));
        }
        let http_url = checked_url(
            &required("ORION_STAGING_HTTP_URL")?,
            "https",
            "/v1/health",
            &server_name,
            connect_addr.port(),
        )?;
        let ws_url = checked_url(
            &required("ORION_STAGING_WS_URL")?,
            "wss",
            "/v1/workers",
            &server_name,
            connect_addr.port(),
        )?;
        let jwt_fd = required("ORION_STAGING_JWT_FD")?
            .parse::<i32>()
            .map_err(|_| fail("staging JWT fd is invalid"))?;
        if jwt_fd < 3 {
            return Err(fail("staging JWT must use an inherited protected fd"));
        }
        let request_id = required("ORION_STAGING_REQUEST_ID")?;
        orion_contracts::ids::validate_id("request_id", &request_id)
            .map_err(|_| fail("staging request ID is invalid"))?;
        let reconnect_max = std::env::var("ORION_STAGING_RECONNECT_MAX")
            .unwrap_or_else(|_| "5".to_owned())
            .parse::<u32>()
            .map_err(|_| fail("staging reconnect limit is invalid"))?;
        if !(1..=5).contains(&reconnect_max) {
            return Err(fail("staging reconnect limit must be 1..5"));
        }
        let reconnect_delay_ms = std::env::var("ORION_STAGING_RECONNECT_DELAY_MS")
            .unwrap_or_else(|_| "2000".to_owned())
            .parse::<u64>()
            .map_err(|_| fail("staging reconnect delay is invalid"))?;
        if !(10..=2000).contains(&reconnect_delay_ms) {
            return Err(fail("staging reconnect delay must be 10..2000ms"));
        }
        Ok(Self {
            connect_addr,
            server_name,
            http_url,
            ws_url,
            ca_file: PathBuf::from(required("ORION_STAGING_CA_FILE")?),
            jwt_fd,
            worker_id: required("ORION_STAGING_WORKER_ID")?,
            hostname: required("ORION_STAGING_HOSTNAME")?,
            environment_id: required("ORION_STAGING_ENVIRONMENT_ID")?,
            request_id,
            reconnect_max,
            reconnect_delay: Duration::from_millis(reconnect_delay_ms),
        })
    }
}

fn checked_url(
    raw: &str,
    scheme: &str,
    path: &str,
    server_name: &str,
    port: u16,
) -> io::Result<Uri> {
    let uri = raw
        .parse::<Uri>()
        .map_err(|_| fail("staging endpoint URI is invalid"))?;
    if uri.scheme_str() != Some(scheme)
        || uri.host() != Some(server_name)
        || uri.port_u16() != Some(port)
        || uri.path() != path
        || uri.query().is_some()
        || uri
            .authority()
            .is_some_and(|value| value.as_str().contains('@'))
    {
        return Err(fail("staging endpoint URI is not approved"));
    }
    Ok(uri)
}

fn tls_config(path: &Path) -> io::Result<Arc<ClientConfig>> {
    let metadata =
        std::fs::symlink_metadata(path).map_err(|_| fail("staging CA is unavailable"))?;
    if !metadata.file_type().is_file() {
        return Err(fail("staging CA must be a regular non-symlink file"));
    }
    let bytes = std::fs::read(path).map_err(|_| fail("staging CA is unreadable"))?;
    if bytes.is_empty() || bytes.len() > MAX_CA_BYTES {
        return Err(fail("staging CA size is invalid"));
    }
    let certificates = CertificateDer::pem_slice_iter(&bytes)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| fail("staging CA is not PEM"))?;
    if certificates.len() != 1 {
        return Err(fail("staging CA must contain exactly one certificate"));
    }
    let mut roots = RootCertStore::empty();
    roots
        .add(certificates.into_iter().next().expect("one CA"))
        .map_err(|_| fail("staging CA is invalid"))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| fail("staging TLS protocols are unavailable"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn read_jwt(fd: i32) -> io::Result<String> {
    let file = File::open(format!("/proc/self/fd/{fd}"))
        .map_err(|_| fail("staging JWT fd is unreadable"))?;
    let metadata = file
        .metadata()
        .map_err(|_| fail("staging JWT fd is invalid"))?;
    if !metadata.file_type().is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(fail("staging JWT fd must be an owner-only regular file"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_JWT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| fail("staging JWT fd is unreadable"))?;
    if bytes.len() > MAX_JWT_BYTES {
        return Err(fail("staging JWT is too large"));
    }
    let mut token = String::from_utf8(bytes).map_err(|_| fail("staging JWT is not UTF-8"))?;
    if token.ends_with('\n') {
        token.pop();
        if token.ends_with('\r') {
            token.pop();
        }
    }
    if token.is_empty()
        || token.bytes().any(|byte| !(33..=126).contains(&byte))
        || token.split('.').count() != 3
    {
        return Err(fail("staging JWT format is invalid"));
    }
    Ok(token)
}

async fn tcp_connect(config: &Config) -> io::Result<TcpStream> {
    TcpStream::connect(config.connect_addr)
        .await
        .map_err(|_| fail("staging TCP connection failed"))
}

async fn http_health(config: &Config, tls: Arc<ClientConfig>) -> io::Result<()> {
    let tcp = tcp_connect(config).await?;
    let server_name = ServerName::try_from(config.server_name.clone())
        .map_err(|_| fail("staging TLS server name is invalid"))?;
    let mut stream = TlsConnector::from(tls)
        .connect(server_name, tcp)
        .await
        .map_err(|_| fail("staging HTTP TLS verification failed"))?;
    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: orion-staging-worker/{}\r\nConnection: close\r\n\r\n",
        config.http_url.path(),
        config.server_name,
        config.connect_addr.port(),
        env!("CARGO_PKG_VERSION")
    );
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    let mut buffer = [0_u8; 4096];
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        response.extend_from_slice(&buffer[..count]);
        if response.len() > MAX_HTTP_BYTES {
            return Err(fail("staging HTTP response exceeded the bound"));
        }
    }
    if !response.starts_with(b"HTTP/1.1 200 ") {
        return Err(fail("staging HTTP health was not successful"));
    }
    Ok(())
}

fn websocket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .read_buffer_size(16 * 1024)
        .write_buffer_size(16 * 1024)
        .max_write_buffer_size(64 * 1024)
        .max_message_size(Some(64 * 1024))
        .max_frame_size(Some(16 * 1024))
}

async fn websocket_connect(
    config: &Config,
    tls: Arc<ClientConfig>,
    token: &str,
) -> io::Result<ClientSocket> {
    let mut request = config
        .ws_url
        .clone()
        .into_client_request()
        .map_err(|_| fail("staging WS request is invalid"))?;
    request.headers_mut().insert(
        "authorization",
        HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| fail("staging JWT header is invalid"))?,
    );
    request.headers_mut().insert(
        "x-request-id",
        HeaderValue::from_str(&config.request_id)
            .map_err(|_| fail("staging request ID header is invalid"))?,
    );
    let tcp = tcp_connect(config).await?;
    let (socket, response) = client_async_tls_with_config(
        request,
        tcp,
        Some(websocket_config()),
        Some(Connector::Rustls(tls)),
    )
    .await
    .map_err(|_| fail("staging WS TLS or authentication failed"))?;
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return Err(fail("staging WS upgrade failed"));
    }
    Ok(socket)
}

async fn send_ws(socket: &mut ClientSocket, message: WsMessage) -> io::Result<()> {
    message
        .validate()
        .map_err(|_| fail("staging WS message is invalid"))?;
    let frame = serde_json::to_string(&message).map_err(|_| fail("staging WS encoding failed"))?;
    tokio::time::timeout(TIMEOUT, socket.send(Message::Text(frame.into())))
        .await
        .map_err(|_| fail("staging WS send timed out"))?
        .map_err(|_| fail("staging WS delivery failed"))?;
    Ok(())
}

async fn register(config: &Config, socket: &mut ClientSocket) -> io::Result<()> {
    send_ws(
        socket,
        WsMessage::Register {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            hostname: config.hostname.clone(),
            environment_id: config.environment_id.clone(),
        },
    )
    .await
}

async fn close_ws(socket: &mut ClientSocket) -> io::Result<()> {
    tokio::time::timeout(TIMEOUT, socket.close(None))
        .await
        .map_err(|_| fail("staging WS close timed out"))?
        .map_err(|_| fail("staging WS close failed"))?;
    Ok(())
}

async fn websocket_register(
    config: &Config,
    tls: Arc<ClientConfig>,
    token: &str,
) -> io::Result<()> {
    let mut socket = websocket_connect(config, tls, token).await?;
    register(config, &mut socket).await?;
    close_ws(&mut socket).await
}

async fn reject_stale_completion(
    config: &Config,
    socket: &mut ClientSocket,
    assignment: &(String, String, String, String),
    lease_id: &str,
    success_message: &'static str,
) -> io::Result<()> {
    let (task_id, attempt_id, _, _) = assignment;
    send_ws(
        socket,
        WsMessage::Complete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.to_owned(),
            success: true,
            exit_code: Some(0),
        },
    )
    .await?;
    for _ in 0..4 {
        let frame = tokio::time::timeout(TIMEOUT, socket.next())
            .await
            .map_err(|_| fail("stale lease response timed out"))?
            .ok_or_else(|| fail("stale lease connection closed"))?
            .map_err(|_| fail("stale lease response failed"))?;
        match frame {
            Message::Text(text) if text.as_str() == "stale_lease" => {
                println!("{success_message}");
                return Ok(());
            }
            Message::Ping(_) | Message::Pong(_) => {}
            Message::Text(text) if text.as_str() == "invalid_jwt" => {
                return Err(fail("stale worker token rejected"));
            }
            Message::Text(text) if text.as_str() == "unavailable" => {
                return Err(fail("stale worker service unavailable"));
            }
            Message::Text(text) if text.as_str() == "conflict" => {
                return Err(fail("stale worker registration conflict"));
            }
            Message::Text(_) => return Err(fail("stale lease response was unexpected")),
            Message::Close(_) => return Err(fail("stale lease connection closed")),
            _ => return Err(fail("stale lease response frame is unsupported")),
        }
    }
    Err(fail("stale lease was not rejected"))
}

fn decode_task(config: &Config, text: &str) -> io::Result<(String, String, String, String)> {
    let value = serde_json::from_str(text).map_err(|_| fail("staging task frame is not JSON"))?;
    let message = decode_ws_message(&value).map_err(|_| fail("staging task frame is invalid"))?;
    let WsMessage::Task {
        worker_id,
        environment_id,
        task_id,
        attempt_id,
        lease_id,
        targets,
        ..
    } = message
    else {
        return Err(fail("staging expected a task message"));
    };
    if worker_id != config.worker_id
        || environment_id != config.environment_id
        || targets.len() != 1
    {
        return Err(fail("staging task assignment is invalid"));
    }
    let target = targets.into_iter().next().expect("one target");
    Ok((task_id, attempt_id, lease_id, target))
}

async fn next_task(
    config: &Config,
    socket: &mut ClientSocket,
) -> io::Result<(String, String, String, String)> {
    loop {
        let frame = tokio::time::timeout(TIMEOUT, socket.next())
            .await
            .map_err(|_| fail("staging task wait timed out"))?
            .ok_or_else(|| fail("staging WS closed before task"))?
            .map_err(|_| fail("staging WS receive failed"))?;
        match frame {
            Message::Text(text) => return decode_task(config, &text),
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(_) => return Err(fail("staging WS closed before task")),
            _ => return Err(fail("staging WS frame is unsupported")),
        }
    }
}

async fn websocket_protocol(
    config: &Config,
    tls: Arc<ClientConfig>,
    token: &str,
) -> io::Result<()> {
    let failed = match std::env::var("ORION_STAGING_TEST_RESULT").as_deref() {
        Ok("success") | Err(std::env::VarError::NotPresent) => false,
        Ok("failed") => true,
        _ => return Err(fail("staging test result is invalid")),
    };
    let output_count = std::env::var("ORION_STAGING_OUTPUT_COUNT")
        .ok()
        .map(|value| {
            value
                .parse::<u64>()
                .ok()
                .filter(|count| (1..=256).contains(count))
                .ok_or_else(|| fail("staging output count is invalid"))
        })
        .transpose()?
        .unwrap_or(1);
    let mut socket = websocket_connect(config, tls, token).await?;
    register(config, &mut socket).await?;
    let (task_id, attempt_id, lease_id, target_path) = next_task(config, &mut socket).await?;
    send_ws(
        &mut socket,
        WsMessage::Ack {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            accepted: true,
        },
    )
    .await?;
    for sequence in 1..=output_count {
        send_ws(
            &mut socket,
            WsMessage::Output {
                namespace: "orion.v1".to_owned(),
                version: 1,
                worker_id: config.worker_id.clone(),
                task_id: task_id.clone(),
                attempt_id: attempt_id.clone(),
                lease_id: lease_id.clone(),
                sequence,
                chunk: "orion2 staging protocol output\n".to_owned(),
            },
        )
        .await?;
    }
    let (target_package, target_name) = target_path
        .rsplit_once(':')
        .ok_or_else(|| fail("staging target path is invalid"))?;
    let target_package = target_package.trim_start_matches("//").to_owned();
    let target_name = target_name.to_owned();
    send_ws(
        &mut socket,
        WsMessage::TargetStatus {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            target_path,
            target_package,
            target_name,
            target_configuration: "linux-x86_64".to_owned(),
            category: "build".to_owned(),
            identifier: "default".to_owned(),
            action: "run".to_owned(),
            status: if failed { "failed" } else { "success" }.to_owned(),
        },
    )
    .await?;
    send_ws(
        &mut socket,
        WsMessage::Complete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            task_id,
            attempt_id,
            lease_id,
            success: !failed,
            exit_code: Some(i32::from(failed)),
        },
    )
    .await?;
    close_ws(&mut socket).await
}

async fn heartbeat(config: &Config, socket: &mut ClientSocket) -> io::Result<()> {
    send_ws(
        socket,
        WsMessage::Heartbeat {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
        },
    )
    .await
}

#[derive(Clone, Copy)]
enum ReconnectFailure {
    ConnectOrUpgrade,
    RegisterSend,
    Assignment,
    AssignmentMismatch,
    AttemptTimeout,
}

impl ReconnectFailure {
    fn label(self) -> &'static str {
        match self {
            Self::ConnectOrUpgrade => "connect_or_upgrade",
            Self::RegisterSend => "register_send",
            Self::Assignment => "assignment",
            Self::AssignmentMismatch => "assignment_mismatch",
            Self::AttemptTimeout => "attempt_timeout",
        }
    }
}

async fn reconnect_once(
    config: &Config,
    tls: Arc<ClientConfig>,
    token: &str,
    expected: &(String, String, String, String),
) -> Result<ClientSocket, ReconnectFailure> {
    let mut socket = websocket_connect(config, tls, token)
        .await
        .map_err(|_| ReconnectFailure::ConnectOrUpgrade)?;
    register(config, &mut socket)
        .await
        .map_err(|_| ReconnectFailure::RegisterSend)?;
    let assignment = next_task(config, &mut socket)
        .await
        .map_err(|_| ReconnectFailure::Assignment)?;
    if &assignment != expected {
        return Err(ReconnectFailure::AssignmentMismatch);
    }
    Ok(socket)
}

async fn reconnect_with_limit(
    config: &Config,
    tls: Arc<ClientConfig>,
    token: &str,
    expected: &(String, String, String, String),
) -> io::Result<ClientSocket> {
    for attempt in 0..config.reconnect_max {
        tokio::time::sleep(config.reconnect_delay).await;
        let failure = match tokio::time::timeout(
            TIMEOUT,
            reconnect_once(config, tls.clone(), token, expected),
        )
        .await
        {
            Ok(Ok(socket)) => return Ok(socket),
            Ok(Err(failure)) => failure,
            Err(_) => ReconnectFailure::AttemptTimeout,
        };
        eprintln!(
            "staging reconnect attempt={} stage={}",
            attempt + 1,
            failure.label()
        );
    }
    Err(fail("staging reconnect limit exceeded"))
}

async fn await_private_gate(variable: &str) -> io::Result<()> {
    let Some(path) = std::env::var_os(variable) else {
        return Ok(());
    };
    tokio::time::sleep(Duration::from_millis(200)).await;
    let path = PathBuf::from(path);
    for _ in 0..1600 {
        if std::fs::symlink_metadata(&path).is_ok_and(|metadata| {
            metadata.file_type().is_file() && metadata.permissions().mode() & 0o077 == 0
        }) {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err(fail("staging private gate timed out"))
}

async fn websocket_reconnect(
    config: &Config,
    tls: Arc<ClientConfig>,
    token: &str,
) -> io::Result<()> {
    let mut socket = websocket_connect(config, tls.clone(), token).await?;
    register(config, &mut socket).await?;
    let assignment = next_task(config, &mut socket).await?;
    let (task_id, attempt_id, lease_id, target_path) = assignment.clone();
    send_ws(
        &mut socket,
        WsMessage::Ack {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            accepted: true,
        },
    )
    .await?;
    await_private_gate("ORION_STAGING_EXPIRED_COMPLETION_GATE_FILE").await?;
    if std::env::var_os("ORION_STAGING_REJECT_EXPIRED").is_some() {
        reject_stale_completion(
            config,
            &mut socket,
            &assignment,
            &lease_id,
            "staging expired lease rejected",
        )
        .await?;
        return close_ws(&mut socket).await;
    }
    let started = tokio::time::Instant::now();
    let deadline = started + Duration::from_secs(45);
    let mut next_heartbeat = started + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let wake = std::cmp::min(next_heartbeat, deadline);
        let event = {
            let sleep = tokio::time::sleep_until(wake);
            tokio::pin!(sleep);
            tokio::select! {
                _ = &mut sleep => None,
                frame = socket.next() => Some(frame),
            }
        };
        match event {
            None => {
                if heartbeat(config, &mut socket).await.is_err() {
                    socket = reconnect_with_limit(config, tls.clone(), token, &assignment).await?;
                    if let Some(stale_lease) = std::env::var_os("ORION_STAGING_STALE_LEASE_ID") {
                        let stale_lease = stale_lease
                            .into_string()
                            .map_err(|_| fail("stale lease ID is invalid"))?;
                        orion_contracts::ids::validate_id("stale_lease_id", &stale_lease)
                            .map_err(|_| fail("stale lease ID is invalid"))?;
                        reject_stale_completion(
                            config,
                            &mut socket,
                            &assignment,
                            &stale_lease,
                            "staging stale lease rejected",
                        )
                        .await?;
                    }
                    await_private_gate("ORION_STAGING_COMPLETION_GATE_FILE").await?;
                    heartbeat(config, &mut socket).await?;
                }
                next_heartbeat += Duration::from_secs(20);
            }
            Some(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
            Some(Some(Ok(Message::Close(_)))) | Some(None) | Some(Some(Err(_))) => {
                socket = reconnect_with_limit(config, tls.clone(), token, &assignment).await?;
                if let Some(stale_lease) = std::env::var_os("ORION_STAGING_STALE_LEASE_ID") {
                    let stale_lease = stale_lease
                        .into_string()
                        .map_err(|_| fail("stale lease ID is invalid"))?;
                    orion_contracts::ids::validate_id("stale_lease_id", &stale_lease)
                        .map_err(|_| fail("stale lease ID is invalid"))?;
                    reject_stale_completion(
                        config,
                        &mut socket,
                        &assignment,
                        &stale_lease,
                        "staging stale lease rejected",
                    )
                    .await?;
                }
                await_private_gate("ORION_STAGING_COMPLETION_GATE_FILE").await?;
                heartbeat(config, &mut socket).await?;
            }
            Some(Some(Ok(Message::Text(text)))) => {
                if decode_task(config, &text)? != assignment {
                    return Err(fail("staging task changed during the lease"));
                }
            }
            Some(Some(Ok(_))) => return Err(fail("staging unexpected WS frame during lease")),
        }
    }
    send_ws(
        &mut socket,
        WsMessage::Output {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            sequence: 1,
            chunk: "orion2 staging protocol output\n".to_owned(),
        },
    )
    .await?;
    let (target_package, target_name) = target_path
        .rsplit_once(':')
        .ok_or_else(|| fail("staging target path is invalid"))?;
    let target_package = target_package.trim_start_matches("//").to_owned();
    let target_name = target_name.to_owned();
    send_ws(
        &mut socket,
        WsMessage::TargetStatus {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            task_id: task_id.clone(),
            attempt_id: attempt_id.clone(),
            lease_id: lease_id.clone(),
            target_path,
            target_package,
            target_name,
            target_configuration: "linux-x86_64".to_owned(),
            category: "build".to_owned(),
            identifier: "default".to_owned(),
            action: "run".to_owned(),
            status: "success".to_owned(),
        },
    )
    .await?;
    send_ws(
        &mut socket,
        WsMessage::Complete {
            namespace: "orion.v1".to_owned(),
            version: 1,
            worker_id: config.worker_id.clone(),
            task_id,
            attempt_id,
            lease_id,
            success: true,
            exit_code: Some(0),
        },
    )
    .await?;
    close_ws(&mut socket).await
}

#[tokio::main]
async fn main() -> io::Result<()> {
    let mut arguments = std::env::args();
    arguments.next();
    let mode = arguments.next().unwrap_or_default();
    if mode == "--version" && arguments.next().is_none() {
        println!("staging-worker {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if arguments.next().is_some() || !matches!(mode.as_str(), "secure" | "protocol" | "reconnect") {
        return Err(fail("usage: staging-worker secure|protocol|reconnect"));
    }
    let config = Config::from_env()?;
    let tls = tls_config(&config.ca_file)?;
    let token = read_jwt(config.jwt_fd)?;
    tokio::time::timeout(TIMEOUT, http_health(&config, tls.clone()))
        .await
        .map_err(|_| fail("staging HTTP health timed out"))??;
    match mode.as_str() {
        "secure" => {
            tokio::time::timeout(TIMEOUT, websocket_register(&config, tls, &token))
                .await
                .map_err(|_| fail("staging WS registration timed out"))??;
            println!(
                "staging-worker secure ok version={}",
                env!("CARGO_PKG_VERSION")
            );
        }
        "protocol" => {
            tokio::time::timeout(
                Duration::from_secs(60),
                websocket_protocol(&config, tls, &token),
            )
            .await
            .map_err(|_| fail("staging WS protocol timed out"))??;
            println!(
                "staging-worker protocol ok version={}",
                env!("CARGO_PKG_VERSION")
            );
        }
        "reconnect" => {
            tokio::time::timeout(
                Duration::from_secs(120),
                websocket_reconnect(&config, tls, &token),
            )
            .await
            .map_err(|_| fail("staging reconnect protocol timed out"))??;
            println!(
                "staging-worker reconnect ok version={}",
                env!("CARGO_PKG_VERSION")
            );
        }
        _ => unreachable!(),
    }
    Ok(())
}
