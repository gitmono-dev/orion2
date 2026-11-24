//! Canonical V2 HMAC-SHA256 signed Mega2 CL webhook ingress (`POST /v1/integrations/mega2/cl-webhooks`).

use std::time::{SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::extract::rejection::BytesRejection;
use axum::http::{HeaderMap, StatusCode};
use hmac::{Hmac, Mac};
use orion_contracts::ids::validate_id;
use orion_contracts::{ErrorEnvelope, TaskSourceRef};
use orion_db::{AcceptClWebhook, AcceptClWebhookOutcome};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;
use subtle::ConstantTimeEq;

use crate::http::{ApiError, AppState, error_response, request_error, submit_error};

type HmacSha256 = Hmac<Sha256>;

/// Canonical normalized HTTP path for Mega2 CL webhook ingress.
pub const MEGA2_CL_WEBHOOK_PATH: &str = "/v1/integrations/mega2/cl-webhooks";

/// Canonical V2 envelope version prefix (`ADR-CLB-02`).
pub const CANONICAL_V2_VERSION: &str = "orion-mega-v2";

/// Error code returned on missing, malformed, expired, or invalid webhook signatures.
pub const INVALID_SIGNATURE_CODE: &str = "invalid_signature";

const HEADER_EVENT: &str = "x-mega-event";
const HEADER_EVENT_ID: &str = "x-mega-event-id";
const HEADER_TIMESTAMP: &str = "x-mega-timestamp";
const HEADER_SIGNATURE_V2: &str = "x-mega-signature-v2";

/// Computes lowercase hex SHA-256 of raw HTTP body bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Computes canonical V2 HMAC-SHA256 signature header value (`sha256=<lowercase_hex>`).
///
/// Envelope (`ADR-CLB-02`):
/// ```text
/// orion-mega-v2\n{METHOD_UPPER}\n{NORMALIZED_PATH}\n{TIMESTAMP_ASCII}\n{EVENT_ID_OR_NONCE}\n{EVENT_TYPE_OR_EMPTY}\n{BODY_SHA256_HEX}
/// ```
pub fn compute_canonical_v2_signature(
    secret: &str,
    method_upper: &str,
    normalized_path: &str,
    timestamp_ascii: &str,
    event_id_or_nonce: &str,
    event_type_or_empty: &str,
    body_sha256_hex: &str,
) -> String {
    let canonical = format!(
        "{CANONICAL_V2_VERSION}\n{method_upper}\n{normalized_path}\n{timestamp_ascii}\n{event_id_or_nonce}\n{event_type_or_empty}\n{body_sha256_hex}"
    );
    // INVARIANT: HMAC-SHA256 accepts keys of any length.
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(canonical.as_bytes());
    let tag = mac.finalize().into_bytes();
    format!("sha256={}", hex::encode(tag))
}

/// Constant-time verification of a canonical V2 `sha256=<64-lowercase-hex>` header.
#[allow(clippy::too_many_arguments)]
pub fn verify_canonical_v2_signature(
    secret: &str,
    method_upper: &str,
    normalized_path: &str,
    timestamp_ascii: &str,
    event_id_or_nonce: &str,
    event_type_or_empty: &str,
    body_sha256_hex: &str,
    provided_header: &str,
) -> bool {
    let Some(provided_hex) = provided_header.strip_prefix("sha256=") else {
        return false;
    };
    if provided_hex.len() != 64
        || !provided_hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return false;
    }
    let Ok(provided_bytes) = hex::decode(provided_hex) else {
        return false;
    };
    let canonical = format!(
        "{CANONICAL_V2_VERSION}\n{method_upper}\n{normalized_path}\n{timestamp_ascii}\n{event_id_or_nonce}\n{event_type_or_empty}\n{body_sha256_hex}"
    );
    // INVARIANT: HMAC-SHA256 accepts keys of any length.
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key size");
    mac.update(canonical.as_bytes());
    let expected_bytes = mac.finalize().into_bytes();
    expected_bytes.as_slice().ct_eq(&provided_bytes).into()
}

