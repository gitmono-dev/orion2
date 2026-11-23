use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::Read;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};

use orion_contracts::SERVER_RUNNER_JWT_POLICY;
use orion_contracts::ids::validate_id;
use thiserror::Error;
use url::{Host, Url};

pub const DEFAULT_WORK_ROOT: &str = "/var/lib/orion-worker";
pub const DEFAULT_CACHE_ROOT: &str = "/var/cache/orion-worker";
pub const DEFAULT_SCORPIO_STORE_ROOT: &str = "/var/lib/scorpiofs/store";
pub const DEFAULT_SCORPIO_ENDPOINT: &str = "http://scorpiofs:2725";
pub const DEFAULT_BUCK2_AGENT_URL: &str = "http://buck2:2730";
pub const DEFAULT_JWT_TTL_SECS: u64 = 300;
pub const MAX_JWT_TTL_SECS: u64 = 900;

pub const DEFAULT_HEARTBEAT_INTERVAL_SECS: u64 = 5;
pub const MAX_HEARTBEAT_INTERVAL_SECS: u64 = 60;

pub const DEFAULT_RENEWAL_MARGIN_SECS: u64 = 60;
pub const MAX_RENEWAL_MARGIN_SECS: u64 = 600;

pub const DEFAULT_HTTP_TIMEOUT_SECS: u64 = 15;
pub const MAX_HTTP_TIMEOUT_SECS: u64 = 300;

pub const DEFAULT_BUILD_TIMEOUT_SECS: u64 = 1_800;
pub const MAX_BUILD_TIMEOUT_SECS: u64 = 14_400;

pub const DEFAULT_OUTPUT_CHUNK_BYTES: usize = 8 * 1024;
pub const MIN_OUTPUT_CHUNK_BYTES: usize = 256;
pub const MAX_OUTPUT_CHUNK_BYTES: usize = 64 * 1024;

pub const DEFAULT_OUTPUT_FLUSH_MS: u64 = 250;
pub const MIN_OUTPUT_FLUSH_MS: u64 = 10;
pub const MAX_OUTPUT_FLUSH_MS: u64 = 5_000;

pub const DEFAULT_OUTPUT_MAX_BYTES: usize = 64 * 1024 * 1024;
pub const MIN_OUTPUT_MAX_BYTES: usize = 1024;
pub const MAX_OUTPUT_MAX_BYTES: usize = 512 * 1024 * 1024;

pub const DEFAULT_MIN_FREE_SPACE_BYTES: u64 = 512 * 1024 * 1024;
pub const MIN_FREE_SPACE_BYTES_LOWER: u64 = 1024 * 1024;
pub const MAX_FREE_SPACE_BYTES_UPPER: u64 = 1024 * 1024 * 1024 * 1024;

