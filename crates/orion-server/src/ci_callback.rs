//! Durable, `lease_epoch`-fenced background dispatcher for `ci_callback_outbox`
//! (`PUT {base}/api/v1/cl/{link}/checks/ci`).

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use axum::http::HeaderMap;
use chrono::{SecondsFormat, TimeDelta, Utc};
use orion_contracts::ErrorEnvelope;
use orion_contracts::ids::validate_id;
use orion_db::{
    CI_OUTBOX_REDRIVE_LIMIT_MAX, CiCallbackOutboxRecord, OrionDb, RandomIdGenerator, SystemClock,
};
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::JoinSet;

use crate::AppState;
use crate::config::Mega2CallbackConfig;
use crate::http::{ApiError, authorize, jwt_error, request_error, submit_error};
use crate::mega2_webhook::{compute_canonical_v2_signature, sha256_hex};

/// Canonical HTTP path for operator-triggered dead-letter CI callback outbox redrive.
pub const MEGA2_OUTBOX_REDRIVE_PATH: &str = "/v1/integrations/mega2/outbox/redrive";

const DEFAULT_REDRIVE_LIMIT: u32 = 50;

/// Maximum delivery attempts before a retryable callback transitions to `dead_letter`.
pub const CI_CALLBACK_MAX_ATTEMPTS: i32 = 20;

/// Exponential backoff bounds for retryable callback errors (`2s..=60s`).
pub const CI_CALLBACK_BACKOFF_MIN_SECS: u64 = 2;
pub const CI_CALLBACK_BACKOFF_MAX_SECS: u64 = 60;

const POLL_FALLBACK_INTERVAL: Duration = Duration::from_secs(2);

/// Deterministic JSON body sent to `PUT /api/v1/cl/{link}/checks/ci`.
///
/// `occurred_at` is derived from immutable `ci_callback_outbox.created_at` so retries and
/// redrives preserve byte-identical `raw_http_body_bytes` for the same `X-Orion-Nonce` while
/// recomputing fresh `X-Orion-Timestamp` and `X-Orion-Signature-V2` headers (`ADR-CLB-02`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CiCallbackPayload {
    pub commit_sha: String,
    pub head_revision: i64,
    pub task_id: String,
    pub attempt_id: String,
    pub ci_generation: i64,
    pub status: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details_url: Option<String>,
    pub occurred_at: String,
}

#[derive(Debug, Deserialize)]
struct Mega2ErrorCodeOnly {
    #[serde(default)]
    code: Option<String>,
}

/// Computes bounded exponential backoff (`2s, 4s, 8s, 16s, 32s, 60s, ...`).
pub fn compute_backoff_secs(attempt_count: i32) -> u64 {
    let shift = attempt_count.clamp(0, 5) as u32;
    CI_CALLBACK_BACKOFF_MIN_SECS
        .saturating_mul(1u64 << shift)
        .min(CI_CALLBACK_BACKOFF_MAX_SECS)
}

/// Builds the deterministic payload for a claimed `ci_callback_outbox` record.
pub fn build_callback_payload(
    config: &Mega2CallbackConfig,
    record: &CiCallbackOutboxRecord,
) -> CiCallbackPayload {
    let details_url = config.details_url_base().map(|base| {
        format!(
            "{base}/workspace/cls/{}/checks?task_id={}&attempt_id={}",
            record.cl_link, record.task_id, record.attempt_id
        )
    });
    CiCallbackPayload {
        commit_sha: record.commit_sha.clone(),
        head_revision: record.head_revision,
        task_id: record.task_id.clone(),
        attempt_id: record.attempt_id.clone(),
        ci_generation: record.ci_generation,
        status: record.status.clone(),
        summary: record.summary.clone(),
        details_url,
        occurred_at: record.created_at.to_rfc3339_opts(SecondsFormat::Secs, true),
    }
}

/// Generates a unique valid Orion ID for a dispatcher instance's `lease_owner`.
pub fn generate_lease_owner() -> String {
    let mut bytes = [0u8; 8];
    if getrandom::getrandom(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        return format!("ci-disp-{:016x}", nanos as u64);
    }
    let val = u64::from_be_bytes(bytes);
    format!("ci-disp-{val:016x}")
}

/// Reusable `lease_epoch`-fenced CI callback dispatcher.
#[derive(Clone)]
pub struct CiCallbackDispatcher {
    db: Arc<OrionDb<SystemClock, RandomIdGenerator>>,
    config: Mega2CallbackConfig,
    client: reqwest::Client,
    lease_owner: String,
}

