use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use http::StatusCode;
use orion_contracts::TaskSourceRef;
use orion_contracts::ids::{validate_commit_sha, validate_repo_path};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex;
use url::Url;

pub const DEFAULT_SCORPIO_HTTP_TIMEOUT_SECS: u64 = 60;
pub const MAX_SCORPIO_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
pub const MST2_NAMESPACE_VIEW_DOMAIN: &[u8] = b"mega.mst2.namespaceview\0";
pub const SCORPIO_WORKSPACES_SUBDIR: &str = "workspaces-v3";

#[derive(Debug, Error)]
pub enum ScorpioError {
    #[error("missing_source_ref: buck2 scorpiofs workspace requires task source")]
    MissingSourceRef,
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
    max_response_bytes: usize,
    client: reqwest::Client,
    control_lock: Mutex<()>,
}

impl std::fmt::Debug for ScorpioWorkspaceProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScorpioWorkspaceProvider")
            .field("endpoint", &self.endpoint.as_str())
            .field("store_root", &self.store_root)
            .field("http_timeout", &self.http_timeout)
            .field("max_response_bytes", &self.max_response_bytes)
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
            max_response_bytes: MAX_SCORPIO_RESPONSE_BYTES,
            client,
            control_lock: Mutex::new(()),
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

    pub fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    pub fn store_root(&self) -> &Path {
        &self.store_root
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
    /// - Always sends `{"target":{"kind":"view","view_id":...},"scope":...,"delivery":"full","upper_policy":"private"}`
    ///   and NEVER falls back to `{"kind":"latest"}`.
    /// - Validates `mount_state == "mounted"`, `metadata_ready == true`, and exact mountpoint
    ///   `<scorpio_store_root>/workspaces-v3/<workspace_id>/mount`.
    /// - On deterministic non-2xx (including `500 SNAPSHOT_ERROR`), diffs `GET /v3/workspaces`
    ///   against the pre-create snapshot inside the SAME exclusive mutex and calls
    ///   `POST /v3/workspaces/{id}/destroy` (`discard_dirty: true`) on every newly added
    ///   `MountState::Failed` entry.
    pub async fn create_workspace(
        &self,
        source: Option<&TaskSourceRef>,
    ) -> Result<ProvisionedScorpioWorkspace, ScorpioError> {
        let Some(source) = source else {
            return Err(ScorpioError::MissingSourceRef);
        };
        validate_repo_path(&source.repo_path).map_err(|err| ScorpioError::InvalidInput {
            reason: format!("invalid source.repo_path '{}': {err}", source.repo_path),
        })?;
        let view_id = derive_mst2_view_id(&source.commit_sha)?;

        let _guard = self.control_lock.lock().await;

        // Snapshot existing workspace IDs before POST so deterministic non-2xx cleanup targets
        // strictly newly added `Failed` entries.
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
            .send_request("POST", "/v3/workspaces", Some(req_bytes), self.http_timeout)
            .await
        {
            Ok(pair) => pair,
            Err(
                err @ (ScorpioError::RedirectNotAllowed { .. }
                | ScorpioError::ResponseTooLarge { .. }),
            ) => {
                // Even if the server returned 3xx or an oversized error body, sweep any newly
                // added `Failed` entries inside the same exclusive mutex before failing closed.
                let _ = self
                    .cleanup_newly_failed_entries_locked(&pre_ids, self.http_timeout)
                    .await;
                return Err(err);
            }
            Err(
                err @ ScorpioError::Transport {
                    response_status: Some(code),
                    ..
                },
            ) if !(200..300).contains(&code) => {
                // Server already sent a deterministic non-2xx status before body stream failed.
                let _ = self
                    .cleanup_newly_failed_entries_locked(&pre_ids, self.http_timeout)
                    .await;
                return Err(err);
            }
            Err(err) => return Err(err),
        };

        if !status.is_success() {
            let (code, message) = parse_error_envelope(&body);
            let (cleaned_failed_ids, cleanup_errors) = self
                .cleanup_newly_failed_entries_locked(&pre_ids, self.http_timeout)
                .await;
            return Err(ScorpioError::CreateFailed {
                status: status.as_u16(),
                code,
                message,
                cleaned_failed_ids,
                cleanup_errors,
            });
        }

        let ws: ScorpioWorkspaceStatus =
            serde_json::from_slice(&body).map_err(|err| ScorpioError::Decode {
                path: "/v3/workspaces".to_owned(),
                reason: err.to_string(),
            })?;

        if let Err(contract_err) = self.validate_created_workspace(&ws) {
            // Best-effort cleanup ONLY if `ws.workspace_id` was newly created (never destroy a
            // pre-existing workspace if a malformed response names an existing ID).
            if !pre_ids.contains(&ws.workspace_id)
                && validate_workspace_id(&ws.workspace_id).is_ok()
            {
                let _ = self
                    .destroy_workspace_raw_locked(&ws.workspace_id, true, self.http_timeout)
                    .await;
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

    /// Calls `POST /v3/workspaces/{id}/destroy` with `{"discard_dirty": discard_dirty}` under the
    /// exclusive control lock. Returns `Ok(())` on HTTP `204` or `404`.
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
        let url = build_endpoint_url(&self.endpoint, path)?;
        let req_method = match method {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            other => {
                return Err(ScorpioError::InvalidInput {
                    reason: format!("unsupported HTTP method {other}"),
                });
            }
        };
        let mut builder = self.client.request(req_method, url).timeout(timeout);
        if let Some(body) = json_body {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body);
        }

        let mut resp = builder
            .send()
            .await
            .map_err(|err| ScorpioError::Transport {
                method,
                path: path.to_owned(),
                is_timeout: err.is_timeout(),
                message: err.to_string(),
                response_status: None,
            })?;

        let status = resp.status();
        if status.is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            return Err(ScorpioError::RedirectNotAllowed {
                status: status.as_u16(),
                location,
            });
        }

        if let Some(content_len) = resp.content_length()
            && content_len > self.max_response_bytes as u64
        {
            return Err(ScorpioError::ResponseTooLarge {
                limit_bytes: self.max_response_bytes,
            });
        }

        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|err| ScorpioError::Transport {
            method,
            path: path.to_owned(),
            is_timeout: err.is_timeout(),
            message: err.to_string(),
            response_status: Some(status.as_u16()),
        })? {
            if buf.len().saturating_add(chunk.len()) > self.max_response_bytes {
                return Err(ScorpioError::ResponseTooLarge {
                    limit_bytes: self.max_response_bytes,
                });
            }
            buf.extend_from_slice(&chunk);
        }

        Ok((status, buf))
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