/// Maximum dotenv file size accepted by `orion-worker check-env-file` (`256 KiB`).
pub const MAX_ENV_FILE_BYTES: u64 = 256 * 1024;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ConfigError {
    #[error("missing required environment variable: {0}")]
    MissingEnv(&'static str),
    #[error("invalid environment variable {key}: {reason}")]
    InvalidValue { key: String, reason: String },
    #[error("unrecognized worker environment variable: {0}")]
    UnrecognizedEnvKey(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceBackend {
    ScorpioFs,
    Libra,
}

impl WorkspaceBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ScorpioFs => "scorpiofs",
            Self::Libra => "libra",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutorKind {
    Buck2,
    Fake,
}

impl ExecutorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Buck2 => "buck2",
            Self::Fake => "fake",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerLimits {
    pub heartbeat_interval_secs: u64,
    pub renewal_margin_secs: u64,
    pub http_timeout_secs: u64,
    pub build_timeout_secs: u64,
    pub output_chunk_bytes: usize,
    pub output_flush_ms: u64,
    pub output_max_bytes: usize,
    pub min_free_space_bytes: u64,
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
    pub workspace_backend: WorkspaceBackend,
    pub executor: ExecutorKind,
    pub scorpio_endpoint: Url,
    pub buck2_agent_url: Url,
    pub mega2_base_url: Option<Url>,
    pub mega2_username: Option<String>,
    pub mega2_token_file: Option<PathBuf>,
    pub upload_artifacts: bool,
    pub limits: WorkerLimits,
    pub jwt_file: Option<PathBuf>,
    pub local_signing: bool,
    pub jwt_hmac_secret_file: Option<PathBuf>,
    pub jwt_ttl_secs: u64,
    pub jwt_issuer: String,
    pub jwt_audience: String,
    pub jwt_current_key_id: Option<String>,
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
            .field("workspace_backend", &self.workspace_backend)
            .field("executor", &self.executor)
            .field("scorpio_endpoint", &self.scorpio_endpoint.as_str())
            .field("buck2_agent_url", &self.buck2_agent_url.as_str())
            .field(
                "mega2_base_url",
                &self.mega2_base_url.as_ref().map(Url::as_str),
            )
            .field("mega2_username", &self.mega2_username)
            .field(
                "mega2_token_file",
                &self.mega2_token_file.as_ref().map(|_| "[REDACTED]"),
            )
            .field("upload_artifacts", &self.upload_artifacts)
            .field("limits", &self.limits)
            .field("jwt_file", &self.jwt_file.as_ref().map(|_| "[REDACTED]"))
            .field("local_signing", &self.local_signing)
            .field(
                "jwt_hmac_secret_file",
                &self.jwt_hmac_secret_file.as_ref().map(|_| "[REDACTED]"),
            )
            .field("jwt_ttl_secs", &self.jwt_ttl_secs)
            .field("jwt_issuer", &self.jwt_issuer)
            .field("jwt_audience", &self.jwt_audience)
            .field("jwt_current_key_id", &self.jwt_current_key_id)
            .field("ca_file", &self.ca_file.as_ref().map(|_| "[REDACTED]"))
            .finish()
    }
}

impl WorkerConfig {
    /// Authoritative registry of all supported worker configuration environment keys.
    pub const SUPPORTED_ENV_KEYS: &'static [&'static str] = &[
        "ORION_ALLOW_CONTAINER_BRIDGE",
        "ORION_JWT_ISSUER",
        "ORION_JWT_AUDIENCE",
        "ORION_JWT_CURRENT_KEY_ID",
        "ORION_WORKER_SERVER_WS_URL",
        "ORION_WORKER_ID",
        "ORION_WORKER_ENVIRONMENT_ID",
        "ORION_WORKER_HOSTNAME",
        "ORION_WORKER_WORK_ROOT",
        "ORION_WORKER_CACHE_ROOT",
        "ORION_WORKER_SCORPIO_STORE_ROOT",
        "ORION_WORKER_WORKSPACE_BACKEND",
        "ORION_WORKER_EXECUTOR",
        "ORION_WORKER_SCORPIO_ENDPOINT",
        "ORION_WORKER_BUCK2_AGENT_URL",
        "ORION_WORKER_MEGA2_BASE_URL",
        "ORION_WORKER_MEGA2_USERNAME",
        "ORION_WORKER_MEGA2_TOKEN_FILE",
        "ORION_WORKER_UPLOAD_ARTIFACTS",
        "ORION_WORKER_HEARTBEAT_INTERVAL_SECS",
        "ORION_WORKER_RENEWAL_MARGIN_SECS",
        "ORION_WORKER_HTTP_TIMEOUT_SECS",
        "ORION_WORKER_BUILD_TIMEOUT_SECS",
        "ORION_WORKER_OUTPUT_CHUNK_BYTES",
        "ORION_WORKER_OUTPUT_FLUSH_MS",
        "ORION_WORKER_OUTPUT_MAX_BYTES",
        "ORION_WORKER_MIN_FREE_SPACE_BYTES",
        "ORION_WORKER_JWT_FILE",
        "ORION_WORKER_LOCAL_SIGNING",
        "ORION_WORKER_JWT_HMAC_SECRET_FILE",
        "ORION_WORKER_JWT_TTL_SECS",
        "ORION_WORKER_CA_FILE",
    ];

    pub fn validate_env_keys(env: &BTreeMap<String, String>) -> Result<(), ConfigError> {
        for key in env.keys() {
            if (key.starts_with("ORION_WORKER_") || key.starts_with("ORION_JWT_"))
                && !Self::SUPPORTED_ENV_KEYS.contains(&key.as_str())
            {
                return Err(ConfigError::UnrecognizedEnvKey(key.clone()));
            }
        }
        Ok(())
    }

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_env_os(std::env::vars_os())
    }

    /// Reads and validates a dotenv file using the real [`WorkerConfig::from_env_map`] loader and
    /// authoritative [`WorkerConfig::SUPPORTED_ENV_KEYS`] registry, without requiring container
    /// runtime secret files (e.g. `/run/secrets/*`) to exist on the host disk.
    pub fn from_env_file(path: &Path) -> Result<Self, ConfigError> {
        let env = Self::parse_dotenv_file(path)?;
        Self::from_env_map(&env)
    }

    /// Parses a dotenv file (`KEY=VALUE` lines with optional `#` comments, `export ` prefix, and
    /// single/double quotes) with strict fail-closed validation on syntax errors, duplicate keys,
    /// and oversized files (`> 256 KiB`).
    pub fn parse_dotenv_file(path: &Path) -> Result<BTreeMap<String, String>, ConfigError> {
        let key_label = path.display().to_string();
        let meta = fs::metadata(path).map_err(|err| ConfigError::InvalidValue {
            key: key_label.clone(),
            reason: format!("failed reading env file metadata: {err}"),
        })?;
        if !meta.is_file() {
            return Err(ConfigError::InvalidValue {
                key: key_label,
                reason: "env file path must be a regular file".to_owned(),
            });
        }
        if meta.len() > MAX_ENV_FILE_BYTES {
            return Err(ConfigError::InvalidValue {
                key: key_label,
                reason: format!("env file exceeds maximum size of {MAX_ENV_FILE_BYTES} bytes"),
            });
        }
        let file = fs::File::open(path).map_err(|err| ConfigError::InvalidValue {
            key: key_label.clone(),
            reason: format!("failed opening env file: {err}"),
        })?;
        let mut raw = Vec::new();
        file.take(MAX_ENV_FILE_BYTES + 1)
            .read_to_end(&mut raw)
            .map_err(|err| ConfigError::InvalidValue {
                key: key_label.clone(),
                reason: format!("failed reading env file: {err}"),
            })?;
        if (raw.len() as u64) > MAX_ENV_FILE_BYTES {
            return Err(ConfigError::InvalidValue {
                key: key_label,
                reason: format!("env file exceeds maximum size of {MAX_ENV_FILE_BYTES} bytes"),
            });
        }
        let text = String::from_utf8(raw).map_err(|err| ConfigError::InvalidValue {
            key: key_label,
            reason: format!("env file is not valid UTF-8: {err}"),
        })?;
        Self::parse_dotenv_str(&text)
    }

    /// Parses dotenv text into a `BTreeMap<String, String>` fail-closed.
    pub fn parse_dotenv_str(content: &str) -> Result<BTreeMap<String, String>, ConfigError> {
        let mut map = BTreeMap::new();
        for (idx, raw_line) in content.lines().enumerate() {
            let line_no = idx + 1;
            let trimmed = raw_line.trim_end_matches('\r').trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let body = if let Some(after) = trimmed.strip_prefix("export") {
                if after.starts_with(|c: char| c.is_ascii_whitespace()) {
                    after.trim_start()
                } else {
                    trimmed
                }
            } else {
                trimmed
            };
            let Some((raw_key, raw_val)) = body.split_once('=') else {
                return Err(ConfigError::InvalidValue {
                    key: format!("line {line_no}"),
                    reason: "expected KEY=VALUE assignment".to_owned(),
                });
            };
            let key = raw_key.trim();
            if !is_valid_env_key_name(key) {
                return Err(ConfigError::InvalidValue {
                    key: format!("line {line_no}"),
                    reason: format!("invalid environment variable name '{key}'"),
                });
            }
            let value = parse_dotenv_value(raw_val.trim(), key, line_no)?;
            if map.insert(key.to_owned(), value).is_some() {
                return Err(ConfigError::InvalidValue {
                    key: key.to_owned(),
                    reason: format!("duplicate key on line {line_no}"),
                });
            }
        }
        Ok(map)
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
        Self::validate_env_keys(env)?;

        let allow_container_bridge = parse_bool_flag(env, "ORION_ALLOW_CONTAINER_BRIDGE", false)?;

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

        let workspace_backend = parse_workspace_backend(env)?;
        let executor = parse_executor_kind(env)?;

        let scorpio_endpoint = match env.get("ORION_WORKER_SCORPIO_ENDPOINT") {
            Some(raw) => validate_http_endpoint(raw.trim(), "ORION_WORKER_SCORPIO_ENDPOINT")?,
            None => {
                validate_http_endpoint(DEFAULT_SCORPIO_ENDPOINT, "ORION_WORKER_SCORPIO_ENDPOINT")?
            }
        };

        let buck2_agent_url = match env.get("ORION_WORKER_BUCK2_AGENT_URL") {
            Some(raw) => validate_http_endpoint(raw.trim(), "ORION_WORKER_BUCK2_AGENT_URL")?,
            None => {
                validate_http_endpoint(DEFAULT_BUCK2_AGENT_URL, "ORION_WORKER_BUCK2_AGENT_URL")?
            }
        };

        let mega2_base_url = match env.get("ORION_WORKER_MEGA2_BASE_URL") {
            Some(raw) => Some(validate_http_endpoint(
                raw.trim(),
                "ORION_WORKER_MEGA2_BASE_URL",
            )?),
            None => None,
        };
        let mega2_username = env
            .get("ORION_WORKER_MEGA2_USERNAME")
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        let mega2_token_file = optional_credential_path(env, "ORION_WORKER_MEGA2_TOKEN_FILE")?;
        let upload_artifacts = parse_bool_flag(env, "ORION_WORKER_UPLOAD_ARTIFACTS", false)?;

        let limits = WorkerLimits {
            heartbeat_interval_secs: parse_bounded_u64(
                env,
                "ORION_WORKER_HEARTBEAT_INTERVAL_SECS",
                DEFAULT_HEARTBEAT_INTERVAL_SECS,
                1,
                MAX_HEARTBEAT_INTERVAL_SECS,
            )?,
            renewal_margin_secs: parse_bounded_u64(
                env,
                "ORION_WORKER_RENEWAL_MARGIN_SECS",
                DEFAULT_RENEWAL_MARGIN_SECS,
                1,
                MAX_RENEWAL_MARGIN_SECS,
            )?,
            http_timeout_secs: parse_bounded_u64(
                env,
                "ORION_WORKER_HTTP_TIMEOUT_SECS",
                DEFAULT_HTTP_TIMEOUT_SECS,
                1,
                MAX_HTTP_TIMEOUT_SECS,
            )?,
            build_timeout_secs: parse_bounded_u64(
                env,
                "ORION_WORKER_BUILD_TIMEOUT_SECS",
                DEFAULT_BUILD_TIMEOUT_SECS,
                1,
                MAX_BUILD_TIMEOUT_SECS,
            )?,
            output_chunk_bytes: parse_bounded_usize(
                env,
                "ORION_WORKER_OUTPUT_CHUNK_BYTES",
                DEFAULT_OUTPUT_CHUNK_BYTES,
                MIN_OUTPUT_CHUNK_BYTES,
                MAX_OUTPUT_CHUNK_BYTES,
            )?,
            output_flush_ms: parse_bounded_u64(
                env,
                "ORION_WORKER_OUTPUT_FLUSH_MS",
                DEFAULT_OUTPUT_FLUSH_MS,
                MIN_OUTPUT_FLUSH_MS,
                MAX_OUTPUT_FLUSH_MS,
            )?,
            output_max_bytes: parse_bounded_usize(
                env,
                "ORION_WORKER_OUTPUT_MAX_BYTES",
                DEFAULT_OUTPUT_MAX_BYTES,
                MIN_OUTPUT_MAX_BYTES,
                MAX_OUTPUT_MAX_BYTES,
            )?,
            min_free_space_bytes: parse_bounded_u64(
                env,
                "ORION_WORKER_MIN_FREE_SPACE_BYTES",
                DEFAULT_MIN_FREE_SPACE_BYTES,
                MIN_FREE_SPACE_BYTES_LOWER,
                MAX_FREE_SPACE_BYTES_UPPER,
            )?,
        };

        let jwt_file = optional_credential_path(env, "ORION_WORKER_JWT_FILE")?;
        let local_signing = parse_bool_flag(env, "ORION_WORKER_LOCAL_SIGNING", false)?;
        let jwt_hmac_secret_file =
            optional_credential_path(env, "ORION_WORKER_JWT_HMAC_SECRET_FILE")?;
        let jwt_ttl_secs = parse_bounded_u64(
            env,
            "ORION_WORKER_JWT_TTL_SECS",
            DEFAULT_JWT_TTL_SECS,
            1,
            MAX_JWT_TTL_SECS,
        )?;
        let jwt_issuer =
            parse_optional_non_empty_string(env, "ORION_JWT_ISSUER", SERVER_RUNNER_JWT_POLICY.iss)?;
        let jwt_audience = parse_optional_non_empty_string(
            env,
            "ORION_JWT_AUDIENCE",
            SERVER_RUNNER_JWT_POLICY.aud,
        )?;
        let jwt_current_key_id = match env.get("ORION_JWT_CURRENT_KEY_ID") {
            Some(raw) => {
                let trimmed = raw.trim();
                validate_id("ORION_JWT_CURRENT_KEY_ID", trimmed).map_err(|err| {
                    ConfigError::InvalidValue {
                        key: "ORION_JWT_CURRENT_KEY_ID".to_owned(),
                        reason: err.error.message,
                    }
                })?;
                Some(trimmed.to_owned())
            }
            None => None,
        };
        let ca_file = optional_credential_path(env, "ORION_WORKER_CA_FILE")?;

        validate_credential_mode(
            jwt_file.is_some(),
            local_signing,
            jwt_hmac_secret_file.is_some(),
        )?;

        Ok(Self {
            server_ws_url,
            worker_id,
            environment_id,
            hostname,
            work_root,
            cache_root,
            scorpio_store_root,
            workspace_backend,
            executor,
            scorpio_endpoint,
            buck2_agent_url,
            mega2_base_url,
            mega2_username,
            mega2_token_file,
            upload_artifacts,
            limits,
            jwt_file,
            local_signing,
            jwt_hmac_secret_file,
            jwt_ttl_secs,
            jwt_issuer,
            jwt_audience,
            jwt_current_key_id,
            ca_file,
        })
    }
}

