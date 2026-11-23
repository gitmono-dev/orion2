use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures_util::StreamExt;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue};
use orion_contracts::ids::validate_commit_sha;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::time::Instant;
use url::Url;
use uuid::Uuid;

use crate::config::WorkerConfig;
use crate::libra::validate_repo_path_strict;

/// Default overall timeout (seconds) for an artifact upload (`batch` + object upload + `commit`).
pub const DEFAULT_ARTIFACT_UPLOAD_TIMEOUT_SECS: u64 = 10;
/// Maximum allowed JSON payload size (1 MiB) for artifact summary / requests.
pub const MAX_ARTIFACT_PAYLOAD_BYTES: usize = 1024 * 1024;
/// Maximum response body size (1 MiB) read from Mega2 artifacts endpoints.
pub const MAX_ARTIFACT_RESPONSE_BYTES: usize = 1024 * 1024;
/// Maximum bearer token file size (16 KiB).
const MAX_TOKEN_FILE_BYTES: u64 = 16 * 1024;
/// Maximum sanitized body preview included in failure diagnostics.
const MAX_DIAGNOSTIC_PREVIEW_BYTES: usize = 256;

/// Default Mega2 artifacts namespace for Orion build summaries.
pub const DEFAULT_ARTIFACT_NAMESPACE: &str = "orion-build";
/// Default Mega2 `ArtifactObjectType` label (`task`).
pub const DEFAULT_ARTIFACT_OBJECT_TYPE: &str = "task";
/// Logical path of the minimal build summary JSON within the artifact set.
pub const BUILD_SUMMARY_ARTIFACT_PATH: &str = "build-summary.json";

#[derive(Debug, Error)]
pub enum ArtifactError {
    #[error("ORION_WORKER_UPLOAD_ARTIFACTS=true requires a trusted ORION_WORKER_MEGA2_BASE_URL")]
    MissingBaseUrl,
    #[error("invalid artifact uploader configuration or input: {reason}")]
    InvalidInput { reason: String },
    #[error("failed to construct artifact HTTP client: {reason}")]
    ClientBuild { reason: String },
}

/// Minimal build summary JSON uploaded when `ORION_WORKER_UPLOAD_ARTIFACTS=true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildArtifactSummary {
    pub task_id: String,
    pub attempt_id: String,
    pub worker_id: String,
    pub environment_id: String,
    pub repo_path: String,
    pub commit_sha: String,
    pub targets: Vec<String>,
    pub success: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub finished_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Outcome of a tolerant artifact upload attempt.
///
/// Uploading artifacts is strictly best-effort and MUST NEVER block or abort workspace cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactUploadOutcome {
    /// `ORION_WORKER_UPLOAD_ARTIFACTS=false` (default): zero outbound HTTP requests made.
    SkippedDisabled,
    /// `batch`, object upload (when not already present), and `commit` (`status == "ok"` with
    /// zero `missing_objects`) succeeded against trusted `ORION_WORKER_MEGA2_BASE_URL`.
    Uploaded {
        batch_status: u16,
        commit_status: u16,
        artifact_set_id: String,
        oid: String,
        payload_bytes: usize,
    },
    /// Any validation, token read, HTTP 3xx/4xx/5xx, off-origin upload href, `missing_objects`,
    /// timeout, or transport failure was logged (with secrets redacted) and swallowed so workspace
    /// cleanup proceeds normally.
    Failed {
        stage: &'static str,
        status: Option<u16>,
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize)]
struct ArtifactObjectDescriptor {
    path: String,
    oid: String,
    size: i64,
    content_type: String,
}

#[derive(Debug, Clone, Serialize)]
struct ArtifactBatchRequest {
    namespace: String,
    object_type: String,
    intent: &'static str,
    objects: Vec<ArtifactObjectDescriptor>,
    metadata: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize)]
struct ArtifactLink {
    href: String,
    #[serde(default)]
    #[allow(dead_code)]
    header: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Deserialize)]
struct ArtifactActions {
    #[serde(default)]
    upload: Option<ArtifactLink>,
}

#[derive(Debug, Clone, Deserialize)]
struct ArtifactBatchObjectResponse {
    oid: String,
    exists: bool,
    #[serde(default)]
    actions: Option<ArtifactActions>,
}

#[derive(Debug, Clone, Deserialize)]
struct ArtifactBatchResponse {
    objects: Vec<ArtifactBatchObjectResponse>,
}

#[derive(Debug, Clone, Serialize)]
struct ArtifactFileDescriptor {
    path: String,
    oid: String,
    size: i64,
}

#[derive(Debug, Clone, Serialize)]
struct ArtifactCommitRequest {
    namespace: String,
    object_type: String,
    files: Vec<ArtifactFileDescriptor>,
    metadata: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize)]
struct ArtifactCommitResponse {
    artifact_set_id: String,
    status: String,
    missing_objects: Vec<String>,
}

