use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

use orion_contracts::ids::validate_id;
use thiserror::Error;
use url::{Host, Url};

pub const DEFAULT_WORK_ROOT: &str = "/var/lib/orion-worker";
pub const DEFAULT_CACHE_ROOT: &str = "/var/cache/orion-worker";
pub const DEFAULT_SCORPIO_STORE_ROOT: &str = "/var/lib/scorpiofs/store";

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    MissingEnv(&'static str),
    #[error("invalid environment variable {key}: {reason}")]
    InvalidValue { key: String, reason: String },
}

#[derive(Clone, PartialEq, Eq)]
pub struct WorkerConfig {
    pub server_ws_url: Url,
    pub worker_id: String,
    pub environment_id: String,
    pub hostname: String,
    pub work_root: PathBuf,
    pub cache_root: PathBuf,
    pub scorpio_store_root: PathBuf,
    pub jwt_file: Option<PathBuf>,
    pub jwt_hmac_secret_file: Option<PathBuf>,
    pub ca_file: Option<PathBuf>,
}

impl fmt::Debug for WorkerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkerConfig")
            .field("server_ws_url", &self.server_ws_url.as_str())
            .field("worker_id", &self.worker_id)
            .field("environment_id", &self.environment_id)
            .field("hostname", &self.hostname)
            .field("work_root", &self.work_root)
            .field("cache_root", &self.cache_root)
            .field("scorpio_store_root", &self.scorpio_store_root)
            .field("jwt_file", &self.jwt_file.as_ref().map(|_| "[REDACTED]"))
            .field(
                "jwt_hmac_secret_file",
                &self.jwt_hmac_secret_file.as_ref().map(|_| "[REDACTED]"),
            )
            .field("ca_file", &self.ca_file.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl WorkerConfig {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_env_os(std::env::vars_os())
    }

    pub fn from_env_os<I>(vars: I) -> Result<Self, ConfigError>
    where
        I: IntoIterator<Item = (OsString, OsString)>,
    {
        let mut env = BTreeMap::new();
        for (raw_key, raw_val) in vars {
            if !raw_key.as_encoded_bytes().starts_with(b"ORION_") {
                continue;
            }
            let key = raw_key
                .into_string()
                .map_err(|bad| ConfigError::InvalidValue {
                    key: bad.to_string_lossy().into_owned(),
                    reason: "ORION_* environment variable name is not valid UTF-8".to_owned(),
                })?;
            let val = raw_val
                .into_string()
                .map_err(|_| ConfigError::InvalidValue {
                    key: key.clone(),
                    reason: "environment variable value is not valid UTF-8".to_owned(),
                })?;
            env.insert(key, val);
        }
        Self::from_env_map(&env)
    }

    pub fn from_env_map(env: &BTreeMap<String, String>) -> Result<Self, ConfigError> {
        let allow_container_bridge = env
            .get("ORION_ALLOW_CONTAINER_BRIDGE")
            .map(|v| v.trim() == "1")
            .unwrap_or(false);

        let ws_raw = required_non_empty(env, "ORION_WORKER_SERVER_WS_URL")?;
        let server_ws_url = validate_server_ws_url(&ws_raw, allow_container_bridge)?;

        let worker_id = required_non_empty(env, "ORION_WORKER_ID")?;
        validate_id("worker_id", &worker_id).map_err(|err| ConfigError::InvalidValue {
            key: "ORION_WORKER_ID".to_owned(),
            reason: err.error.message,
        })?;

        let environment_id = required_non_empty(env, "ORION_WORKER_ENVIRONMENT_ID")?;
        validate_id("environment_id", &environment_id).map_err(|err| {
            ConfigError::InvalidValue {
                key: "ORION_WORKER_ENVIRONMENT_ID".to_owned(),
                reason: err.error.message,
            }
        })?;

        let hostname = required_non_empty(env, "ORION_WORKER_HOSTNAME")?;
        validate_id("hostname", &hostname).map_err(|err| ConfigError::InvalidValue {
            key: "ORION_WORKER_HOSTNAME".to_owned(),
            reason: err.error.message,
        })?;

        let work_root = parse_root_path(
            env.get("ORION_WORKER_WORK_ROOT")
                .map(String::as_str)
                .unwrap_or(DEFAULT_WORK_ROOT),
            "ORION_WORKER_WORK_ROOT",
        )?;
        let cache_root = parse_root_path(
            env.get("ORION_WORKER_CACHE_ROOT")
                .map(String::as_str)
                .unwrap_or(DEFAULT_CACHE_ROOT),
            "ORION_WORKER_CACHE_ROOT",
        )?;
        let scorpio_store_root = parse_root_path(
            env.get("ORION_WORKER_SCORPIO_STORE_ROOT")
                .map(String::as_str)
                .unwrap_or(DEFAULT_SCORPIO_STORE_ROOT),
            "ORION_WORKER_SCORPIO_STORE_ROOT",
        )?;

        let jwt_file = optional_credential_path(env, "ORION_WORKER_JWT_FILE")?;
        let jwt_hmac_secret_file =
            optional_credential_path(env, "ORION_WORKER_JWT_HMAC_SECRET_FILE")?;
        let ca_file = optional_credential_path(env, "ORION_WORKER_CA_FILE")?;

        Ok(Self {
            server_ws_url,
            worker_id,
            environment_id,
            hostname,
            work_root,
            cache_root,
            scorpio_store_root,
            jwt_file,
            jwt_hmac_secret_file,
            ca_file,
        })
    }
}