fn is_valid_env_key_name(key: &str) -> bool {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn parse_dotenv_value(raw: &str, key: &str, line_no: usize) -> Result<String, ConfigError> {
    if raw.is_empty() {
        return Ok(String::new());
    }
    if let Some(after_open) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after_open.chars();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            if ch == '"' {
                closed = true;
                break;
            }
            if ch == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => {
                        return Err(ConfigError::InvalidValue {
                            key: key.to_owned(),
                            reason: format!("unterminated escape sequence on line {line_no}"),
                        });
                    }
                }
            } else {
                out.push(ch);
            }
        }
        if !closed {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: format!("unclosed double quote on line {line_no}"),
            });
        }
        let trailing = chars.as_str().trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: format!("unexpected trailing tokens after closing quote on line {line_no}"),
            });
        }
        return Ok(out);
    }
    if let Some(after_open) = raw.strip_prefix('\'') {
        let Some((inner, trailing)) = after_open.split_once('\'') else {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: format!("unclosed single quote on line {line_no}"),
            });
        };
        let trailing = trailing.trim();
        if !trailing.is_empty() && !trailing.starts_with('#') {
            return Err(ConfigError::InvalidValue {
                key: key.to_owned(),
                reason: format!("unexpected trailing tokens after closing quote on line {line_no}"),
            });
        }
        return Ok(inner.to_owned());
    }

    // Unquoted value: strip inline `# ...` comment ONLY when preceded by ASCII whitespace.
    let mut prev_ws = false;
    for (idx, ch) in raw.char_indices() {
        if ch == '#' && prev_ws {
            return Ok(raw[..idx].trim_end().to_owned());
        }
        prev_ws = ch.is_ascii_whitespace();
    }
    Ok(raw.to_owned())
}