/// Optional `mega2` build-summary artifact uploader (`WK-17`).
///
/// Disabled by default (`ORION_WORKER_UPLOAD_ARTIFACTS=false`, making zero outbound requests and
/// zero token-file reads). When explicitly enabled, talks strictly to the configured trusted
/// `ORION_WORKER_MEGA2_BASE_URL` origin (`/api/v1/repos/{encoded_repo}/artifacts/{batch,objects/{oid},commit}`)
/// with redirects disabled, zero retries, a 10s overall timeout, and a 1 MiB payload ceiling.
/// All failures are logged with bearer tokens redacted across every structured log field and
/// returned tolerantly without blocking subsequent workspace cleanup.
pub struct ArtifactUploader {
    enabled: bool,
    mega2_base_url: Option<Url>,
    token_file: Option<PathBuf>,
    timeout: Duration,
    max_payload_bytes: usize,
    max_response_bytes: usize,
    client: Option<reqwest::Client>,
}

impl fmt::Debug for ArtifactUploader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArtifactUploader")
            .field("enabled", &self.enabled)
            .field(
                "mega2_base_url",
                &self.mega2_base_url.as_ref().map(Url::as_str),
            )
            .field(
                "token_file",
                &self.token_file.as_ref().map(|_| "[REDACTED]"),
            )
            .field("timeout", &self.timeout)
            .field("max_payload_bytes", &self.max_payload_bytes)
            .field("max_response_bytes", &self.max_response_bytes)
            .finish()
    }
}

