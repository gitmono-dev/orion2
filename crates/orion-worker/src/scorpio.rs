use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use http::StatusCode;
use orion_contracts::TaskSourceRef;
use orion_contracts::ids::{validate_commit_sha, validate_repo_path};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex;
use tokio::time::Instant;
use url::Url;

use crate::config::WorkspaceBackend;
use crate::workspace::{DirtyWorkspacesRecord, WorkspaceManager};

pub const DEFAULT_SCORPIO_HTTP_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_SCORPIO_RECONCILE_DEADLINE_SECS: u64 = 30;
pub const MAX_SCORPIO_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const MST2_NAMESPACE_VIEW_DOMAIN: &[u8] = b"mega.mst2.namespaceview\0";
pub const SCORPIO_WORKSPACES_SUBDIR: &str = "workspaces-v3";
/// Linux `FUSE_SUPER_MAGIC` (`statfs.f_type`).
pub const FUSE_SUPER_MAGIC: i64 = 0x6573_5546;

#[derive(Debug, Error)]
pub enum ScorpioError {
    #[error("missing_source_ref: buck2 scorpiofs workspace requires task source")]
    MissingSourceRef,
    #[error("scorpiofs provider is degraded: {reason}")]
    Degraded { reason: String },
    #[error("invalid scorpiofs configuration or request: {reason}")]
    InvalidInput { reason: String },
    #[error("scorpiofs HTTP redirect not allowed (status {status}, location {location:?})")]
    RedirectNotAllowed {
        status: u16,
        location: Option<String>,
    },
    #[error("scorpiofs response body exceeded limit of {limit_bytes} bytes")]
    ResponseTooLarge { limit_bytes: usize },
    #[error("scorpiofs HTTP request error ({method} {path}): {message}")]
    Transport {
        method: &'static str,
        path: String,
        message: String,
        is_timeout: bool,
        response_status: Option<u16>,
    },
    #[error("scorpiofs response decode error ({path}): {reason}")]
    Decode { path: String, reason: String },
    #[error("scorpiofs workspace contract validation failed: {reason}")]
    InvalidWorkspaceContract { reason: String },
    #[error("scorpiofs create failed (HTTP {status}, code={code:?}): {message}")]
    CreateFailed {
        status: u16,
        code: Option<String>,
        message: String,
        cleaned_failed_ids: Vec<String>,
        cleanup_errors: Vec<String>,
    },
    #[error("scorpiofs HTTP error ({method} {path}, status {status}, code={code:?}): {message}")]
    HttpStatus {
        method: &'static str,
        path: String,
        status: u16,
        code: Option<String>,
        message: String,
    },
}