fn validate_credential_mode(
    has_jwt_file: bool,
    local_signing: bool,
    has_secret_file: bool,
) -> Result<(), ConfigError> {
    match (has_jwt_file, local_signing, has_secret_file) {
        (true, false, false) | (false, true, true) => Ok(()),
        (true, true, _) | (true, _, true) => Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_JWT_FILE".to_owned(),
            reason: "cannot configure both JWT file mode and local signing mode".to_owned(),
        }),
        (false, true, false) => Err(ConfigError::MissingEnv("ORION_WORKER_JWT_HMAC_SECRET_FILE")),
        (false, false, true) => Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_JWT_HMAC_SECRET_FILE".to_owned(),
            reason: "requires ORION_WORKER_LOCAL_SIGNING=1".to_owned(),
        }),
        (false, false, false) => Err(ConfigError::MissingEnv("ORION_WORKER_JWT_FILE")),
    }
}

fn parse_workspace_backend(
    env: &BTreeMap<String, String>,
) -> Result<WorkspaceBackend, ConfigError> {
    let Some(raw) = env.get("ORION_WORKER_WORKSPACE_BACKEND") else {
        return Ok(WorkspaceBackend::ScorpioFs);
    };
    match raw.trim() {
        "scorpiofs" => Ok(WorkspaceBackend::ScorpioFs),
        "libra" => Ok(WorkspaceBackend::Libra),
        other => Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_WORKSPACE_BACKEND".to_owned(),
            reason: format!("expected 'scorpiofs' or 'libra', got '{other}'"),
        }),
    }
}