impl CiCallbackDispatcher {
    pub fn new(
        db: Arc<OrionDb<SystemClock, RandomIdGenerator>>,
        config: Mega2CallbackConfig,
        lease_owner: String,
    ) -> Result<Self, ErrorEnvelope> {
        orion_contracts::ids::validate_id("lease_owner", &lease_owner)?;
        let client = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(config.callback_timeout_secs()))
            .build()
            .map_err(|_| {
                ErrorEnvelope::new(
                    ErrorEnvelope::UNAVAILABLE,
                    "failed to build CI callback HTTP client",
                )
            })?;
        Ok(Self {
            db,
            config,
            client,
            lease_owner,
        })
    }

    pub fn lease_owner(&self) -> &str {
        &self.lease_owner
    }

    /// Claims up to `max_in_flight` (`<= 16`) due rows and dispatches them concurrently via a
    /// bounded `JoinSet`. Returns the number of claimed rows.
    pub async fn dispatch_once(&self) -> Result<usize, ErrorEnvelope> {
        let now = Utc::now();
        let claimed = self
            .db
            .claim_due_ci_callbacks(
                self.config.max_in_flight(),
                &self.lease_owner,
                self.config.outbox_lease_secs() as i64,
                now,
            )
            .await?;
        let count = claimed.len();
        if count == 0 {
            return Ok(0);
        }

        let mut join_set = JoinSet::new();
        for record in claimed {
            let dispatcher = self.clone();
            join_set.spawn(async move {
                let _ = dispatcher.deliver_claimed_row(&record).await;
            });
        }
        while join_set.join_next().await.is_some() {}
        Ok(count)
    }

    /// Delivers a single already-claimed `ci_callback_outbox` record and applies its
    /// `lease_epoch`-fenced DB state transition.
    pub async fn deliver_claimed_row(
        &self,
        record: &CiCallbackOutboxRecord,
    ) -> Result<(), ErrorEnvelope> {
        let normalized_path = format!("/api/v1/cl/{}/checks/ci", record.cl_link);
        let target_url = format!("{}{normalized_path}", self.config.base_url());

        // Freeze serialized JSON payload bytes into `ci_callback_outbox.payload_json` before the
        // first HTTP attempt so retries and redrives preserve byte-identical `body_sha256` for the
        // same immutable `X-Orion-Nonce` even across restarts or `ORION_MEGA2_DETAILS_URL_BASE` changes.
        let body_json = match &record.payload_json {
            Some(frozen) => frozen.clone(),
            None => {
                let payload = build_callback_payload(&self.config, record);
                let candidate = serde_json::to_string(&payload).map_err(|_| {
                    ErrorEnvelope::new(
                        ErrorEnvelope::INVALID_REQUEST,
                        "failed to encode CI callback payload",
                    )
                })?;
                let Some(frozen) = self
                    .db
                    .freeze_ci_callback_payload(
                        record.id,
                        &self.lease_owner,
                        record.lease_epoch,
                        &candidate,
                        Utc::now(),
                    )
                    .await?
                else {
                    // Lease was lost or expired before sending; abort cleanly without HTTP call.
                    return Ok(());
                };
                frozen
            }
        };
        let body_bytes = body_json.into_bytes();
        let body_sha256 = sha256_hex(&body_bytes);

        // Fresh timestamp and canonical V2 signature on EVERY delivery attempt (ADR-CLB-02).
        let timestamp_ascii = Utc::now().timestamp().to_string();
        let signature_v2 = compute_canonical_v2_signature(
            self.config.secret(),
            "PUT",
            &normalized_path,
            &timestamp_ascii,
            &record.nonce,
            "",
            &body_sha256,
        );

        let send_result = self
            .client
            .put(&target_url)
            .header("content-type", "application/json")
            .header("x-orion-timestamp", &timestamp_ascii)
            .header("x-orion-nonce", &record.nonce)
            .header("x-orion-signature-v2", &signature_v2)
            .body(body_bytes)
            .send()
            .await;

        let now = Utc::now();
        match send_result {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    let _ = self
                        .db
                        .mark_ci_callback_delivered(
                            record.id,
                            &self.lease_owner,
                            record.lease_epoch,
                            None,
                            now,
                        )
                        .await?;
                    return Ok(());
                }

                if let Some(reason) = recognize_permanent_error(status, resp).await {
                    let updated = self
                        .db
                        .mark_ci_callback_delivered(
                            record.id,
                            &self.lease_owner,
                            record.lease_epoch,
                            Some(&reason),
                            now,
                        )
                        .await?;
                    let event = serde_json::json!({
                        "event": "ci_callback.permanent_stop",
                        "outbox_id": record.id,
                        "cl_link": record.cl_link,
                        "status": status.as_u16(),
                        "reason": reason,
                        "lease_applied": updated,
                    });
                    eprintln!("{event}");
                    return Ok(());
                }

                let err_summary = format!("retryable_http_{}", status.as_u16());
                self.record_retryable_failure(record, &err_summary, now)
                    .await
            }
            Err(err) => {
                let kind = if err.is_timeout() {
                    "transport_timeout"
                } else if err.is_connect() {
                    "transport_connect_error"
                } else {
                    "transport_error"
                };
                self.record_retryable_failure(record, kind, now).await
            }
        }
    }

    async fn record_retryable_failure(
        &self,
        record: &CiCallbackOutboxRecord,
        err_summary: &str,
        now: chrono::DateTime<Utc>,
    ) -> Result<(), ErrorEnvelope> {
        let next_attempt_count = record.attempt_count.saturating_add(1);
        if next_attempt_count >= CI_CALLBACK_MAX_ATTEMPTS {
            let _ = self
                .db
                .mark_ci_callback_dead_letter(
                    record.id,
                    &self.lease_owner,
                    record.lease_epoch,
                    err_summary,
                    now,
                )
                .await?;
        } else {
            let backoff_secs = compute_backoff_secs(record.attempt_count);
            let next_retry_at = now + TimeDelta::seconds(backoff_secs as i64);
            let _ = self
                .db
                .reschedule_ci_callback(
                    record.id,
                    &self.lease_owner,
                    record.lease_epoch,
                    next_retry_at,
                    err_summary,
                    now,
                )
                .await?;
        }
        Ok(())
    }
}