impl ScorpioError {
    pub fn error_code(&self) -> Option<&str> {
        match self {
            Self::MissingSourceRef => Some("missing_source_ref"),
            Self::CreateFailed { code, .. } | Self::HttpStatus { code, .. } => code.as_deref(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScorpioMountState {
    Creating,
    Mounted,
    Retiring,
    Unmounted,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScorpioHydrationState {
    Idle,
    Running,
    Complete,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScorpioDirtyState {
    Clean,
    Dirty,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScorpioPinState {
    Incomplete,
    CompleteSnapshot,
    FileClosureOnly,
    Revoking,
    Released,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScorpioLeaseState {
    NotResolved,
    GrantedLocally,
    Expired,
    Failed,
}

/// Wire representation of `scorpiofs` `WorkspaceStatus` (`scorpiofs/src/workspace/types.rs:114-126`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScorpioWorkspaceStatus {
    pub workspace_id: String,
    pub generation: String,
    pub snapshot_id: Option<String>,
    pub mountpoint: String,
    pub mount_state: ScorpioMountState,
    pub metadata_ready: bool,
    pub hydration_state: ScorpioHydrationState,
    pub dirty_state: ScorpioDirtyState,
    pub lease_state: ScorpioLeaseState,
    pub local_pin_state: ScorpioPinState,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScorpioHealthResponse {
    pub status: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub uptime_secs: Option<u64>,
    #[serde(default)]
    pub mount_count: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionedScorpioWorkspace {
    pub workspace_id: String,
    pub view_id: String,
    pub mountpoint: PathBuf,
    pub status: ScorpioWorkspaceStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupReconcileReport {
    pub destroyed_api_workspaces: Vec<String>,
    pub removed_disk_residuals: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountProbeResult {
    NotFound,
    NotFuse,
    ActiveFuseMount,
    StaleFuseMount,
}

/// Abstraction for probing whether a residual directory under `<scorpio_store_root>/workspaces-v3/`
/// is an active FUSE mount (`FUSE_SUPER_MAGIC = 0x65735546`) or a stale FUSE mount (`ENOTCONN`).
pub trait MountProbe: Send + Sync {
    fn probe(&self, path: &Path) -> Result<MountProbeResult, io::Error>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct StatfsMountProbe;

impl MountProbe for StatfsMountProbe {
    fn probe(&self, path: &Path) -> Result<MountProbeResult, io::Error> {
        let c_path = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::zeroed();
        // SAFETY: `c_path` is NUL-terminated and `stat` is valid writable memory.
        let rc = unsafe { libc::statfs(c_path.as_ptr(), stat.as_mut_ptr()) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            return match err.raw_os_error() {
                Some(libc::ENOENT) => Ok(MountProbeResult::NotFound),
                Some(libc::ENOTCONN) => Ok(MountProbeResult::StaleFuseMount),
                _ => Err(err),
            };
        }
        // SAFETY: `statfs` returned 0, initializing `stat`.
        let stat = unsafe { stat.assume_init() };
        if stat.f_type == FUSE_SUPER_MAGIC {
            Ok(MountProbeResult::ActiveFuseMount)
        } else {
            Ok(MountProbeResult::NotFuse)
        }
    }
}

/// Request body for `POST /v3/workspaces`.
///
/// Intentionally omits `Latest` so `ScorpioWorkspaceProvider` can NEVER fall back to
/// `{"kind":"latest"}` at compile time.
#[derive(Debug, Clone, Serialize)]
struct CreateWorkspaceRequest {
    target: FixedViewTarget,
    scope: String,
    delivery: &'static str,
    upper_policy: &'static str,
}

#[derive(Debug, Clone, Serialize)]
struct FixedViewTarget {
    kind: &'static str,
    view_id: String,
}

#[derive(Debug, Clone, Serialize)]
struct DestroyWorkspaceRequest {
    discard_dirty: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct ScorpioErrorEnvelope {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

/// Computes the canonical `mega2` / MST/2 `namespace_view_id`:
/// `sha256("mega.mst2.namespaceview\0" || commit_sha.as_bytes())` formatted as
/// `sha256:<64-lowercase-hex>`.
pub fn derive_mst2_view_id(commit_sha: &str) -> Result<String, ScorpioError> {
    validate_commit_sha(commit_sha).map_err(|err| ScorpioError::InvalidInput {
        reason: format!("invalid commit_sha '{commit_sha}': {err}"),
    })?;
    let mut hasher = Sha256::new();
    hasher.update(MST2_NAMESPACE_VIEW_DOMAIN);
    hasher.update(commit_sha.as_bytes());
    Ok(format!("sha256:{}", hex::encode(hasher.finalize())))
}

/// 1:1 exclusive HTTP client and controller for a dedicated `scorpiofs` container instance.
pub struct ScorpioWorkspaceProvider {
    endpoint: Url,
    store_root: PathBuf,
    http_timeout: Duration,
    reconcile_deadline: Duration,
    max_response_bytes: usize,
    client: reqwest::Client,
    control_lock: Mutex<()>,
    degraded_reason: StdMutex<Option<String>>,
    dirty_store: Option<Arc<WorkspaceManager>>,
    mount_probe: Arc<dyn MountProbe>,
}

impl std::fmt::Debug for ScorpioWorkspaceProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScorpioWorkspaceProvider")
            .field("endpoint", &self.endpoint.as_str())
            .field("store_root", &self.store_root)
            .field("http_timeout", &self.http_timeout)
            .field("reconcile_deadline", &self.reconcile_deadline)
            .field("max_response_bytes", &self.max_response_bytes)
            .field("degraded_reason", &self.degraded_reason())
            .finish()
    }
}

impl ScorpioWorkspaceProvider {
    pub fn new(endpoint: Url, store_root: impl Into<PathBuf>) -> Result<Self, ScorpioError> {
        Self::with_timeout(
            endpoint,
            store_root,
            Duration::from_secs(DEFAULT_SCORPIO_HTTP_TIMEOUT_SECS),
        )
    }

    pub fn with_timeout(
        endpoint: Url,
        store_root: impl Into<PathBuf>,
        http_timeout: Duration,
    ) -> Result<Self, ScorpioError> {
        if endpoint.scheme() != "http" && endpoint.scheme() != "https" {
            return Err(ScorpioError::InvalidInput {
                reason: format!(
                    "scorpiofs endpoint must use http or https scheme: {}",
                    endpoint
                ),
            });
        }
        if !endpoint.username().is_empty() || endpoint.password().is_some() {
            return Err(ScorpioError::InvalidInput {
                reason: "scorpiofs endpoint must not embed credentials".to_owned(),
            });
        }
        if endpoint.query().is_some() || endpoint.fragment().is_some() {
            return Err(ScorpioError::InvalidInput {
                reason: "scorpiofs endpoint must not contain query or fragment".to_owned(),
            });
        }
        if http_timeout.is_zero() {
            return Err(ScorpioError::InvalidInput {
                reason: "scorpiofs http_timeout must be greater than zero".to_owned(),
            });
        }
        let store_root = store_root.into();
        validate_store_root(&store_root)?;

        // Explicitly disable redirects (fail-closed on any 3xx) and protocol retries (zero
        // mutating retries).
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            // A proxy would answer 502 for a dropped connection, hiding an ambiguous create.
            .no_proxy()
            .retry(reqwest::retry::never())
            .timeout(http_timeout)
            .build()
            .map_err(|err| ScorpioError::InvalidInput {
                reason: format!("build reqwest client: {err}"),
            })?;

        Ok(Self {
            endpoint,
            store_root,
            http_timeout,
            reconcile_deadline: Duration::from_secs(DEFAULT_SCORPIO_RECONCILE_DEADLINE_SECS),
            max_response_bytes: MAX_SCORPIO_RESPONSE_BYTES,
            client,
            control_lock: Mutex::new(()),
            degraded_reason: StdMutex::new(None),
            dirty_store: None,
            mount_probe: Arc::new(StatfsMountProbe),
        })
    }

    pub fn with_max_response_bytes(mut self, max_bytes: usize) -> Result<Self, ScorpioError> {
        if max_bytes == 0 || max_bytes > MAX_SCORPIO_RESPONSE_BYTES {
            return Err(ScorpioError::InvalidInput {
                reason: format!(
                    "max_response_bytes {max_bytes} must be in 1..={MAX_SCORPIO_RESPONSE_BYTES}"
                ),
            });
        }
        self.max_response_bytes = max_bytes;
        Ok(self)
    }

    pub fn with_reconcile_deadline(mut self, deadline: Duration) -> Result<Self, ScorpioError> {
        if deadline.is_zero() {
            return Err(ScorpioError::InvalidInput {
                reason: "scorpiofs reconcile_deadline must be greater than zero".to_owned(),
            });
        }
        self.reconcile_deadline = deadline;
        Ok(self)
    }

    pub fn with_workspace_manager(
        mut self,
        manager: Arc<WorkspaceManager>,
    ) -> Result<Self, ScorpioError> {
        // Always bind the persisted dirty store to `WorkspaceBackend::ScorpioFs` on the same
        // `<work_root>/auth/.worker_dirty_workspaces.json` so scorpiofs records are never written
        // under a mismatched backend label.
        let scorpio_mgr = WorkspaceManager::new(
            manager.work_root().to_path_buf(),
            manager.cache_root().to_path_buf(),
            WorkspaceBackend::ScorpioFs,
        )
        .map_err(|err| ScorpioError::InvalidInput {
            reason: format!("invalid WorkspaceManager for scorpio dirty store: {err}"),
        })?;
        self.dirty_store = Some(Arc::new(scorpio_mgr));
        Ok(self)
    }

    pub fn with_work_root(mut self, work_root: impl Into<PathBuf>) -> Result<Self, ScorpioError> {
        let work_root = work_root.into();
        let cache_fallback = work_root.join(".scorpio-cache-unused");
        let mgr = WorkspaceManager::new(work_root, cache_fallback, WorkspaceBackend::ScorpioFs)
            .map_err(|err| ScorpioError::InvalidInput {
                reason: format!("invalid work_root for scorpio dirty store: {err}"),
            })?;
        self.dirty_store = Some(Arc::new(mgr));
        Ok(self)
    }

    pub fn with_mount_probe(mut self, probe: Arc<dyn MountProbe>) -> Self {
        self.mount_probe = probe;
        self
    }

    pub fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    pub fn store_root(&self) -> &Path {
        &self.store_root
    }

    pub fn is_degraded(&self) -> bool {
        self.degraded_reason().is_some()
    }

    pub fn degraded_reason(&self) -> Option<String> {
        lock_unpoisoned(&self.degraded_reason).clone()
    }

    fn set_degraded(&self, reason: impl Into<String>) {
        let mut guard = lock_unpoisoned(&self.degraded_reason);
        *guard = Some(reason.into());
    }

    fn persist_dirty_record(&self, workspace_id: &str, reason: &str) -> Result<(), String> {
        let Some(store) = self.dirty_store.as_ref() else {
            return Err(
                "dirty marker store not configured (missing with_work_root/with_workspace_manager)"
                    .to_owned(),
            );
        };
        let id = if crate::workspace::validate_attempt_id(workspace_id).is_ok() {
            workspace_id
        } else {
            "scorpio_unclean_workspace"
        };
        match store.cleanup_attempt_with_reason(id, false, reason) {
            // `cleanup_attempt_with_reason(_, false, _)` always returns `Err(Degraded)` when
            // persistence succeeds; surface any persistence failure explicitly.
            Err(crate::workspace::WorkspaceError::Degraded { reason: msg }) => {
                if msg.contains("failed to persist") {
                    Err(msg)
                } else {
                    Ok(())
                }
            }
            Err(other) => Err(other.to_string()),
            Ok(()) => Ok(()),
        }
    }

    fn enter_degraded(&self, workspace_id: &str, base_reason: String) -> ScorpioError {
        self.set_degraded(base_reason.clone());
        let final_reason = match self.persist_dirty_record(workspace_id, &base_reason) {
            Ok(()) => base_reason,
            Err(persist_err) => {
                let combined = format!("{base_reason}; dirty marker warning: {persist_err}");
                self.set_degraded(combined.clone());
                combined
            }
        };
        ScorpioError::Degraded {
            reason: final_reason,
        }
    }

    fn require_dirty_store(&self, op: &str) -> Result<(), ScorpioError> {
        if self.dirty_store.is_none() {
            let reason = format!(
                "{op} refused: scorpiofs dirty marker store is not configured (call with_work_root or with_workspace_manager)"
            );
            self.set_degraded(reason.clone());
            return Err(ScorpioError::Degraded { reason });
        }
        Ok(())
    }

    /// Calls `GET /health` with redirect disabled, timeout, and 4 MiB response guard.
    pub async fn health_check(&self) -> Result<ScorpioHealthResponse, ScorpioError> {
        let (status, body) = self
            .send_request("GET", "/health", None, self.http_timeout)
            .await?;
        if !status.is_success() {
            return Err(decode_http_status_error("GET", "/health", status, &body));
        }
        serde_json::from_slice(&body).map_err(|err| ScorpioError::Decode {
            path: "/health".to_owned(),
            reason: err.to_string(),
        })
    }

    /// Calls `GET /v3/workspaces` under the exclusive control lock.
    pub async fn list_workspaces(&self) -> Result<Vec<ScorpioWorkspaceStatus>, ScorpioError> {
        let _guard = self.control_lock.lock().await;
        self.list_workspaces_locked(self.http_timeout).await
    }

    /// Creates a fixed-`view_id` CoW workspace via `POST /v3/workspaces` under the exclusive
    /// 1:1 control mutex.
    ///
    /// - Rejects `source == None` with `ScorpioError::MissingSourceRef` (`missing_source_ref`).
    /// - Rejects immediately with `ScorpioError::Degraded` if the provider is degraded.
    /// - Always sends `{"target":{"kind":"view","view_id":...},"scope":...,"delivery":"full","upper_policy":"private"}`
    ///   and NEVER falls back to `{"kind":"latest"}`.
    /// - Validates `mount_state == "mounted"`, `metadata_ready == true`, and exact mountpoint
    ///   `<scorpio_store_root>/workspaces-v3/<workspace_id>/mount`.
    /// - On deterministic non-2xx (including `500 SNAPSHOT_ERROR`), diffs `GET /v3/workspaces`
    ///   against the pre-create snapshot inside the SAME exclusive mutex and calls
    ///   `POST /v3/workspaces/{id}/destroy` (`discard_dirty: true`) on every newly added
    ///   `MountState::Failed` entry.
    /// - On ambiguous results (timeout, connection reset, EOF, or broken/unparseable 2xx body),
    ///   immediately enters `Degraded` and performs best-effort cleanup bounded by a single
    ///   `reconcile_deadline` (default 30s) constraining each `list`/`destroy` HTTP timeout to
    ///   `min(http_timeout, remaining)`.
    pub async fn create_workspace(
        &self,
        source: Option<&TaskSourceRef>,
    ) -> Result<ProvisionedScorpioWorkspace, ScorpioError> {
        if let Some(reason) = self.degraded_reason() {
            return Err(ScorpioError::Degraded { reason });
        }
        let Some(source) = source else {
            return Err(ScorpioError::MissingSourceRef);
        };
        validate_repo_path(&source.repo_path).map_err(|err| ScorpioError::InvalidInput {
            reason: format!("invalid source.repo_path '{}': {err}", source.repo_path),
        })?;
        let view_id = derive_mst2_view_id(&source.commit_sha)?;

        let _guard = self.control_lock.lock().await;
        if let Some(reason) = self.degraded_reason() {
            return Err(ScorpioError::Degraded { reason });
        }
        // Fail closed before issuing any mutating POST if no durable dirty-marker store is
        // configured, guaranteeing ambiguous creates or cleanup failures can always persist.
        self.require_dirty_store("create_workspace")?;

        // Snapshot existing workspace IDs before POST so failure cleanup targets strictly newly
        // added entries without ever touching a live workspace.
        let pre_ids: HashSet<String> = self
            .list_workspaces_locked(self.http_timeout)
            .await?
            .into_iter()
            .map(|ws| ws.workspace_id)
            .collect();

        let payload = CreateWorkspaceRequest {
            target: FixedViewTarget {
                kind: "view",
                view_id: view_id.clone(),
            },
            scope: source.repo_path.clone(),
            delivery: "full",
            upper_policy: "private",
        };
        let req_bytes = serde_json::to_vec(&payload).map_err(|err| ScorpioError::InvalidInput {
            reason: format!("serialize create workspace request: {err}"),
        })?;

        let (status, body) = match self
            .send_request_with_status("POST", "/v3/workspaces", Some(req_bytes), self.http_timeout)
            .await
        {
            Ok(pair) => pair,
            Err((Some(st), err @ ScorpioError::ResponseTooLarge { .. })) if st.is_success() => {
                // Received 2xx headers for POST /v3/workspaces but body exceeded 4 MiB so
                // workspace_id is unknown -> ambiguous create -> degrade + bounded sweep!
                self.reconcile_ambiguous_create_locked(&pre_ids, &err.to_string())
                    .await;
                return Err(err);
            }
            Err((
                _,
                err @ (ScorpioError::RedirectNotAllowed { .. }
                | ScorpioError::ResponseTooLarge { .. }),
            )) => {
                // Even if the server returned 3xx or an oversized error body, sweep any newly
                // added `Failed` entries inside the same exclusive mutex before failing closed.
                let (_, cleanup_errors) = self
                    .cleanup_newly_failed_entries_locked(&pre_ids, self.http_timeout)
                    .await;
                if !cleanup_errors.is_empty() {
                    let _ = self.enter_degraded(
                        "failed_create_cleanup",
                        format!(
                            "failed to clean up newly failed scorpiofs entries after {err}: {}",
                            cleanup_errors.join("; ")
                        ),
                    );
                }
                return Err(err);
            }
            Err((
                _,
                err @ ScorpioError::Transport {
                    response_status: Some(code),
                    ..
                },
            )) if !(200..300).contains(&code) => {
                // Server already sent a deterministic non-2xx status before body stream failed.
                let (_, cleanup_errors) = self
                    .cleanup_newly_failed_entries_locked(&pre_ids, self.http_timeout)
                    .await;
                if !cleanup_errors.is_empty() {
                    let _ = self.enter_degraded(
                        "failed_create_cleanup",
                        format!(
                            "failed to clean up newly failed scorpiofs entries after HTTP {code}: {}",
                            cleanup_errors.join("; ")
                        ),
                    );
                }
                return Err(err);
            }
            Err((_, err @ ScorpioError::Transport { .. })) => {
                // Ambiguous create outcome (timeout, connection reset, EOF, or broken 2xx body):
                // transition to Degraded immediately and run deadline-bounded best-effort sweep.
                self.reconcile_ambiguous_create_locked(&pre_ids, &err.to_string())
                    .await;
                return Err(err);
            }
            Err((_, err)) => return Err(err),
        };

        if !status.is_success() {
            let (code, message) = parse_error_envelope(&body);
            let (cleaned_failed_ids, cleanup_errors) = self
                .cleanup_newly_failed_entries_locked(&pre_ids, self.http_timeout)
                .await;
            if !cleanup_errors.is_empty() {
                let _ = self.enter_degraded(
                    "failed_create_cleanup",
                    format!(
                        "failed to clean up newly failed scorpiofs entries after HTTP {}: {}",
                        status.as_u16(),
                        cleanup_errors.join("; ")
                    ),
                );
            }
            return Err(ScorpioError::CreateFailed {
                status: status.as_u16(),
                code,
                message,
                cleaned_failed_ids,
                cleanup_errors,
            });
        }

        let ws: ScorpioWorkspaceStatus = match serde_json::from_slice(&body) {
            Ok(ws) => ws,
            Err(err) => {
                let decode_err = ScorpioError::Decode {
                    path: "/v3/workspaces".to_owned(),
                    reason: err.to_string(),
                };
                // 2xx response could not be parsed -> ambiguous workspace_id -> degrade & sweep!
                self.reconcile_ambiguous_create_locked(&pre_ids, &decode_err.to_string())
                    .await;
                return Err(decode_err);
            }
        };

        if let Err(contract_err) = self.validate_created_workspace(&ws) {
            // Clean up ONLY if `ws.workspace_id` was newly created (never destroy a pre-existing
            // workspace if a malformed response names an existing ID). If cleanup fails or the ID
            // is invalid, fail closed into `Degraded` so the orphan cannot be ignored.
            if !pre_ids.contains(&ws.workspace_id) {
                match validate_workspace_id(&ws.workspace_id) {
                    Ok(()) => {
                        if let Err(destroy_err) = self
                            .destroy_workspace_raw_locked(&ws.workspace_id, true, self.http_timeout)
                            .await
                        {
                            let _ = self.enter_degraded(
                                &ws.workspace_id,
                                format!(
                                    "failed to destroy invalid created workspace '{}': {destroy_err}",
                                    ws.workspace_id
                                ),
                            );
                        }
                    }
                    Err(id_err) => {
                        let _ = self.enter_degraded(
                            "invalid_created_workspace",
                            format!("cannot destroy created workspace with invalid id: {id_err}"),
                        );
                    }
                }
            }
            return Err(contract_err);
        }

        let mountpoint = PathBuf::from(&ws.mountpoint);
        Ok(ProvisionedScorpioWorkspace {
            workspace_id: ws.workspace_id.clone(),
            view_id,
            mountpoint,
            status: ws,
        })
    }

    /// Low-level HTTP `POST /v3/workspaces/{id}/destroy` accepting HTTP `204` or `404`.
    pub async fn destroy_workspace_http(
        &self,
        workspace_id: &str,
        discard_dirty: bool,
    ) -> Result<(), ScorpioError> {
        validate_workspace_id(workspace_id)?;
        let _guard = self.control_lock.lock().await;
        self.destroy_workspace_raw_locked(workspace_id, discard_dirty, self.http_timeout)
            .await
    }

    /// Destroys a `scorpiofs` workspace (`discard_dirty=true`) under the exclusive control mutex.
    ///
    /// Accepts HTTP `204` or `404`. Any other failure immediately marks the provider `Degraded`
    /// and persists a dirty workspace record (when configured) so subsequent tasks are refused
    /// across restarts until verified clean.
    pub async fn destroy_workspace(&self, workspace_id: &str) -> Result<(), ScorpioError> {
        let _guard = self.control_lock.lock().await;
        self.require_dirty_store("destroy_workspace")?;
        self.destroy_workspace_locked(workspace_id).await
    }

    /// Releases a `scorpiofs` workspace ONLY when `agent_stop_and_clean_confirmed == true`.
    ///
    /// When `agent_stop_and_clean_confirmed == false` (covering `UnconfirmedStop` and
    /// `CleanupFailedDegraded`), skips `/destroy`, preserves the live workspace, persists the
    /// dirty record to `.worker_dirty_workspaces.json`, and enters `Degraded` immediately.
    pub async fn release_workspace(
        &self,
        workspace_id: &str,
        agent_stop_and_clean_confirmed: bool,
    ) -> Result<(), ScorpioError> {
        let _guard = self.control_lock.lock().await;
        self.require_dirty_store("release_workspace")?;
        if !agent_stop_and_clean_confirmed {
            let reason = format!(
                "preserved scorpiofs workspace '{workspace_id}' because buck2-agent stop/clean unconfirmed"
            );
            return Err(self.enter_degraded(workspace_id, reason));
        }
        self.destroy_workspace_locked(workspace_id).await
    }

    /// Startup reconciliation gate for a 1:1 exclusive `scorpiofs` instance.
    ///
    /// Executes strictly under the exclusive `control_lock`:
    /// 1. Requires a configured dirty marker store (`with_work_root` / `with_workspace_manager`)
    ///    so any degradation discovered during startup can be durably persisted.
    /// 2. Checks `dirty_marker` (or configured `WorkspaceManager::dirty_workspaces_path()`):
    ///    if the file is corrupt, a symlink, unreadable, or contains any unresolved `"scorpiofs"`
    ///    entry, transitions to `Degraded` WITHOUT calling `/destroy` or deleting disk dirs.
    /// 3. If `agent_confirmed == false`, transitions to `Degraded`, persists a dirty marker, and
    ///    preserves both API workspaces and disk directories.
    /// 4. When `agent_confirmed == true` and no unresolved `"scorpiofs"` dirty record exists:
    ///    - Calls `GET /v3/workspaces` and `destroy(discard_dirty=true)` on every API-visible entry.
    ///    - Scans `<scorpio_store_root>/workspaces-v3/`: removes unmounted residual directories,
    ///      and fails closed into `Degraded` on any scan error (other than `NotFound`) or if any
    ///      active (`FUSE_SUPER_MAGIC`) or stale (`ENOTCONN`) FUSE mount is detected.
    pub async fn reconcile_startup(
        &self,
        agent_confirmed: bool,
        dirty_marker: Option<&Path>,
    ) -> Result<StartupReconcileReport, ScorpioError> {
        let _guard = self.control_lock.lock().await;
        if let Some(reason) = self.degraded_reason() {
            return Err(ScorpioError::Degraded { reason });
        }
        // Fail closed if no durable dirty-marker store is configured.
        self.require_dirty_store("reconcile_startup")?;

        // 1. Always check the configured durable dirty marker FIRST; if an additional
        // `dirty_marker` path is supplied, check it too so an alternate/absent path can NEVER
        // bypass the real configured marker!
        let mut marker_paths = Vec::new();
        if let Some(store) = self.dirty_store.as_ref() {
            marker_paths.push(store.dirty_workspaces_path());
        }
        if let Some(extra) = dirty_marker {
            let extra_buf = extra.to_path_buf();
            if !marker_paths.iter().any(|p| p == &extra_buf) {
                marker_paths.push(extra_buf);
            }
        }
        for path in &marker_paths {
            match inspect_dirty_marker_for_scorpio(path) {
                Ok(None) => {}
                Ok(Some(count)) => {
                    let reason = format!(
                        "startup reconcile refused: {count} unresolved scorpiofs dirty record(s) in {}",
                        path.display()
                    );
                    self.set_degraded(reason.clone());
                    return Err(ScorpioError::Degraded { reason });
                }
                Err(reason) => {
                    self.set_degraded(reason.clone());
                    return Err(ScorpioError::Degraded { reason });
                }
            }
        }

        // 2. Refuse destructive cleanup if buck2-agent stop/clean is not confirmed.
        if !agent_confirmed {
            let reason = "startup scorpiofs reconcile refused: buck2-agent stop/clean unconfirmed"
                .to_owned();
            return Err(self.enter_degraded("startup_unconfirmed", reason));
        }

        // 3. Destroy all API-visible workspaces first.
        let api_workspaces = match self.list_workspaces_locked(self.http_timeout).await {
            Ok(list) => list,
            Err(err) => {
                let reason = format!("startup scorpiofs list failed: {err}");
                return Err(self.enter_degraded("startup_list_failed", reason));
            }
        };

        let mut destroyed_api_workspaces = Vec::new();
        for ws in api_workspaces {
            self.destroy_workspace_locked(&ws.workspace_id).await?;
            destroyed_api_workspaces.push(ws.workspace_id);
        }

        // 4. Scan `<scorpio_store_root>/workspaces-v3/` for residual disk directories and mounts.
        // Only `ErrorKind::NotFound` means the directory is absent; any other stat/permission/IO
        // error MUST fail closed into `Degraded`.
        let workspaces_dir = self.store_root.join(SCORPIO_WORKSPACES_SUBDIR);
        let mut removed_disk_residuals = Vec::new();
        let ws_meta = match fs::symlink_metadata(&workspaces_dir) {
            Ok(meta) => Some(meta),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => {
                let reason = format!(
                    "stat {} failed during startup reconcile: {err}",
                    workspaces_dir.display()
                );
                return Err(self.enter_degraded("startup_disk_scan", reason));
            }
        };
        if let Some(ws_meta) = ws_meta {
            if ws_meta.file_type().is_symlink() {
                let reason = format!(
                    "workspaces-v3 directory is a symlink: {}",
                    workspaces_dir.display()
                );
                return Err(self.enter_degraded("startup_disk_scan", reason));
            }

            let rd = match fs::read_dir(&workspaces_dir) {
                Ok(rd) => rd,
                Err(err) => {
                    let reason = format!(
                        "read_dir {} failed during startup reconcile: {err}",
                        workspaces_dir.display()
                    );
                    return Err(self.enter_degraded("startup_disk_scan", reason));
                }
            };

            let mut entries = Vec::new();
            for item in rd {
                let entry = match item {
                    Ok(e) => e,
                    Err(err) => {
                        let reason = format!(
                            "iterate {} failed during startup reconcile: {err}",
                            workspaces_dir.display()
                        );
                        return Err(self.enter_degraded("startup_disk_scan", reason));
                    }
                };
                entries.push((entry.file_name(), entry.path()));
            }
            entries.sort_by(|(a, _), (b, _)| a.cmp(b));

            for (raw_name, entry_path) in entries {
                let display_name = raw_name.to_string_lossy().into_owned();
                let mount_subdir = entry_path.join("mount");

                for probe_target in [&mount_subdir, &entry_path] {
                    match self.mount_probe.probe(probe_target) {
                        Ok(MountProbeResult::NotFound | MountProbeResult::NotFuse) => {}
                        Ok(MountProbeResult::ActiveFuseMount) => {
                            let reason = format!(
                                "residual active FUSE mount (0x65735546) detected at {}",
                                probe_target.display()
                            );
                            return Err(self.enter_degraded(&display_name, reason));
                        }
                        Ok(MountProbeResult::StaleFuseMount) => {
                            let reason = format!(
                                "residual stale FUSE mount (ENOTCONN) detected at {}",
                                probe_target.display()
                            );
                            return Err(self.enter_degraded(&display_name, reason));
                        }
                        Err(err) => {
                            let reason = format!(
                                "failed to probe residual path {}: {err}",
                                probe_target.display()
                            );
                            return Err(self.enter_degraded(&display_name, reason));
                        }
                    }
                }

                let remove_res = match fs::symlink_metadata(&entry_path) {
                    Ok(meta) if meta.file_type().is_dir() => fs::remove_dir_all(&entry_path),
                    Ok(_) => fs::remove_file(&entry_path),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(err),
                };
                if let Err(err) = remove_res {
                    let reason = format!(
                        "failed to remove residual scorpiofs dir {}: {err}",
                        entry_path.display()
                    );
                    return Err(self.enter_degraded(&display_name, reason));
                }
                removed_disk_residuals.push(display_name);
            }
        }

        Ok(StartupReconcileReport {
            destroyed_api_workspaces,
            removed_disk_residuals,
        })
    }

    async fn destroy_workspace_locked(&self, workspace_id: &str) -> Result<(), ScorpioError> {
        if let Err(err) = validate_workspace_id(workspace_id) {
            let reason = format!("destroy_workspace invalid id '{workspace_id}': {err}");
            return Err(self.enter_degraded(workspace_id, reason));
        }
        match self
            .destroy_workspace_raw_locked(workspace_id, true, self.http_timeout)
            .await
        {
            Ok(()) => Ok(()),
            Err(err) => {
                let reason = format!("destroy_workspace '{workspace_id}' failed: {err}");
                Err(self.enter_degraded(workspace_id, reason))
            }
        }
    }

    /// Runs best-effort cleanup after an ambiguous `POST /v3/workspaces` outcome, strictly bounded
    /// by a single `self.reconcile_deadline` constraining every sub-request timeout to
    /// `min(http_timeout, remaining)`. Always marks the provider `Degraded` (and persists a dirty
    /// marker when configured) regardless of whether entries were found, `list` blocked until
    /// deadline, or `list` returned an empty array.
    async fn reconcile_ambiguous_create_locked(&self, pre_ids: &HashSet<String>, cause: &str) {
        let base_reason = format!("ambiguous POST /v3/workspaces outcome ({cause})");
        // Durably persist `.worker_dirty_workspaces.json` and mark Degraded BEFORE starting the
        // up-to-30s best-effort sweep so a crash mid-sweep cannot lose the dirty state on restart.
        let _ = self.enter_degraded("ambiguous_create", base_reason.clone());

        let deadline = Instant::now() + self.reconcile_deadline;
        let mut cleaned_ids = Vec::new();
        let mut sweep_note = String::new();

        if let Some(budget) = remaining_request_timeout(deadline, self.http_timeout) {
            match tokio::time::timeout(budget, self.list_workspaces_locked(budget)).await {
                Ok(Ok(current)) => {
                    for ws in current {
                        if pre_ids.contains(&ws.workspace_id) {
                            continue;
                        }
                        if validate_workspace_id(&ws.workspace_id).is_err() {
                            continue;
                        }
                        let Some(destroy_budget) =
                            remaining_request_timeout(deadline, self.http_timeout)
                        else {
                            sweep_note =
                                "reconcile_deadline exhausted during destroy sweep".to_owned();
                            break;
                        };
                        if let Ok(Ok(())) = tokio::time::timeout(
                            destroy_budget,
                            self.destroy_workspace_raw_locked(
                                &ws.workspace_id,
                                true,
                                destroy_budget,
                            ),
                        )
                        .await
                        {
                            cleaned_ids.push(ws.workspace_id);
                        }
                    }
                }
                Ok(Err(err)) => {
                    sweep_note = format!("list failed during ambiguous sweep: {err}");
                }
                Err(_) => {
                    sweep_note =
                        "reconcile_deadline exhausted while waiting for blocked list".to_owned();
                }
            }
        } else {
            sweep_note = "reconcile_deadline already exhausted".to_owned();
        }

        let final_reason = if sweep_note.is_empty() {
            format!(
                "{base_reason}; best-effort cleaned {} new workspace(s)",
                cleaned_ids.len()
            )
        } else {
            format!(
                "{base_reason}; {sweep_note} (cleaned {} new workspace(s))",
                cleaned_ids.len()
            )
        };
        let _ = self.enter_degraded("ambiguous_create", final_reason);
    }

    fn validate_created_workspace(&self, ws: &ScorpioWorkspaceStatus) -> Result<(), ScorpioError> {
        validate_workspace_id(&ws.workspace_id)?;
        if ws.mount_state != ScorpioMountState::Mounted {
            return Err(ScorpioError::InvalidWorkspaceContract {
                reason: format!(
                    "expected mount_state=mounted for '{}', got {:?}",
                    ws.workspace_id, ws.mount_state
                ),
            });
        }
        if !ws.metadata_ready {
            return Err(ScorpioError::InvalidWorkspaceContract {
                reason: format!("expected metadata_ready=true for '{}'", ws.workspace_id),
            });
        }
        let expected_mountpoint = self
            .store_root
            .join(SCORPIO_WORKSPACES_SUBDIR)
            .join(&ws.workspace_id)
            .join("mount");
        let actual_path = Path::new(&ws.mountpoint);
        for comp in actual_path.components() {
            if matches!(comp, Component::ParentDir) {
                return Err(ScorpioError::InvalidWorkspaceContract {
                    reason: format!("mountpoint contains '..': {}", ws.mountpoint),
                });
            }
        }
        if actual_path != expected_mountpoint {
            return Err(ScorpioError::InvalidWorkspaceContract {
                reason: format!(
                    "mountpoint '{}' does not match expected '{}'",
                    ws.mountpoint,
                    expected_mountpoint.display()
                ),
            });
        }
        Ok(())
    }

    async fn list_workspaces_locked(
        &self,
        timeout: Duration,
    ) -> Result<Vec<ScorpioWorkspaceStatus>, ScorpioError> {
        let (status, body) = self
            .send_request("GET", "/v3/workspaces", None, timeout)
            .await?;
        if !status.is_success() {
            return Err(decode_http_status_error(
                "GET",
                "/v3/workspaces",
                status,
                &body,
            ));
        }
        serde_json::from_slice(&body).map_err(|err| ScorpioError::Decode {
            path: "/v3/workspaces".to_owned(),
            reason: err.to_string(),
        })
    }

    async fn destroy_workspace_raw_locked(
        &self,
        workspace_id: &str,
        discard_dirty: bool,
        timeout: Duration,
    ) -> Result<(), ScorpioError> {
        validate_workspace_id(workspace_id)?;
        let path = format!("/v3/workspaces/{workspace_id}/destroy");
        let body =
            serde_json::to_vec(&DestroyWorkspaceRequest { discard_dirty }).map_err(|err| {
                ScorpioError::InvalidInput {
                    reason: format!("serialize destroy request: {err}"),
                }
            })?;
        let (status, resp_body) = self
            .send_request("POST", &path, Some(body), timeout)
            .await?;
        if status == StatusCode::NO_CONTENT || status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(decode_http_status_error("POST", &path, status, &resp_body))
    }

    async fn cleanup_newly_failed_entries_locked(
        &self,
        pre_ids: &HashSet<String>,
        timeout: Duration,
    ) -> (Vec<String>, Vec<String>) {
        let mut cleaned = Vec::new();
        let mut errors = Vec::new();
        let current = match self.list_workspaces_locked(timeout).await {
            Ok(list) => list,
            Err(err) => {
                errors.push(format!("list after failed create: {err}"));
                return (cleaned, errors);
            }
        };
        for ws in current {
            if pre_ids.contains(&ws.workspace_id) {
                continue;
            }
            if ws.mount_state != ScorpioMountState::Failed {
                continue;
            }
            if let Err(err) = validate_workspace_id(&ws.workspace_id) {
                errors.push(format!("invalid failed workspace_id: {err}"));
                continue;
            }
            match self
                .destroy_workspace_raw_locked(&ws.workspace_id, true, timeout)
                .await
            {
                Ok(()) => cleaned.push(ws.workspace_id),
                Err(err) => {
                    errors.push(format!("destroy failed entry '{}': {err}", ws.workspace_id))
                }
            }
        }
        (cleaned, errors)
    }

    async fn send_request(
        &self,
        method: &'static str,
        path: &str,
        json_body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<(StatusCode, Vec<u8>), ScorpioError> {
        self.send_request_with_status(method, path, json_body, timeout)
            .await
            .map_err(|(_, err)| err)
    }

    async fn send_request_with_status(
        &self,
        method: &'static str,
        path: &str,
        json_body: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<(StatusCode, Vec<u8>), (Option<StatusCode>, ScorpioError)> {
        let url = build_endpoint_url(&self.endpoint, path).map_err(|e| (None, e))?;
        let req_method = match method {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            other => {
                return Err((
                    None,
                    ScorpioError::InvalidInput {
                        reason: format!("unsupported HTTP method {other}"),
                    },
                ));
            }
        };
        let mut builder = self.client.request(req_method, url).timeout(timeout);
        if let Some(body) = json_body {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }

        let mut resp = builder.send().await.map_err(|err| {
            (
                None,
                ScorpioError::Transport {
                    method,
                    path: path.to_owned(),
                    is_timeout: err.is_timeout(),
                    message: err.to_string(),
                    response_status: None,
                },
            )
        })?;

        let status = resp.status();
        if status.is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            return Err((
                Some(status),
                ScorpioError::RedirectNotAllowed {
                    status: status.as_u16(),
                    location,
                },
            ));
        }

        if let Some(content_len) = resp.content_length()
            && content_len > self.max_response_bytes as u64
        {
            return Err((
                Some(status),
                ScorpioError::ResponseTooLarge {
                    limit_bytes: self.max_response_bytes,
                },
            ));
        }

        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|err| {
            (
                Some(status),
                ScorpioError::Transport {
                    method,
                    path: path.to_owned(),
                    is_timeout: err.is_timeout(),
                    message: err.to_string(),
                    response_status: Some(status.as_u16()),
                },
            )
        })? {
            if buf.len().saturating_add(chunk.len()) > self.max_response_bytes {
                return Err((
                    Some(status),
                    ScorpioError::ResponseTooLarge {
                        limit_bytes: self.max_response_bytes,
                    },
                ));
            }
            buf.extend_from_slice(&chunk);
        }

        Ok((status, buf))
    }
}

fn remaining_request_timeout(deadline: Instant, http_timeout: Duration) -> Option<Duration> {
    let remaining = deadline.checked_duration_since(Instant::now())?;
    if remaining.is_zero() {
        return None;
    }
    Some(http_timeout.min(remaining))
}

fn inspect_dirty_marker_for_scorpio(path: &Path) -> Result<Option<usize>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "dirty marker {} is a symlink (fail-closed)",
                    path.display()
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!(
                "failed to stat dirty marker {}: {err}",
                path.display()
            ));
        }
    }
    let bytes = fs::read(path)
        .map_err(|err| format!("failed to read dirty marker {}: {err}", path.display()))?;
    let record: DirtyWorkspacesRecord = serde_json::from_slice(&bytes)
        .map_err(|err| format!("corrupt dirty marker {}: {err}", path.display()))?;
    record
        .validate()
        .map_err(|reason| format!("invalid dirty marker {}: {reason}", path.display()))?;
    let scorpio_count = record
        .entries
        .iter()
        .filter(|e| e.backend == WorkspaceBackend::ScorpioFs.as_str())
        .count();
    if scorpio_count > 0 {
        Ok(Some(scorpio_count))
    } else {
        Ok(None)
    }
}

fn build_endpoint_url(base: &Url, path: &str) -> Result<Url, ScorpioError> {
    let mut url = base.clone();
    let trimmed_base = url.path().trim_end_matches('/');
    let full_path = if trimmed_base.is_empty() {
        path.to_owned()
    } else {
        format!("{trimmed_base}{path}")
    };
    url.set_path(&full_path);
    Ok(url)
}

fn validate_store_root(path: &Path) -> Result<(), ScorpioError> {
    if !path.is_absolute() || path == Path::new("/") {
        return Err(ScorpioError::InvalidInput {
            reason: format!(
                "scorpio_store_root must be a non-root absolute path: {}",
                path.display()
            ),
        });
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(ScorpioError::InvalidInput {
                reason: format!(
                    "scorpio_store_root must not contain '..': {}",
                    path.display()
                ),
            });
        }
    }
    Ok(())
}

pub fn validate_workspace_id(workspace_id: &str) -> Result<(), ScorpioError> {
    if workspace_id.is_empty()
        || workspace_id.len() > 128
        || workspace_id == "."
        || workspace_id == ".."
        || workspace_id.contains('/')
        || workspace_id.contains('\\')
        || workspace_id.contains("..")
        || workspace_id.contains('\0')
        || !workspace_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    {
        return Err(ScorpioError::InvalidWorkspaceContract {
            reason: format!("invalid scorpiofs workspace_id '{workspace_id}'"),
        });
    }
    Ok(())
}

fn parse_error_envelope(body: &[u8]) -> (Option<String>, String) {
    if let Ok(env) = serde_json::from_slice::<ScorpioErrorEnvelope>(body) {
        let message = env
            .message
            .unwrap_or_else(|| String::from_utf8_lossy(body).into_owned());
        return (env.code, message);
    }
    let text = String::from_utf8_lossy(body).trim().to_owned();
    (
        None,
        if text.is_empty() {
            "empty error body".to_owned()
        } else {
            text
        },
    )
}

fn decode_http_status_error(
    method: &'static str,
    path: &str,
    status: StatusCode,
    body: &[u8],
) -> ScorpioError {
    let (code, message) = parse_error_envelope(body);
    ScorpioError::HttpStatus {
        method,
        path: path.to_owned(),
        status: status.as_u16(),
        code,
        message,
    }
}

fn lock_unpoisoned<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}