fn parse_executor_kind(env: &BTreeMap<String, String>) -> Result<ExecutorKind, ConfigError> {
    let Some(raw) = env.get("ORION_WORKER_EXECUTOR") else {
        return Ok(ExecutorKind::Buck2);
    };
    match raw.trim() {
        "buck2" => Ok(ExecutorKind::Buck2),
        "fake" => Ok(ExecutorKind::Fake),
        other => Err(ConfigError::InvalidValue {
            key: "ORION_WORKER_EXECUTOR".to_owned(),
            reason: format!("expected 'buck2' or 'fake', got '{other}'"),
        }),
    }
}

fn parse_bool_flag(
    env: &BTreeMap<String, String>,
    key: &'static str,
    default: bool,
) -> Result<bool, ConfigError> {
    let Some(raw) = env.get(key) else {
        return Ok(default);
    };
    match raw.trim() {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        other => Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("expected boolean ('1'/'0'/'true'/'false'), got '{other}'"),
        }),
    }
}

fn parse_bounded_u64(
    env: &BTreeMap<String, String>,
    key: &'static str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ConfigError> {
    let Some(raw) = env.get(key) else {
        return Ok(default);
    };
    let trimmed = raw.trim();
    let val = trimmed
        .parse::<u64>()
        .map_err(|_| ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("must be a positive integer in {min}..={max}, got '{trimmed}'"),
        })?;
    if val < min || val > max {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("value {val} is outside allowed range {min}..={max}"),
        });
    }
    Ok(val)
}