impl ArtifactUploader {
    /// Creates a disabled uploader that guarantees zero outbound HTTP requests.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            mega2_base_url: None,
            token_file: None,
            timeout: Duration::from_secs(DEFAULT_ARTIFACT_UPLOAD_TIMEOUT_SECS),
            max_payload_bytes: MAX_ARTIFACT_PAYLOAD_BYTES,
            max_response_bytes: MAX_ARTIFACT_RESPONSE_BYTES,
            client: None,
        }
    }

    /// Constructs an uploader from validated [`WorkerConfig`].
    pub fn from_config(config: &WorkerConfig) -> Result<Self, ArtifactError> {
        Self::new(
            config.upload_artifacts,
            config.mega2_base_url.clone(),
            config.mega2_token_file.clone(),
        )
    }

    /// Constructs an uploader with the default 10s overall timeout.
    pub fn new(
        enabled: bool,
        mega2_base_url: Option<Url>,
        token_file: Option<PathBuf>,
    ) -> Result<Self, ArtifactError> {
        Self::with_timeout(
            enabled,
            mega2_base_url,
            token_file,
            Duration::from_secs(DEFAULT_ARTIFACT_UPLOAD_TIMEOUT_SECS),
        )
    }

    /// Constructs an uploader with an explicit overall timeout.
    pub fn with_timeout(
        enabled: bool,
        mega2_base_url: Option<Url>,
        token_file: Option<PathBuf>,
        timeout: Duration,
    ) -> Result<Self, ArtifactError> {
        if timeout.is_zero() {
            return Err(ArtifactError::InvalidInput {
                reason: "artifact upload timeout must be greater than zero".to_owned(),
            });
        }
        if !enabled {
            return Ok(Self {
                enabled: false,
                mega2_base_url: None,
                token_file: None,
                timeout,
                max_payload_bytes: MAX_ARTIFACT_PAYLOAD_BYTES,
                max_response_bytes: MAX_ARTIFACT_RESPONSE_BYTES,
                client: None,
            });
        }

        let Some(base_url) = mega2_base_url else {
            return Err(ArtifactError::MissingBaseUrl);
        };
        validate_trusted_base_url(&base_url)?;

        if let Some(ref path) = token_file
            && !path.is_absolute()
        {
            return Err(ArtifactError::InvalidInput {
                reason: "mega2 token_file must be an absolute path".to_owned(),
            });
        }

        // Explicitly disable redirects (fail-closed on 3xx) and protocol retries (zero retries
        // on mutating POST/PUT requests).
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .timeout(timeout)
            .build()
            .map_err(|err| ArtifactError::ClientBuild {
                reason: err.to_string(),
            })?;

        Ok(Self {
            enabled: true,
            mega2_base_url: Some(base_url),
            token_file,
            timeout,
            max_payload_bytes: MAX_ARTIFACT_PAYLOAD_BYTES,
            max_response_bytes: MAX_ARTIFACT_RESPONSE_BYTES,
            client: Some(client),
        })
    }

    /// Returns whether artifact uploads are enabled.
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Runs the post-build sequence: performs the best-effort artifact upload and ALWAYS executes
    /// `cleanup` afterwards, regardless of whether the upload skipped, succeeded, or failed.
    pub async fn upload_then_cleanup<F, Fut, T, E>(
        &self,
        summary: &BuildArtifactSummary,
        cleanup: F,
    ) -> (ArtifactUploadOutcome, Result<T, E>)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let upload_outcome = self.upload_build_summary(summary).await;
        let cleanup_outcome = cleanup().await;
        (upload_outcome, cleanup_outcome)
    }

    /// Uploads a minimal build summary JSON to Mega2 (`batch`, same-origin object `PUT` if not
    /// already present, then `commit`) when enabled.
    ///
    /// Always returns an [`ArtifactUploadOutcome`] without propagating errors so callers never
    /// interrupt subsequent workspace cleanup.
    pub async fn upload_build_summary(
        &self,
        summary: &BuildArtifactSummary,
    ) -> ArtifactUploadOutcome {
        if !self.enabled {
            return ArtifactUploadOutcome::SkippedDisabled;
        }

        let (Some(base_url), Some(client)) = (&self.mega2_base_url, &self.client) else {
            return self.record_failure(
                summary,
                "config",
                None,
                "artifact uploader enabled without initialized HTTP client",
                None,
            );
        };

        let deadline = Instant::now() + self.timeout;

        // Read optional bearer token early (after disabled short-circuit, before any network call)
        // so that if any subsequent step fails, even accidental occurrences of the token in
        // metadata fields are redacted from structured logs and failure reasons.
        let bearer_token = match &self.token_file {
            Some(path) => match read_bearer_token_bounded(path, deadline).await {
                Ok(token) => Some(token),
                Err(reason) => {
                    return self.record_failure(summary, "auth", None, &reason, None);
                }
            },
            None => None,
        };
        let secret = bearer_token.as_deref();

        if let Err(err) = validate_commit_sha(&summary.commit_sha) {
            return self.record_failure(
                summary,
                "validate",
                None,
                &format!("invalid commit_sha: {err}"),
                secret,
            );
        }

        let batch_url = match build_artifact_endpoint_url(base_url, &summary.repo_path, "batch") {
            Ok(url) => url,
            Err(err) => {
                return self.record_failure(summary, "validate", None, &err.to_string(), secret);
            }
        };
        let commit_url = match build_artifact_endpoint_url(base_url, &summary.repo_path, "commit") {
            Ok(url) => url,
            Err(err) => {
                return self.record_failure(summary, "validate", None, &err.to_string(), secret);
            }
        };

        let summary_bytes = match serde_json::to_vec(summary) {
            Ok(bytes) => bytes,
            Err(err) => {
                return self.record_failure(
                    summary,
                    "serialize",
                    None,
                    &format!("failed to serialize build summary: {err}"),
                    secret,
                );
            }
        };
        if summary_bytes.len() > self.max_payload_bytes {
            return self.record_failure(
                summary,
                "payload_limit",
                None,
                &format!(
                    "build summary payload ({} bytes) exceeds maximum limit of {} bytes",
                    summary_bytes.len(),
                    self.max_payload_bytes
                ),
                secret,
            );
        }
        let summary_value = match serde_json::to_value(summary) {
            Ok(val) => val,
            Err(err) => {
                return self.record_failure(
                    summary,
                    "serialize",
                    None,
                    &format!("failed to convert build summary to JSON value: {err}"),
                    secret,
                );
            }
        };

        let oid = Uuid::new_v4().to_string();
        let size = match i64::try_from(summary_bytes.len()) {
            Ok(sz) => sz,
            Err(_) => {
                return self.record_failure(
                    summary,
                    "payload_limit",
                    None,
                    "build summary size overflow",
                    secret,
                );
            }
        };

        let batch_req = ArtifactBatchRequest {
            namespace: DEFAULT_ARTIFACT_NAMESPACE.to_owned(),
            object_type: DEFAULT_ARTIFACT_OBJECT_TYPE.to_owned(),
            intent: "upload",
            objects: vec![ArtifactObjectDescriptor {
                path: BUILD_SUMMARY_ARTIFACT_PATH.to_owned(),
                oid: oid.clone(),
                size,
                content_type: "application/json".to_owned(),
            }],
            metadata: summary_value.clone(),
        };
        let batch_body = match serde_json::to_vec(&batch_req) {
            Ok(bytes) => bytes,
            Err(err) => {
                return self.record_failure(
                    summary,
                    "serialize",
                    None,
                    &format!("failed to serialize batch request: {err}"),
                    secret,
                );
            }
        };
        if batch_body.len() > self.max_payload_bytes {
            return self.record_failure(
                summary,
                "payload_limit",
                None,
                &format!(
                    "batch request payload ({} bytes) exceeds maximum limit of {} bytes",
                    batch_body.len(),
                    self.max_payload_bytes
                ),
                secret,
            );
        }

        let commit_req = ArtifactCommitRequest {
            namespace: DEFAULT_ARTIFACT_NAMESPACE.to_owned(),
            object_type: DEFAULT_ARTIFACT_OBJECT_TYPE.to_owned(),
            files: vec![ArtifactFileDescriptor {
                path: BUILD_SUMMARY_ARTIFACT_PATH.to_owned(),
                oid: oid.clone(),
                size,
            }],
            metadata: summary_value,
        };
        let commit_body = match serde_json::to_vec(&commit_req) {
            Ok(bytes) => bytes,
            Err(err) => {
                return self.record_failure(
                    summary,
                    "serialize",
                    None,
                    &format!("failed to serialize commit request: {err}"),
                    secret,
                );
            }
        };
        if commit_body.len() > self.max_payload_bytes {
            return self.record_failure(
                summary,
                "payload_limit",
                None,
                &format!(
                    "commit request payload ({} bytes) exceeds maximum limit of {} bytes",
                    commit_body.len(),
                    self.max_payload_bytes
                ),
                secret,
            );
        }

        let auth_header = match secret {
            Some(tok) => match build_bearer_header(tok) {
                Ok(val) => Some(val),
                Err(reason) => {
                    return self.record_failure(summary, "auth", None, &reason, secret);
                }
            },
            None => None,
        };

        // 1. Negotiate batch upload.
        let (batch_status, batch_resp_bytes) = match self
            .send_bounded(
                client,
                reqwest::Method::POST,
                &batch_url,
                "application/json",
                batch_body,
                auth_header.as_ref(),
                deadline,
                secret,
            )
            .await
        {
            Ok(res) => res,
            Err((status, reason)) => {
                return self.record_failure(summary, "batch", status, &reason, secret);
            }
        };

        let batch_resp: ArtifactBatchResponse = match serde_json::from_slice(&batch_resp_bytes) {
            Ok(parsed) => parsed,
            Err(err) => {
                return self.record_failure(
                    summary,
                    "batch",
                    Some(batch_status),
                    &format!("failed to decode batch response JSON: {err}"),
                    secret,
                );
            }
        };

        let Some(batch_obj) = batch_resp.objects.iter().find(|o| o.oid == oid) else {
            return self.record_failure(
                summary,
                "batch",
                Some(batch_status),
                "batch response omitted requested artifact object oid",
                secret,
            );
        };

        // 2. If the object does not yet exist on Mega2, upload the summary JSON bytes strictly to
        //    the trusted `ORION_WORKER_MEGA2_BASE_URL` origin (same-origin `actions.upload.href`
        //    or fallback `PUT /api/v1/repos/{repo}/artifacts/objects/{oid}`).
        if !batch_obj.exists {
            let upload_url = match batch_obj
                .actions
                .as_ref()
                .and_then(|a| a.upload.as_ref())
                .map(|link| link.href.as_str())
            {
                Some(href) => {
                    match resolve_same_origin_upload_url(base_url, &summary.repo_path, &oid, href) {
                        Ok(url) => url,
                        Err(err) => {
                            return self.record_failure(
                                summary,
                                "upload",
                                None,
                                &err.to_string(),
                                secret,
                            );
                        }
                    }
                }
                None => match build_artifact_object_url(base_url, &summary.repo_path, &oid) {
                    Ok(url) => url,
                    Err(err) => {
                        return self.record_failure(
                            summary,
                            "upload",
                            None,
                            &err.to_string(),
                            secret,
                        );
                    }
                },
            };

            if let Err((status, reason)) = self
                .send_bounded(
                    client,
                    reqwest::Method::PUT,
                    &upload_url,
                    "application/octet-stream",
                    summary_bytes.clone(),
                    auth_header.as_ref(),
                    deadline,
                    secret,
                )
                .await
            {
                return self.record_failure(summary, "upload", status, &reason, secret);
            }
        }

        // 3. Commit the artifact set manifest and verify Mega2 reports `status == "ok"` with zero
        //    `missing_objects`.
        let (commit_status, commit_resp_bytes) = match self
            .send_bounded(
                client,
                reqwest::Method::POST,
                &commit_url,
                "application/json",
                commit_body,
                auth_header.as_ref(),
                deadline,
                secret,
            )
            .await
        {
            Ok(res) => res,
            Err((status, reason)) => {
                return self.record_failure(summary, "commit", status, &reason, secret);
            }
        };

        let commit_resp: ArtifactCommitResponse = match serde_json::from_slice(&commit_resp_bytes) {
            Ok(parsed) => parsed,
            Err(err) => {
                return self.record_failure(
                    summary,
                    "commit",
                    Some(commit_status),
                    &format!("failed to decode commit response JSON: {err}"),
                    secret,
                );
            }
        };

        if commit_resp.status != "ok" || !commit_resp.missing_objects.is_empty() {
            return self.record_failure(
                summary,
                "commit",
                Some(commit_status),
                &format!(
                    "commit did not succeed (status={}, missing_objects={})",
                    commit_resp.status,
                    commit_resp.missing_objects.len()
                ),
                secret,
            );
        }

        ArtifactUploadOutcome::Uploaded {
            batch_status,
            commit_status,
            artifact_set_id: sanitize_text(&commit_resp.artifact_set_id, secret),
            oid,
            payload_bytes: summary_bytes.len(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_bounded(
        &self,
        client: &reqwest::Client,
        method: reqwest::Method,
        url: &Url,
        content_type: &'static str,
        body: Vec<u8>,
        auth_header: Option<&HeaderValue>,
        deadline: Instant,
        secret: Option<&str>,
    ) -> Result<(u16, Vec<u8>), (Option<u16>, String)> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| {
                (
                    None,
                    format!("artifact upload timed out after {:?}", self.timeout),
                )
            })?;
        if remaining.is_zero() {
            return Err((
                None,
                format!("artifact upload timed out after {:?}", self.timeout),
            ));
        }

        let mut req = client
            .request(method, url.clone())
            .header(CONTENT_TYPE, content_type)
            .body(body)
            .timeout(remaining);
        if let Some(header_val) = auth_header {
            req = req.header(AUTHORIZATION, header_val.clone());
        }

        let resp = match tokio::time::timeout_at(deadline, req.send()).await {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) => {
                let msg = if err.is_timeout() {
                    format!("HTTP request timed out after {:?}", self.timeout)
                } else {
                    sanitize_text(&err.to_string(), secret)
                };
                return Err((None, msg));
            }
            Err(_) => {
                return Err((
                    None,
                    format!("HTTP request timed out after {:?}", self.timeout),
                ));
            }
        };

        let status = resp.status();
        let status_code = status.as_u16();

        if status.is_redirection() {
            let location = resp
                .headers()
                .get(http::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(|s| sanitize_text(s, secret));
            return Err((
                Some(status_code),
                format!("HTTP redirect not allowed (status {status_code}, location={location:?})"),
            ));
        }

        let resp_bytes =
            read_response_bounded(resp, self.max_response_bytes, deadline, self.timeout)
                .await
                .map_err(|msg| (Some(status_code), sanitize_text(&msg, secret)))?;

        if !status.is_success() {
            let preview = sanitize_preview(&resp_bytes, secret);
            return Err((
                Some(status_code),
                format!("HTTP {status_code} error: {preview}"),
            ));
        }

        Ok((status_code, resp_bytes))
    }

    fn record_failure(
        &self,
        summary: &BuildArtifactSummary,
        stage: &'static str,
        status: Option<u16>,
        raw_reason: &str,
        secret: Option<&str>,
    ) -> ArtifactUploadOutcome {
        let reason = sanitize_text(raw_reason, secret);
        let task_id = sanitize_text(&summary.task_id, secret);
        let attempt_id = sanitize_text(&summary.attempt_id, secret);
        let repo_path = sanitize_text(&summary.repo_path, secret);
        tracing::warn!(
            stage,
            status = ?status,
            task_id = %task_id,
            attempt_id = %attempt_id,
            repo_path = %repo_path,
            reason = %reason,
            "optional artifact upload failed; continuing without blocking workspace cleanup"
        );
        ArtifactUploadOutcome::Failed {
            stage,
            status,
            reason,
        }
    }
}