fn required_non_empty(
    env: &BTreeMap<String, String>,
    key: &'static str,
) -> Result<String, ConfigError> {
    let value = env
        .get(key)
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or(ConfigError::MissingEnv(key))?;
    Ok(value)
}

fn optional_credential_path(
    env: &BTreeMap<String, String>,
    key: &'static str,
) -> Result<Option<PathBuf>, ConfigError> {
    let Some(raw) = env.get(key) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let path = parse_root_path(trimmed, key)?;
    Ok(Some(path))
}

fn validate_server_ws_url(raw: &str, allow_container_bridge: bool) -> Result<Url, ConfigError> {
    let url = Url::parse(raw).map_err(|err| ConfigError::InvalidValue {
        key: "ORION_WORKER_SERVER_WS_URL".to_owned(),
        reason: format!("invalid URL: {err}"),
    })?;

    let scheme = url.scheme();
    if scheme != "wss" && scheme != "ws" {
        return Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_SERVER_WS_URL".to_owned(),
            reason: format!("scheme must be wss or ws, got {scheme}"),
        });
    }

    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_SERVER_WS_URL".to_owned(),
            reason: "userinfo is forbidden in server WS URL".to_owned(),
        });
    }

    if url.query().is_some() || url.fragment().is_some() {
        return Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_SERVER_WS_URL".to_owned(),
            reason: "query and fragment are forbidden in server WS URL".to_owned(),
        });
    }

    if url.path() != "/v1/workers" {
        return Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_SERVER_WS_URL".to_owned(),
            reason: format!("path must be /v1/workers, got {}", url.path()),
        });
    }

    let Some(host) = url.host() else {
        return Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_SERVER_WS_URL".to_owned(),
            reason: "host is required".to_owned(),
        });
    };

    if scheme == "ws"
        && !is_allowed_plaintext_ws_host(
            &host,
            has_explicit_nonzero_port(raw, &url),
            allow_container_bridge,
        )
    {
        return Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_SERVER_WS_URL".to_owned(),
            reason: "plaintext ws:// requires a loopback/private IP literal, or an explicit non-zero port with a Compose service name when ORION_ALLOW_CONTAINER_BRIDGE=1".to_owned(),
        });
    }

    Ok(url)
}

fn has_explicit_nonzero_port(raw: &str, url: &Url) -> bool {
    if let Some(port) = url.port() {
        return port != 0;
    }
    // `Url::port()` normalizes default ports (e.g. `:80` for `ws://`) to `None`.
    let Some(after_scheme) = raw.split_once("://").map(|(_, rest)| rest) else {
        return false;
    };
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let Some((_, port_str)) = authority.rsplit_once(':') else {
        return false;
    };
    matches!(port_str.parse::<u16>(), Ok(p) if p != 0)
}

fn is_allowed_plaintext_ws_host(
    host: &Host<&str>,
    has_explicit_port: bool,
    allow_container_bridge: bool,
) -> bool {
    match host {
        Host::Ipv4(ip) => is_internal_ip(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => is_internal_ip(IpAddr::V6(*ip)),
        Host::Domain(domain) => {
            if !allow_container_bridge || !has_explicit_port {
                return false;
            }
            is_valid_bridge_service_name(domain)
        }
    }
}

fn is_valid_bridge_service_name(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > 63 || domain.contains('.') {
        return false;
    }
    let bytes = domain.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    let Some(&last) = bytes.last() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || !last.is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

pub fn is_internal_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 || v6.is_unicast_link_local()
        }
    }
}