#[derive(Debug, Deserialize)]
struct Mega2ClWebhookPayload {
    #[serde(default)]
    event: Option<String>,
    cl: Mega2ClPayload,
    #[serde(default)]
    repository: Option<Mega2RepositoryPayload>,
}

#[derive(Debug, Deserialize)]
struct Mega2ClPayload {
    link: String,
    status: String,
    #[serde(default)]
    path: Option<String>,
    head_commit: String,
    #[serde(default)]
    head_revision: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct Mega2RepositoryPayload {
    path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Mega2ClWebhookResponse {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepted_head_revision: Option<i64>,
}

fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    if values.next().is_some() {
        return None;
    }
    first.to_str().ok()
}

fn validate_event_type_header(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && !value.contains("..")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn invalid_signature(message: &str, request_id: &str) -> ApiError {
    error_response(
        StatusCode::UNAUTHORIZED,
        INVALID_SIGNATURE_CODE,
        message,
        request_id,
    )
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(crate) async fn handle_cl_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<Mega2ClWebhookResponse>, ApiError> {
    let header_request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| validate_id("request_id", value).is_ok())
        .unwrap_or("");

    let Some(config) = state.mega2_webhook().cloned() else {
        return Err(error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorEnvelope::UNAVAILABLE,
            "mega2 CL webhook integration is not configured",
            header_request_id,
        ));
    };

    let raw_body = body.map_err(|_| {
        request_error(
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "request body must be at most 65536 bytes",
            ),
            header_request_id,
        )
    })?;