/// Validates a trusted `ORION_WORKER_MEGA2_BASE_URL` (http/https, host present, no userinfo,
/// no query or fragment, and root path `""` or `"/"` so artifact endpoints resolve strictly to
/// `/api/v1/repos/{encoded_repo}/artifacts/...`).
pub fn validate_trusted_base_url(base_url: &Url) -> Result<(), ArtifactError> {
    if base_url.scheme() != "http" && base_url.scheme() != "https" {
        return Err(ArtifactError::InvalidInput {
            reason: format!(
                "mega2_base_url must use http or https scheme: {}",
                base_url.scheme()
            ),
        });
    }
    if base_url.host_str().is_none() {
        return Err(ArtifactError::InvalidInput {
            reason: "mega2_base_url must contain a valid host".to_owned(),
        });
    }
    if !base_url.username().is_empty() || base_url.password().is_some() {
        return Err(ArtifactError::InvalidInput {
            reason: "mega2_base_url must not embed credentials".to_owned(),
        });
    }
    if base_url.query().is_some() || base_url.fragment().is_some() {
        return Err(ArtifactError::InvalidInput {
            reason: "mega2_base_url must not contain query or fragment".to_owned(),
        });
    }
    if !matches!(base_url.path(), "" | "/") {
        return Err(ArtifactError::InvalidInput {
            reason: format!(
                "mega2_base_url must not contain a non-root path prefix: {}",
                base_url.path()
            ),
        });
    }
    Ok(())
}

