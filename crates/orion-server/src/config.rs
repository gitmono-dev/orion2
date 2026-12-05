//! Process environment for the control-plane binary.
//!
//! A missing required variable, or an HMAC secret shorter than 32 bytes,
//! returns before any socket bind.

use std::fmt;

const REQUIRED_COMMON: [&str; 3] = [
    "ORION_LISTEN",
    "ORION_DATABASE_URL",
    "ORION_JWT_HMAC_SECRET",
];

const REQUIRED_S3: [&str; 4] = [
    "ORION_S3_ENDPOINT",
    "ORION_S3_BUCKET",
    "ORION_S3_ACCESS_KEY_ID",
    "ORION_S3_SECRET_ACCESS_KEY",
];

const FORBIDDEN_S3_IN_GCS: [&str; 14] = [
    "ORION_S3_ENDPOINT",
    "ORION_S3_ENDPOINT_FILE",
    "ORION_S3_BUCKET",
    "ORION_S3_BUCKET_FILE",
    "ORION_S3_ACCESS_KEY_ID",
    "ORION_S3_SECRET_ACCESS_KEY",
    "ORION_S3_ACCESS_KEY_ID_FILE",
    "ORION_S3_SECRET_ACCESS_KEY_FILE",
    "ORION_S3_REGION",
    "ORION_S3_REGION_FILE",
    "ORION_S3_FORCE_PATH_STYLE",
    "ORION_S3_PREFIX",
    "ORION_S3_SESSION_TOKEN",
    "ORION_S3_SESSION_TOKEN_FILE",
];

const FORBIDDEN_GOOGLE_IN_GCS: [&str; 12] = [
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_SERVICE_ACCOUNT",
    "GOOGLE_SERVICE_ACCOUNT_PATH",
    "GOOGLE_SERVICE_ACCOUNT_KEY",
    "GOOGLE_BUCKET",
    "GOOGLE_BUCKET_NAME",
    "GOOGLE_BASE_URL",
    "GOOGLE_BEARER_TOKEN",
    "GOOGLE_SKIP_SIGNATURE",
    "GCE_METADATA_HOST",
    "GCE_METADATA_ROOT",
    "GCE_METADATA_IP",
];

/// Selected object storage backend kind. Defaults to [`ObjectStoreKind::S3`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectStoreKind {
    S3,
    Gcs,
}

impl ObjectStoreKind {
    /// Canonical `production_snapshot.object_store` label (single source of truth).
    pub const fn label(self) -> &'static str {
        match self {
            Self::S3 => "AwsS3",
            Self::Gcs => "Gcs",
        }
    }
}

/// Validated object storage backend configuration. Secrets stay crate-private and out of `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ObjectStoreConfig {
    S3 {
        endpoint: String,
        bucket: String,
        access_key_id: String,
        secret_access_key: String,
    },
    Gcs {
        bucket: String,
    },
}

impl ObjectStoreConfig {
    pub(crate) fn kind(&self) -> ObjectStoreKind {
        match self {
            Self::S3 { .. } => ObjectStoreKind::S3,
            Self::Gcs { .. } => ObjectStoreKind::Gcs,
        }
    }

    pub(crate) fn label(&self) -> &'static str {
        self.kind().label()
    }

    pub fn is_complete(&self) -> bool {
        match self {
            Self::S3 {
                endpoint,
                bucket,
                access_key_id,
                secret_access_key,
            } => {
                !endpoint.is_empty()
                    && !bucket.is_empty()
                    && !access_key_id.is_empty()
                    && !secret_access_key.is_empty()
            }
            Self::Gcs { bucket } => !bucket.is_empty(),
        }
    }
}

impl fmt::Debug for ObjectStoreConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::S3 {
                endpoint, bucket, ..
            } => f
                .debug_struct("S3")
                .field("endpoint", endpoint)
                .field("bucket", bucket)
                .field("access_key_id", &"***")
                .field("secret_access_key", &"***")
                .finish(),
            Self::Gcs { bucket } => f.debug_struct("Gcs").field("bucket", bucket).finish(),
        }
    }
}

/// Explicit opt-in environment variable allowing container bridge test-network
/// bindings (`0.0.0.0:<nonzero-port>`) and internal service S3 endpoints.
pub const CONTAINER_BRIDGE_ENV: &str = "ORION_ALLOW_CONTAINER_BRIDGE";

fn allow_container_bridge_opt_in(value: Option<&str>) -> bool {
    value == Some("1")
}

/// Optional Mega2 CL webhook ingress settings. Secret stays out of `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Mega2WebhookConfig {
    secret: String,
    default_env_id: String,
    default_targets: Vec<String>,
    max_skew_secs: i64,
    replay_retention_secs: i64,
}

impl Mega2WebhookConfig {
    pub const DEFAULT_ENV_ID: &'static str = "default";
    /// Valid Buck2 root-package wildcard that satisfies `validate_target` and `targets_target_path_check`
    /// (both forbid `..` traversal, so `//...` is rejected by contract and DB schema).
    pub const DEFAULT_TARGET: &'static str = "//:";
    pub const DEFAULT_MAX_SKEW_SECS: i64 = 300;
    pub const MIN_REPLAY_RETENTION_SECS: i64 = 604_800; // 7 days hard lower bound (ADR-CLB-02)
    pub const MAX_REPLAY_RETENTION_SECS: i64 = 31_536_000; // 365 days safety upper bound

    pub fn new(
        secret: String,
        default_env_id: String,
        default_targets: Vec<String>,
        max_skew_secs: i64,
        replay_retention_secs: i64,
    ) -> Result<Self, ConfigError> {
        if secret.len() < 32 {
            return Err(ConfigError {
                message: "ORION_MEGA2_CL_WEBHOOK_SECRET must be at least 32 bytes".to_owned(),
            });
        }
        orion_contracts::ids::validate_id("ORION_MEGA2_DEFAULT_ENV_ID", &default_env_id).map_err(
            |_| ConfigError {
                message: "ORION_MEGA2_DEFAULT_ENV_ID must be a valid Orion ID".to_owned(),
            },
        )?;
        if default_targets.is_empty() {
            return Err(ConfigError {
                message: "ORION_MEGA2_DEFAULT_TARGETS must contain at least one valid target"
                    .to_owned(),
            });
        }
        for target in &default_targets {
            orion_contracts::ids::validate_target(target).map_err(|err| ConfigError {
                message: format!("ORION_MEGA2_DEFAULT_TARGETS contains invalid target: {err}"),
            })?;
        }
        if !(1..=3600).contains(&max_skew_secs) {
            return Err(ConfigError {
                message: "ORION_MEGA2_WEBHOOK_MAX_SKEW_SECS must be 1..=3600".to_owned(),
            });
        }
        if !(Self::MIN_REPLAY_RETENTION_SECS..=Self::MAX_REPLAY_RETENTION_SECS)
            .contains(&replay_retention_secs)
        {
            return Err(ConfigError {
                message: format!(
                    "ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS must be >= {} and <= {}",
                    Self::MIN_REPLAY_RETENTION_SECS,
                    Self::MAX_REPLAY_RETENTION_SECS
                ),
            });
        }
        Ok(Self {
            secret,
            default_env_id,
            default_targets,
            max_skew_secs,
            replay_retention_secs,
        })
    }

    pub(crate) fn secret(&self) -> &str {
        &self.secret
    }

    pub fn default_env_id(&self) -> &str {
        &self.default_env_id
    }

    pub fn default_targets(&self) -> &[String] {
        &self.default_targets
    }

    pub fn max_skew_secs(&self) -> i64 {
        self.max_skew_secs
    }

    pub fn replay_retention_secs(&self) -> i64 {
        self.replay_retention_secs
    }
}

impl fmt::Debug for Mega2WebhookConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mega2WebhookConfig")
            .field("secret", &"***")
            .field("default_env_id", &self.default_env_id)
            .field("default_targets", &self.default_targets)
            .field("max_skew_secs", &self.max_skew_secs)
            .field("replay_retention_secs", &self.replay_retention_secs)
            .finish()
    }
}

/// Optional Mega2 outbound CI callback outbox dispatcher settings. Secret stays out of `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub struct Mega2CallbackConfig {
    base_url: String,
    secret: String,
    details_url_base: Option<String>,
    callback_timeout_secs: u64,
    outbox_lease_secs: u64,
    max_in_flight: u32,
}