fn parse_root_path(raw: &str, key: &'static str) -> Result<PathBuf, ConfigError> {
    if raw.is_empty() || raw.contains('\0') {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "path must be non-empty and must not contain NUL".to_owned(),
        });
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "path must be absolute".to_owned(),
        });
    }
    let mut has_normal_component = false;
    for comp in path.components() {
        match comp {
            Component::ParentDir => {
                return Err(ConfigError::InvalidValue {
                    key: key.to_owned(),
                    reason: "path must not contain '..'".to_owned(),
                });
            }
            Component::Normal(_) => {
                has_normal_component = true;
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    if !has_normal_component {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "path must not point to filesystem root '/'".to_owned(),
        });
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    fn base_env() -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "ORION_WORKER_SERVER_WS_URL".to_owned(),
                "wss://orion.example.com/v1/workers".to_owned(),
            ),
            ("ORION_WORKER_ID".to_owned(), "worker-01".to_owned()),
            ("ORION_WORKER_ENVIRONMENT_ID".to_owned(), "env01".to_owned()),
            ("ORION_WORKER_HOSTNAME".to_owned(), "node-01".to_owned()),
        ])
    }

    #[test]
    fn accepts_valid_wss_and_internal_ws_urls() {
        let cfg = WorkerConfig::from_env_map(&base_env()).expect("valid wss config");
        assert_eq!(
            cfg.server_ws_url.as_str(),
            "wss://orion.example.com/v1/workers"
        );
        assert_eq!(cfg.work_root, PathBuf::from(DEFAULT_WORK_ROOT));
        assert_eq!(cfg.cache_root, PathBuf::from(DEFAULT_CACHE_ROOT));
        assert_eq!(
            cfg.scorpio_store_root,
            PathBuf::from(DEFAULT_SCORPIO_STORE_ROOT)
        );

        for ws_url in [
            "ws://127.0.0.1:7001/v1/workers",
            "ws://[::1]:7001/v1/workers",
            "ws://10.0.0.5:7001/v1/workers",
            "ws://172.20.0.5:7001/v1/workers",
            "ws://192.168.1.10:7001/v1/workers",
        ] {
            let mut env = base_env();
            env.insert("ORION_WORKER_SERVER_WS_URL".to_owned(), ws_url.to_owned());
            assert!(
                WorkerConfig::from_env_map(&env).is_ok(),
                "expected internal ip ws url to pass: {ws_url}"
            );
        }

        let mut bridge_env = base_env();
        bridge_env.insert("ORION_ALLOW_CONTAINER_BRIDGE".to_owned(), "1".to_owned());
        for bridge_url in [
            "ws://orion-server:7001/v1/workers",
            "ws://orion-server:80/v1/workers",
        ] {
            bridge_env.insert(
                "ORION_WORKER_SERVER_WS_URL".to_owned(),
                bridge_url.to_owned(),
            );
            assert!(
                WorkerConfig::from_env_map(&bridge_env).is_ok(),
                "expected bridge url to pass: {bridge_url}"
            );
        }
    }

    #[test]
    fn rejects_invalid_server_ws_urls() {
        for bad_url in [
            "https://orion.example.com/v1/workers",
            "http://127.0.0.1:7001/v1/workers",
            "wss://orion.example.com/v1/tasks",
            "wss://orion.example.com/v1/workers?foo=1",
            "wss://orion.example.com/v1/workers#frag",
            "wss://user:pass@orion.example.com/v1/workers",
            "ws://public.example.com/v1/workers",
            "ws://8.8.8.8:7001/v1/workers",
            "ws://com/v1/workers",
            "ws://orion-server:7001/v1/workers",
            "ws://foo.internal:7001/v1/workers",
            "ws://foo.local:7001/v1/workers",
            "ws://foo.test:7001/v1/workers",
        ] {
            let mut env = base_env();
            env.insert("ORION_WORKER_SERVER_WS_URL".to_owned(), bad_url.to_owned());
            assert!(
                WorkerConfig::from_env_map(&env).is_err(),
                "expected bad url to fail: {bad_url}"
            );
        }

        // Even with bridge opt-in, portless names, multi-label domains, and port 0 are rejected.
        for bad_bridge_url in [
            "ws://com/v1/workers",
            "ws://orion-server/v1/workers",
            "ws://orion-server:0/v1/workers",
            "ws://foo.internal:7001/v1/workers",
            "ws://public.example.com:7001/v1/workers",
        ] {
            let mut env = base_env();
            env.insert("ORION_ALLOW_CONTAINER_BRIDGE".to_owned(), "1".to_owned());
            env.insert(
                "ORION_WORKER_SERVER_WS_URL".to_owned(),
                bad_bridge_url.to_owned(),
            );
            assert!(
                WorkerConfig::from_env_map(&env).is_err(),
                "expected bad bridge url to fail: {bad_bridge_url}"
            );
        }
    }

    #[test]
    fn validates_worker_environment_and_hostname_ids() {
        for key in [
            "ORION_WORKER_ID",
            "ORION_WORKER_ENVIRONMENT_ID",
            "ORION_WORKER_HOSTNAME",
        ] {
            for bad_id in ["-leading-dash", "has..dots", "has space", ""] {
                let mut env = base_env();
                env.insert(key.to_owned(), bad_id.to_owned());
                assert!(
                    WorkerConfig::from_env_map(&env).is_err(),
                    "expected invalid {key}={bad_id:?} to fail"
                );
            }
        }
    }

    #[test]
    fn rejects_relative_root_or_traversal_paths() {
        for key in [
            "ORION_WORKER_WORK_ROOT",
            "ORION_WORKER_CACHE_ROOT",
            "ORION_WORKER_SCORPIO_STORE_ROOT",
        ] {
            for bad_path in ["relative/path", "/", "///", "/.", "/var/lib/../etc"] {
                let mut env = base_env();
                env.insert(key.to_owned(), bad_path.to_owned());
                assert!(
                    WorkerConfig::from_env_map(&env).is_err(),
                    "expected invalid {key}={bad_path:?} to fail"
                );
            }
        }
    }

    #[test]
    fn debug_output_redacts_credential_paths() {
        let mut env = base_env();
        env.insert(
            "ORION_WORKER_JWT_FILE".to_owned(),
            "/run/secrets/worker-jwt-super-secret.jwt".to_owned(),
        );
        env.insert(
            "ORION_WORKER_JWT_HMAC_SECRET_FILE".to_owned(),
            "/run/secrets/hmac-key-top-secret.key".to_owned(),
        );
        env.insert(
            "ORION_WORKER_CA_FILE".to_owned(),
            "/run/secrets/internal-ca-cert.pem".to_owned(),
        );
        let cfg = WorkerConfig::from_env_map(&env).expect("valid config with secret paths");
        let rendered = format!("{cfg:?}");
        assert!(!rendered.contains("worker-jwt-super-secret.jwt"));
        assert!(!rendered.contains("hmac-key-top-secret.key"));
        assert!(!rendered.contains("internal-ca-cert.pem"));
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn missing_required_fields_fail_closed() {
        for key in [
            "ORION_WORKER_SERVER_WS_URL",
            "ORION_WORKER_ID",
            "ORION_WORKER_ENVIRONMENT_ID",
            "ORION_WORKER_HOSTNAME",
        ] {
            let mut env = base_env();
            env.remove(key);
            assert_eq!(
                WorkerConfig::from_env_map(&env),
                Err(ConfigError::MissingEnv(key))
            );
        }
    }

    #[test]
    fn ignores_unrelated_non_utf8_env_and_rejects_non_utf8_worker_env() {
        let mut vars: Vec<(OsString, OsString)> = base_env()
            .into_iter()
            .map(|(k, v)| (OsString::from(k), OsString::from(v)))
            .collect();
        vars.push((
            OsString::from("UNRELATED_BAD_ENV"),
            OsString::from_vec(vec![0xff]),
        ));
        assert!(WorkerConfig::from_env_os(vars.clone()).is_ok());

        let mut bad_other = vars.clone();
        bad_other.push((
            OsString::from("ORION_OTHER"),
            OsString::from_vec(vec![0xff]),
        ));
        assert!(matches!(
            WorkerConfig::from_env_os(bad_other),
            Err(ConfigError::InvalidValue { key, .. }) if key == "ORION_OTHER"
        ));

        let mut bad_key = vars.clone();
        bad_key.push((
            OsString::from_vec(b"ORION_BAD_\xff".to_vec()),
            OsString::from("1"),
        ));
        assert!(matches!(
            WorkerConfig::from_env_os(bad_key),
            Err(ConfigError::InvalidValue { .. })
        ));

        vars.push((
            OsString::from("ORION_WORKER_WORK_ROOT"),
            OsString::from_vec(vec![0xff]),
        ));
        assert!(matches!(
            WorkerConfig::from_env_os(vars),
            Err(ConfigError::InvalidValue { key, .. }) if key == "ORION_WORKER_WORK_ROOT"
        ));
    }
}