/// Builds a Mega2 artifacts endpoint URL (`POST /api/v1/repos/{encoded_repo}/artifacts/{action}`)
/// strictly anchored to the trusted `base_url` origin.
pub fn build_artifact_endpoint_url(
    base_url: &Url,
    repo_path: &str,
    action: &str,
) -> Result<Url, ArtifactError> {
    validate_trusted_base_url(base_url)?;
    if action != "batch" && action != "commit" {
        return Err(ArtifactError::InvalidInput {
            reason: format!("unsupported artifact action '{action}'"),
        });
    }
    let encoded_repo = encode_validated_repo(repo_path)?;
    let mut url = base_url.clone();
    url.set_path(&format!("/api/v1/repos/{encoded_repo}/artifacts/{action}"));
    url.set_query(None);
    url.set_fragment(None);
    ensure_same_origin(base_url, &url)?;
    Ok(url)
}

fn build_artifact_object_url(
    base_url: &Url,
    repo_path: &str,
    oid: &str,
) -> Result<Url, ArtifactError> {
    validate_trusted_base_url(base_url)?;
    if Uuid::parse_str(oid).is_err() {
        return Err(ArtifactError::InvalidInput {
            reason: "artifact object oid must be a valid UUID".to_owned(),
        });
    }
    let encoded_repo = encode_validated_repo(repo_path)?;
    let mut url = base_url.clone();
    url.set_path(&format!(
        "/api/v1/repos/{encoded_repo}/artifacts/objects/{oid}"
    ));
    url.set_query(None);
    url.set_fragment(None);
    ensure_same_origin(base_url, &url)?;
    Ok(url)
}