impl Mega2CallbackConfig {
    pub const DEFAULT_TIMEOUT_SECS: u64 = 10;
    pub const MIN_TIMEOUT_SECS: u64 = 2;
    pub const MAX_TIMEOUT_SECS: u64 = 15;
    pub const DEFAULT_LEASE_SECS: u64 = 45;
    pub const MIN_LEASE_OVERHEAD_SECS: u64 = 30;
    pub const MAX_LEASE_SECS: u64 = 3600;
    pub const DEFAULT_MAX_IN_FLIGHT: u32 = 8;
    pub const MIN_MAX_IN_FLIGHT: u32 = 1;
    pub const MAX_MAX_IN_FLIGHT: u32 = 16;

    pub fn validate_timing_bounds(
        callback_timeout_secs: u64,
        outbox_lease_secs: u64,
        max_in_flight: u32,
    ) -> Result<(), ConfigError> {
        if !(Self::MIN_TIMEOUT_SECS..=Self::MAX_TIMEOUT_SECS).contains(&callback_timeout_secs) {
            return Err(ConfigError {
                message: format!(
                    "ORION_MEGA2_CALLBACK_TIMEOUT_SECS must be {}..={}",
                    Self::MIN_TIMEOUT_SECS,
                    Self::MAX_TIMEOUT_SECS
                ),
            });
        }
        let min_lease = callback_timeout_secs + Self::MIN_LEASE_OVERHEAD_SECS;
        if outbox_lease_secs < min_lease || outbox_lease_secs > Self::MAX_LEASE_SECS {
            return Err(ConfigError {
                message: format!(
                    "ORION_MEGA2_OUTBOX_LEASE_SECS must be >= ORION_MEGA2_CALLBACK_TIMEOUT_SECS + {} ({}) and <= {}",
                    Self::MIN_LEASE_OVERHEAD_SECS,
                    min_lease,
                    Self::MAX_LEASE_SECS
                ),
            });
        }
        if !(Self::MIN_MAX_IN_FLIGHT..=Self::MAX_MAX_IN_FLIGHT).contains(&max_in_flight) {
            return Err(ConfigError {
                message: format!(
                    "ORION_MEGA2_OUTBOX_MAX_IN_FLIGHT must be {}..={}",
                    Self::MIN_MAX_IN_FLIGHT,
                    Self::MAX_MAX_IN_FLIGHT
                ),
            });
        }
        Ok(())
    }

    pub fn new(
        base_url: String,
        secret: String,
        details_url_base: Option<String>,
        callback_timeout_secs: u64,
        outbox_lease_secs: u64,
        max_in_flight: u32,
        allow_container_bridge: bool,
    ) -> Result<Self, ConfigError> {
        Self::validate_timing_bounds(callback_timeout_secs, outbox_lease_secs, max_in_flight)?;
        if secret.len() < 32 {
            return Err(ConfigError {
                message: "ORION_MEGA2_CALLBACK_SECRET must be at least 32 bytes".to_owned(),
            });
        }
        let parsed = url::Url::parse(&base_url).map_err(|_| ConfigError {
            message: "ORION_MEGA2_CALLBACK_BASE_URL must be a valid URL".to_owned(),
        })?;
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(ConfigError {
                message:
                    "ORION_MEGA2_CALLBACK_BASE_URL must not contain userinfo, query, or fragment"
                        .to_owned(),
            });
        }
        if !matches!(parsed.path(), "" | "/") {
            return Err(ConfigError {
                message: "ORION_MEGA2_CALLBACK_BASE_URL must not contain a path prefix".to_owned(),
            });
        }
        let Some(host) = parsed.host() else {
            return Err(ConfigError {
                message: "ORION_MEGA2_CALLBACK_BASE_URL must include a host".to_owned(),
            });
        };
        match parsed.scheme() {
            "https" => {}
            "http" => {
                let is_loopback = match host {
                    url::Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
                    url::Host::Ipv4(v4) => v4.is_loopback(),
                    url::Host::Ipv6(v6) => v6.is_loopback(),
                };
                if !is_loopback && !allow_container_bridge {
                    return Err(ConfigError {
                        message: "ORION_MEGA2_CALLBACK_BASE_URL must use https:// or loopback http:// unless ORION_ALLOW_CONTAINER_BRIDGE=1".to_owned(),
                    });
                }
            }
            _ => {
                return Err(ConfigError {
                    message: "ORION_MEGA2_CALLBACK_BASE_URL scheme must be https or http"
                        .to_owned(),
                });
            }
        }
        let normalized_details = match details_url_base {
            Some(raw) if !raw.is_empty() => {
                let details_parsed = url::Url::parse(&raw).map_err(|_| ConfigError {
                    message: "ORION_MEGA2_DETAILS_URL_BASE must be a valid http(s) URL".to_owned(),
                })?;
                if !matches!(details_parsed.scheme(), "http" | "https")
                    || details_parsed.host().is_none()
                    || !details_parsed.username().is_empty()
                    || details_parsed.password().is_some()
                    || details_parsed.query().is_some()
                    || details_parsed.fragment().is_some()
                {
                    return Err(ConfigError {
                        message: "ORION_MEGA2_DETAILS_URL_BASE must be a clean http(s) base URL"
                            .to_owned(),
                    });
                }
                Some(raw.trim_end_matches('/').to_owned())
            }
            _ => None,
        };
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_owned(),
            secret,
            details_url_base: normalized_details,
            callback_timeout_secs,
            outbox_lease_secs,
            max_in_flight,
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(crate) fn secret(&self) -> &str {
        &self.secret
    }

    pub fn details_url_base(&self) -> Option<&str> {
        self.details_url_base.as_deref()
    }

    pub fn callback_timeout_secs(&self) -> u64 {
        self.callback_timeout_secs
    }

    pub fn outbox_lease_secs(&self) -> u64 {
        self.outbox_lease_secs
    }

    pub fn max_in_flight(&self) -> u32 {
        self.max_in_flight
    }
}

impl fmt::Debug for Mega2CallbackConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mega2CallbackConfig")
            .field("base_url", &self.base_url)
            .field("secret", &"***")
            .field("details_url_base", &self.details_url_base)
            .field("callback_timeout_secs", &self.callback_timeout_secs)
            .field("outbox_lease_secs", &self.outbox_lease_secs)
            .field("max_in_flight", &self.max_in_flight)
            .finish()
    }
}

/// Loaded process configuration. Secrets stay out of `Debug`.
pub struct ServerConfig {
    listen: String,
    allow_container_bridge: bool,
    database_url: String,
    jwt_hmac_secret: String,
    object_store: ObjectStoreConfig,
    migration_timeout: std::time::Duration,
    shutdown_timeout: std::time::Duration,
    lock_key: String,
    database_max_connections: u32,
    jwt_issuer: String,
    jwt_audience: String,
    jwt_key_ring: Option<orion_contracts::OwnedJwtKeyRing>,
    mega2_webhook: Option<Mega2WebhookConfig>,
    mega2_callback: Option<Mega2CallbackConfig>,
    outbox_max_redrive_age_secs: i64,
}

impl ServerConfig {
    pub const STARTUP_TIMEOUT_DEFAULT: std::time::Duration = std::time::Duration::from_secs(90);
    pub const MIGRATION_TIMEOUT_DEFAULT: std::time::Duration = std::time::Duration::from_secs(60);
    pub const SHUTDOWN_TIMEOUT_DEFAULT: std::time::Duration = std::time::Duration::from_secs(30);

    pub fn listen(&self) -> &str {
        &self.listen
    }

    pub fn allow_container_bridge(&self) -> bool {
        self.allow_container_bridge
    }

    pub fn migration_timeout(&self) -> std::time::Duration {
        self.migration_timeout
    }

    pub fn shutdown_timeout(&self) -> std::time::Duration {
        self.shutdown_timeout
    }

    pub fn database_max_connections(&self) -> u32 {
        self.database_max_connections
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

    pub(crate) fn object_store(&self) -> &ObjectStoreConfig {
        &self.object_store
    }

    pub fn object_store_label(&self) -> &'static str {
        self.object_store.label()
    }

    pub(crate) fn s3_config(&self) -> orion_logs::AwsS3Config {
        match &self.object_store {
            ObjectStoreConfig::S3 {
                endpoint,
                bucket,
                access_key_id,
                secret_access_key,
            } => orion_logs::AwsS3Config {
                endpoint: endpoint.clone(),
                bucket: bucket.clone(),
                access_key_id: access_key_id.clone(),
                secret: secret_access_key.clone(),
            },
            ObjectStoreConfig::Gcs { .. } => orion_logs::AwsS3Config {
                endpoint: String::new(),
                bucket: String::new(),
                access_key_id: String::new(),
                secret: String::new(),
            },
        }
    }