/// Recognizes ONLY explicit, contract-defined permanent Mega2 CI callback rejection codes so
/// proxy-generated 404s, misrouted endpoints, malformed bodies, or unknown 409s are never
/// silently discarded and instead remain retryable / dead-lettered.
async fn recognize_permanent_error(
    status: reqwest::StatusCode,
    resp: reqwest::Response,
) -> Option<String> {
    if status != reqwest::StatusCode::CONFLICT && status != reqwest::StatusCode::NOT_FOUND {
        return None;
    }
    let bytes = resp.bytes().await.ok()?;
    let slice = if bytes.len() > 4096 {
        &bytes[..4096]
    } else {
        &bytes
    };
    let parsed = serde_json::from_slice::<Mega2ErrorCodeOnly>(slice).ok()?;
    let code = parsed.code?;
    let is_permanent = match status {
        reqwest::StatusCode::CONFLICT => matches!(
            code.as_str(),
            "stale_head_revision"
                | "cl_not_open"
                | "stale_commit"
                | "already_terminal"
                | "nonce_conflict"
        ),
        reqwest::StatusCode::NOT_FOUND => code == "cl_not_found",
        _ => false,
    };
    is_permanent.then(|| format!("permanent_http_{}:{code}", status.as_u16()))
}

/// Handle to the running background CI callback dispatcher task.
pub(crate) struct CiCallbackWorker {
    pub(crate) task: tokio::task::JoinHandle<()>,
}

impl Drop for CiCallbackWorker {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl CiCallbackWorker {
    pub(crate) async fn stop(mut self) {
        if self.task.is_finished() {
            return;
        }
        // Allow the shutdown-aware select loop to exit naturally (dropping any in-flight JoinSet
        // cleanly without touching DB state) before falling back to abort.
        if tokio::time::timeout(Duration::from_secs(1), &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
            let _ = (&mut self.task).await;
        }
    }
}

/// Spawns the optional background CI callback outbox dispatcher tied to `state.shutdown()`
/// and `state.ci_outbox_notify()`. Returns `None` when `ORION_MEGA2_CALLBACK_BASE_URL` is unset.
pub(crate) fn spawn(state: AppState) -> Result<Option<CiCallbackWorker>, ErrorEnvelope> {
    let Some(config) = state.mega2_callback().cloned() else {
        return Ok(None);
    };
    let dispatcher =
        CiCallbackDispatcher::new(state.db_arc(), config.clone(), generate_lease_owner())?;
    let shutdown = state.shutdown().clone();
    let notify: Arc<Notify> = state.ci_outbox_notify();
    let max_in_flight = config.max_in_flight() as usize;

    let task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(POLL_FALLBACK_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if shutdown.is_cancelled() {
                break;
            }
            let claimed = tokio::select! {
                _ = shutdown.cancelled() => break,
                res = dispatcher.dispatch_once() => res.unwrap_or(0),
            };
            if claimed >= max_in_flight {
                // Full batch claimed: loop immediately to drain remaining due work.
                continue;
            }
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = notify.notified() => {}
                _ = interval.tick() => {}
            }
        }
    });

    Ok(Some(CiCallbackWorker { task }))
}

