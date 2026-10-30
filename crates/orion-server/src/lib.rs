//! Loopback control-plane process.

#![deny(unsafe_code)]

mod config;
mod cursor;
mod http;
mod janitor;
mod sse;
mod targets;
mod ws;

pub use config::{ConfigError, ServerConfig, boot_from_process_env, boot_with, load_config};
pub use http::AppState;
pub use janitor::tick as janitor_tick;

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

pub async fn serve(listener: tokio::net::TcpListener, state: AppState) -> std::io::Result<()> {
    let _guard = acquire_app_state(&state)?;
    state
        .db()
        .mark_connected_sessions_disconnected()
        .await
        .map_err(std::io::Error::other)?;
    let mut janitor = janitor::spawn(state.clone());
    tokio::select! {
        result = std::future::IntoFuture::into_future(axum::serve(listener, router(state))) => result,
        _ = &mut janitor.task => Err(std::io::Error::other("janitor stopped")),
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