    pub(crate) fn jwt_policies(
        &self,
    ) -> (
        orion_contracts::OwnedJwtPolicy,
        orion_contracts::OwnedJwtPolicy,
    ) {
        let mut http =
            orion_contracts::OwnedJwtPolicy::from(&orion_contracts::SERVER_HTTP_JWT_POLICY);
        let mut runner =
            orion_contracts::OwnedJwtPolicy::from(&orion_contracts::SERVER_RUNNER_JWT_POLICY);
        http.iss = self.jwt_issuer.clone();
        http.aud = self.jwt_audience.clone();
        runner.iss = self.jwt_issuer.clone();
        runner.aud = self.jwt_audience.clone();
        (http, runner)
    }

    pub fn jwt_key_ids(&self) -> (Option<&str>, Option<&str>) {
        let current = self
            .jwt_key_ring
            .as_ref()
            .map(|ring| ring.current.id.as_str());
        let previous = self
            .jwt_key_ring
            .as_ref()
            .and_then(|ring| ring.previous.as_ref())
            .map(|previous| previous.id.as_str());
        (current, previous)
    }

    pub(crate) fn jwt_key_ring(&self) -> Option<orion_contracts::OwnedJwtKeyRing> {
        self.jwt_key_ring.clone()
    }

    pub fn mega2_webhook(&self) -> Option<&Mega2WebhookConfig> {
        self.mega2_webhook.as_ref()
    }

    pub fn mega2_callback(&self) -> Option<&Mega2CallbackConfig> {
        self.mega2_callback.as_ref()
    }

    pub fn outbox_max_redrive_age_secs(&self) -> i64 {
        self.outbox_max_redrive_age_secs
    }

    fn is_complete(&self) -> bool {
        !self.listen.is_empty()
            && !self.database_url.is_empty()
            && self.jwt_hmac_secret.len() >= 32
            && self.object_store.is_complete()
            && !self.jwt_issuer.is_empty()
            && !self.jwt_audience.is_empty()
    }
}

impl fmt::Debug for ServerConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerConfig")
            .field("listen", &self.listen)
            .field("allow_container_bridge", &self.allow_container_bridge)
            .field("database_url", &"***")
            .field("jwt_hmac_secret", &"***")
            .field("object_store", &self.object_store)
            .field("migration_timeout", &self.migration_timeout)
            .field("shutdown_timeout", &self.shutdown_timeout)
            .field("lock_key", &self.lock_key)
            .field("jwt_issuer", &self.jwt_issuer)
            .field("jwt_audience", &self.jwt_audience)
            .field("jwt_key_ring", &self.jwt_key_ring)
            .field("mega2_webhook", &self.mega2_webhook)
            .field("mega2_callback", &self.mega2_callback)
            .field(
                "outbox_max_redrive_age_secs",
                &self.outbox_max_redrive_age_secs,
            )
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

    fn listen_host(allow_container_bridge: bool) -> Self {
        let message = if allow_container_bridge {
            "ORION_LISTEN host must be 127.0.0.1 or 0.0.0.0 with a non-zero port"
        } else {
            "ORION_LISTEN host must be 127.0.0.1"
        };
        Self {
            message: message.to_owned(),
        }
    }
}

fn parse_loopback_listen(listen: &str) -> Result<(), ConfigError> {
    let Some((host, port)) = listen.rsplit_once(':') else {
        return Err(ConfigError::listen_host(false));
    };
    if host != "127.0.0.1" {
        return Err(ConfigError::listen_host(false));
    }
    let port: u16 = port.parse().map_err(|_| ConfigError::listen_host(false))?;
    if port == 0 {
        return Err(ConfigError::listen_host(false));
    }
    Ok(())
}

fn parse_listen(listen: &str, allow_container_bridge: bool) -> Result<(), ConfigError> {
    if !allow_container_bridge {
        return parse_loopback_listen(listen);
    }
    if parse_loopback_listen(listen).is_ok() {
        return Ok(());
    }
    let Some((host, port)) = listen.rsplit_once(':') else {
        return Err(ConfigError::listen_host(true));
    };
    if host != "0.0.0.0" {
        return Err(ConfigError::listen_host(true));
    }
    if port.is_empty() || port.starts_with('0') || !port.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ConfigError::listen_host(true));
    }
    let port: u16 = port.parse().map_err(|_| ConfigError::listen_host(true))?;
    if port == 0 {
        return Err(ConfigError::listen_host(true));
    }
    Ok(())
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

