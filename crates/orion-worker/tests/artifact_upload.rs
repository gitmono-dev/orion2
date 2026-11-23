use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{post, put};
use orion_worker::{
    ArtifactUploadOutcome, ArtifactUploader, BuildArtifactSummary, MAX_ARTIFACT_PAYLOAD_BYTES,
    WorkerConfig, WorkspaceBackend, WorkspaceManager,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};
use url::Url;

fn sample_summary() -> BuildArtifactSummary {
    BuildArtifactSummary {
        task_id: "task-art-1".to_owned(),
        attempt_id: "attempt-art-1".to_owned(),
        worker_id: "worker-test-1".to_owned(),
        environment_id: "env-linux-x86_64".to_owned(),
        repo_path: "/org/orion2".to_owned(),
        commit_sha: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        targets: vec!["//smoke:ok".to_owned()],
        success: true,
        exit_code: Some(0),
        duration_ms: 123,
        finished_at: "2026-11-23T04:50:00Z".to_owned(),
        notes: Some("minimal summary".to_owned()),
    }
}

#[derive(Debug, Clone)]
struct CapturedRequest {
    method: &'static str,
    path: String,
    authorization: Option<String>,
    body: Value,
}

#[derive(Clone, Default)]
struct MockState {
    hits: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
    stored_objects: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    batch_mode: Arc<Mutex<MockResponseMode>>,
    commit_mode: Arc<Mutex<MockResponseMode>>,
}

#[derive(Debug, Clone, Default)]
enum MockResponseMode {
    /// Stateful Mega2-like protocol: `batch` returns `exists=false` with same-origin PUT href,
    /// `PUT /objects/{oid}` stores bytes, and `commit` checks `stored_objects` and returns
    /// `status: "ok"` only when every object exists (otherwise `status: "missing_objects"`).
    #[default]
    StatefulOk,
    /// Returns a custom upload href template from `batch` (`{repo}` and `{oid}` are substituted
    /// with the actual request's encoded repo and generated OID so each negative case isolates a
    /// single violation).
    CustomUploadHref {
        template: String,
    },
    /// `batch` falsely claims `exists: true` without storing bytes, so `commit` returns `200`
    /// with `status: "missing_objects"` (matching real Mega2 `artifact_service.rs:793`).
    BatchExistsTrueWithoutObject,
    /// `commit` returns `200` with `missing_objects` field omitted (contract violation).
    CommitOmitMissingObjects,
    /// `commit` echoes the bearer token inside `artifact_set_id` on `200 OK`.
    CommitEchoAuthInSetId,
    Status {
        code: StatusCode,
        body: String,
    },
    Redirect {
        location: String,
    },
    EchoAuthIn500,
    Delay(Duration),
}