fn parse_bounded_usize(
    env: &BTreeMap<String, String>,
    key: &'static str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, ConfigError> {
    let Some(raw) = env.get(key) else {
        return Ok(default);
    };
    let trimmed = raw.trim();
    let val = trimmed
        .parse::<usize>()
        .map_err(|_| ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("must be a positive integer in {min}..={max}, got '{trimmed}'"),
        })?;
    if val < min || val > max {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("value {val} is outside allowed range {min}..={max}"),
        });
    }
    Ok(val)
}

fn validate_http_endpoint(raw: &str, key: &'static str) -> Result<Url, ConfigError> {
    let url = Url::parse(raw).map_err(|err| ConfigError::InvalidValue {
        key: key.to_owned(),
        reason: format!("invalid URL: {err}"),
    })?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!("scheme must be http or https, got '{scheme}'"),
        });
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "userinfo is forbidden in HTTP endpoint URL".to_owned(),
        });
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "query and fragment are forbidden in HTTP endpoint URL".to_owned(),
        });
    }
    if url.host().is_none() {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "host is required in HTTP endpoint URL".to_owned(),
        });
    }
    if url.port() == Some(0) {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "port 0 is forbidden in HTTP endpoint URL".to_owned(),
        });
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: format!(
                "endpoint URL must not contain a non-root path, got '{}'",
                url.path()
            ),
        });
    }
    Ok(url)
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