fn parse_object_store_kind(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<ObjectStoreKind, ConfigError> {
    match get("ORION_OBJECT_STORE").as_deref() {
        None | Some("s3") => Ok(ObjectStoreKind::S3),
        Some("gcs") => Ok(ObjectStoreKind::Gcs),
        Some(_) => Err(ConfigError {
            message: "ORION_OBJECT_STORE must be 's3' or 'gcs'".to_owned(),
        }),
    }
}

fn validate_gcs_bucket_name(bucket: &str) -> Result<(), ConfigError> {
    orion_logs::validate_gcs_bucket(bucket).map_err(|_| ConfigError {
        message: "ORION_GCS_BUCKET is invalid".to_owned(),
    })
}

fn reject_forbidden_for_backend(
    kind: ObjectStoreKind,
    get: &impl Fn(&str) -> Option<String>,
) -> Result<(), ConfigError> {
    match kind {
        ObjectStoreKind::S3 => {
            if get("ORION_GCS_BUCKET").is_some() {
                return Err(ConfigError {
                    message: "ORION_GCS_BUCKET is forbidden when ORION_OBJECT_STORE=s3".to_owned(),
                });
            }
        }
        ObjectStoreKind::Gcs => {
            for name in FORBIDDEN_S3_IN_GCS {
                if get(name).is_some() {
                    return Err(ConfigError {
                        message: format!("{name} is forbidden when ORION_OBJECT_STORE=gcs"),
                    });
                }
            }
            for name in FORBIDDEN_GOOGLE_IN_GCS {
                if get(name).is_some() {
                    return Err(ConfigError {
                        message: format!("{name} is forbidden when ORION_OBJECT_STORE=gcs"),
                    });
                }
            }
        }
    }
    Ok(())
}

fn load_object_store_config(
    get: &impl Fn(&str) -> Option<String>,
) -> Result<ObjectStoreConfig, ConfigError> {
    let kind = parse_object_store_kind(get)?;
    reject_forbidden_for_backend(kind, get)?;
    match kind {
        ObjectStoreKind::S3 => {
            let mut values = Vec::with_capacity(REQUIRED_S3.len());
            for name in REQUIRED_S3 {
                match get(name).filter(|value| !value.is_empty()) {
                    Some(value) => values.push(value),
                    None => return Err(ConfigError::missing(name)),
                }
            }
            Ok(ObjectStoreConfig::S3 {
                endpoint: values[0].clone(),
                bucket: values[1].clone(),
                access_key_id: values[2].clone(),
                secret_access_key: values[3].clone(),
            })
        }
        ObjectStoreKind::Gcs => {
            let Some(bucket) = get("ORION_GCS_BUCKET").filter(|value| !value.is_empty()) else {
                return Err(ConfigError::missing("ORION_GCS_BUCKET"));
            };
            validate_gcs_bucket_name(&bucket)?;
            Ok(ObjectStoreConfig::Gcs { bucket })
        }
    }
}

/// Read the required variables for the selected backend. Does not bind a socket.
pub fn load_config(get: impl Fn(&str) -> Option<String>) -> Result<ServerConfig, ConfigError> {
    let mut values = Vec::with_capacity(REQUIRED_COMMON.len());
    for name in REQUIRED_COMMON {
        match get(name).filter(|value| !value.is_empty()) {
            Some(value) => values.push(value),
            None => return Err(ConfigError::missing(name)),
        }
    }
    let object_store = load_object_store_config(&get)?;
    let jwt_hmac_secret = values[2].clone();
    if jwt_hmac_secret.len() < 32 {
        return Err(ConfigError::short_hmac());
    }
    let allow_container_bridge =
        allow_container_bridge_opt_in(get(CONTAINER_BRIDGE_ENV).as_deref());
    parse_listen(&values[0], allow_container_bridge)?;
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
    let jwt_issuer = get("ORION_JWT_ISSUER")
        .unwrap_or_else(|| orion_contracts::SERVER_HTTP_JWT_POLICY.iss.to_owned());
    let jwt_audience = get("ORION_JWT_AUDIENCE")
        .unwrap_or_else(|| orion_contracts::SERVER_HTTP_JWT_POLICY.aud.to_owned());
    if !jwt_issuer.starts_with("https://")
        || jwt_issuer
            .bytes()
            .any(|byte| matches!(byte, b'\r' | b'\n' | 0))
        || jwt_audience.is_empty()
        || jwt_audience
            .bytes()
            .any(|byte| matches!(byte, b'\r' | b'\n' | 0))
    {
        return Err(ConfigError {
            message: "ORION_JWT_ISSUER and ORION_JWT_AUDIENCE are invalid".to_owned(),
        });
    }
    let database_max_connections = match get("ORION_DB_MAX_CONNECTIONS") {
        Some(value) => {
            let max = value.parse::<u32>().map_err(|_| ConfigError {
                message: "ORION_DB_MAX_CONNECTIONS must be 2..=50".to_owned(),
            })?;
            if !(2..=50).contains(&max) {
                return Err(ConfigError {
                    message: "ORION_DB_MAX_CONNECTIONS must be 2..=50".to_owned(),
                });
            }
            max
        }
        None => 10,
    };
    let mega2_default_env_id = get("ORION_MEGA2_DEFAULT_ENV_ID")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| Mega2WebhookConfig::DEFAULT_ENV_ID.to_owned());
    orion_contracts::ids::validate_id("ORION_MEGA2_DEFAULT_ENV_ID", &mega2_default_env_id)
        .map_err(|_| ConfigError {
            message: "ORION_MEGA2_DEFAULT_ENV_ID must be a valid Orion ID".to_owned(),
        })?;
    let mega2_default_targets = match get("ORION_MEGA2_DEFAULT_TARGETS") {
        Some(raw) => {
            let parsed: Vec<String> = raw
                .split(',')
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect();
            if parsed.is_empty() {
                return Err(ConfigError {
                    message: "ORION_MEGA2_DEFAULT_TARGETS must contain at least one valid target"
                        .to_owned(),
                });
            }
            for target in &parsed {
                orion_contracts::ids::validate_target(target).map_err(|err| ConfigError {
                    message: format!("ORION_MEGA2_DEFAULT_TARGETS contains invalid target: {err}"),
                })?;
            }
            parsed
        }
        None => vec![Mega2WebhookConfig::DEFAULT_TARGET.to_owned()],
    };
    let mega2_max_skew_secs = match get("ORION_MEGA2_WEBHOOK_MAX_SKEW_SECS") {
        Some(raw) => {
            let secs = raw.parse::<i64>().map_err(|_| ConfigError {
                message: "ORION_MEGA2_WEBHOOK_MAX_SKEW_SECS must be 1..=3600".to_owned(),
            })?;
            if !(1..=3600).contains(&secs) {
                return Err(ConfigError {
                    message: "ORION_MEGA2_WEBHOOK_MAX_SKEW_SECS must be 1..=3600".to_owned(),
                });
            }
            secs
        }
        None => Mega2WebhookConfig::DEFAULT_MAX_SKEW_SECS,
    };
    let mega2_replay_retention_secs = match get("ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS") {
        Some(raw) => {
            let secs = raw.parse::<i64>().map_err(|_| ConfigError {
                message: format!(
                    "ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS must be >= {} and <= {}",
                    Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS,
                    Mega2WebhookConfig::MAX_REPLAY_RETENTION_SECS
                ),
            })?;
            if !(Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS
                ..=Mega2WebhookConfig::MAX_REPLAY_RETENTION_SECS)
                .contains(&secs)
            {
                return Err(ConfigError {
                    message: format!(
                        "ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS must be >= {} and <= {}",
                        Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS,
                        Mega2WebhookConfig::MAX_REPLAY_RETENTION_SECS
                    ),
                });
            }
            secs
        }
        None => Mega2WebhookConfig::MIN_REPLAY_RETENTION_SECS,
    };
    let mega2_webhook = match get("ORION_MEGA2_CL_WEBHOOK_SECRET") {
        Some(secret) => Some(Mega2WebhookConfig::new(
            secret,
            mega2_default_env_id,
            mega2_default_targets,
            mega2_max_skew_secs,
            mega2_replay_retention_secs,
        )?),
        None => None,
    };
    let callback_timeout_secs = match get("ORION_MEGA2_CALLBACK_TIMEOUT_SECS") {
        Some(raw) => raw.parse::<u64>().map_err(|_| ConfigError {
            message: format!(
                "ORION_MEGA2_CALLBACK_TIMEOUT_SECS must be {}..={}",
                Mega2CallbackConfig::MIN_TIMEOUT_SECS,
                Mega2CallbackConfig::MAX_TIMEOUT_SECS
            ),
        })?,
        None => Mega2CallbackConfig::DEFAULT_TIMEOUT_SECS,
    };
    let outbox_lease_secs = match get("ORION_MEGA2_OUTBOX_LEASE_SECS") {
        Some(raw) => raw.parse::<u64>().map_err(|_| ConfigError {
            message: "ORION_MEGA2_OUTBOX_LEASE_SECS must be a positive integer".to_owned(),
        })?,
        None => Mega2CallbackConfig::DEFAULT_LEASE_SECS,
    };
    let outbox_max_in_flight = match get("ORION_MEGA2_OUTBOX_MAX_IN_FLIGHT") {
        Some(raw) => raw.parse::<u32>().map_err(|_| ConfigError {
            message: format!(
                "ORION_MEGA2_OUTBOX_MAX_IN_FLIGHT must be {}..={}",
                Mega2CallbackConfig::MIN_MAX_IN_FLIGHT,
                Mega2CallbackConfig::MAX_MAX_IN_FLIGHT
            ),
        })?,
        None => Mega2CallbackConfig::DEFAULT_MAX_IN_FLIGHT,
    };
    Mega2CallbackConfig::validate_timing_bounds(
        callback_timeout_secs,
        outbox_lease_secs,
        outbox_max_in_flight,
    )?;
    let outbox_max_redrive_age_secs = match get("ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS") {
        Some(raw) => {
            let secs = raw.parse::<i64>().map_err(|_| ConfigError {
                message: format!(
                    "ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS must be {}..={}",
                    orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MIN,
                    orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX
                ),
            })?;
            if !(orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MIN
                ..=orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX)
                .contains(&secs)
            {
                return Err(ConfigError {
                    message: format!(
                        "ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS must be {}..={}",
                        orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MIN,
                        orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX
                    ),
                });
            }
            secs
        }
        None => orion_db::CI_OUTBOX_MAX_REDRIVE_AGE_SECS_MAX,
    };
    let callback_details_url_base = get("ORION_MEGA2_DETAILS_URL_BASE");
    let callback_secret = get("ORION_MEGA2_CALLBACK_SECRET");
    let mega2_callback = match get("ORION_MEGA2_CALLBACK_BASE_URL").filter(|v| !v.is_empty()) {
        Some(base_url) => {
            let Some(secret) = callback_secret else {
                return Err(ConfigError {
                    message:
                        "ORION_MEGA2_CALLBACK_SECRET is required when ORION_MEGA2_CALLBACK_BASE_URL is set"
                            .to_owned(),
                });
            };
            Some(Mega2CallbackConfig::new(
                base_url,
                secret,
                callback_details_url_base,
                callback_timeout_secs,
                outbox_lease_secs,
                outbox_max_in_flight,
                allow_container_bridge,
            )?)
        }
        None => {
            if let Some(secret) = callback_secret
                && secret.len() < 32
            {
                return Err(ConfigError {
                    message: "ORION_MEGA2_CALLBACK_SECRET must be at least 32 bytes".to_owned(),
                });
            }
            None
        }
    };
    Ok(ServerConfig {
        listen: values[0].clone(),
        allow_container_bridge,
        database_url: values[1].clone(),
        jwt_hmac_secret,
        object_store,
        migration_timeout,
        shutdown_timeout,
        lock_key,
        database_max_connections,
        jwt_issuer,
        jwt_audience,
        jwt_key_ring: None,
        mega2_webhook,
        mega2_callback,
        outbox_max_redrive_age_secs,
    })
}

