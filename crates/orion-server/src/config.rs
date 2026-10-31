//! Process environment for the control-plane binary.
//!
//! A missing required variable, or an HMAC secret shorter than 32 bytes,
//! returns before any socket bind.

use std::fmt;

const REQUIRED: [&str; 7] = [
    "ORION_LISTEN",
    "ORION_DATABASE_URL",
    "ORION_JWT_HMAC_SECRET",
    "ORION_S3_ENDPOINT",
    "ORION_S3_BUCKET",
    "ORION_S3_ACCESS_KEY_ID",
    "ORION_S3_SECRET_ACCESS_KEY",
];

/// Loaded process configuration. Secrets stay out of `Debug`.
pub struct ServerConfig {
    listen: String,
    database_url: String,
    jwt_hmac_secret: String,
    s3_endpoint: String,
    s3_bucket: String,
    s3_access_key_id: String,
    s3_secret_access_key: String,
    migration_timeout: std::time::Duration,
    shutdown_timeout: std::time::Duration,
    lock_key: String,
}

impl ServerConfig {
    pub const STARTUP_TIMEOUT_DEFAULT: std::time::Duration = std::time::Duration::from_secs(90);
    pub const MIGRATION_TIMEOUT_DEFAULT: std::time::Duration = std::time::Duration::from_secs(60);
    pub const SHUTDOWN_TIMEOUT_DEFAULT: std::time::Duration = std::time::Duration::from_secs(30);

    pub fn listen(&self) -> &str {
        &self.listen
    }

    pub fn migration_timeout(&self) -> std::time::Duration {
        self.migration_timeout
    }

    pub fn shutdown_timeout(&self) -> std::time::Duration {
        self.shutdown_timeout
    }

    pub fn advisory_lock_key(&self) -> i64 {
        orion_db::advisory_lock_key(&self.lock_key)
    }

    pub fn listen_host(&self) -> &str {
        self.listen
            .split_once(':')
            .map(|(host, _)| host)
            .unwrap_or("")
    }

    pub fn database_url(&self) -> &str {
        &self.database_url
    }

    pub(crate) fn jwt_hmac_secret(&self) -> &str {
        &self.jwt_hmac_secret
    }

    pub(crate) fn s3_config(&self) -> orion_logs::AwsS3Config {
        orion_logs::AwsS3Config {
            endpoint: self.s3_endpoint.clone(),
            bucket: self.s3_bucket.clone(),
            access_key_id: self.s3_access_key_id.clone(),
            secret: self.s3_secret_access_key.clone(),
        }
    }

    fn is_complete(&self) -> bool {
        !self.listen.is_empty()
            && !self.database_url.is_empty()
            && self.jwt_hmac_secret.len() >= 32
            && !self.s3_endpoint.is_empty()
            && !self.s3_bucket.is_empty()
            && !self.s3_access_key_id.is_empty()
            && !self.s3_secret_access_key.is_empty()
    }
}

impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig")
            .field("listen", &self.listen)
            .field("database_url", &"***")
            .field("jwt_hmac_secret", &"***")
            .field("s3_endpoint", &self.s3_endpoint)
            .field("s3_bucket", &self.s3_bucket)
            .field("s3_access_key_id", &"***")
            .field("s3_secret_access_key", &"***")
            .field("migration_timeout", &self.migration_timeout)
            .field("shutdown_timeout", &self.shutdown_timeout)
            .field("lock_key", &self.lock_key)
            .finish()
    }
}

/// Why the process must not bind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    message: String,
}

impl ConfigError {
    fn missing(name: &str) -> Self {
        Self {
            message: format!("missing required environment variable {name}"),
        }
    }

    fn short_hmac() -> Self {
        Self {
            message: "ORION_JWT_HMAC_SECRET must be at least 32 bytes".to_owned(),
        }
    }

    fn listen_host() -> Self {
        Self {
            message: "ORION_LISTEN host must be 127.0.0.1".to_owned(),
        }
    }
}