fn parse_optional_non_empty_string(
    env: &BTreeMap<String, String>,
    key: &'static str,
    default: &str,
) -> Result<String, ConfigError> {
    let Some(raw) = env.get(key) else {
        return Ok(default.to_owned());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::InvalidValue {
            key: key.to_owned(),
            reason: "must not be empty when set".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

fn optional_credential_path(
    env: &BTreeMap<String, String>,
    key: &'static str,
) -> Result<Option<PathBuf>, ConfigError> {
    let Some(raw) = env.get(key) else {
        return Ok(None);
    };
    let path = parse_root_path(raw.trim(), key)?;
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
            (
                "ORION_WORKER_JWT_FILE".to_owned(),
                "/run/secrets/worker.jwt".to_owned(),
            ),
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
        assert_eq!(cfg.workspace_backend, WorkspaceBackend::ScorpioFs);
        assert_eq!(cfg.executor, ExecutorKind::Buck2);
        assert_eq!(cfg.scorpio_endpoint.as_str(), "http://scorpiofs:2725/");
        assert_eq!(cfg.buck2_agent_url.as_str(), "http://buck2:2730/");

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
        let mut file_env = base_env();
        file_env.insert(
            "ORION_WORKER_JWT_FILE".to_owned(),
            "/run/secrets/worker-jwt-super-secret.jwt".to_owned(),
        );
        file_env.insert(
            "ORION_WORKER_CA_FILE".to_owned(),
            "/run/secrets/internal-ca-cert.pem".to_owned(),
        );
        file_env.insert(
            "ORION_WORKER_MEGA2_TOKEN_FILE".to_owned(),
            "/run/secrets/mega2-token-secret.txt".to_owned(),
        );
        let cfg_file = WorkerConfig::from_env_map(&file_env).expect("valid file mode config");
        let rendered_file = format!("{cfg_file:?}");
        assert!(!rendered_file.contains("worker-jwt-super-secret.jwt"));
        assert!(!rendered_file.contains("internal-ca-cert.pem"));
        assert!(!rendered_file.contains("mega2-token-secret.txt"));
        assert!(rendered_file.contains("[REDACTED]"));

        let mut local_env = base_env();
        local_env.remove("ORION_WORKER_JWT_FILE");
        local_env.insert("ORION_WORKER_LOCAL_SIGNING".to_owned(), "1".to_owned());
        local_env.insert(
            "ORION_WORKER_JWT_HMAC_SECRET_FILE".to_owned(),
            "/run/secrets/hmac-key-top-secret.key".to_owned(),
        );
        local_env.insert(
            "ORION_WORKER_CA_FILE".to_owned(),
            "/run/secrets/internal-ca-cert.pem".to_owned(),
        );
        let cfg_local = WorkerConfig::from_env_map(&local_env).expect("valid local signing config");
        let rendered_local = format!("{cfg_local:?}");
        assert!(!rendered_local.contains("hmac-key-top-secret.key"));
        assert!(!rendered_local.contains("internal-ca-cert.pem"));
        assert!(rendered_local.contains("[REDACTED]"));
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

    #[test]
    fn accepts_valid_backends_executors_endpoints_and_limits() {
        let mut env = base_env();
        env.insert(
            "ORION_WORKER_WORKSPACE_BACKEND".to_owned(),
            "libra".to_owned(),
        );
        env.insert("ORION_WORKER_EXECUTOR".to_owned(), "fake".to_owned());
        env.insert(
            "ORION_WORKER_SCORPIO_ENDPOINT".to_owned(),
            "https://scorpiofs.internal:2725".to_owned(),
        );
        env.insert(
            "ORION_WORKER_BUCK2_AGENT_URL".to_owned(),
            "http://127.0.0.1:2730".to_owned(),
        );
        env.insert(
            "ORION_WORKER_MEGA2_BASE_URL".to_owned(),
            "http://mega2:8000".to_owned(),
        );
        env.insert("ORION_WORKER_UPLOAD_ARTIFACTS".to_owned(), "1".to_owned());
        env.insert(
            "ORION_WORKER_HEARTBEAT_INTERVAL_SECS".to_owned(),
            "10".to_owned(),
        );
        env.insert(
            "ORION_WORKER_RENEWAL_MARGIN_SECS".to_owned(),
            "30".to_owned(),
        );
        env.insert("ORION_WORKER_HTTP_TIMEOUT_SECS".to_owned(), "20".to_owned());
        env.insert(
            "ORION_WORKER_BUILD_TIMEOUT_SECS".to_owned(),
            "600".to_owned(),
        );
        env.insert(
            "ORION_WORKER_OUTPUT_CHUNK_BYTES".to_owned(),
            "4096".to_owned(),
        );
        env.insert("ORION_WORKER_OUTPUT_FLUSH_MS".to_owned(), "100".to_owned());
        env.insert(
            "ORION_WORKER_OUTPUT_MAX_BYTES".to_owned(),
            "1048576".to_owned(),
        );
        env.insert(
            "ORION_WORKER_MIN_FREE_SPACE_BYTES".to_owned(),
            "2097152".to_owned(),
        );

        let cfg = WorkerConfig::from_env_map(&env).expect("valid full config");
        assert_eq!(cfg.workspace_backend, WorkspaceBackend::Libra);
        assert_eq!(cfg.executor, ExecutorKind::Fake);
        assert_eq!(
            cfg.scorpio_endpoint.as_str(),
            "https://scorpiofs.internal:2725/"
        );
        assert_eq!(cfg.buck2_agent_url.as_str(), "http://127.0.0.1:2730/");
        assert_eq!(
            cfg.mega2_base_url.as_ref().map(Url::as_str),
            Some("http://mega2:8000/")
        );
        assert!(cfg.upload_artifacts);
        assert_eq!(cfg.limits.heartbeat_interval_secs, 10);
        assert_eq!(cfg.limits.renewal_margin_secs, 30);
        assert_eq!(cfg.limits.http_timeout_secs, 20);
        assert_eq!(cfg.limits.build_timeout_secs, 600);
        assert_eq!(cfg.limits.output_chunk_bytes, 4096);
        assert_eq!(cfg.limits.output_flush_ms, 100);
        assert_eq!(cfg.limits.output_max_bytes, 1_048_576);
        assert_eq!(cfg.limits.min_free_space_bytes, 2_097_152);
    }

    #[test]
    fn rejects_invalid_backend_executor_and_endpoints() {
        for bad_backend in ["", "   ", "git", "overlay", "SCORPIOFS"] {
            let mut env = base_env();
            env.insert(
                "ORION_WORKER_WORKSPACE_BACKEND".to_owned(),
                bad_backend.to_owned(),
            );
            assert!(
                WorkerConfig::from_env_map(&env).is_err(),
                "expected invalid backend {bad_backend:?} to fail"
            );
        }

        for bad_exec in ["", "   ", "local", "docker", "BUCK2"] {
            let mut env = base_env();
            env.insert("ORION_WORKER_EXECUTOR".to_owned(), bad_exec.to_owned());
            assert!(
                WorkerConfig::from_env_map(&env).is_err(),
                "expected invalid executor {bad_exec:?} to fail"
            );
        }

        for key in [
            "ORION_WORKER_SCORPIO_ENDPOINT",
            "ORION_WORKER_BUCK2_AGENT_URL",
            "ORION_WORKER_MEGA2_BASE_URL",
        ] {
            for bad_url in [
                "",
                "   ",
                "ftp://scorpiofs:2725",
                "ws://scorpiofs:2725",
                "http://user:pass@scorpiofs:2725",
                "http://scorpiofs:2725?foo=bar",
                "http://scorpiofs:2725#frag",
                "http://scorpiofs:2725/extra/path",
                "http://scorpiofs:0",
                "not-a-url",
            ] {
                let mut env = base_env();
                env.insert(key.to_owned(), bad_url.to_owned());
                assert!(
                    WorkerConfig::from_env_map(&env).is_err(),
                    "expected invalid {key}={bad_url:?} to fail"
                );
            }
        }
    }

    #[test]
    fn rejects_zero_negative_and_out_of_range_limits() {
        let cases = [
            ("ORION_WORKER_HEARTBEAT_INTERVAL_SECS", ""),
            ("ORION_WORKER_HEARTBEAT_INTERVAL_SECS", "   "),
            ("ORION_WORKER_HEARTBEAT_INTERVAL_SECS", "0"),
            ("ORION_WORKER_HEARTBEAT_INTERVAL_SECS", "-1"),
            ("ORION_WORKER_HEARTBEAT_INTERVAL_SECS", "61"),
            ("ORION_WORKER_RENEWAL_MARGIN_SECS", "0"),
            ("ORION_WORKER_RENEWAL_MARGIN_SECS", "601"),
            ("ORION_WORKER_HTTP_TIMEOUT_SECS", "0"),
            ("ORION_WORKER_HTTP_TIMEOUT_SECS", "301"),
            ("ORION_WORKER_BUILD_TIMEOUT_SECS", ""),
            ("ORION_WORKER_BUILD_TIMEOUT_SECS", "0"),
            ("ORION_WORKER_BUILD_TIMEOUT_SECS", "14401"),
            ("ORION_WORKER_OUTPUT_CHUNK_BYTES", ""),
            ("ORION_WORKER_OUTPUT_CHUNK_BYTES", "0"),
            ("ORION_WORKER_OUTPUT_CHUNK_BYTES", "255"),
            ("ORION_WORKER_OUTPUT_CHUNK_BYTES", "65537"),
            ("ORION_WORKER_OUTPUT_FLUSH_MS", "0"),
            ("ORION_WORKER_OUTPUT_FLUSH_MS", "9"),
            ("ORION_WORKER_OUTPUT_FLUSH_MS", "5001"),
            ("ORION_WORKER_OUTPUT_MAX_BYTES", "0"),
            ("ORION_WORKER_OUTPUT_MAX_BYTES", "512"),
            ("ORION_WORKER_OUTPUT_MAX_BYTES", "536870913"),
            ("ORION_WORKER_MIN_FREE_SPACE_BYTES", "0"),
            ("ORION_WORKER_MIN_FREE_SPACE_BYTES", "1024"),
            ("ORION_WORKER_MIN_FREE_SPACE_BYTES", "not-a-number"),
        ];
        for (key, bad_val) in cases {
            let mut env = base_env();
            env.insert(key.to_owned(), bad_val.to_owned());
            assert!(
                WorkerConfig::from_env_map(&env).is_err(),
                "expected invalid {key}={bad_val:?} to fail"
            );
        }
    }

    #[test]
    fn rejects_invalid_boolean_flags() {
        for key in [
            "ORION_WORKER_UPLOAD_ARTIFACTS",
            "ORION_ALLOW_CONTAINER_BRIDGE",
        ] {
            for bad_bool in ["", "   ", "yes", "no", "2", "TRUE"] {
                let mut env = base_env();
                env.insert(key.to_owned(), bad_bool.to_owned());
                assert!(
                    matches!(
                        WorkerConfig::from_env_map(&env),
                        Err(ConfigError::InvalidValue { key: err_key, .. }) if err_key == key
                    ),
                    "expected invalid boolean {key}={bad_bool:?} to fail"
                );
            }
        }
    }

    #[test]
    fn rejects_unrecognized_worker_env_keys() {
        let mut env = base_env();
        env.insert(
            "ORION_WORKER_UNRECOGNIZED_KEY".to_owned(),
            "unexpected".to_owned(),
        );
        assert_eq!(
            WorkerConfig::validate_env_keys(&env),
            Err(ConfigError::UnrecognizedEnvKey(
                "ORION_WORKER_UNRECOGNIZED_KEY".to_owned()
            ))
        );
        assert_eq!(
            WorkerConfig::from_env_map(&env),
            Err(ConfigError::UnrecognizedEnvKey(
                "ORION_WORKER_UNRECOGNIZED_KEY".to_owned()
            ))
        );
    }

    #[test]
    fn supported_env_keys_registry_has_no_duplicates() {
        let mut seen = std::collections::BTreeSet::new();
        for key in WorkerConfig::SUPPORTED_ENV_KEYS {
            assert!(
                seen.insert(*key),
                "duplicate key in SUPPORTED_ENV_KEYS: {key}"
            );
        }
        assert!(seen.contains("ORION_WORKER_WORKSPACE_BACKEND"));
        assert!(seen.contains("ORION_WORKER_EXECUTOR"));
        assert!(seen.contains("ORION_WORKER_SCORPIO_ENDPOINT"));
        assert!(seen.contains("ORION_WORKER_BUCK2_AGENT_URL"));
    }
}