fn resolve_same_origin_upload_url(
    base_url: &Url,
    repo_path: &str,
    oid: &str,
    href: &str,
) -> Result<Url, ArtifactError> {
    let expected = build_artifact_object_url(base_url, repo_path, oid)?;
    let resolved = if href.starts_with('/') {
        base_url
            .join(href)
            .map_err(|err| ArtifactError::InvalidInput {
                reason: format!("invalid relative upload href: {err}"),
            })?
    } else {
        Url::parse(href).map_err(|err| ArtifactError::InvalidInput {
            reason: format!("invalid upload href URL: {err}"),
        })?
    };
    if !resolved.username().is_empty() || resolved.password().is_some() {
        return Err(ArtifactError::InvalidInput {
            reason: "upload href must not embed credentials".to_owned(),
        });
    }
    ensure_same_origin(base_url, &resolved)?;
    if resolved.path() != expected.path()
        || resolved.query().is_some()
        || resolved.fragment().is_some()
    {
        return Err(ArtifactError::InvalidInput {
            reason: format!(
                "upload href must exactly match expected object endpoint {}, got {}",
                expected.path(),
                resolved.path()
            ),
        });
    }
    Ok(resolved)
}

fn ensure_same_origin(base_url: &Url, candidate: &Url) -> Result<(), ArtifactError> {
    if candidate.scheme() != base_url.scheme()
        || candidate.host_str() != base_url.host_str()
        || candidate.port_or_known_default() != base_url.port_or_known_default()
    {
        return Err(ArtifactError::InvalidInput {
            reason: "artifact URL drifted outside trusted mega2_base_url origin".to_owned(),
        });
    }
    Ok(())
}

fn encode_validated_repo(repo_path: &str) -> Result<String, ArtifactError> {
    validate_repo_path_strict(repo_path).map_err(|err| ArtifactError::InvalidInput {
        reason: err.to_string(),
    })?;
    let trimmed_repo = repo_path.trim_start_matches('/');
    if trimmed_repo.is_empty() {
        return Err(ArtifactError::InvalidInput {
            reason: "repo_path must not be root '/'".to_owned(),
        });
    }
    Ok(percent_encode_repo_segment(trimmed_repo))
}

/// Percent-encodes a validated repo identifier as a single URL path segment (encoding `/` as
/// `%2F`, matching `mega2`'s `/api/v1/repos/{repo}/artifacts/{batch,commit}` contract).
fn percent_encode_repo_segment(repo: &str) -> String {
    let mut out = String::with_capacity(repo.len() + 8);
    for byte in repo.bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(char::from(byte));
        } else {
            out.push('%');
            let hi = (byte >> 4) & 0x0f;
            let lo = byte & 0x0f;
            out.push(hex_upper(hi));
            out.push(hex_upper(lo));
        }
    }
    out
}

fn hex_upper(nibble: u8) -> char {
    match nibble {
        0..=9 => char::from(b'0' + nibble),
        10..=15 => char::from(b'A' + (nibble - 10)),
        _ => '0',
    }
}