fn parse_loopback_listen(listen: &str) -> Result<(), ConfigError> {
    let Some((host, port)) = listen.rsplit_once(':') else {
        return Err(ConfigError::listen_host());
    };
    if host != "127.0.0.1" {
        return Err(ConfigError::listen_host());
    }
    let port: u16 = port.parse().map_err(|_| ConfigError::listen_host())?;
    if port == 0 {
        return Err(ConfigError::listen_host());
    }
    Ok(())
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

/// Read the seven required variables. Does not bind a socket.
pub fn load_config(get: impl Fn(&str) -> Option<String>) -> Result<ServerConfig, ConfigError> {
    let mut values = Vec::with_capacity(REQUIRED.len());
    for name in REQUIRED {
        match get(name).filter(|value| !value.is_empty()) {
            Some(value) => values.push(value),
            None => return Err(ConfigError::missing(name)),
        }
    }
    let jwt_hmac_secret = values[2].clone();
    if jwt_hmac_secret.len() < 32 {
        return Err(ConfigError::short_hmac());
    }
    parse_loopback_listen(&values[0])?;
    let migration_timeout = match get("ORION_MIGRATION_TIMEOUT_SECONDS") {
        Some(value) => {
            let seconds = value.parse::<u64>().map_err(|_| ConfigError {
                message: "ORION_MIGRATION_TIMEOUT_SECONDS must be 1..60".to_owned(),
            })?;
            if !(1..=60).contains(&seconds) {
                return Err(ConfigError {
                    message: "ORION_MIGRATION_TIMEOUT_SECONDS must be 1..60".to_owned(),
                });
            }
            std::time::Duration::from_secs(seconds)
        }
        None => ServerConfig::MIGRATION_TIMEOUT_DEFAULT,
    };
    let shutdown_timeout = match get("ORION_SHUTDOWN_TIMEOUT_SECONDS") {
        Some(value) => {
            let seconds = value.parse::<u64>().map_err(|_| ConfigError {
                message: "ORION_SHUTDOWN_TIMEOUT_SECONDS must be 1..30".to_owned(),
            })?;
            if !(1..=30).contains(&seconds) {
                return Err(ConfigError {
                    message: "ORION_SHUTDOWN_TIMEOUT_SECONDS must be 1..30".to_owned(),
                });
            }
            std::time::Duration::from_secs(seconds)
        }
        None => ServerConfig::SHUTDOWN_TIMEOUT_DEFAULT,
    };
    let lock_key = get("ORION_LOCK_KEY").unwrap_or_else(|| "orion2-production".to_owned());
    if lock_key.is_empty()
        || lock_key.len() > 128
        || !lock_key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(ConfigError {
            message:
                "ORION_LOCK_KEY must contain 1..128 alphanumeric, dot, underscore or dash bytes"
                    .to_owned(),
        });
    }
    Ok(ServerConfig {
        listen: values[0].clone(),
        database_url: values[1].clone(),
        jwt_hmac_secret,
        s3_endpoint: values[3].clone(),
        s3_bucket: values[4].clone(),
        s3_access_key_id: values[5].clone(),
        s3_secret_access_key: values[6].clone(),
        migration_timeout,
        shutdown_timeout,
        lock_key,
    })
}

/// Load configuration, then bind. The bind callback is not called on error.
pub fn boot_with(
    get: impl Fn(&str) -> Option<String>,
    mut bind: impl FnMut(&ServerConfig),
) -> Result<(), ConfigError> {
    let config = load_config(get)?;
    if !config.is_complete() {
        return Err(ConfigError::short_hmac());
    }
    bind(&config);
    Ok(())
}

/// Load process environment and bind `ORION_LISTEN`.
///
/// Returns before `TcpListener::bind` when configuration is rejected.
pub fn boot_from_process_env() -> Result<std::net::TcpListener, ConfigError> {
    let config = load_config(|name| std::env::var(name).ok())?;
    if !config.is_complete() {
        return Err(ConfigError::short_hmac());
    }
    std::net::TcpListener::bind(config.listen()).map_err(|_| ConfigError {
        message: "failed to bind ORION_LISTEN".to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{boot_with, load_config};

    fn legal_env() -> HashMap<String, String> {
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

    #[test]
    fn legal_required_variables_return_ok_on_loopback() {
        let env = legal_env();
        let config = load_config(|key| env.get(key).cloned()).expect("legal config");
        assert_eq!(config.listen_host(), "127.0.0.1");
    }

    #[test]
    fn non_loopback_listen_does_not_bind() {
        let mut env = legal_env();
        env.insert("ORION_LISTEN".to_owned(), "0.0.0.0:9".to_owned());
        let mut bound = false;
        let err = boot_with(|key| env.get(key).cloned(), |_| bound = true).expect_err("host");
        assert!(!bound, "process bound despite {err}");
    }

    #[test]
    fn ok_config_has_no_region_field() {
        let env = legal_env();
        let config = load_config(|key| env.get(key).cloned()).expect("legal config");
        let source = include_str!("config.rs");
        let struct_body = source
            .split("pub struct ServerConfig")
            .nth(1)
            .expect("struct")
            .split("impl ServerConfig")
            .next()
            .expect("struct body");
        let needle = ["re", "gion"].concat();
        assert!(!struct_body.contains(&needle));
        let debug = format!("{config:?}");
        assert!(!debug.contains(&needle));
    }
}