fn default_redrive_limit() -> u32 {
    DEFAULT_REDRIVE_LIMIT
}

/// Optional JSON request body for `POST /v1/integrations/mega2/outbox/redrive`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedriveOutboxRequest {
    #[serde(default = "default_redrive_limit")]
    pub limit: u32,
}

/// JSON response body for `POST /v1/integrations/mega2/outbox/redrive`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RedriveOutboxResponse {
    pub redriven_count: u64,
    pub skipped_expired_count: u64,
}

pub(crate) async fn handle_redrive_outbox(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<RedriveOutboxResponse>, ApiError> {
    let header_request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| validate_id("request_id", value).is_ok())
        .unwrap_or("");
    let raw_body = body.map_err(|_| {
        request_error(
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "request body must be at most 65536 bytes",
            ),
            header_request_id,
        )
    })?;
    let (claims, request_id) = authorize(&state, &headers, "task.write")?;
    validate_id("actor", &claims.sub).map_err(|err| jwt_error(err, &request_id))?;

    let limit = if raw_body.is_empty() {
        DEFAULT_REDRIVE_LIMIT
    } else {
        let parsed: RedriveOutboxRequest = serde_json::from_slice(&raw_body).map_err(|_| {
            request_error(
                ErrorEnvelope::new(
                    ErrorEnvelope::INVALID_REQUEST,
                    "redrive request body must be valid JSON with optional limit (1..=100)",
                ),
                &request_id,
            )
        })?;
        parsed.limit
    };
    if !(1..=CI_OUTBOX_REDRIVE_LIMIT_MAX).contains(&limit) {
        return Err(request_error(
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                format!("limit must be within 1..={CI_OUTBOX_REDRIVE_LIMIT_MAX}"),
            ),
            &request_id,
        ));
    }

    let result = state
        .db()
        .redrive_dead_letter_ci_callbacks(
            &claims.environment_id,
            limit,
            state.outbox_max_redrive_age_secs(),
            Utc::now(),
        )
        .await
        .map_err(|err| submit_error(err, &request_id))?;

    if result.redriven_count > 0 {
        state.notify_ci_outbox();
    }

    Ok(Json(RedriveOutboxResponse {
        redriven_count: result.redriven_count,
        skipped_expired_count: result.skipped_expired_count,
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use chrono::TimeZone;

    use super::*;
    use crate::config::{Mega2CallbackConfig, load_config, load_config_with_secret_files};
    use crate::mega2_webhook::verify_canonical_v2_signature;

    fn base_env() -> HashMap<String, String> {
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
    fn config_rejects_lease_below_timeout_plus_30_and_enforces_url_and_secret_bounds() {
        let secret = "mega2-callback-test-secret-at-least-32-bytes";

        // lease < timeout + 30 fails closed even when base URL is unset.
        let mut bad_lease = base_env();
        bad_lease.insert(
            "ORION_MEGA2_CALLBACK_TIMEOUT_SECS".to_owned(),
            "10".to_owned(),
        );
        bad_lease.insert("ORION_MEGA2_OUTBOX_LEASE_SECS".to_owned(), "39".to_owned());
        let err = load_config(|k| bad_lease.get(k).cloned())
            .expect_err("lease < timeout + 30 must fail closed");
        assert!(err.to_string().contains("40"), "{err}");

        // timeout=15 with default lease=45 satisfies 45 >= 15 + 30; lease=44 fails.
        let mut bad_lease_15 = base_env();
        bad_lease_15.insert(
            "ORION_MEGA2_CALLBACK_TIMEOUT_SECS".to_owned(),
            "15".to_owned(),
        );
        bad_lease_15.insert("ORION_MEGA2_OUTBOX_LEASE_SECS".to_owned(), "44".to_owned());
        load_config(|k| bad_lease_15.get(k).cloned()).expect_err("44 < 15+30 must fail");

        // Timeout out of [2, 15] fails closed.
        for bad_t in ["1", "16", "0"] {
            let mut env = base_env();
            env.insert(
                "ORION_MEGA2_CALLBACK_TIMEOUT_SECS".to_owned(),
                bad_t.to_owned(),
            );
            load_config(|k| env.get(k).cloned()).expect_err("out-of-range timeout");
        }

        // max_in_flight out of [1, 16] fails closed.
        for bad_m in ["0", "17"] {
            let mut env = base_env();
            env.insert(
                "ORION_MEGA2_OUTBOX_MAX_IN_FLIGHT".to_owned(),
                bad_m.to_owned(),
            );
            load_config(|k| env.get(k).cloned()).expect_err("out-of-range max_in_flight");
        }

        // Non-loopback HTTP without container bridge opt-in fails closed.
        let mut non_loopback_http = base_env();
        non_loopback_http.insert(
            "ORION_MEGA2_CALLBACK_BASE_URL".to_owned(),
            "http://mega2:8000".to_owned(),
        );
        non_loopback_http.insert("ORION_MEGA2_CALLBACK_SECRET".to_owned(), secret.to_owned());
        load_config(|k| non_loopback_http.get(k).cloned())
            .expect_err("non-loopback http without bridge opt-in must fail");

        // With ORION_ALLOW_CONTAINER_BRIDGE=1, container bridge HTTP is accepted.
        non_loopback_http.insert("ORION_ALLOW_CONTAINER_BRIDGE".to_owned(), "1".to_owned());
        let bridge_cfg =
            load_config(|k| non_loopback_http.get(k).cloned()).expect("bridge http allowed");
        let cb = bridge_cfg.mega2_callback().expect("callback configured");
        assert_eq!(cb.base_url(), "http://mega2:8000");
        assert_eq!(cb.callback_timeout_secs(), 10);
        assert_eq!(cb.outbox_lease_secs(), 45);
        assert_eq!(cb.max_in_flight(), 8);
        assert!(!format!("{bridge_cfg:?}").contains(secret));

        // Base URL with a non-root path prefix fails closed (would diverge from canonical /api/v1/cl/...).
        let mut path_prefix = base_env();
        path_prefix.insert(
            "ORION_MEGA2_CALLBACK_BASE_URL".to_owned(),
            "https://mega2.internal/prefix".to_owned(),
        );
        path_prefix.insert("ORION_MEGA2_CALLBACK_SECRET".to_owned(), secret.to_owned());
        load_config(|k| path_prefix.get(k).cloned())
            .expect_err("path-bearing callback base URL must fail closed");

        // Base URL without secret fails closed.
        let mut no_secret = base_env();
        no_secret.insert(
            "ORION_MEGA2_CALLBACK_BASE_URL".to_owned(),
            "https://mega2.internal".to_owned(),
        );
        load_config(|k| no_secret.get(k).cloned()).expect_err("missing callback secret");

        // Short secret (< 32B) fails closed.
        no_secret.insert(
            "ORION_MEGA2_CALLBACK_SECRET".to_owned(),
            "short-secret".to_owned(),
        );
        load_config(|k| no_secret.get(k).cloned()).expect_err("short callback secret");

        // Secret-file mode accepts ORION_MEGA2_CALLBACK_SECRET_FILE and forbids direct env.
        let mut sf_env = HashMap::from([
            ("ORION_LISTEN".to_owned(), "127.0.0.1:9".to_owned()),
            ("ORION_DATABASE_URL_FILE".to_owned(), "/s/db".to_owned()),
            ("ORION_JWT_HMAC_SECRET_FILE".to_owned(), "/s/jwt".to_owned()),
            (
                "ORION_S3_ENDPOINT".to_owned(),
                "http://127.0.0.1:9000".to_owned(),
            ),
            ("ORION_S3_BUCKET".to_owned(), "orion2-test".to_owned()),
            (
                "ORION_S3_ACCESS_KEY_ID_FILE".to_owned(),
                "/s/s3id".to_owned(),
            ),
            (
                "ORION_S3_SECRET_ACCESS_KEY_FILE".to_owned(),
                "/s/s3sec".to_owned(),
            ),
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
            (
                "ORION_MEGA2_CALLBACK_BASE_URL".to_owned(),
                "https://mega2.internal/".to_owned(),
            ),
            (
                "ORION_MEGA2_CALLBACK_SECRET_FILE".to_owned(),
                "/s/cb".to_owned(),
            ),
            (
                "ORION_MEGA2_DETAILS_URL_BASE".to_owned(),
                "https://megaui.internal/".to_owned(),
            ),
        ]);
        let reader = |p: &str| match p {
            "/s/db" => Some("postgres://127.0.0.1/orion2\n".to_owned()),
            "/s/jwt" => Some("orion2-test-only-jwt-hmac-secret-32b\n".to_owned()),
            "/s/s3id" => Some("access\n".to_owned()),
            "/s/s3sec" => Some("secret-value\n".to_owned()),
            "/s/cb" => Some(format!("{secret}\n")),
            _ => None,
        };
        let sf_cfg =
            load_config_with_secret_files(|k| sf_env.get(k).cloned(), reader).expect("sf ok");
        let sf_cb = sf_cfg.mega2_callback().expect("sf cb");
        assert_eq!(sf_cb.base_url(), "https://mega2.internal");
        assert_eq!(sf_cb.details_url_base(), Some("https://megaui.internal"));
        assert!(!format!("{sf_cfg:?}").contains(secret));

        sf_env.insert("ORION_MEGA2_CALLBACK_SECRET".to_owned(), secret.to_owned());
        load_config_with_secret_files(|k| sf_env.get(k).cloned(), reader)
            .expect_err("direct ORION_MEGA2_CALLBACK_SECRET forbidden in secret-file mode");

        // ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS must be within [3600, 604800] (shared 7d safety bound).
        for bad_age in ["0", "3599", "604801", "not-a-number"] {
            let mut env = base_env();
            env.insert(
                "ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS".to_owned(),
                bad_age.to_owned(),
            );
            load_config(|k| env.get(k).cloned())
                .expect_err("out-of-range ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS must fail");
        }
        for good_age in [3600_i64, 604_800_i64] {
            let mut env = base_env();
            env.insert(
                "ORION_MEGA2_OUTBOX_MAX_REDRIVE_AGE_SECS".to_owned(),
                good_age.to_string(),
            );
            let cfg = load_config(|k| env.get(k).cloned()).expect("valid max redrive age");
            assert_eq!(cfg.outbox_max_redrive_age_secs(), good_age);
        }
        let default_cfg = load_config(|k| base_env().get(k).cloned()).expect("default cfg");
        assert_eq!(default_cfg.outbox_max_redrive_age_secs(), 604_800);
    }

    #[test]
    fn backoff_is_bounded_and_payload_and_v2_signature_are_deterministic() {
        let observed: Vec<u64> = (0..8).map(compute_backoff_secs).collect();
        assert_eq!(observed, vec![2, 4, 8, 16, 32, 60, 60, 60]);

        let cfg = Mega2CallbackConfig::new(
            "http://127.0.0.1:8000".to_owned(),
            "mega2-callback-test-secret-at-least-32-bytes".to_owned(),
            Some("http://127.0.0.1:7001".to_owned()),
            10,
            45,
            8,
            false,
        )
        .expect("cfg");
        let created_at = Utc.with_ymd_and_hms(2026, 11, 24, 12, 0, 0).unwrap();
        let rec = CiCallbackOutboxRecord {
            id: 7,
            environment_id: "default".to_owned(),
            task_id: "task-1".to_owned(),
            attempt_id: "att-1".to_owned(),
            cl_link: "cl-abc123".to_owned(),
            commit_sha: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
            head_revision: 3,
            ci_generation: 42,
            status: "running".to_owned(),
            summary: "Build running".to_owned(),
            payload_json: None,
            nonce: "cio-0123456789abcdef0123456789abcdef".to_owned(),
            state: "pending".to_owned(),
            lease_owner: Some("ci-disp-1".to_owned()),
            lease_epoch: 1,
            lease_expires_at: None,
            attempt_count: 0,
            next_retry_at: created_at,
            last_error: None,
            created_at,
            updated_at: created_at,
        };
        let p1 = serde_json::to_vec(&build_callback_payload(&cfg, &rec)).expect("json1");
        let p2 = serde_json::to_vec(&build_callback_payload(&cfg, &rec)).expect("json2");
        assert_eq!(p1, p2, "body bytes must remain identical across retries");

        let path = format!("/api/v1/cl/{}/checks/ci", rec.cl_link);
        let sig = compute_canonical_v2_signature(
            cfg.secret(),
            "PUT",
            &path,
            "1795435200",
            &rec.nonce,
            "",
            &sha256_hex(&p1),
        );
        assert!(verify_canonical_v2_signature(
            cfg.secret(),
            "PUT",
            &path,
            "1795435200",
            &rec.nonce,
            "",
            &sha256_hex(&p1),
            &sig
        ));
    }
}