async fn handle_batch(
    State(state): State<MockState>,
    AxumPath(repo): AxumPath<String>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    state.hits.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get(http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    state.requests.lock().expect("lock").push(CapturedRequest {
        method: "POST",
        path: format!("/api/v1/repos/{repo}/artifacts/batch"),
        authorization: auth.clone(),
        body: parsed.clone(),
    });

    let oid = parsed["objects"][0]["oid"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let size = parsed["objects"][0]["size"].as_i64().unwrap_or(0);
    let mode = state.batch_mode.lock().expect("lock").clone();

    match mode {
        MockResponseMode::StatefulOk => {
            let encoded_repo = repo.replace('/', "%2F");
            let href = format!("/api/v1/repos/{encoded_repo}/artifacts/objects/{oid}");
            let payload = json!({
                "transfer": "basic",
                "objects": [{
                    "oid": oid,
                    "size": size,
                    "exists": false,
                    "actions": {
                        "upload": {
                            "href": href
                        }
                    }
                }]
            });
            (StatusCode::OK, payload.to_string()).into_response()
        }
        MockResponseMode::CustomUploadHref { template } => {
            let encoded_repo = repo.replace('/', "%2F");
            let href = template
                .replace("{repo}", &encoded_repo)
                .replace("{oid}", &oid);
            let payload = json!({
                "transfer": "basic",
                "objects": [{
                    "oid": oid,
                    "size": size,
                    "exists": false,
                    "actions": {
                        "upload": {
                            "href": href
                        }
                    }
                }]
            });
            (StatusCode::OK, payload.to_string()).into_response()
        }
        MockResponseMode::BatchExistsTrueWithoutObject => {
            let payload = json!({
                "transfer": "basic",
                "objects": [{
                    "oid": oid,
                    "size": size,
                    "exists": true
                }]
            });
            (StatusCode::OK, payload.to_string()).into_response()
        }
        MockResponseMode::Status { code, body } => (code, body).into_response(),
        MockResponseMode::Redirect { location } => (
            StatusCode::FOUND,
            [(http::header::LOCATION, location)],
            "redirecting",
        )
            .into_response(),
        MockResponseMode::EchoAuthIn500 => {
            let leaked = auth.unwrap_or_default();
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("server error echoing auth header: {leaked}"),
            )
                .into_response()
        }
        MockResponseMode::Delay(dur) => {
            tokio::time::sleep(dur).await;
            (
                StatusCode::OK,
                r#"{"transfer":"basic","objects":[]}"#.to_owned(),
            )
                .into_response()
        }
        MockResponseMode::CommitOmitMissingObjects | MockResponseMode::CommitEchoAuthInSetId => {
            (StatusCode::INTERNAL_SERVER_ERROR, "unexpected batch mode").into_response()
        }
    }
}

async fn handle_put_object(
    State(state): State<MockState>,
    AxumPath((repo, oid)): AxumPath<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    state.hits.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get(http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    state.requests.lock().expect("lock").push(CapturedRequest {
        method: "PUT",
        path: format!("/api/v1/repos/{repo}/artifacts/objects/{oid}"),
        authorization: auth,
        body: parsed,
    });
    state
        .stored_objects
        .lock()
        .expect("lock")
        .insert(oid, body.to_vec());
    StatusCode::NO_CONTENT
}

async fn handle_commit(
    State(state): State<MockState>,
    AxumPath(repo): AxumPath<String>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    state.hits.fetch_add(1, Ordering::SeqCst);
    let auth = headers
        .get(http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let parsed: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
    state.requests.lock().expect("lock").push(CapturedRequest {
        method: "POST",
        path: format!("/api/v1/repos/{repo}/artifacts/commit"),
        authorization: auth.clone(),
        body: parsed.clone(),
    });

    let mode = state.commit_mode.lock().expect("lock").clone();
    match mode {
        MockResponseMode::StatefulOk => {
            let files = parsed["files"].as_array().cloned().unwrap_or_default();
            let stored = state.stored_objects.lock().expect("lock");
            let mut missing = Vec::new();
            for f in &files {
                let oid = f["oid"].as_str().unwrap_or_default();
                let expected_size = f["size"].as_i64().unwrap_or(-1);
                match stored.get(oid) {
                    Some(bytes) if i64::try_from(bytes.len()).ok() == Some(expected_size) => {}
                    _ => missing.push(oid.to_owned()),
                }
            }
            if !missing.is_empty() {
                let payload = json!({
                    "artifact_set_id": "set-missing",
                    "status": "missing_objects",
                    "missing_objects": missing
                });
                return (StatusCode::OK, payload.to_string()).into_response();
            }
            let payload = json!({
                "artifact_set_id": "set-1",
                "status": "ok",
                "missing_objects": []
            });
            (StatusCode::OK, payload.to_string()).into_response()
        }
        MockResponseMode::CommitOmitMissingObjects => (
            StatusCode::OK,
            r#"{"artifact_set_id":"set-no-field","status":"ok"}"#.to_owned(),
        )
            .into_response(),
        MockResponseMode::CommitEchoAuthInSetId => {
            let leaked = auth.unwrap_or_default();
            let payload = json!({
                "artifact_set_id": format!("set-{leaked}"),
                "status": "ok",
                "missing_objects": []
            });
            (StatusCode::OK, payload.to_string()).into_response()
        }
        MockResponseMode::Status { code, body } => (code, body).into_response(),
        MockResponseMode::Redirect { location } => (
            StatusCode::FOUND,
            [(http::header::LOCATION, location)],
            "redirecting",
        )
            .into_response(),
        MockResponseMode::Delay(dur) => {
            tokio::time::sleep(dur).await;
            (
                StatusCode::OK,
                r#"{"artifact_set_id":"set-late","status":"ok","missing_objects":[]}"#.to_owned(),
            )
                .into_response()
        }
        _ => (StatusCode::INTERNAL_SERVER_ERROR, "unexpected mode").into_response(),
    }
}

async fn spawn_mock_mega2(state: MockState) -> (Url, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/api/v1/repos/{repo}/artifacts/batch", post(handle_batch))
        .route(
            "/api/v1/repos/{repo}/artifacts/objects/{oid}",
            put(handle_put_object),
        )
        .route("/api/v1/repos/{repo}/artifacts/commit", post(handle_commit))
        .route(
            "/redirect-target",
            post(|State(state): State<MockState>| async move {
                state.hits.fetch_add(1, Ordering::SeqCst);
                (StatusCode::OK, "should never be reached")
            }),
        )
        .with_state(state);

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base_url = Url::parse(&format!("http://{addr}")).expect("base url");
    (base_url, handle)
}

/// Minimal process-wide `tracing::Subscriber` capturing all emitted log messages and fields.
#[derive(Clone)]
struct LogCaptureSubscriber {
    lines: Arc<Mutex<Vec<String>>>,
}

fn global_log_capture() -> Arc<Mutex<Vec<String>>> {
    static LOGS: std::sync::OnceLock<Arc<Mutex<Vec<String>>>> = std::sync::OnceLock::new();
    Arc::clone(LOGS.get_or_init(|| {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let subscriber = LogCaptureSubscriber {
            lines: Arc::clone(&lines),
        };
        let _ = tracing::subscriber::set_global_default(subscriber);
        lines
    }))
}

struct LineVisitor(String);

impl Visit for LineVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.push_str(&format!(" {}={value}", field.name()));
    }
}

impl Subscriber for LogCaptureSubscriber {
    fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _span: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _span: &Id, _values: &Record<'_>) {}
    fn record_follows_from(&self, _span: &Id, _follows: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut visitor = LineVisitor(String::new());
        event.record(&mut visitor);
        self.lines.lock().expect("lock").push(visitor.0);
    }

    fn enter(&self, _span: &Id) {}
    fn exit(&self, _span: &Id) {}
}

#[tokio::test]
async fn disabled_by_default_makes_zero_outbound_http_requests_and_zero_token_reads() {
    let state = MockState::default();
    let (base_url, server) = spawn_mock_mega2(state.clone()).await;

    // Verify WorkerConfig defaults `ORION_WORKER_UPLOAD_ARTIFACTS` to `false`.
    let tmp = tempfile::tempdir().expect("tempdir");
    let jwt_file = tmp.path().join("worker.jwt");
    fs::write(&jwt_file, "placeholder.jwt.token").expect("write jwt");
    // Point token_file at a non-existent path: if the disabled uploader ever tried to open it,
    // it would fail with an auth error instead of returning SkippedDisabled.
    let nonexistent_token = tmp.path().join("never-opened.token");
    let mut env = BTreeMap::new();
    env.insert(
        "ORION_WORKER_SERVER_WS_URL".to_owned(),
        "ws://127.0.0.1:8080/v1/workers".to_owned(),
    );
    env.insert("ORION_WORKER_ID".to_owned(), "worker-1".to_owned());
    env.insert("ORION_WORKER_ENVIRONMENT_ID".to_owned(), "env-1".to_owned());
    env.insert(
        "ORION_WORKER_HOSTNAME".to_owned(),
        "worker-host-1".to_owned(),
    );
    env.insert(
        "ORION_WORKER_WORK_ROOT".to_owned(),
        tmp.path().join("work").display().to_string(),
    );
    env.insert(
        "ORION_WORKER_CACHE_ROOT".to_owned(),
        tmp.path().join("cache").display().to_string(),
    );
    env.insert(
        "ORION_WORKER_SCORPIO_STORE_ROOT".to_owned(),
        tmp.path().join("scorpio").display().to_string(),
    );
    env.insert(
        "ORION_WORKER_MEGA2_BASE_URL".to_owned(),
        base_url.as_str().to_owned(),
    );
    env.insert(
        "ORION_WORKER_MEGA2_TOKEN_FILE".to_owned(),
        nonexistent_token.display().to_string(),
    );
    env.insert(
        "ORION_WORKER_JWT_FILE".to_owned(),
        jwt_file.display().to_string(),
    );
    let cfg = WorkerConfig::from_env_map(&env).expect("default config");
    assert!(!cfg.upload_artifacts);

    let uploader = ArtifactUploader::from_config(&cfg).expect("disabled uploader");
    assert!(!uploader.is_enabled());

    let outcome = uploader.upload_build_summary(&sample_summary()).await;
    assert_eq!(outcome, ArtifactUploadOutcome::SkippedDisabled);
    assert_eq!(
        state.hits.load(Ordering::SeqCst),
        0,
        "disabled uploader must make zero outbound HTTP requests"
    );

    server.abort();
}

#[tokio::test]
async fn enabled_uploads_summary_object_batch_and_commit_to_trusted_mega2() {
    let state = MockState::default();
    let (base_url, server) = spawn_mock_mega2(state.clone()).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let token_file = tmp.path().join("mega.token");
    let secret = "mega-ci-upload-secret-42";
    fs::write(&token_file, format!("{secret}\n")).expect("write token");

    let uploader = ArtifactUploader::new(true, Some(base_url), Some(token_file)).expect("uploader");
    let summary = sample_summary();
    let outcome = uploader.upload_build_summary(&summary).await;

    let uploaded_oid = match outcome {
        ArtifactUploadOutcome::Uploaded {
            batch_status,
            commit_status,
            artifact_set_id,
            oid,
            payload_bytes,
        } => {
            assert_eq!(batch_status, 200);
            assert_eq!(commit_status, 200);
            assert_eq!(artifact_set_id, "set-1");
            assert!(!oid.is_empty());
            assert!(payload_bytes > 0 && payload_bytes <= MAX_ARTIFACT_PAYLOAD_BYTES);
            oid
        }
        other => panic!("expected Uploaded outcome, got {other:?}"),
    };

    // Verify full Mega2 sequence: POST batch -> PUT objects/{oid} -> POST commit.
    let reqs = state.requests.lock().expect("lock").clone();
    assert_eq!(reqs.len(), 3);
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/api/v1/repos/org/orion2/artifacts/batch");
    assert_eq!(
        reqs[0].authorization.as_deref(),
        Some("Bearer mega-ci-upload-secret-42")
    );
    assert_eq!(reqs[0].body["namespace"], "orion-build");
    assert_eq!(reqs[0].body["object_type"], "task");
    assert_eq!(reqs[0].body["intent"], "upload");
    assert_eq!(reqs[0].body["metadata"]["task_id"], "task-art-1");

    assert_eq!(reqs[1].method, "PUT");
    assert_eq!(
        reqs[1].path,
        format!("/api/v1/repos/org/orion2/artifacts/objects/{uploaded_oid}")
    );
    assert_eq!(
        reqs[1].authorization.as_deref(),
        Some("Bearer mega-ci-upload-secret-42")
    );
    assert_eq!(reqs[1].body["task_id"], "task-art-1");
    assert_eq!(reqs[1].body["commit_sha"], summary.commit_sha);

    assert_eq!(reqs[2].method, "POST");
    assert_eq!(reqs[2].path, "/api/v1/repos/org/orion2/artifacts/commit");
    assert_eq!(
        reqs[2].authorization.as_deref(),
        Some("Bearer mega-ci-upload-secret-42")
    );
    assert_eq!(reqs[2].body["namespace"], "orion-build");
    assert_eq!(reqs[2].body["object_type"], "task");
    assert_eq!(reqs[2].body["files"][0]["oid"], uploaded_oid);

    // Verify raw uploaded bytes match serialized BuildArtifactSummary.
    let stored = state.stored_objects.lock().expect("lock");
    let raw = stored
        .get(&uploaded_oid)
        .expect("summary object bytes must be persisted on server");
    let decoded: BuildArtifactSummary =
        serde_json::from_slice(raw).expect("uploaded object bytes must be valid summary JSON");
    assert_eq!(decoded, summary);

    server.abort();
}

#[tokio::test]
async fn http_500_4xx_redirect_missing_objects_and_off_origin_href_never_block_cleanup() {
    let state = MockState::default();
    let (base_url, server) = spawn_mock_mega2(state.clone()).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let ws_mgr = WorkspaceManager::new(
        tmp.path().join("work"),
        tmp.path().join("cache"),
        WorkspaceBackend::Libra,
    )
    .expect("ws_mgr");
    let uploader = ArtifactUploader::new(true, Some(base_url.clone()), None).expect("uploader");

    // Case 1: HTTP 500 on batch -> returns Failed tolerantly; upload_then_cleanup still cleans.
    *state.batch_mode.lock().expect("lock") = MockResponseMode::Status {
        code: StatusCode::INTERNAL_SERVER_ERROR,
        body: "internal db error".to_owned(),
    };
    let attempt1 = ws_mgr.prepare_attempt("attempt-500").expect("attempt1");
    let (out1, clean1) = uploader
        .upload_then_cleanup(&sample_summary(), || async {
            ws_mgr.cleanup_attempt(&attempt1.attempt_id, true)
        })
        .await;
    assert!(matches!(
        out1,
        ArtifactUploadOutcome::Failed {
            stage: "batch",
            status: Some(500),
            ..
        }
    ));
    clean1.expect("cleanup must run after 500 failure");
    assert!(!attempt1.attempt_dir.exists());

    // Case 2: HTTP 403 on commit -> returns Failed tolerantly; upload_then_cleanup still cleans.
    *state.batch_mode.lock().expect("lock") = MockResponseMode::StatefulOk;
    *state.commit_mode.lock().expect("lock") = MockResponseMode::Status {
        code: StatusCode::FORBIDDEN,
        body: "token scope mismatch".to_owned(),
    };
    let attempt2 = ws_mgr.prepare_attempt("attempt-403").expect("attempt2");
    let (out2, clean2) = uploader
        .upload_then_cleanup(&sample_summary(), || async {
            ws_mgr.cleanup_attempt(&attempt2.attempt_id, true)
        })
        .await;
    assert!(matches!(
        out2,
        ArtifactUploadOutcome::Failed {
            stage: "commit",
            status: Some(403),
            ..
        }
    ));
    clean2.expect("cleanup must run after 403 failure");
    assert!(!attempt2.attempt_dir.exists());

    // Case 3: HTTP 302 redirect on batch -> must NOT follow redirect AND cleanup still runs!
    let hits_before = state.hits.load(Ordering::SeqCst);
    *state.batch_mode.lock().expect("lock") = MockResponseMode::Redirect {
        location: format!("{base_url}redirect-target"),
    };
    *state.commit_mode.lock().expect("lock") = MockResponseMode::StatefulOk;
    let attempt3 = ws_mgr.prepare_attempt("attempt-302").expect("attempt3");
    let (out3, clean3) = uploader
        .upload_then_cleanup(&sample_summary(), || async {
            ws_mgr.cleanup_attempt(&attempt3.attempt_id, true)
        })
        .await;
    assert!(matches!(
        out3,
        ArtifactUploadOutcome::Failed {
            stage: "batch",
            status: Some(302),
            ..
        }
    ));
    assert_eq!(
        state.hits.load(Ordering::SeqCst),
        hits_before + 1,
        "uploader must refuse redirects without issuing a follow-up request"
    );
    clean3.expect("cleanup must run after 302 redirect failure");
    assert!(!attempt3.attempt_dir.exists());

    // Case 4: Commit returns 200 with `status: "missing_objects"` -> treated as Failed, not Uploaded.
    *state.batch_mode.lock().expect("lock") = MockResponseMode::BatchExistsTrueWithoutObject;
    *state.commit_mode.lock().expect("lock") = MockResponseMode::StatefulOk;
    let attempt4 = ws_mgr.prepare_attempt("attempt-missing").expect("attempt4");
    let (out4, clean4) = uploader
        .upload_then_cleanup(&sample_summary(), || async {
            ws_mgr.cleanup_attempt(&attempt4.attempt_id, true)
        })
        .await;
    match out4 {
        ArtifactUploadOutcome::Failed {
            stage: "commit",
            status: Some(200),
            reason,
        } => {
            assert!(
                reason.contains("missing_objects"),
                "expected missing_objects reason, got: {reason}"
            );
        }
        other => panic!("expected Failed on missing_objects commit response, got {other:?}"),
    }
    clean4.expect("cleanup must run after missing_objects failure");
    assert!(!attempt4.attempt_dir.exists());

    // Case 5 & 6: Batch returns malformed upload hrefs (off-origin, extra path suffix with actual
    // OID, wrong repo with actual OID, wrong OID with matching repo, or query string with actual
    // repo+OID) -> each isolated variant is rejected fail-closed with zero PUTs, and cleanup runs.
    for (idx, (label, template)) in [
        (
            "off-origin",
            "http://evil.invalid:9999/api/v1/repos/{repo}/artifacts/objects/{oid}",
        ),
        (
            "extra-suffix",
            "/api/v1/repos/{repo}/artifacts/objects/{oid}/extra",
        ),
        (
            "wrong-repo",
            "/api/v1/repos/other%2Frepo/artifacts/objects/{oid}",
        ),
        (
            "wrong-oid",
            "/api/v1/repos/{repo}/artifacts/objects/00000000-0000-0000-0000-000000000000",
        ),
        (
            "query-param",
            "/api/v1/repos/{repo}/artifacts/objects/{oid}?sig=1",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let hits_before = state.hits.load(Ordering::SeqCst);
        *state.batch_mode.lock().expect("lock") = MockResponseMode::CustomUploadHref {
            template: template.to_owned(),
        };
        let attempt = ws_mgr
            .prepare_attempt(&format!("attempt-href-{idx}-{label}"))
            .expect("attempt");
        let (out, clean) = uploader
            .upload_then_cleanup(&sample_summary(), || async {
                ws_mgr.cleanup_attempt(&attempt.attempt_id, true)
            })
            .await;
        assert!(
            matches!(
                out,
                ArtifactUploadOutcome::Failed {
                    stage: "upload",
                    status: None,
                    ..
                }
            ),
            "expected upload-stage rejection for {label}, got {out:?}"
        );
        assert_eq!(
            state.hits.load(Ordering::SeqCst),
            hits_before + 1,
            "rejected href ({label}) must issue zero PUT requests after batch"
        );
        clean.expect("cleanup must run after malformed upload href rejection");
        assert!(!attempt.attempt_dir.exists());
    }

    // Case 7: Commit omits required `missing_objects` field -> rejected strictly as Failed.
    *state.batch_mode.lock().expect("lock") = MockResponseMode::StatefulOk;
    *state.commit_mode.lock().expect("lock") = MockResponseMode::CommitOmitMissingObjects;
    let attempt7 = ws_mgr
        .prepare_attempt("attempt-omit-field")
        .expect("attempt7");
    let (out7, clean7) = uploader
        .upload_then_cleanup(&sample_summary(), || async {
            ws_mgr.cleanup_attempt(&attempt7.attempt_id, true)
        })
        .await;
    assert!(matches!(
        out7,
        ArtifactUploadOutcome::Failed {
            stage: "commit",
            status: Some(200),
            ..
        }
    ));
    clean7.expect("cleanup must run after strict commit decode failure");
    assert!(!attempt7.attempt_dir.exists());

    server.abort();
}

#[tokio::test]
async fn timeout_is_tolerated_within_budget_and_never_blocks_cleanup() {
    let state = MockState::default();
    *state.batch_mode.lock().expect("lock") = MockResponseMode::Delay(Duration::from_secs(3));
    let (base_url, server) = spawn_mock_mega2(state).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let ws_mgr = WorkspaceManager::new(
        tmp.path().join("work"),
        tmp.path().join("cache"),
        WorkspaceBackend::Libra,
    )
    .expect("ws_mgr");
    let attempt = ws_mgr.prepare_attempt("attempt-timeout").expect("attempt");

    let uploader =
        ArtifactUploader::with_timeout(true, Some(base_url), None, Duration::from_millis(150))
            .expect("uploader");

    let started = std::time::Instant::now();
    let (outcome, clean_res) = uploader
        .upload_then_cleanup(&sample_summary(), || async {
            ws_mgr.cleanup_attempt(&attempt.attempt_id, true)
        })
        .await;
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_secs(1),
        "timed-out upload should return promptly within budget, took {elapsed:?}"
    );
    match outcome {
        ArtifactUploadOutcome::Failed {
            stage,
            status,
            reason,
        } => {
            assert_eq!(stage, "batch");
            assert_eq!(status, None);
            assert!(
                reason.contains("timed out"),
                "expected timeout reason, got: {reason}"
            );
        }
        other => panic!("expected Failed timeout outcome, got {other:?}"),
    }

    clean_res.expect("cleanup must proceed after artifact upload timeout");
    assert!(!attempt.attempt_dir.exists());

    server.abort();
}

#[tokio::test]
async fn bearer_token_is_redacted_from_debug_outcome_and_all_tracing_log_fields() {
    let state = MockState::default();
    *state.batch_mode.lock().expect("lock") = MockResponseMode::EchoAuthIn500;
    let (base_url, server) = spawn_mock_mega2(state.clone()).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let token_file = tmp.path().join("secret_bearer_token.txt");
    let secret = "orion-ultra-secret-bearer-value-XYZ999";
    fs::write(&token_file, secret).expect("write secret");

    let uploader = ArtifactUploader::new(true, Some(base_url), Some(token_file)).expect("uploader");

    let dbg = format!("{uploader:?}");
    assert!(!dbg.contains(secret));
    assert!(!dbg.contains("secret_bearer_token.txt"));
    assert!(dbg.contains("[REDACTED]"));

    let captured_lines = global_log_capture();
    let mut summary = sample_summary();
    // Deliberately embed the secret in structured log fields as well as echoed response body to
    // prove EVERY field emitted to `tracing::warn!` is redacted.
    summary.task_id = format!("task-with-{secret}");
    summary.attempt_id = format!("attempt-redact-unique-1-{secret}");
    summary.repo_path = format!("/org/{secret}");

    let outcome = uploader.upload_build_summary(&summary).await;

    let outcome_dbg = format!("{outcome:?}");
    assert!(
        !outcome_dbg.contains(secret),
        "outcome Debug must never contain bearer token: {outcome_dbg}"
    );
    match outcome {
        ArtifactUploadOutcome::Failed {
            stage: "batch",
            status: Some(500),
            reason,
        } => {
            assert!(!reason.contains(secret));
            assert!(reason.contains("[REDACTED]"));
        }
        other => panic!("expected 500 Failed outcome, got {other:?}"),
    }

    let logs = captured_lines.lock().expect("lock").clone();
    assert!(
        logs.iter()
            .any(|line| line.contains("attempt-redact-unique-1-[REDACTED]")
                && line.contains("task-with-[REDACTED]")
                && line.contains("/org/[REDACTED]")),
        "expected structured warning log with all fields redacted, got: {logs:?}"
    );
    for line in &logs {
        assert!(
            !line.contains(secret),
            "tracing log leaked bearer token: {line}"
        );
    }

    // Success path: even if commit response echoes the bearer token inside `artifact_set_id`,
    // the returned `Uploaded` outcome and its `Debug` output must redact it.
    *state.batch_mode.lock().expect("lock") = MockResponseMode::StatefulOk;
    *state.commit_mode.lock().expect("lock") = MockResponseMode::CommitEchoAuthInSetId;
    let ok_outcome = uploader.upload_build_summary(&sample_summary()).await;
    let ok_dbg = format!("{ok_outcome:?}");
    assert!(
        !ok_dbg.contains(secret),
        "Uploaded outcome Debug leaked bearer token: {ok_dbg}"
    );
    match ok_outcome {
        ArtifactUploadOutcome::Uploaded {
            artifact_set_id, ..
        } => {
            assert!(!artifact_set_id.contains(secret));
            assert!(artifact_set_id.contains("[REDACTED]"));
        }
        other => panic!("expected Uploaded outcome with redacted artifact_set_id, got {other:?}"),
    }

    server.abort();
}

#[tokio::test]
async fn oversized_payload_over_1mib_fails_tolerantly_with_zero_http_requests() {
    let state = MockState::default();
    let (base_url, server) = spawn_mock_mega2(state.clone()).await;

    let uploader = ArtifactUploader::new(true, Some(base_url), None).expect("uploader");
    let mut big = sample_summary();
    big.notes = Some("a".repeat(MAX_ARTIFACT_PAYLOAD_BYTES + 1));

    let outcome = uploader.upload_build_summary(&big).await;
    assert!(matches!(
        outcome,
        ArtifactUploadOutcome::Failed {
            stage: "payload_limit",
            status: None,
            ..
        }
    ));
    assert_eq!(
        state.hits.load(Ordering::SeqCst),
        0,
        "oversized payload must be rejected before issuing any HTTP request"
    );

    server.abort();
}
