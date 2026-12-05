//! Loopback control-plane process.

#![deny(unsafe_code)]

pub mod ci_callback;
mod config;
mod cursor;
mod http;
mod janitor;
pub mod mega2_webhook;
mod sse;
mod targets;
mod ws;

pub use config::{
    ConfigError, Mega2CallbackConfig, Mega2WebhookConfig, ObjectStoreKind, ServerConfig,
    boot_from_process_env, boot_with, load_config, load_config_from_process_env,
    load_config_with_secret_files,
};
pub use http::{AppState, DynamicObjectStore, build_log_store};
pub use janitor::tick as janitor_tick;

#[derive(Clone)]
pub struct Shutdown {
    sender: tokio::sync::watch::Sender<bool>,
    deadline: std::time::Duration,
    cancelled_at: std::sync::Arc<std::sync::Mutex<Option<tokio::time::Instant>>>,
}

impl Shutdown {
    pub fn new(deadline: std::time::Duration) -> Self {
        let (sender, _) = tokio::sync::watch::channel(false);
        Self {
            sender,
            deadline,
            cancelled_at: std::sync::Arc::new(std::sync::Mutex::new(None)),
        }
    }

    pub fn cancel(&self) {
        if !self.is_cancelled() {
            let mut cancelled_at = self
                .cancelled_at
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if cancelled_at.is_none() {
                *cancelled_at = Some(tokio::time::Instant::now());
            }
            drop(cancelled_at);
            self.sender.send_replace(true);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        *self.sender.borrow()
    }

    pub fn deadline(&self) -> std::time::Duration {
        self.deadline
    }

    pub fn remaining(&self) -> std::time::Duration {
        let cancelled_at = self
            .cancelled_at
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cancelled_at.map_or(self.deadline, |instant| {
            self.deadline.saturating_sub(instant.elapsed())
        })
    }

    pub async fn cancelled(&self) {
        let mut receiver = self.sender.subscribe();
        if *receiver.borrow_and_update() {
            return;
        }
        while receiver.changed().await.is_ok() {
            if *receiver.borrow_and_update() {
                return;
            }
        }
    }

    pub async fn deadline_reached(&self) {
        self.cancelled().await;
        tokio::time::sleep(self.remaining()).await;
    }
}

static ACTIVE_POOLS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<usize>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

struct AppStateGuard(usize);

impl Drop for AppStateGuard {
    fn drop(&mut self) {
        let mut active = ACTIVE_POOLS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        active.remove(&self.0);
    }
}

fn acquire_app_state(state: &AppState) -> std::io::Result<AppStateGuard> {
    let key = std::ptr::from_ref(state.db().pool().options()) as usize;
    let mut active = ACTIVE_POOLS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !active.insert(key) {
        return Err(std::io::Error::other(
            "conflict: another AppState is serving this pool",
        ));
    }
    Ok(AppStateGuard(key))
}

pub fn router(state: AppState) -> axum::Router {
    http::router(state.clone()).merge(
        axum::Router::new()
            .route(
                "/v1/attempts/{attempt_id}/targets",
                axum::routing::get(targets::list),
            )
            .with_state(state),
    )
}

pub async fn close_pool_with_deadline<F>(shutdown: &Shutdown, close: F) -> std::io::Result<()>
where
    F: std::future::Future<Output = ()>,
{
    tokio::time::timeout(shutdown.remaining(), close)
        .await
        .map_err(|_| std::io::Error::other("database pool close timed out"))?;
    Ok(())
}

async fn close_pool(state: &AppState, shutdown: &Shutdown) -> std::io::Result<()> {
    close_pool_with_deadline(shutdown, state.db().pool().close()).await
}

pub async fn serve(listener: tokio::net::TcpListener, state: AppState) -> std::io::Result<()> {
    let _guard = acquire_app_state(&state)?;
    let shutdown = state.shutdown().clone();
    tokio::select! {
        result = state.db().mark_connected_sessions_disconnected() => {
            result.map_err(std::io::Error::other)?;
        }
        _ = shutdown.cancelled() => {
            return close_pool(&state, &shutdown).await;
        }
    }
    let mut janitor = janitor::spawn(state.clone());
    let ci_worker = ci_callback::spawn(state.clone()).map_err(std::io::Error::other)?;
    let cancellation = shutdown.clone();
    let result = tokio::select! {
        result = axum::serve(
            listener,
            router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
            .with_graceful_shutdown(async move { cancellation.cancelled().await }) => result,
        _ = &mut janitor.task => {
            if shutdown.is_cancelled() {
                Ok(())
            } else {
                Err(std::io::Error::other("janitor stopped"))
            }
        },
        _ = shutdown.deadline_reached() => Err(std::io::Error::other("graceful shutdown timed out")),
    };
    if let Some(worker) = ci_worker {
        worker.stop().await;
    }
    janitor.stop().await;
    close_pool(&state, &shutdown).await?;
    result
}

enum LockWatchOutcome {
    Lost,
    Cancelled,
}

async fn watch_advisory_lock(
    mut lock: orion_db::AdvisoryLock,
    shutdown: Shutdown,
) -> LockWatchOutcome {
    loop {
        if !matches!(lock.is_held().await, Ok(true)) {
            shutdown.cancel();
            return LockWatchOutcome::Lost;
        }
        tokio::select! {
            _ = shutdown.cancelled() => return LockWatchOutcome::Cancelled,
            _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
        }
    }
}

pub struct AdvisoryLockWatchdog {
    task: tokio::task::JoinHandle<LockWatchOutcome>,
}

impl Drop for AdvisoryLockWatchdog {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn spawn_advisory_lock_watchdog(
    lock: orion_db::AdvisoryLock,
    shutdown: Shutdown,
) -> AdvisoryLockWatchdog {
    AdvisoryLockWatchdog {
        task: tokio::spawn(watch_advisory_lock(lock, shutdown)),
    }
}

impl AdvisoryLockWatchdog {
    async fn stop(mut self, shutdown: &Shutdown) -> std::io::Result<LockWatchOutcome> {
        if !self.task.is_finished() {
            shutdown.cancel();
        }
        (&mut self.task)
            .await
            .map_err(|_| std::io::Error::other("advisory lock watchdog stopped"))
    }
}

pub async fn serve_with_advisory_lock(
    listener: tokio::net::TcpListener,
    state: AppState,
    watchdog: AdvisoryLockWatchdog,
) -> std::io::Result<()> {
    let shutdown = state.shutdown().clone();
    let result = serve(listener, state).await;
    let outcome = watchdog.stop(&shutdown).await?;
    match outcome {
        LockWatchOutcome::Lost => Err(std::io::Error::other("advisory lock lost")),
        LockWatchOutcome::Cancelled => result,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::boot_with;

    fn complete_env() -> HashMap<String, String> {
        HashMap::from([
            ("ORION_LISTEN".to_owned(), "127.0.0.1:9".to_owned()),
            (
                "ORION_DATABASE_URL".to_owned(),
                "postgres://127.0.0.1/orion2".to_owned(),
            ),
            (
                "ORION_JWT_HMAC_SECRET".to_owned(),
                "orion2-test-only-jwt-hmac-secret-32b".to_owned(),
            ),
            (
                "ORION_S3_ENDPOINT".to_owned(),
                "http://127.0.0.1:9000".to_owned(),
            ),
            ("ORION_S3_BUCKET".to_owned(), "orion2-test".to_owned()),
            ("ORION_S3_ACCESS_KEY_ID".to_owned(), "access".to_owned()),
            (
                "ORION_S3_SECRET_ACCESS_KEY".to_owned(),
                "secret-value".to_owned(),
            ),
        ])
    }

    fn assert_rejected(env: HashMap<String, String>) {
        let mut bound = false;
        let err = boot_with(|key| env.get(key).cloned(), |_| bound = true).expect_err("rejected");
        assert!(!bound, "process bound despite {err}");
    }

    #[test]
    fn axum_ws_feature_is_enabled() {
        let manifest = include_str!("../Cargo.toml");
        assert!(
            manifest.contains("features = [\"ws\"]"),
            "orion-server must enable axum's ws feature"
        );
        let message = std::any::type_name::<axum::extract::ws::Message>();
        assert!(message.contains("Message"));
    }

    #[test]
    fn missing_database_url_does_not_bind() {
        let mut env = complete_env();
        env.remove("ORION_DATABASE_URL");
        assert_rejected(env);
    }

    #[test]
    fn missing_jwt_hmac_secret_does_not_bind() {
        let mut env = complete_env();
        env.remove("ORION_JWT_HMAC_SECRET");
        assert_rejected(env);
    }

    #[test]
    fn short_jwt_hmac_secret_does_not_bind() {
        let mut env = complete_env();
        env.insert("ORION_JWT_HMAC_SECRET".to_owned(), "short".to_owned());
        assert_rejected(env);
    }

    #[test]
    fn missing_s3_endpoint_does_not_bind() {
        let mut env = complete_env();
        env.remove("ORION_S3_ENDPOINT");
        assert_rejected(env);
    }

    #[test]
    fn missing_s3_bucket_does_not_bind() {
        let mut env = complete_env();
        env.remove("ORION_S3_BUCKET");
        assert_rejected(env);
    }

    #[test]
    fn missing_s3_access_key_id_does_not_bind() {
        let mut env = complete_env();
        env.remove("ORION_S3_ACCESS_KEY_ID");
        assert_rejected(env);
    }

    #[test]
    fn missing_s3_secret_access_key_does_not_bind() {
        let mut env = complete_env();
        env.remove("ORION_S3_SECRET_ACCESS_KEY");
        assert_rejected(env);
    }

    #[test]
    fn missing_listen_does_not_bind() {
        let mut env = complete_env();
        env.remove("ORION_LISTEN");
        assert_rejected(env);
    }
}
