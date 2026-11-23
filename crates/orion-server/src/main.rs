use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::main]
async fn main() {
    let mut arguments = std::env::args();
    let _program = arguments.next();
    match (
        arguments.next().as_deref(),
        arguments.next().as_deref(),
        arguments.next(),
    ) {
        (Some("health-check"), None, None) => {
            if let Err(_error) = health_check(false).await {
                eprintln!("health check failed");
                std::process::exit(1);
            }
            return;
        }
        (Some("health-check"), Some("--ready"), None) => {
            if let Err(_error) = health_check(true).await {
                eprintln!("health check failed");
                std::process::exit(1);
            }
            return;
        }
        (None, None, None) => {}
        _ => {
            eprintln!("usage: orion-server [health-check [--ready]]");
            std::process::exit(2);
        }
    }
    if let Err(err) = run().await {
        eprintln!("{err}");
        std::process::exit(1);
    }
}

struct TaskGuard(tokio::task::JoinHandle<()>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct RunningService {
    listener: tokio::net::TcpListener,
    state: orion_server::AppState,
    watchdog: orion_server::AdvisoryLockWatchdog,
    startup_bridge: TaskGuard,
}

async fn startup_step<T, E: std::error::Error + 'static>(
    shutdown: &orion_server::Shutdown,
    future: impl std::future::Future<Output = Result<T, E>>,
    message: &'static str,
) -> Result<T, Box<dyn std::error::Error>> {
    tokio::select! {
        _ = shutdown.cancelled() => {
            Err(std::io::Error::new(std::io::ErrorKind::Interrupted, message).into())
        }
        result = future => {
            result.map_err(|error| Box::new(error) as Box<dyn std::error::Error>)
        }
    }
}

#[cfg(unix)]
fn spawn_signal_handler(shutdown: orion_server::Shutdown) -> std::io::Result<TaskGuard> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    Ok(TaskGuard(tokio::spawn(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        shutdown.cancel();
    })))
}

#[cfg(not(unix))]
fn spawn_signal_handler(shutdown: orion_server::Shutdown) -> std::io::Result<TaskGuard> {
    Ok(TaskGuard(tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        shutdown.cancel();
    })))
}

async fn start(
    config: &orion_server::ServerConfig,
    startup_shutdown: orion_server::Shutdown,
) -> Result<RunningService, Box<dyn std::error::Error>> {
    let lock = startup_step(
        &startup_shutdown,
        orion_db::acquire_advisory_lock(
            config.database_url(),
            config.advisory_lock_key(),
            std::time::Duration::from_secs(10),
        ),
        "startup cancelled while waiting for advisory lock",
    )
    .await?;
    let state = startup_step(
        &startup_shutdown,
        orion_server::AppState::from_config(config),
        "startup cancelled while initializing state",
    )
    .await?;
    let watchdog = orion_server::spawn_advisory_lock_watchdog(lock, state.shutdown().clone());
    let startup_bridge = TaskGuard(tokio::spawn({
        let source = startup_shutdown.clone();
        let target = state.shutdown().clone();
        async move {
            source.cancelled().await;
            target.cancel();
        }
    }));
    startup_step(
        &startup_shutdown,
        state.migrate(config.migration_timeout()),
        "startup cancelled during migration",
    )
    .await?;
    startup_step(
        &startup_shutdown,
        state.preflight_readiness(),
        "startup cancelled during storage preflight",
    )
    .await?;
    let boot_nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    startup_step(
        &startup_shutdown,
        state.preflight_roundtrip(&format!("boot-{}-{boot_nanos}", std::process::id())),
        "startup cancelled during storage preflight",
    )
    .await?;
    if startup_shutdown.is_cancelled() || state.shutdown().is_cancelled() {
        return Err(
            std::io::Error::new(std::io::ErrorKind::Interrupted, "startup cancelled").into(),
        );
    }
    let listener = startup_step(
        &startup_shutdown,
        tokio::net::TcpListener::bind(config.listen()),
        "startup cancelled while binding listener",
    )
    .await?;
    state.mark_startup_ready();
    Ok(RunningService {
        listener,
        state,
        watchdog,
        startup_bridge,
    })
}

fn resolve_health_check_address(
    listen: Option<&str>,
    allow_container_bridge: Option<&str>,
) -> Option<std::net::SocketAddr> {
    let allow_bridge = allow_container_bridge == Some("1");
    let parsed = listen?.parse::<std::net::SocketAddr>().ok()?;
    if parsed.port() == 0 {
        return None;
    }
    if parsed.ip().is_loopback() {
        return Some(parsed);
    }
    if allow_bridge && parsed.ip() == std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED) {
        return Some(std::net::SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            parsed.port(),
        ));
    }
    None
}