pub fn load_config_with_secret_files(
    get: impl Fn(&str) -> Option<String>,
    read: impl Fn(&str) -> Option<String>,
) -> Result<ServerConfig, ConfigError> {
    let store_kind = parse_object_store_kind(&get)?;
    reject_forbidden_for_backend(store_kind, &get)?;
    for name in ["ORION_JWT_ISSUER", "ORION_JWT_AUDIENCE"] {
        if get(name).filter(|value| !value.is_empty()).is_none() {
            return Err(ConfigError::missing(name));
        }
    }
    if get("ORION_JWT_ISSUER").as_deref() == Some(orion_contracts::TEST_JWT_POLICY.iss) {
        return Err(ConfigError {
            message: "ORION_JWT_ISSUER must not use the test trust domain".to_owned(),
        });
    }
    let current_key_id = get("ORION_JWT_CURRENT_KEY_ID")
        .filter(|id| orion_contracts::ids::validate_id("jwt key id", id).is_ok())
        .ok_or_else(|| ConfigError {
            message: "ORION_JWT_CURRENT_KEY_ID must be a valid key ID".to_owned(),
        })?;
    if get("ORION_JWT_PREVIOUS_HMAC_SECRET").is_some() {
        return Err(ConfigError {
            message: "ORION_JWT_PREVIOUS_HMAC_SECRET is forbidden; use *_FILE".to_owned(),
        });
    }
    let previous_id = get("ORION_JWT_PREVIOUS_KEY_ID");
    let previous_file = get("ORION_JWT_PREVIOUS_HMAC_SECRET_FILE");
    if previous_id.is_some() != previous_file.is_some() {
        return Err(ConfigError {
            message: "previous JWT key ID and secret file must be configured together".to_owned(),
        });
    }
    let previous = match (previous_id, previous_file) {
        (Some(id), Some(path)) => {
            if orion_contracts::ids::validate_id("jwt key id", &id).is_err() || id == current_key_id
            {
                return Err(ConfigError {
                    message: "ORION_JWT_PREVIOUS_KEY_ID must be distinct and valid".to_owned(),
                });
            }
            let secret = read(&path).and_then(|mut value| {
                while matches!(value.chars().last(), Some('\n' | '\r')) {
                    value.pop();
                }
                if value.is_empty() || value.contains('\r') || value.contains('\n') {
                    None
                } else {
                    Some(value)
                }
            });
            let Some(secret) = secret.filter(|secret| secret.len() >= 32) else {
                return Err(ConfigError {
                    message: "ORION_JWT_PREVIOUS_HMAC_SECRET_FILE is invalid".to_owned(),
                });
            };
            Some(orion_contracts::OwnedJwtKey { id, secret })
        }
        (None, None) => None,
        _ => unreachable!(),
    };
    const COMMON_SECRETS: [(&str, &str); 2] = [
        ("ORION_DATABASE_URL", "ORION_DATABASE_URL_FILE"),
        ("ORION_JWT_HMAC_SECRET", "ORION_JWT_HMAC_SECRET_FILE"),
    ];
    const S3_SECRETS: [(&str, &str); 2] = [
        ("ORION_S3_ACCESS_KEY_ID", "ORION_S3_ACCESS_KEY_ID_FILE"),
        (
            "ORION_S3_SECRET_ACCESS_KEY",
            "ORION_S3_SECRET_ACCESS_KEY_FILE",
        ),
    ];
    let mut secrets = std::collections::HashMap::new();
    let required_secrets: Vec<(&str, &str)> = match store_kind {
        ObjectStoreKind::S3 => COMMON_SECRETS.into_iter().chain(S3_SECRETS).collect(),
        ObjectStoreKind::Gcs => COMMON_SECRETS.into_iter().collect(),
    };
    for (name, file) in required_secrets {
        if get(name).is_some() {
            return Err(ConfigError {
                message: format!("{name} is forbidden; use {file}"),
            });
        }
        let Some(path) = get(file).filter(|value| !value.is_empty()) else {
            return Err(ConfigError::missing(file));
        };
        let Some(secret) = read(&path).and_then(|mut value| {
            while matches!(value.chars().last(), Some('\n' | '\r')) {
                value.pop();
            }
            if value.is_empty() || value.contains('\r') || value.contains('\n') {
                None
            } else {
                Some(value)
            }
        }) else {
            return Err(ConfigError::missing(file));
        };
        secrets.insert(name, secret);
    }
    if get("ORION_MEGA2_CL_WEBHOOK_SECRET").is_some() {
        return Err(ConfigError {
            message:
                "ORION_MEGA2_CL_WEBHOOK_SECRET is forbidden; use ORION_MEGA2_CL_WEBHOOK_SECRET_FILE"
                    .to_owned(),
        });
    }
    if let Some(path) = get("ORION_MEGA2_CL_WEBHOOK_SECRET_FILE") {
        if path.is_empty() {
            return Err(ConfigError {
                message: "ORION_MEGA2_CL_WEBHOOK_SECRET_FILE must not be empty".to_owned(),
            });
        }
        let Some(secret) = read(&path).and_then(|mut value| {
            while matches!(value.chars().last(), Some('\n' | '\r')) {
                value.pop();
            }
            if value.is_empty() || value.contains('\r') || value.contains('\n') {
                None
            } else {
                Some(value)
            }
        }) else {
            return Err(ConfigError {
                message: "ORION_MEGA2_CL_WEBHOOK_SECRET_FILE is invalid".to_owned(),
            });
        };
        secrets.insert("ORION_MEGA2_CL_WEBHOOK_SECRET", secret);
    }
    if get("ORION_MEGA2_CALLBACK_SECRET").is_some() {
        return Err(ConfigError {
            message:
                "ORION_MEGA2_CALLBACK_SECRET is forbidden; use ORION_MEGA2_CALLBACK_SECRET_FILE"
                    .to_owned(),
        });
    }
    if let Some(path) = get("ORION_MEGA2_CALLBACK_SECRET_FILE") {
        if path.is_empty() {
            return Err(ConfigError {
                message: "ORION_MEGA2_CALLBACK_SECRET_FILE must not be empty".to_owned(),
            });
        }
        let Some(secret) = read(&path).and_then(|mut value| {
            while matches!(value.chars().last(), Some('\n' | '\r')) {
                value.pop();
            }
            if value.is_empty() || value.contains('\r') || value.contains('\n') {
                None
            } else {
                Some(value)
            }
        }) else {
            return Err(ConfigError {
                message: "ORION_MEGA2_CALLBACK_SECRET_FILE is invalid".to_owned(),
            });
        };
        secrets.insert("ORION_MEGA2_CALLBACK_SECRET", secret);
    }
    let mut config = load_config(|name| secrets.get(name).cloned().or_else(|| get(name)))?;
    config.jwt_key_ring = Some(orion_contracts::OwnedJwtKeyRing {
        current: orion_contracts::OwnedJwtKey {
            id: current_key_id,
            secret: config.jwt_hmac_secret.clone(),
        },
        previous,
    });
    Ok(config)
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

/// Rejects any forbidden backend-conflicting variable prefixes from a full
/// environment key list (used by process-env entrypoints before secret-file reads).
/// Matches ASCII prefix bytes directly so non-UTF-8 Unix names also fail closed.
fn reject_forbidden_env_names_for_backend(
    kind: ObjectStoreKind,
    names: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<(), ConfigError> {
    let format_rejected = |raw: &std::ffi::OsStr, prefix: &str, mode: &str| {
        if let Some(name) = raw.to_str() {
            ConfigError {
                message: format!("{name} is forbidden when ORION_OBJECT_STORE={mode}"),
            }
        } else {
            ConfigError {
                message: format!(
                    "{prefix}* (non-utf8 name) is forbidden when ORION_OBJECT_STORE={mode}"
                ),
            }
        }
    };

    for raw_name in names {
        let bytes = raw_name.as_encoded_bytes();
        match kind {
            ObjectStoreKind::S3 => {
                if bytes.starts_with(b"ORION_GCS_") {
                    return Err(format_rejected(&raw_name, "ORION_GCS_", "s3"));
                }
            }
            ObjectStoreKind::Gcs => {
                for (prefix_bytes, prefix_str) in [
                    (&b"ORION_S3_"[..], "ORION_S3_"),
                    (&b"GOOGLE_"[..], "GOOGLE_"),
                    (&b"GCE_METADATA_"[..], "GCE_METADATA_"),
                ] {
                    if bytes.starts_with(prefix_bytes) {
                        return Err(format_rejected(&raw_name, prefix_str, "gcs"));
                    }
                }
            }
        }
    }
    Ok(())
}

/// Load production configuration from the process environment, rejecting any
/// `ORION_S3_*`, `GOOGLE_*`, or `GCE_METADATA_*` prefix in GCS mode (and any
/// `ORION_GCS_*` prefix in S3 mode) before reading any secret files.
pub fn load_config_from_process_env() -> Result<ServerConfig, ConfigError> {
    let kind = parse_object_store_kind(&|name| std::env::var(name).ok())?;
    reject_forbidden_env_names_for_backend(kind, std::env::vars_os().map(|(name, _)| name))?;
    load_config_with_secret_files(
        |name| std::env::var(name).ok(),
        |path| std::fs::read_to_string(path).ok(),
    )
}

/// Load process environment and bind `ORION_LISTEN`.
///
/// Returns before `TcpListener::bind` when configuration is rejected.
pub fn boot_from_process_env() -> Result<std::net::TcpListener, ConfigError> {
    let config = load_config_from_process_env()?;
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

    fn secret_file_env() -> HashMap<String, String> {
        let mut env = legal_env();
        for name in [
            "ORION_DATABASE_URL",
            "ORION_JWT_HMAC_SECRET",
            "ORION_S3_ACCESS_KEY_ID",
            "ORION_S3_SECRET_ACCESS_KEY",
        ] {
            env.remove(name);
        }
        for (name, path) in [
            ("ORION_DATABASE_URL_FILE", "/database"),
            ("ORION_JWT_HMAC_SECRET_FILE", "/jwt"),
            ("ORION_S3_ACCESS_KEY_ID_FILE", "/s3-id"),
            ("ORION_S3_SECRET_ACCESS_KEY_FILE", "/s3-secret"),
        ] {
            env.insert(name.to_owned(), path.to_owned());
        }
        env.insert(
            "ORION_JWT_ISSUER".to_owned(),
            "https://orion.staging.test/issuer".to_owned(),
        );
        env.insert(
            "ORION_JWT_AUDIENCE".to_owned(),
            "orion.v1.staging.server".to_owned(),
        );
        env.insert(
            "ORION_JWT_CURRENT_KEY_ID".to_owned(),
            "staging-current".to_owned(),
        );
        env
    }

    fn read_test_secret(path: &str) -> Option<String> {
        let name = match path {
            "/database" => "ORION_DATABASE_URL",
            "/jwt" => "ORION_JWT_HMAC_SECRET",
            "/s3-id" => "ORION_S3_ACCESS_KEY_ID",
            "/s3-secret" => "ORION_S3_SECRET_ACCESS_KEY",
            _ => return None,
        };
        legal_env().get(name).cloned()
    }

    #[test]
    fn secret_files_are_additive_and_redacted() {
        let env = secret_file_env();
        let config =
            super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
                .expect("secret file config");
        assert_eq!(config.database_max_connections(), 10);
        assert!(!format!("{config:?}").contains("secret-value"));
    }

    #[test]
    fn prd19_secret_config_requires_explicit_non_test_trust() {
        let mut env = secret_file_env();
        let config =
            super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
                .expect("staging trust");
        let (http, runner) = config.jwt_policies();
        assert_eq!(http.iss, "https://orion.staging.test/issuer");
        assert_eq!(http.aud, "orion.v1.staging.server");
        assert_eq!(runner.allowed_scopes, ["runner.connect"]);
        env.remove("ORION_JWT_AUDIENCE");
        super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
            .expect_err("missing audience");
        env.insert(
            "ORION_JWT_AUDIENCE".to_owned(),
            "orion.v1.staging.server".to_owned(),
        );
        env.insert(
            "ORION_JWT_ISSUER".to_owned(),
            orion_contracts::TEST_JWT_POLICY.iss.to_owned(),
        );
        super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
            .expect_err("test issuer");
    }

    #[test]
    fn prd19_staging_and_production_configuration_is_isolated() {
        let staging = super::load_config(|key| legal_env().get(key).cloned()).expect("staging");
        let mut env = legal_env();
        for (name, value) in [
            ("ORION_LISTEN", "127.0.0.1:10"),
            (
                "ORION_DATABASE_URL",
                "postgres://production@127.0.0.1/orion2",
            ),
            (
                "ORION_JWT_HMAC_SECRET",
                "production-test-only-hmac-secret-32b",
            ),
            ("ORION_S3_BUCKET", "orion2-production"),
            ("ORION_S3_ACCESS_KEY_ID", "production-access"),
            ("ORION_S3_SECRET_ACCESS_KEY", "production-secret"),
            ("ORION_JWT_ISSUER", "https://orion.production.test/issuer"),
            ("ORION_JWT_AUDIENCE", "orion.v1.production.server"),
        ] {
            env.insert(name.to_owned(), value.to_owned());
        }
        let production = super::load_config(|key| env.get(key).cloned()).expect("production");
        assert_ne!(staging.listen, production.listen);
        assert_ne!(staging.database_url, production.database_url);
        assert_ne!(staging.jwt_hmac_secret, production.jwt_hmac_secret);
        let staging_s3 = staging.s3_config();
        let production_s3 = production.s3_config();
        assert_ne!(staging_s3.bucket, production_s3.bucket);
        assert_ne!(staging_s3.access_key_id, production_s3.access_key_id);
        assert_ne!(staging_s3.secret, production_s3.secret);
        assert_ne!(staging.jwt_issuer, production.jwt_issuer);
        assert_ne!(staging.jwt_audience, production.jwt_audience);
    }

    #[test]
    fn prd52_loads_current_then_previous_from_protected_files() {
        let mut env = secret_file_env();
        env.insert(
            "ORION_JWT_PREVIOUS_KEY_ID".to_owned(),
            "staging-previous".to_owned(),
        );
        env.insert(
            "ORION_JWT_PREVIOUS_HMAC_SECRET_FILE".to_owned(),
            "/jwt-previous".to_owned(),
        );
        let previous_secret = "previous-test-only-hmac-secret-32-bytes";
        let config = super::load_config_with_secret_files(
            |key| env.get(key).cloned(),
            |path| {
                if path == "/jwt-previous" {
                    Some(previous_secret.to_owned())
                } else {
                    read_test_secret(path)
                }
            },
        )
        .expect("key ring");
        let ring = config.jwt_key_ring().expect("configured key ring");
        assert_eq!(ring.current.id, "staging-current");
        assert_eq!(
            ring.previous.as_ref().map(|previous| previous.id.as_str()),
            Some("staging-previous")
        );
        assert_eq!(
            ring.decoding_secret(Some("staging-previous")),
            Some(previous_secret)
        );
        assert_eq!(ring.decoding_secret(Some("unknown")), None);
        assert!(!format!("{config:?}").contains(previous_secret));
        env.insert(
            "ORION_JWT_PREVIOUS_HMAC_SECRET".to_owned(),
            "plaintext-is-forbidden".to_owned(),
        );
        super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
            .expect_err("direct previous secret");
        env.remove("ORION_JWT_PREVIOUS_HMAC_SECRET");
        env.remove("ORION_JWT_PREVIOUS_HMAC_SECRET_FILE");
        super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
            .expect_err("unpaired previous configuration");
    }

    #[test]
    fn direct_secret_environment_is_rejected() {
        let mut env = secret_file_env();
        env.insert(
            "ORION_JWT_HMAC_SECRET".to_owned(),
            "plaintext-must-not-be-used".to_owned(),
        );
        super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
            .expect_err("direct secret environment");
    }

    #[test]
    fn pool_limits_are_enforced() {
        for value in ["2", "50"] {
            let mut env = secret_file_env();
            env.insert("ORION_DB_MAX_CONNECTIONS".to_owned(), value.to_owned());
            let config =
                super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
                    .expect("valid pool limit");
            assert_eq!(
                config.database_max_connections(),
                value.parse::<u32>().expect("limit")
            );
        }
        for value in ["1", "51", "invalid"] {
            let mut env = secret_file_env();
            env.insert("ORION_DB_MAX_CONNECTIONS".to_owned(), value.to_owned());
            super::load_config_with_secret_files(|key| env.get(key).cloned(), read_test_secret)
                .expect_err("invalid pool limit");
        }
    }

    #[test]
    fn prd51_restart_loads_new_secret_files_without_hot_reload() {
        let env = secret_file_env();
        let values = std::cell::RefCell::new(legal_env());
        let load = || {
            super::load_config_with_secret_files(
                |key| env.get(key).cloned(),
                |path| {
                    let name = match path {
                        "/database" => "ORION_DATABASE_URL",
                        "/jwt" => "ORION_JWT_HMAC_SECRET",
                        "/s3-id" => "ORION_S3_ACCESS_KEY_ID",
                        "/s3-secret" => "ORION_S3_SECRET_ACCESS_KEY",
                        _ => return None,
                    };
                    values.borrow().get(name).cloned()
                },
            )
            .expect("rotation configuration")
        };
        let old = load();
        for (name, value) in [
            ("ORION_DATABASE_URL", "postgres://new-role@127.0.0.1/orion2"),
            (
                "ORION_JWT_HMAC_SECRET",
                "new-test-only-jwt-hmac-secret-32-bytes",
            ),
            ("ORION_S3_ACCESS_KEY_ID", "new-access"),
            ("ORION_S3_SECRET_ACCESS_KEY", "new-secret-value"),
        ] {
            values
                .borrow_mut()
                .insert(name.to_owned(), value.to_owned());
        }
        let new = load();
        assert_eq!(old.database_url, "postgres://127.0.0.1/orion2");
        assert_eq!(old.s3_config().access_key_id, "access");
        assert_eq!(new.database_url, "postgres://new-role@127.0.0.1/orion2");
        assert_eq!(
            new.jwt_hmac_secret,
            "new-test-only-jwt-hmac-secret-32-bytes"
        );
        assert_eq!(new.s3_config().access_key_id, "new-access");
        assert_eq!(new.s3_config().secret, "new-secret-value");
        assert!(!format!("{new:?}").contains("new-secret-value"));
    }

    #[test]
    fn container_bridge_default_and_non_one_values_keep_strict_loopback() {
        // Default mode preserves prior loopback u16 port parsing behavior verbatim.
        for legacy_loopback in ["127.0.0.1:8080", "127.0.0.1:08080", "127.0.0.1:+8080"] {
            let mut env = legal_env();
            env.insert("ORION_LISTEN".to_owned(), legacy_loopback.to_owned());
            let cfg = load_config(|key| env.get(key).cloned())
                .expect("default mode preserves prior loopback u16 parsing");
            assert!(!cfg.allow_container_bridge());
            assert_eq!(cfg.listen(), legacy_loopback);
        }

        for flag in [
            None,
            Some(""),
            Some("0"),
            Some("true"),
            Some("yes"),
            Some(" 1 "),
        ] {
            for listen in [
                "0.0.0.0:8080",
                "10.0.0.1:8080",
                "127.0.0.1:0",
                "[::1]:8080",
                "[::]:8080",
            ] {
                let mut env = legal_env();
                env.insert("ORION_LISTEN".to_owned(), listen.to_owned());
                if let Some(value) = flag {
                    env.insert(super::CONTAINER_BRIDGE_ENV.to_owned(), value.to_owned());
                }
                let mut bound = false;
                let err = boot_with(|key| env.get(key).cloned(), |_| bound = true)
                    .expect_err("must reject listen without bridge=1");
                assert!(
                    !bound,
                    "must not bind for flag={flag:?} listen={listen}: {err}"
                );
            }
        }
    }

    #[test]
    fn container_bridge_opt_in_allows_only_loopback_or_unspecified_v4_nonzero_port() {
        for valid in ["0.0.0.0:8080", "127.0.0.1:8080"] {
            let mut env = legal_env();
            env.insert(super::CONTAINER_BRIDGE_ENV.to_owned(), "1".to_owned());
            env.insert("ORION_LISTEN".to_owned(), valid.to_owned());
            let cfg = load_config(|key| env.get(key).cloned()).expect("bridge listen allowed");
            assert!(cfg.allow_container_bridge());
            assert_eq!(cfg.listen(), valid);

            let mut sec_env = secret_file_env();
            sec_env.insert(super::CONTAINER_BRIDGE_ENV.to_owned(), "1".to_owned());
            sec_env.insert("ORION_LISTEN".to_owned(), valid.to_owned());
            let sec_cfg = super::load_config_with_secret_files(
                |key| sec_env.get(key).cloned(),
                read_test_secret,
            )
            .expect("secret file config allows bridge listen");
            assert!(sec_cfg.allow_container_bridge());
            assert_eq!(sec_cfg.listen(), valid);
        }

        for rejected in [
            "0.0.0.0:0",
            "127.0.0.1:0",
            "0.0.0.0:+8080",
            "0.0.0.0:08080",
            "0.0.0.0:65536",
            "10.0.0.1:8080",
            "192.168.1.2:8080",
            "[::]:8080",
            "[::1]:8080",
            "localhost:8080",
            "0.0.0.0",
        ] {
            let mut env = legal_env();
            env.insert(super::CONTAINER_BRIDGE_ENV.to_owned(), "1".to_owned());
            env.insert("ORION_LISTEN".to_owned(), rejected.to_owned());
            let mut bound = false;
            let err = boot_with(|key| env.get(key).cloned(), |_| bound = true)
                .expect_err("must reject invalid or non-bridge listen");
            assert!(!bound, "must not bind for rejected={rejected}: {err}");
        }
    }

    fn legal_gcs_env() -> HashMap<String, String> {
        HashMap::from([
            ("ORION_LISTEN".to_owned(), "127.0.0.1:8080".to_owned()),
            (
                "ORION_DATABASE_URL".to_owned(),
                "postgres://127.0.0.1/orion2".to_owned(),
            ),
            (
                "ORION_JWT_HMAC_SECRET".to_owned(),
                "orion2-test-only-jwt-hmac-secret-32b".to_owned(),
            ),
            ("ORION_OBJECT_STORE".to_owned(), "gcs".to_owned()),
            (
                "ORION_GCS_BUCKET".to_owned(),
                "orion2-staging-logs".to_owned(),
            ),
        ])
    }

    fn secret_file_gcs_env() -> HashMap<String, String> {
        HashMap::from([
            ("ORION_LISTEN".to_owned(), "127.0.0.1:8080".to_owned()),
            ("ORION_DATABASE_URL_FILE".to_owned(), "/database".to_owned()),
            ("ORION_JWT_HMAC_SECRET_FILE".to_owned(), "/jwt".to_owned()),
            (
                "ORION_JWT_ISSUER".to_owned(),
                "https://orion.staging.test/issuer".to_owned(),
            ),
            (
                "ORION_JWT_AUDIENCE".to_owned(),
                "orion.v1.staging.server".to_owned(),
            ),
            (
                "ORION_JWT_CURRENT_KEY_ID".to_owned(),
                "staging-current".to_owned(),
            ),
            ("ORION_OBJECT_STORE".to_owned(), "gcs".to_owned()),
            (
                "ORION_GCS_BUCKET".to_owned(),
                "orion2-staging-logs".to_owned(),
            ),
        ])
    }

    #[test]
    fn gcs_config_default_and_explicit_s3_preserve_behavior_and_reject_gcs_bucket() {
        let default_s3 = load_config(|k| legal_env().get(k).cloned()).expect("default s3");
        assert_eq!(default_s3.object_store_label(), "AwsS3");
        assert!(default_s3.is_complete());

        let mut explicit_s3_env = legal_env();
        explicit_s3_env.insert("ORION_OBJECT_STORE".to_owned(), "s3".to_owned());
        let explicit_s3 = load_config(|k| explicit_s3_env.get(k).cloned()).expect("explicit s3");
        assert_eq!(explicit_s3.object_store_label(), "AwsS3");
        assert!(explicit_s3.is_complete());

        let canary = "gcs-bucket-secret-canary-42";
        for mode in [None, Some("s3")] {
            let mut env = legal_env();
            if let Some(m) = mode {
                env.insert("ORION_OBJECT_STORE".to_owned(), m.to_owned());
            }
            env.insert("ORION_GCS_BUCKET".to_owned(), canary.to_owned());

            let err = load_config(|k| env.get(k).cloned()).expect_err("s3 must reject gcs bucket");
            let msg = format!("{err} {err:?}");
            assert!(msg.contains("ORION_GCS_BUCKET"), "msg={msg}");
            assert!(!msg.contains(canary), "error must not leak value: {msg}");

            let mut bound = false;
            let boot_err = boot_with(|k| env.get(k).cloned(), |_| bound = true)
                .expect_err("boot_with must reject s3+gcs");
            assert!(!bound);
            assert!(boot_err.to_string().contains("ORION_GCS_BUCKET"));
            assert!(!boot_err.to_string().contains(canary));

            let mut sec_env = secret_file_env();
            if let Some(m) = mode {
                sec_env.insert("ORION_OBJECT_STORE".to_owned(), m.to_owned());
            }
            sec_env.insert("ORION_GCS_BUCKET".to_owned(), canary.to_owned());
            let sec_err =
                super::load_config_with_secret_files(|k| sec_env.get(k).cloned(), read_test_secret)
                    .expect_err("secret-file loader must reject s3+gcs");
            assert!(sec_err.to_string().contains("ORION_GCS_BUCKET"));
            assert!(!sec_err.to_string().contains(canary));
        }
    }

    #[test]
    fn gcs_config_rejects_invalid_backend_and_missing_or_invalid_gcs_bucket() {
        for bad_backend in [
            "",
            "S3",
            "GCS",
            "r2",
            "local",
            "gcs ",
            "secret-backend-canary",
        ] {
            let mut env = legal_env();
            env.insert("ORION_OBJECT_STORE".to_owned(), bad_backend.to_owned());
            let err = load_config(|k| env.get(k).cloned()).expect_err("invalid backend");
            let msg = format!("{err} {err:?}");
            assert!(msg.contains("ORION_OBJECT_STORE"), "msg={msg}");
            if !bad_backend.is_empty() && bad_backend != "s3" && bad_backend != "gcs" {
                assert!(!msg.contains(bad_backend), "must not leak value: {msg}");
            }

            let mut bound = false;
            assert!(boot_with(|k| env.get(k).cloned(), |_| bound = true).is_err());
            assert!(!bound);

            let mut sec_env = secret_file_env();
            sec_env.insert("ORION_OBJECT_STORE".to_owned(), bad_backend.to_owned());
            let sec_err =
                super::load_config_with_secret_files(|k| sec_env.get(k).cloned(), read_test_secret)
                    .expect_err("secret-file loader must reject invalid backend");
            assert!(sec_err.to_string().contains("ORION_OBJECT_STORE"));
        }

        // Missing or empty ORION_GCS_BUCKET in gcs mode.
        let mut missing = legal_gcs_env();
        missing.remove("ORION_GCS_BUCKET");
        let err = load_config(|k| missing.get(k).cloned()).expect_err("missing bucket");
        assert!(err.to_string().contains("ORION_GCS_BUCKET"));

        let mut empty = legal_gcs_env();
        empty.insert("ORION_GCS_BUCKET".to_owned(), String::new());
        let err = load_config(|k| empty.get(k).cloned()).expect_err("empty bucket");
        assert!(err.to_string().contains("ORION_GCS_BUCKET"));

        // Invalid bucket value must fail without leaking the value.
        let bad_bucket = "INVALID/BUCKET?canary=secret999";
        let mut invalid = legal_gcs_env();
        invalid.insert("ORION_GCS_BUCKET".to_owned(), bad_bucket.to_owned());
        let err = load_config(|k| invalid.get(k).cloned()).expect_err("invalid bucket");
        assert!(err.to_string().contains("ORION_GCS_BUCKET"));
        assert!(!err.to_string().contains(bad_bucket));
    }

    #[test]
    fn gcs_config_loads_without_reading_s3_secrets_and_rejects_s3_and_google_denylist() {
        // Valid GCS config via load_config + boot_with + is_complete.
        let env = legal_gcs_env();
        let cfg = load_config(|k| env.get(k).cloned()).expect("valid gcs config");
        assert_eq!(cfg.object_store_label(), "Gcs");
        assert!(cfg.is_complete());
        assert_eq!(
            cfg.object_store(),
            &super::ObjectStoreConfig::Gcs {
                bucket: "orion2-staging-logs".to_owned(),
            }
        );
        let mut bound = false;
        boot_with(
            |k| env.get(k).cloned(),
            |loaded| {
                assert_eq!(loaded.object_store_label(), "Gcs");
                bound = true;
            },
        )
        .expect("boot_with succeeds for valid gcs config");
        assert!(bound);

        // Valid GCS config via load_config_with_secret_files must NOT read any S3 secret files.
        let sec_env = secret_file_gcs_env();
        let read_paths = std::cell::RefCell::new(Vec::<String>::new());
        let sec_cfg = super::load_config_with_secret_files(
            |k| sec_env.get(k).cloned(),
            |path| {
                read_paths.borrow_mut().push(path.to_owned());
                read_test_secret(path)
            },
        )
        .expect("secret-file gcs config");
        assert_eq!(sec_cfg.object_store_label(), "Gcs");
        assert!(sec_cfg.is_complete());
        assert_eq!(
            read_paths.borrow().as_slice(),
            &["/database".to_owned(), "/jwt".to_owned()],
            "gcs mode must never read S3 secret files"
        );

        // All 14 known S3 variables (including *_FILE and ORION_S3_REGION) and all 12 Google/GCE
        // variables must be rejected across all loaders without reading S3 secret files or echoing values.
        let forbidden_vars: Vec<&str> = super::FORBIDDEN_S3_IN_GCS
            .into_iter()
            .chain(super::FORBIDDEN_GOOGLE_IN_GCS)
            .collect();
        assert_eq!(forbidden_vars.len(), 26);

        // Process-env prefix scanner must reject ANY arbitrary ORION_S3_*, GOOGLE_*, or GCE_METADATA_*
        // variable in GCS mode and any ORION_GCS_* variable in S3 mode.
        for arbitrary_gcs_forbidden in [
            "ORION_S3_REGION",
            "ORION_S3_CUSTOM_EXTRA",
            "GOOGLE_CLOUD_PROJECT",
            "GCE_METADATA_CUSTOM",
        ] {
            let err = super::reject_forbidden_env_names_for_backend(
                super::ObjectStoreKind::Gcs,
                [
                    std::ffi::OsString::from("ORION_OBJECT_STORE"),
                    std::ffi::OsString::from(arbitrary_gcs_forbidden),
                ],
            )
            .expect_err("prefix scanner must reject forbidden prefix in gcs mode");
            assert!(err.to_string().contains(arbitrary_gcs_forbidden));
        }
        let s3_prefix_err = super::reject_forbidden_env_names_for_backend(
            super::ObjectStoreKind::S3,
            [std::ffi::OsString::from("ORION_GCS_CUSTOM")],
        )
        .expect_err("prefix scanner must reject ORION_GCS_* in s3 mode");
        assert!(s3_prefix_err.to_string().contains("ORION_GCS_CUSTOM"));

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt as _;
            for (kind, raw_prefix, expected_prefix) in [
                (
                    super::ObjectStoreKind::Gcs,
                    &b"ORION_S3_\xff"[..],
                    "ORION_S3_",
                ),
                (super::ObjectStoreKind::Gcs, &b"GOOGLE_\xff"[..], "GOOGLE_"),
                (
                    super::ObjectStoreKind::Gcs,
                    &b"GCE_METADATA_\xff"[..],
                    "GCE_METADATA_",
                ),
                (
                    super::ObjectStoreKind::S3,
                    &b"ORION_GCS_\xff"[..],
                    "ORION_GCS_",
                ),
            ] {
                let err = super::reject_forbidden_env_names_for_backend(
                    kind,
                    [std::ffi::OsString::from_vec(raw_prefix.to_vec())],
                )
                .expect_err("non-utf8 forbidden prefix name must fail closed");
                assert!(err.to_string().contains(expected_prefix));
            }
        }

        for name in forbidden_vars {
            let canary = format!("canary-value-for-{name}-secret");

            let mut e = legal_gcs_env();
            e.insert(name.to_owned(), canary.clone());
            let err = load_config(|k| e.get(k).cloned())
                .expect_err(&format!("load_config must reject {name} in gcs mode"));
            let msg = format!("{err} {err:?}");
            assert!(msg.contains(name), "error must name {name}: {msg}");
            assert!(!msg.contains(&canary), "error must not leak value: {msg}");

            let mut bound = false;
            let boot_err = boot_with(|k| e.get(k).cloned(), |_| bound = true)
                .expect_err(&format!("boot_with must reject {name} in gcs mode"));
            assert!(!bound);
            assert!(boot_err.to_string().contains(name));
            assert!(!boot_err.to_string().contains(&canary));

            let mut se = secret_file_gcs_env();
            se.insert(name.to_owned(), canary.clone());
            let called_read = std::cell::Cell::new(false);
            let sec_err = super::load_config_with_secret_files(
                |k| se.get(k).cloned(),
                |path| {
                    called_read.set(true);
                    read_test_secret(path)
                },
            )
            .expect_err(&format!(
                "load_config_with_secret_files must reject {name} in gcs mode"
            ));
            assert!(
                !called_read.get(),
                "must reject forbidden {name} before reading any secret file"
            );
            let sec_msg = format!("{sec_err} {sec_err:?}");
            assert!(sec_msg.contains(name), "error must name {name}: {sec_msg}");
            assert!(
                !sec_msg.contains(&canary),
                "error must not leak value: {sec_msg}"
            );
        }
    }
}