async fn read_bearer_token_bounded(path: &Path, deadline: Instant) -> Result<String, String> {
    let read_fut = async move {
        let file = tokio::fs::File::open(path)
            .await
            .map_err(|_| "failed to open mega2 token file".to_owned())?;
        let meta = file
            .metadata()
            .await
            .map_err(|_| "failed to stat mega2 token file".to_owned())?;
        if !meta.is_file() {
            return Err("mega2 token_file must be a regular file".to_owned());
        }
        if meta.len() > MAX_TOKEN_FILE_BYTES {
            return Err(format!(
                "mega2 token file exceeds maximum size of {MAX_TOKEN_FILE_BYTES} bytes"
            ));
        }
        let mut buf = Vec::new();
        file.take(MAX_TOKEN_FILE_BYTES + 1)
            .read_to_end(&mut buf)
            .await
            .map_err(|_| "failed to read mega2 token file".to_owned())?;
        if (buf.len() as u64) > MAX_TOKEN_FILE_BYTES {
            return Err(format!(
                "mega2 token file exceeds maximum size of {MAX_TOKEN_FILE_BYTES} bytes"
            ));
        }
        let raw =
            String::from_utf8(buf).map_err(|_| "mega2 token file is not valid UTF-8".to_owned())?;
        let token = raw.trim_end_matches(['\r', '\n']).to_owned();
        if token.is_empty() {
            return Err("mega2 token file is empty".to_owned());
        }
        if token.bytes().any(|b| b <= 0x20 || b >= 0x7f) {
            return Err(
                "mega2 bearer token contains illegal whitespace or non-ASCII control characters"
                    .to_owned(),
            );
        }
        Ok(token)
    };

    tokio::time::timeout_at(deadline, read_fut)
        .await
        .map_err(|_| "reading mega2 token file timed out".to_owned())?
}

fn build_bearer_header(token: &str) -> Result<HeaderValue, String> {
    let mut val = HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| "failed to construct Authorization header from bearer token".to_owned())?;
    val.set_sensitive(true);
    Ok(val)
}