async fn health_check_with(
    listen: Option<&str>,
    allow_container_bridge: Option<&str>,
    ready: bool,
) -> std::io::Result<()> {
    let failure = || std::io::Error::other("health check failed");
    let address =
        resolve_health_check_address(listen, allow_container_bridge).ok_or_else(failure)?;
    let path = if ready { "/v1/ready" } else { "/v1/health" };
    let request = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        tokio::net::TcpStream::connect(address),
    )
    .await
    .map_err(|_| failure())?
    .map_err(|_| failure())?;
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        stream.write_all(request.as_bytes()),
    )
    .await
    .map_err(|_| failure())?
    .map_err(|_| failure())?;
    let mut response = [0_u8; 1024];
    let read = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        stream.read(&mut response),
    )
    .await
    .map_err(|_| failure())?
    .map_err(|_| failure())?;
    if !String::from_utf8_lossy(&response[..read]).starts_with("HTTP/1.1 200") {
        return Err(failure());
    }
    Ok(())
}

async fn health_check(ready: bool) -> std::io::Result<()> {
    let listen = std::env::var("ORION_LISTEN").ok();
    let allow_bridge = std::env::var("ORION_ALLOW_CONTAINER_BRIDGE").ok();
    health_check_with(listen.as_deref(), allow_bridge.as_deref(), ready).await
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = orion_server::load_config_with_secret_files(
        |name| std::env::var(name).ok(),
        |path| std::fs::read_to_string(path).ok(),
    )?;
    let startup_shutdown = orion_server::Shutdown::new(config.shutdown_timeout());
    let signals = spawn_signal_handler(startup_shutdown.clone())?;
    let service = match tokio::time::timeout(
        orion_server::ServerConfig::STARTUP_TIMEOUT_DEFAULT,
        start(&config, startup_shutdown.clone()),
    )
    .await
    {
        Ok(result) => result?,
        Err(_) => {
            startup_shutdown.cancel();
            return Err(
                std::io::Error::new(std::io::ErrorKind::TimedOut, "startup timed out").into(),
            );
        }
    };
    drop(signals);
    let RunningService {
        listener,
        state,
        watchdog,
        startup_bridge,
    } = service;
    drop(startup_bridge);
    let service_signals = spawn_signal_handler(state.shutdown().clone())?;
    let result = orion_server::serve_with_advisory_lock(listener, state, watchdog).await;
    drop(service_signals);
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{health_check_with, resolve_health_check_address};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn health_check_address_resolution_respects_bridge_opt_in() {
        assert_eq!(
            resolve_health_check_address(Some("127.0.0.1:8080"), None),
            Some("127.0.0.1:8080".parse().expect("loopback addr"))
        );
        for flag in [None, Some(""), Some("0"), Some("true")] {
            assert_eq!(
                resolve_health_check_address(Some("0.0.0.0:8080"), flag),
                None,
                "0.0.0.0 must be rejected when bridge flag={flag:?}"
            );
        }
        assert_eq!(
            resolve_health_check_address(Some("0.0.0.0:8080"), Some("1")),
            Some("127.0.0.1:8080".parse().expect("mapped loopback addr"))
        );
        for rejected in ["0.0.0.0:0", "127.0.0.1:0", "10.0.0.1:8080", "[::]:8080"] {
            assert_eq!(
                resolve_health_check_address(Some(rejected), Some("1")),
                None,
                "must reject {rejected} even with bridge=1"
            );
        }
    }

    #[tokio::test]
    async fn health_check_probes_loopback_for_unspecified_v4_when_bridge_opted_in() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let port = listener.local_addr().expect("addr").port();
        let listen_unspecified = format!("0.0.0.0:{port}");

        // Without opt-in, 0.0.0.0:<port> fails immediately without connecting.
        assert!(
            health_check_with(Some(&listen_unspecified), None, false)
                .await
                .is_err()
        );
        assert!(
            health_check_with(Some(&listen_unspecified), Some("0"), true)
                .await
                .is_err()
        );

        let server = tokio::spawn(async move {
            for expected_path in ["/v1/health", "/v1/ready"] {
                let (mut sock, peer) = listener.accept().await.expect("accept");
                assert!(peer.ip().is_loopback(), "probe peer must be loopback");
                let mut buf = [0_u8; 512];
                let n = sock.read(&mut buf).await.expect("read req");
                let req = String::from_utf8_lossy(&buf[..n]);
                assert!(
                    req.starts_with(&format!("GET {expected_path} HTTP/1.1\r\n")),
                    "unexpected request: {req}"
                );
                sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                    .await
                    .expect("write resp");
            }
        });

        health_check_with(Some(&listen_unspecified), Some("1"), false)
            .await
            .expect("health-check must succeed via 127.0.0.1");
        health_check_with(Some(&listen_unspecified), Some("1"), true)
            .await
            .expect("health-check --ready must succeed via 127.0.0.1");
        server.await.expect("server join");
    }
}