    // 1. Validate canonical V2 headers & signature BEFORE parsing untrusted JSON.
    let Some(timestamp_str) = single_header(&headers, HEADER_TIMESTAMP) else {
        return Err(invalid_signature(
            "missing or duplicate X-Mega-Timestamp header",
            header_request_id,
        ));
    };
    if timestamp_str.is_empty() || !timestamp_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_signature(
            "invalid X-Mega-Timestamp header",
            header_request_id,
        ));
    }
    let Ok(timestamp) = timestamp_str.parse::<i64>() else {
        return Err(invalid_signature(
            "invalid X-Mega-Timestamp header",
            header_request_id,
        ));
    };
    let now = unix_now();
    if (i128::from(now) - i128::from(timestamp)).abs() > i128::from(config.max_skew_secs()) {
        return Err(invalid_signature(
            "webhook timestamp outside allowed skew window",
            header_request_id,
        ));
    }

    let Some(event_id) = single_header(&headers, HEADER_EVENT_ID) else {
        return Err(invalid_signature(
            "missing or duplicate X-Mega-Event-Id header",
            header_request_id,
        ));
    };
    if validate_id("event_id", event_id).is_err() {
        return Err(invalid_signature(
            "invalid X-Mega-Event-Id header",
            header_request_id,
        ));
    }

    let Some(event_type) = single_header(&headers, HEADER_EVENT) else {
        return Err(invalid_signature(
            "missing or duplicate X-Mega-Event header",
            header_request_id,
        ));
    };
    if !validate_event_type_header(event_type) {
        return Err(invalid_signature(
            "invalid X-Mega-Event header",
            header_request_id,
        ));
    }

    let Some(signature_v2) = single_header(&headers, HEADER_SIGNATURE_V2) else {
        return Err(invalid_signature(
            "missing or duplicate X-Mega-Signature-V2 header",
            header_request_id,
        ));
    };

    let body_sha256 = sha256_hex(&raw_body);
    if !verify_canonical_v2_signature(
        config.secret(),
        "POST",
        MEGA2_CL_WEBHOOK_PATH,
        timestamp_str,
        event_id,
        event_type,
        &body_sha256,
        signature_v2,
    ) {
        return Err(invalid_signature(
            "webhook signature verification failed",
            header_request_id,
        ));
    }

    let request_id = if header_request_id.is_empty() {
        event_id.to_owned()
    } else {
        header_request_id.to_owned()
    };

    let environment_id = config.default_env_id().to_owned();

    // 2. Fail closed on replay conflict BEFORE parsing/validating body fields so a reused
    //    `event_id` with a different signed (even malformed or invalid-source) body returns
    //    `409 conflict` rather than `400 invalid_request`.
    let existing_replay = sqlx::query(
        "SELECT event_type, body_sha256
         FROM webhook_replay_events
         WHERE environment_id = $1 AND event_id = $2",
    )
    .bind(&environment_id)
    .bind(event_id)
    .fetch_optional(state.db().pool())
    .await
    .map_err(|_| {
        error_response(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorEnvelope::UNAVAILABLE,
            "persistence operation failed",
            &request_id,
        )
    })?;
    if let Some(row) = existing_replay {
        let stored_event: String = row.try_get("event_type").unwrap_or_default();
        let stored_sha: String = row.try_get("body_sha256").unwrap_or_default();
        if stored_event != event_type || stored_sha != body_sha256 {
            return Err(error_response(
                StatusCode::CONFLICT,
                ErrorEnvelope::CONFLICT,
                "webhook event_id already recorded with different event_type or body_sha256",
                &request_id,
            ));
        }
    }

    // 3. Parse verified payload JSON.
    let payload: Mega2ClWebhookPayload = serde_json::from_slice(&raw_body).map_err(|_| {
        request_error(
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "webhook body must be valid JSON",
            ),
            &request_id,
        )
    })?;
    if let Some(body_event) = payload.event.as_deref()
        && body_event != event_type
    {
        return Err(request_error(
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "payload event does not match X-Mega-Event header",
            ),
            &request_id,
        ));
    }

    // 4. Only accept `cl.created`/`cl.updated` with `cl.status == "open"` and `cl.head_revision >= 1`.
    let head_revision = match payload.cl.head_revision {
        Some(rev) if rev >= 1 => Some(rev),
        _ => None,
    };
    let is_actionable = matches!(event_type, "cl.created" | "cl.updated")
        && payload.cl.status == "open"
        && head_revision.is_some();

    if !is_actionable {
        // Atomically reserve `(environment_id, event_id)` under `environments FOR UPDATE` (same
        // table-rank lock serialization as `accept_cl_webhook_in_txn`) so ignored events cannot
        // be later reused or raced by a different actionable event with the same `event_id`.
        let mut txn = state.db().begin().await.map_err(|_| {
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorEnvelope::UNAVAILABLE,
                "persistence operation failed",
                &request_id,
            )
        })?;
        sqlx::query(
            "INSERT INTO environments (environment_id, created_at)
             VALUES ($1, NOW())
             ON CONFLICT (environment_id) DO NOTHING",
        )
        .bind(&environment_id)
        .execute(&mut *txn)
        .await
        .map_err(|_| {
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorEnvelope::UNAVAILABLE,
                "persistence operation failed",
                &request_id,
            )
        })?;
        sqlx::query("SELECT environment_id FROM environments WHERE environment_id = $1 FOR UPDATE")
            .bind(&environment_id)
            .fetch_one(&mut *txn)
            .await
            .map_err(|_| {
                error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ErrorEnvelope::UNAVAILABLE,
                    "persistence operation failed",
                    &request_id,
                )
            })?;
        let locked = sqlx::query(
            "SELECT event_type, body_sha256
             FROM webhook_replay_events
             WHERE environment_id = $1 AND event_id = $2
             FOR UPDATE",
        )
        .bind(&environment_id)
        .bind(event_id)
        .fetch_optional(&mut *txn)
        .await
        .map_err(|_| {
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorEnvelope::UNAVAILABLE,
                "persistence operation failed",
                &request_id,
            )
        })?;
        if let Some(row) = locked {
            let stored_event: String = row.try_get("event_type").unwrap_or_default();
            let stored_sha: String = row.try_get("body_sha256").unwrap_or_default();
            if stored_event != event_type || stored_sha != body_sha256 {
                return Err(error_response(
                    StatusCode::CONFLICT,
                    ErrorEnvelope::CONFLICT,
                    "webhook event_id already recorded with different event_type or body_sha256",
                    &request_id,
                ));
            }
        } else {
            sqlx::query(
                "INSERT INTO webhook_replay_events (
                    environment_id, event_id, event_type, body_sha256,
                    task_id, attempt_id, expires_at, created_at
                 ) VALUES (
                    $1, $2, $3, $4,
                    NULL, NULL, NOW() + ($5::bigint * INTERVAL '1 second'), NOW()
                 )",
            )
            .bind(&environment_id)
            .bind(event_id)
            .bind(event_type)
            .bind(&body_sha256)
            .bind(config.replay_retention_secs())
            .execute(&mut *txn)
            .await
            .map_err(|_| {
                error_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    ErrorEnvelope::UNAVAILABLE,
                    "persistence operation failed",
                    &request_id,
                )
            })?;
        }
        txn.commit().await.map_err(|_| {
            error_response(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorEnvelope::UNAVAILABLE,
                "persistence operation failed",
                &request_id,
            )
        })?;
        return Ok(Json(Mega2ClWebhookResponse {
            action: "ignored".to_owned(),
            task_id: None,
            attempt_id: None,
            head_revision: None,
            accepted_head_revision: None,
        }));
    }

    // INVARIANT: `is_actionable` requires `head_revision.is_some()`.
    let head_revision = head_revision.expect("actionable webhook requires head_revision >= 1");

    let repo_path = payload
        .cl
        .path
        .or_else(|| payload.repository.map(|repo| repo.path))
        .unwrap_or_default();
    let cl_link = payload.cl.link;
    let source = TaskSourceRef {
        repo_path,
        commit_sha: payload.cl.head_commit,
        cl_link: Some(cl_link.clone()),
        ref_name: Some(format!("refs/cl/{cl_link}")),
        head_revision: Some(head_revision),
    };
    source
        .validate()
        .map_err(|err| request_error(err, &request_id))?;

    let accepted = state
        .db()
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: environment_id.clone(),
            event_id: event_id.to_owned(),
            event_type: event_type.to_owned(),
            body_sha256,
            replay_retention_secs: config.replay_retention_secs(),
            targets: config.default_targets().to_vec(),
            source,
            head_revision,
            request_id: request_id.clone(),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .map_err(|err| submit_error(err, &request_id))?;

    match accepted.outcome {
        AcceptClWebhookOutcome::Created => {
            for cancelled_lease in &accepted.cancelled_leases {
                let _ = crate::ws::try_send_cancel(
                    &state,
                    &environment_id,
                    &cancelled_lease.task_id,
                    cancelled_lease,
                )
                .await;
            }
            state.notify_ci_outbox();
            let _ = crate::ws::try_dispatch_environment(&state, &environment_id).await;
            Ok(Json(Mega2ClWebhookResponse {
                action: "created".to_owned(),
                task_id: accepted.task_id,
                attempt_id: accepted.attempt_id,
                head_revision: Some(accepted.head_revision),
                accepted_head_revision: Some(accepted.accepted_head_revision),
            }))
        }
        AcceptClWebhookOutcome::Deduplicated => Ok(Json(Mega2ClWebhookResponse {
            action: "deduplicated".to_owned(),
            task_id: accepted.task_id,
            attempt_id: accepted.attempt_id,
            head_revision: Some(accepted.head_revision),
            accepted_head_revision: Some(accepted.accepted_head_revision),
        })),
        AcceptClWebhookOutcome::IgnoredStaleRevision => Ok(Json(Mega2ClWebhookResponse {
            action: "ignored_stale_revision".to_owned(),
            task_id: None,
            attempt_id: None,
            head_revision: Some(accepted.head_revision),
            accepted_head_revision: Some(accepted.accepted_head_revision),
        })),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::config::{Mega2WebhookConfig, load_config, load_config_with_secret_files};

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
    fn canonical_v2_signature_accepts_exact_and_rejects_substitutions() {
        let secret = "mega2-webhook-test-secret-at-least-32-bytes";
        let body = br#"{"event":"cl.created","cl":{"link":"cl01","status":"open","head_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","head_revision":1}}"#;
        let body_sha = sha256_hex(body);
        let sig = compute_canonical_v2_signature(
            secret,
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-01",
            "cl.created",
            &body_sha,
        );
        assert!(sig.starts_with("sha256="));
        assert_eq!(sig.len(), 7 + 64);

        assert!(verify_canonical_v2_signature(
            secret,
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-01",
            "cl.created",
            &body_sha,
            &sig
        ));

        // Reject uppercase hex, missing prefix, wrong secret, method, path, header substitutions, body tamper.
        assert!(!verify_canonical_v2_signature(
            secret,
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-01",
            "cl.created",
            &body_sha,
            &sig.to_ascii_uppercase()
        ));
        assert!(!verify_canonical_v2_signature(
            secret,
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-01",
            "cl.created",
            &body_sha,
            sig.trim_start_matches("sha256=")
        ));
        assert!(!verify_canonical_v2_signature(
            "wrong-secret-that-is-also-at-least-32-bytes",
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-01",
            "cl.created",
            &body_sha,
            &sig
        ));
        assert!(!verify_canonical_v2_signature(
            secret,
            "PUT",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-01",
            "cl.created",
            &body_sha,
            &sig
        ));
        assert!(!verify_canonical_v2_signature(
            secret,
            "POST",
            "/v1/tasks",
            "1700000000",
            "evt-01",
            "cl.created",
            &body_sha,
            &sig
        ));
        assert!(!verify_canonical_v2_signature(
            secret,
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000001",
            "evt-01",
            "cl.created",
            &body_sha,
            &sig
        ));
        assert!(!verify_canonical_v2_signature(
            secret,
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-02",
            "cl.created",
            &body_sha,
            &sig
        ));
        assert!(!verify_canonical_v2_signature(
            secret,
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-01",
            "cl.updated",
            &body_sha,
            &sig
        ));
        assert!(!verify_canonical_v2_signature(
            secret,
            "POST",
            MEGA2_CL_WEBHOOK_PATH,
            "1700000000",
            "evt-01",
            "cl.created",
            &sha256_hex(b"{}"),
            &sig
        ));
    }

    #[test]
    fn config_enforces_replay_retention_lower_bound_secret_length_redaction_and_targets() {
        let secret = "mega2-webhook-test-secret-at-least-32-bytes";

        // Retention < 604800 must fail closed even when secret is unset.
        let mut short_retention_no_secret = base_env();
        short_retention_no_secret.insert(
            "ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS".to_owned(),
            "604799".to_owned(),
        );
        let err = load_config(|k| short_retention_no_secret.get(k).cloned())
            .expect_err("retention < 604800 must fail closed");
        assert!(err.to_string().contains("604800"), "{err}");

        // Secret < 32 bytes must fail closed.
        let mut short_secret = base_env();
        short_secret.insert(
            "ORION_MEGA2_CL_WEBHOOK_SECRET".to_owned(),
            "too-short-secret".to_owned(),
        );
        load_config(|k| short_secret.get(k).cloned()).expect_err("short secret must fail closed");

        // Invalid target (traversal //...) must fail closed at startup.
        let mut bad_targets = base_env();
        bad_targets.insert(
            "ORION_MEGA2_CL_WEBHOOK_SECRET".to_owned(),
            secret.to_owned(),
        );
        bad_targets.insert("ORION_MEGA2_DEFAULT_TARGETS".to_owned(), "//...".to_owned());
        load_config(|k| bad_targets.get(k).cloned()).expect_err("//... must fail closed");

        // Valid config with defaults + Debug redaction.
        let mut valid = base_env();
        valid.insert(
            "ORION_MEGA2_CL_WEBHOOK_SECRET".to_owned(),
            secret.to_owned(),
        );
        let cfg = load_config(|k| valid.get(k).cloned()).expect("valid webhook config");
        let wh = cfg.mega2_webhook().expect("webhook config present");
        assert_eq!(wh.default_env_id(), Mega2WebhookConfig::DEFAULT_ENV_ID);
        assert_eq!(wh.default_targets(), &["//:".to_owned()]);
        assert_eq!(wh.max_skew_secs(), 300);
        assert_eq!(wh.replay_retention_secs(), 604_800);
        let debug_str = format!("{cfg:?}");
        assert!(!debug_str.contains(secret), "secret leaked into Debug");

        // Secret-file mode accepts ORION_MEGA2_CL_WEBHOOK_SECRET_FILE and rejects direct env var.
        let mut sf_env = HashMap::from([
            ("ORION_LISTEN".to_owned(), "127.0.0.1:9".to_owned()),
            ("ORION_DATABASE_URL_FILE".to_owned(), "/sec/db".to_owned()),
            (
                "ORION_JWT_HMAC_SECRET_FILE".to_owned(),
                "/sec/jwt".to_owned(),
            ),
            (
                "ORION_S3_ENDPOINT".to_owned(),
                "http://127.0.0.1:9000".to_owned(),
            ),
            ("ORION_S3_BUCKET".to_owned(), "orion2-test".to_owned()),
            (
                "ORION_S3_ACCESS_KEY_ID_FILE".to_owned(),
                "/sec/s3id".to_owned(),
            ),
            (
                "ORION_S3_SECRET_ACCESS_KEY_FILE".to_owned(),
                "/sec/s3sec".to_owned(),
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
                "ORION_MEGA2_CL_WEBHOOK_SECRET_FILE".to_owned(),
                "/sec/wh".to_owned(),
            ),
            (
                "ORION_MEGA2_DEFAULT_TARGETS".to_owned(),
                "//app:server, //lib:core".to_owned(),
            ),
            (
                "ORION_MEGA2_WEBHOOK_REPLAY_RETENTION_SECS".to_owned(),
                "604800".to_owned(),
            ),
        ]);
        let reader = |p: &str| match p {
            "/sec/db" => Some("postgres://127.0.0.1/orion2\n".to_owned()),
            "/sec/jwt" => Some("orion2-test-only-jwt-hmac-secret-32b\n".to_owned()),
            "/sec/s3id" => Some("access\n".to_owned()),
            "/sec/s3sec" => Some("secret-value\n".to_owned()),
            "/sec/wh" => Some(format!("{secret}\n")),
            _ => None,
        };
        let sf_cfg =
            load_config_with_secret_files(|k| sf_env.get(k).cloned(), reader).expect("sf config");
        let sf_wh = sf_cfg.mega2_webhook().expect("sf webhook");
        assert_eq!(
            sf_wh.default_targets(),
            &["//app:server".to_owned(), "//lib:core".to_owned()]
        );
        assert!(!format!("{sf_cfg:?}").contains(secret));

        sf_env.insert(
            "ORION_MEGA2_CL_WEBHOOK_SECRET".to_owned(),
            secret.to_owned(),
        );
        load_config_with_secret_files(|k| sf_env.get(k).cloned(), reader)
            .expect_err("direct ORION_MEGA2_CL_WEBHOOK_SECRET forbidden in secret-file mode");
    }
}