async fn read_response_bounded(
    resp: reqwest::Response,
    limit: usize,
    deadline: Instant,
    overall_timeout: Duration,
) -> Result<Vec<u8>, String> {
    let mut stream = resp.bytes_stream();
    let mut out = Vec::new();
    while let Some(chunk_res) = tokio::time::timeout_at(deadline, stream.next())
        .await
        .map_err(|_| format!("reading response body timed out after {overall_timeout:?}"))?
    {
        let chunk = chunk_res.map_err(|err| format!("failed reading response body: {err}"))?;
        if out.len().saturating_add(chunk.len()) > limit {
            return Err(format!("response body exceeded limit of {limit} bytes"));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Redacts any occurrence of `secret` and strips ASCII control characters so logs and error
/// strings remain safe and structured.
pub fn sanitize_text(input: &str, secret: Option<&str>) -> String {
    let redacted = match secret {
        Some(tok) if !tok.is_empty() => input.replace(tok, "[REDACTED]"),
        _ => input.to_owned(),
    };
    redacted
        .chars()
        .map(|c| if c.is_control() && c != ' ' { ' ' } else { c })
        .collect()
}

fn sanitize_preview(bytes: &[u8], secret: Option<&str>) -> String {
    let raw = String::from_utf8_lossy(bytes);
    let sanitized = sanitize_text(&raw, secret);
    if sanitized.len() <= MAX_DIAGNOSTIC_PREVIEW_BYTES {
        sanitized
    } else {
        let mut end = MAX_DIAGNOSTIC_PREVIEW_BYTES;
        while end > 0 && !sanitized.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &sanitized[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_disabled_and_endpoint_url_validation() {
        let uploader = ArtifactUploader::disabled();
        assert!(!uploader.is_enabled());

        let base = Url::parse("http://mega2:8000").expect("base");
        let batch_url =
            build_artifact_endpoint_url(&base, "/org/orion2", "batch").expect("batch url");
        assert_eq!(
            batch_url.as_str(),
            "http://mega2:8000/api/v1/repos/org%2Forion2/artifacts/batch"
        );
        let commit_url =
            build_artifact_endpoint_url(&base, "/org/orion2", "commit").expect("commit url");
        assert_eq!(
            commit_url.as_str(),
            "http://mega2:8000/api/v1/repos/org%2Forion2/artifacts/commit"
        );

        // Non-root path prefix on mega2_base_url is rejected so paths stay strictly `/api/v1/...`.
        let prefixed = Url::parse("https://mega2.internal/prefix/").expect("prefixed");
        assert!(build_artifact_endpoint_url(&prefixed, "/team/app", "batch").is_err());
        assert!(ArtifactUploader::new(true, Some(prefixed), None).is_err());

        for bad_repo in [
            "",
            "/",
            "no-leading-slash",
            "/repo/../escape",
            "/repo?x=1",
            "/repo#frag",
            "/repo@evil",
            "/repo\\win",
        ] {
            assert!(
                build_artifact_endpoint_url(&base, bad_repo, "batch").is_err(),
                "expected repo_path '{bad_repo}' to fail"
            );
        }
        assert!(build_artifact_endpoint_url(&base, "/org/orion2", "delete").is_err());

        // Off-origin, wrong-repo, wrong-oid, extra-segment, or query-bearing upload href must be rejected.
        let oid = "00000000-0000-0000-0000-000000000001";
        assert!(
            resolve_same_origin_upload_url(
                &base,
                "/org/orion2",
                oid,
                "http://evil.invalid:8000/api/v1/repos/org%2Forion2/artifacts/objects/00000000-0000-0000-0000-000000000001"
            )
            .is_err()
        );
        assert!(
            resolve_same_origin_upload_url(
                &base,
                "/org/orion2",
                oid,
                "http://mega2:8000/other/path"
            )
            .is_err()
        );
        assert!(
            resolve_same_origin_upload_url(
                &base,
                "/org/orion2",
                oid,
                "/api/v1/repos/org%2Forion2/artifacts/objects/00000000-0000-0000-0000-000000000001/extra"
            )
            .is_err()
        );
        assert!(
            resolve_same_origin_upload_url(
                &base,
                "/org/orion2",
                oid,
                "/api/v1/repos/other%2Frepo/artifacts/objects/00000000-0000-0000-0000-000000000001"
            )
            .is_err()
        );
        assert!(
            resolve_same_origin_upload_url(
                &base,
                "/org/orion2",
                oid,
                "/api/v1/repos/org%2Forion2/artifacts/objects/00000000-0000-0000-0000-000000000002"
            )
            .is_err()
        );
        assert!(
            resolve_same_origin_upload_url(
                &base,
                "/org/orion2",
                oid,
                "/api/v1/repos/org%2Forion2/artifacts/objects/00000000-0000-0000-0000-000000000001?sig=1"
            )
            .is_err()
        );
        let ok_href = resolve_same_origin_upload_url(
            &base,
            "/org/orion2",
            oid,
            "/api/v1/repos/org%2Forion2/artifacts/objects/00000000-0000-0000-0000-000000000001",
        )
        .expect("same-origin exact object upload href");
        assert_eq!(
            ok_href.as_str(),
            "http://mega2:8000/api/v1/repos/org%2Forion2/artifacts/objects/00000000-0000-0000-0000-000000000001"
        );

        // Commit response strictly requires `missing_objects` (no silent default).
        assert!(
            serde_json::from_str::<ArtifactCommitResponse>(
                r#"{"artifact_set_id":"set-1","status":"ok"}"#
            )
            .is_err()
        );

        let bad_base = Url::parse("http://user:pass@mega2:8000").expect("bad base");
        assert!(ArtifactUploader::new(true, Some(bad_base), None).is_err());
        assert!(matches!(
            ArtifactUploader::new(true, None, None),
            Err(ArtifactError::MissingBaseUrl)
        ));
    }

    #[test]
    fn debug_and_sanitization_redact_bearer_secrets() {
        let base = Url::parse("http://mega2:8000").expect("base");
        let uploader = ArtifactUploader::new(
            true,
            Some(base),
            Some(PathBuf::from("/run/secrets/mega_bearer_tok")),
        )
        .expect("uploader");

        let dbg = format!("{uploader:?}");
        assert!(!dbg.contains("/run/secrets/mega_bearer_tok"));
        assert!(dbg.contains("[REDACTED]"));

        let secret = "mega-super-secret-token-98765";
        let sanitized = sanitize_text(
            "upstream rejected Bearer mega-super-secret-token-98765\nnext line",
            Some(secret),
        );
        assert!(!sanitized.contains(secret));
        assert!(sanitized.contains("[REDACTED]"));
        assert!(!sanitized.contains('\n'));
    }

    #[tokio::test]
    async fn oversized_summary_fails_locally_without_network_call() {
        let base = Url::parse("http://127.0.0.1:9").expect("base");
        let uploader = ArtifactUploader::new(true, Some(base), None).expect("uploader");
        let summary = BuildArtifactSummary {
            task_id: "task-oversized".to_owned(),
            attempt_id: "attempt-1".to_owned(),
            worker_id: "worker-1".to_owned(),
            environment_id: "env-1".to_owned(),
            repo_path: "/org/orion2".to_owned(),
            commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            targets: vec!["//smoke:ok".to_owned()],
            success: true,
            exit_code: Some(0),
            duration_ms: 42,
            finished_at: "2026-11-23T00:00:00Z".to_owned(),
            notes: Some("x".repeat(MAX_ARTIFACT_PAYLOAD_BYTES + 128)),
        };

        let outcome = uploader.upload_build_summary(&summary).await;
        match outcome {
            ArtifactUploadOutcome::Failed {
                stage,
                status,
                reason,
            } => {
                assert_eq!(stage, "payload_limit");
                assert_eq!(status, None);
                assert!(reason.contains("exceeds maximum limit"));
            }
            other => panic!("expected payload_limit failure, got {other:?}"),
        }
    }
}
