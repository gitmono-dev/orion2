use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use orion_contracts::TaskSourceRef;
use orion_worker::{
    MAX_SCORPIO_RESPONSE_BYTES, ScorpioDirtyState, ScorpioError, ScorpioHydrationState,
    ScorpioLeaseState, ScorpioMountState, ScorpioPinState, ScorpioWorkspaceProvider,
    ScorpioWorkspaceStatus, derive_mst2_view_id,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use url::Url;

const TEST_COMMIT_SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const TEST_STORE_ROOT: &str = "/var/lib/scorpiofs/store";

fn sample_source() -> TaskSourceRef {
    TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: TEST_COMMIT_SHA.to_owned(),
        cl_link: None,
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: None,
    }
}

fn sample_status(
    id: &str,
    mount_state: ScorpioMountState,
    metadata_ready: bool,
    mountpoint: impl Into<String>,
) -> ScorpioWorkspaceStatus {
    ScorpioWorkspaceStatus {
        workspace_id: id.to_owned(),
        generation: "1".to_owned(),
        snapshot_id: Some("sha256:snap".to_owned()),
        mountpoint: mountpoint.into(),
        mount_state,
        metadata_ready,
        hydration_state: ScorpioHydrationState::Complete,
        dirty_state: ScorpioDirtyState::Clean,
        lease_state: ScorpioLeaseState::GrantedLocally,
        local_pin_state: ScorpioPinState::CompleteSnapshot,
        last_error: None,
    }
}

async fn spawn_router(router: Router) -> (Url, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let url = Url::parse(&format!("http://{addr}")).expect("url");
    (url, handle)
}

#[tokio::test]
async fn view_id_and_http_guards() {
    // 1. Exact MST/2 view_id formula matches mega2 SnapshotView::from_commit.
    let mut expected_hasher = Sha256::new();
    expected_hasher.update(b"mega.mst2.namespaceview\0");
    expected_hasher.update(TEST_COMMIT_SHA.as_bytes());
    let expected = format!("sha256:{}", hex::encode(expected_hasher.finalize()));

    let derived = derive_mst2_view_id(TEST_COMMIT_SHA).expect("derive view_id");
    assert_eq!(derived, expected);
    assert!(derived.starts_with("sha256:"));
    assert_eq!(derived.len(), 7 + 64);

    // Invalid commit_sha rejected fail-closed.
    assert!(derive_mst2_view_id("not-a-sha").is_err());
    assert!(derive_mst2_view_id("").is_err());

    // 2. Redirects are strictly refused (never followed).
    let redirect_hits = Arc::new(AtomicUsize::new(0));
    let redirect_hits_clone = Arc::clone(&redirect_hits);
    let redirect_router = Router::new()
        .route(
            "/health",
            get(move || {
                let hits = Arc::clone(&redirect_hits_clone);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    Response::builder()
                        .status(StatusCode::FOUND)
                        .header(header::LOCATION, HeaderValue::from_static("/other"))
                        .body(Body::empty())
                        .expect("resp")
                }
            }),
        )
        .route("/other", get(|| async { Json(json!({"status": "ok"})) }));
    let (redirect_url, redirect_handle) = spawn_router(redirect_router).await;
    let provider = ScorpioWorkspaceProvider::new(redirect_url, TEST_STORE_ROOT).expect("provider");
    let err = provider
        .health_check()
        .await
        .expect_err("302 redirect must be rejected");
    assert!(matches!(
        err,
        ScorpioError::RedirectNotAllowed { status: 302, .. }
    ));
    assert_eq!(redirect_hits.load(Ordering::SeqCst), 1);
    redirect_handle.abort();

    // 3. Responses exceeding 4 MiB are rejected fail-closed (both with Content-Length and streamed).
    let oversized_router = Router::new().route(
        "/health",
        get(|| async {
            let body = vec![b'x'; MAX_SCORPIO_RESPONSE_BYTES + 1];
            Response::builder()
                .status(StatusCode::OK)
                .body(Body::from(body))
                .expect("resp")
        }),
    );
    let (oversized_url, oversized_handle) = spawn_router(oversized_router).await;
    let provider = ScorpioWorkspaceProvider::new(oversized_url, TEST_STORE_ROOT).expect("provider");
    let err = provider
        .health_check()
        .await
        .expect_err("> 4 MiB response must be rejected");
    assert!(matches!(
        err,
        ScorpioError::ResponseTooLarge {
            limit_bytes: MAX_SCORPIO_RESPONSE_BYTES
        }
    ));
    oversized_handle.abort();

    // 4. Streaming response exceeding custom byte cap without Content-Length is rejected.
    let stream_router = Router::new().route(
        "/health",
        get(|| async {
            let chunks = vec![
                Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![b'a'; 600])),
                Ok::<_, std::io::Error>(axum::body::Bytes::from(vec![b'b'; 600])),
            ];
            let stream = futures_util::stream::iter(chunks);
            Response::builder()
                .status(StatusCode::OK)
                .body(Body::from_stream(stream))
                .expect("resp")
        }),
    );
    let (stream_url, stream_handle) = spawn_router(stream_router).await;
    let provider = ScorpioWorkspaceProvider::new(stream_url, TEST_STORE_ROOT)
        .expect("provider")
        .with_max_response_bytes(1024)
        .expect("max bytes");
    let err = provider
        .health_check()
        .await
        .expect_err("streamed > max_response_bytes must be rejected");
    assert!(matches!(
        err,
        ScorpioError::ResponseTooLarge { limit_bytes: 1024 }
    ));
    stream_handle.abort();

    // 5. Timeout fails closed with zero mutating retries.
    let post_attempts = Arc::new(AtomicUsize::new(0));
    let post_attempts_clone = Arc::clone(&post_attempts);
    let slow_router = Router::new().route(
        "/v3/workspaces",
        get(|| async { Json(Vec::<ScorpioWorkspaceStatus>::new()) }).post(move || {
            let attempts = Arc::clone(&post_attempts_clone);
            async move {
                attempts.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(400)).await;
                StatusCode::OK
            }
        }),
    );
    let (slow_url, slow_handle) = spawn_router(slow_router).await;
    let slow_work_dir = tempfile::tempdir().expect("tempdir");
    let provider = ScorpioWorkspaceProvider::with_timeout(
        slow_url,
        TEST_STORE_ROOT,
        Duration::from_millis(120),
    )
    .expect("provider")
    .with_work_root(slow_work_dir.path())
    .expect("work_root");
    let err = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("timed-out POST must fail");
    assert!(matches!(
        err,
        ScorpioError::Transport {
            is_timeout: true,
            ..
        }
    ));
    assert_eq!(
        post_attempts.load(Ordering::SeqCst),
        1,
        "POST /v3/workspaces must never perform mutating retries"
    );
    slow_handle.abort();
}

#[tokio::test]
async fn missing_source_ref_fails_closed_without_http_requests() {
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let router = Router::new().route(
        "/v3/workspaces",
        get(move || {
            let h = Arc::clone(&hits_clone);
            async move {
                h.fetch_add(1, Ordering::SeqCst);
                Json(Vec::<ScorpioWorkspaceStatus>::new())
            }
        }),
    );
    let (url, handle) = spawn_router(router).await;
    let _work_dir = tempfile::tempdir().expect("tempdir");
    let provider = ScorpioWorkspaceProvider::new(url, TEST_STORE_ROOT)
        .expect("provider")
        .with_work_root(_work_dir.path())
        .expect("work_root");

    let err = provider
        .create_workspace(None)
        .await
        .expect_err("source=None must fail closed");
    assert!(matches!(err, ScorpioError::MissingSourceRef));
    assert_eq!(err.error_code(), Some("missing_source_ref"));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    handle.abort();
}

#[tokio::test]
async fn create_workspace_sends_fixed_view_contract_and_validates_mountpoint() {
    #[derive(Clone, Default)]
    struct AppState {
        captured_create_body: Arc<Mutex<Option<Value>>>,
    }

    let state = AppState::default();
    let router = Router::new()
        .route(
            "/health",
            get(|| async { Json(json!({"status": "ok", "version": "0.4.1", "uptime_secs": 3})) }),
        )
        .route(
            "/v3/workspaces",
            get(|| async { Json(Vec::<ScorpioWorkspaceStatus>::new()) }).post(
                |State(st): State<AppState>, Json(body): Json<Value>| async move {
                    *st.captured_create_body.lock().await = Some(body);
                    Json(sample_status(
                        "ws-01",
                        ScorpioMountState::Mounted,
                        true,
                        format!("{TEST_STORE_ROOT}/workspaces-v3/ws-01/mount"),
                    ))
                },
            ),
        )
        .with_state(state.clone());

    let (url, handle) = spawn_router(router).await;
    let _work_dir = tempfile::tempdir().expect("tempdir");
    let provider = ScorpioWorkspaceProvider::new(url, TEST_STORE_ROOT)
        .expect("provider")
        .with_work_root(_work_dir.path())
        .expect("work_root");

    let health = provider.health_check().await.expect("health");
    assert_eq!(health.status, "ok");

    let provisioned = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect("create workspace");
    let expected_view_id = derive_mst2_view_id(TEST_COMMIT_SHA).expect("view_id");
    assert_eq!(provisioned.workspace_id, "ws-01");
    assert_eq!(provisioned.view_id, expected_view_id);
    assert_eq!(
        provisioned.mountpoint,
        PathBuf::from(format!("{TEST_STORE_ROOT}/workspaces-v3/ws-01/mount"))
    );

    let sent = state
        .captured_create_body
        .lock()
        .await
        .clone()
        .expect("captured body");
    assert_eq!(
        sent,
        json!({
            "target": {
                "kind": "view",
                "view_id": expected_view_id,
            },
            "scope": "/project/orion2",
            "delivery": "full",
            "upper_policy": "private",
        })
    );
    handle.abort();
}

#[tokio::test]
async fn create_workspace_rejects_unmounted_unready_or_wrong_mountpoint_and_cleans_up() {
    #[derive(Clone)]
    struct AppState {
        response: Arc<Mutex<ScorpioWorkspaceStatus>>,
        destroyed: Arc<Mutex<Vec<(String, bool)>>>,
    }

    let state = AppState {
        response: Arc::new(Mutex::new(sample_status(
            "ws-bad",
            ScorpioMountState::Creating,
            true,
            format!("{TEST_STORE_ROOT}/workspaces-v3/ws-bad/mount"),
        ))),
        destroyed: Arc::new(Mutex::new(Vec::new())),
    };

    let router = Router::new()
        .route(
            "/v3/workspaces",
            get(|| async {
                Json(vec![sample_status(
                    "ws-preexisting",
                    ScorpioMountState::Mounted,
                    true,
                    format!("{TEST_STORE_ROOT}/workspaces-v3/ws-preexisting/mount"),
                )])
            })
            .post(|State(st): State<AppState>| async move {
                Json(st.response.lock().await.clone())
            }),
        )
        .route(
            "/v3/workspaces/{id}/destroy",
            post(
                |State(st): State<AppState>,
                 AxumPath(id): AxumPath<String>,
                 Json(body): Json<Value>| async move {
                    let discard = body
                        .get("discard_dirty")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    st.destroyed.lock().await.push((id, discard));
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(state.clone());

    let (url, handle) = spawn_router(router).await;
    let _work_dir = tempfile::tempdir().expect("tempdir");
    let provider = ScorpioWorkspaceProvider::new(url, TEST_STORE_ROOT)
        .expect("provider")
        .with_work_root(_work_dir.path())
        .expect("work_root");

    // Case 1: mount_state != mounted
    let err1 = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("non-mounted state must be rejected");
    assert!(matches!(
        err1,
        ScorpioError::InvalidWorkspaceContract { .. }
    ));

    // Case 2: metadata_ready == false
    *state.response.lock().await = sample_status(
        "ws-unready",
        ScorpioMountState::Mounted,
        false,
        format!("{TEST_STORE_ROOT}/workspaces-v3/ws-unready/mount"),
    );
    let err2 = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("metadata_ready=false must be rejected");
    assert!(matches!(
        err2,
        ScorpioError::InvalidWorkspaceContract { .. }
    ));

    // Case 3: unexpected mountpoint outside `<store_root>/workspaces-v3/<id>/mount`
    *state.response.lock().await = sample_status(
        "ws-wrong-mp",
        ScorpioMountState::Mounted,
        true,
        "/tmp/escaped/mount",
    );
    let err3 = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("wrong mountpoint must be rejected");
    assert!(matches!(
        err3,
        ScorpioError::InvalidWorkspaceContract { .. }
    ));

    // Case 4: bad contract naming a pre-existing workspace MUST NOT destroy that existing workspace!
    *state.response.lock().await = sample_status(
        "ws-preexisting",
        ScorpioMountState::Mounted,
        false,
        format!("{TEST_STORE_ROOT}/workspaces-v3/ws-preexisting/mount"),
    );
    let err4 = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("bad contract for preexisting id must be rejected");
    assert!(matches!(
        err4,
        ScorpioError::InvalidWorkspaceContract { .. }
    ));

    let destroyed = state.destroyed.lock().await.clone();
    assert_eq!(
        destroyed,
        vec![
            ("ws-bad".to_owned(), true),
            ("ws-unready".to_owned(), true),
            ("ws-wrong-mp".to_owned(), true),
        ]
    );
    handle.abort();
}

#[tokio::test]
async fn snapshot_error_500_fails_closed_without_latest_and_destroys_only_new_failed_entries() {
    #[derive(Clone)]
    struct AppState {
        workspaces: Arc<Mutex<Vec<ScorpioWorkspaceStatus>>>,
        create_bodies: Arc<Mutex<Vec<Value>>>,
        destroyed: Arc<Mutex<Vec<(String, bool)>>>,
    }

    // Seed a pre-existing workspace (even a pre-existing Failed entry) that MUST NOT be touched!
    let state = AppState {
        workspaces: Arc::new(Mutex::new(vec![
            sample_status(
                "ws-preexisting-mounted",
                ScorpioMountState::Mounted,
                true,
                format!("{TEST_STORE_ROOT}/workspaces-v3/ws-preexisting-mounted/mount"),
            ),
            sample_status(
                "ws-preexisting-failed",
                ScorpioMountState::Failed,
                false,
                format!("{TEST_STORE_ROOT}/workspaces-v3/ws-preexisting-failed/mount"),
            ),
        ])),
        create_bodies: Arc::new(Mutex::new(Vec::new())),
        destroyed: Arc::new(Mutex::new(Vec::new())),
    };

    let router =
        Router::new()
            .route(
                "/v3/workspaces",
                get(|State(st): State<AppState>| async move {
                    Json(st.workspaces.lock().await.clone())
                })
                .post(
                    |State(st): State<AppState>, Json(body): Json<Value>| async move {
                        st.create_bodies.lock().await.push(body);
                        // Real scorpiofs leaves a MountState::Failed entry on SNAPSHOT_ERROR.
                        st.workspaces.lock().await.push(sample_status(
                            "ws-new-failed",
                            ScorpioMountState::Failed,
                            false,
                            format!("{TEST_STORE_ROOT}/workspaces-v3/ws-new-failed/mount"),
                        ));
                        (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(json!({
                                "code": "SNAPSHOT_ERROR",
                                "message": "view_id not published on remote MST/2"
                            })),
                        )
                            .into_response()
                    },
                ),
            )
            .route(
                "/v3/workspaces/{id}/destroy",
                post(
                    |State(st): State<AppState>,
                     AxumPath(id): AxumPath<String>,
                     Json(body): Json<Value>| async move {
                        let discard = body
                            .get("discard_dirty")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        st.destroyed.lock().await.push((id.clone(), discard));
                        st.workspaces
                            .lock()
                            .await
                            .retain(|ws| ws.workspace_id != id);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(state.clone());

    let (url, handle) = spawn_router(router).await;
    let _work_dir = tempfile::tempdir().expect("tempdir");
    let provider = ScorpioWorkspaceProvider::new(url, TEST_STORE_ROOT)
        .expect("provider")
        .with_work_root(_work_dir.path())
        .expect("work_root");

    let err = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("500 SNAPSHOT_ERROR must fail closed");

    match err {
        ScorpioError::CreateFailed {
            status,
            code,
            cleaned_failed_ids,
            cleanup_errors,
            ..
        } => {
            assert_eq!(status, 500);
            assert_eq!(code.as_deref(), Some("SNAPSHOT_ERROR"));
            assert_eq!(cleaned_failed_ids, vec!["ws-new-failed".to_owned()]);
            assert!(cleanup_errors.is_empty());
        }
        other => panic!("expected CreateFailed, got {other:?}"),
    }

    // Must have sent EXACTLY 1 POST /v3/workspaces (never retried, never fell back to `latest`).
    let create_bodies = state.create_bodies.lock().await.clone();
    assert_eq!(create_bodies.len(), 1);
    assert_eq!(create_bodies[0]["target"]["kind"], json!("view"));

    // Must have destroyed ONLY `ws-new-failed` with `discard_dirty: true`, leaving preexisting entries intact.
    let destroyed = state.destroyed.lock().await.clone();
    assert_eq!(destroyed, vec![("ws-new-failed".to_owned(), true)]);
    let remaining: Vec<String> = state
        .workspaces
        .lock()
        .await
        .iter()
        .map(|w| w.workspace_id.clone())
        .collect();
    assert_eq!(
        remaining,
        vec![
            "ws-preexisting-mounted".to_owned(),
            "ws-preexisting-failed".to_owned()
        ]
    );

    // Oversized 500 response body must STILL clean up newly added Failed entries!
    let oversized_state = AppState {
        workspaces: Arc::new(Mutex::new(Vec::new())),
        create_bodies: Arc::new(Mutex::new(Vec::new())),
        destroyed: Arc::new(Mutex::new(Vec::new())),
    };
    let oversized_router =
        Router::new()
            .route(
                "/v3/workspaces",
                get(|State(st): State<AppState>| async move {
                    Json(st.workspaces.lock().await.clone())
                })
                .post(|State(st): State<AppState>| async move {
                    st.workspaces.lock().await.push(sample_status(
                        "ws-oversized-failed",
                        ScorpioMountState::Failed,
                        false,
                        format!("{TEST_STORE_ROOT}/workspaces-v3/ws-oversized-failed/mount"),
                    ));
                    Response::builder()
                        .status(StatusCode::INTERNAL_SERVER_ERROR)
                        .body(Body::from(vec![b'e'; 2048]))
                        .expect("resp")
                }),
            )
            .route(
                "/v3/workspaces/{id}/destroy",
                post(
                    |State(st): State<AppState>,
                     AxumPath(id): AxumPath<String>,
                     Json(body): Json<Value>| async move {
                        let discard = body
                            .get("discard_dirty")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        st.destroyed.lock().await.push((id, discard));
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(oversized_state.clone());
    let (ov_url, ov_handle) = spawn_router(oversized_router).await;
    let ov_work_dir = tempfile::tempdir().expect("tempdir");
    let ov_provider = ScorpioWorkspaceProvider::new(ov_url, TEST_STORE_ROOT)
        .expect("provider")
        .with_max_response_bytes(1024)
        .expect("max bytes")
        .with_work_root(ov_work_dir.path())
        .expect("work_root");
    let ov_err = ov_provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("oversized 500 must fail");
    assert!(matches!(
        ov_err,
        ScorpioError::ResponseTooLarge { limit_bytes: 1024 }
    ));
    assert_eq!(
        *oversized_state.destroyed.lock().await,
        vec![("ws-oversized-failed".to_owned(), true)]
    );
    ov_handle.abort();

    // Known 500 status followed by broken body stream AND 302 redirect on create must BOTH
    // sweep newly added Failed entries under the exclusive lock!
    let stream_err_state = AppState {
        workspaces: Arc::new(Mutex::new(Vec::new())),
        create_bodies: Arc::new(Mutex::new(Vec::new())),
        destroyed: Arc::new(Mutex::new(Vec::new())),
    };
    let mode = Arc::new(AtomicUsize::new(0));
    let mode_post = Arc::clone(&mode);
    let stream_err_router =
        Router::new()
            .route(
                "/v3/workspaces",
                get(|State(st): State<AppState>| async move {
                    Json(st.workspaces.lock().await.clone())
                })
                .post(move |State(st): State<AppState>| {
                    let m = mode_post.fetch_add(1, Ordering::SeqCst);
                    async move {
                        if m == 0 {
                            st.workspaces.lock().await.push(sample_status(
                                "ws-500-truncated",
                                ScorpioMountState::Failed,
                                false,
                                format!("{TEST_STORE_ROOT}/workspaces-v3/ws-500-truncated/mount"),
                            ));
                            let (tx, rx) = tokio::sync::mpsc::channel::<
                                Result<axum::body::Bytes, std::io::Error>,
                            >(2);
                            tokio::spawn(async move {
                                let _ = tx
                                    .send(Ok(axum::body::Bytes::from_static(
                                        b"{\"code\":\"SNAPSHOT_ERROR\",",
                                    )))
                                    .await;
                                tokio::time::sleep(Duration::from_millis(30)).await;
                                let _ = tx
                                    .send(Err(std::io::Error::new(
                                        std::io::ErrorKind::ConnectionReset,
                                        "broken body",
                                    )))
                                    .await;
                            });
                            let stream = futures_util::stream::unfold(rx, |mut rx| async move {
                                rx.recv().await.map(|item| (item, rx))
                            });
                            Response::builder()
                                .status(StatusCode::INTERNAL_SERVER_ERROR)
                                .header(header::CONTENT_LENGTH, "1024")
                                .body(Body::from_stream(stream))
                                .expect("resp")
                        } else {
                            st.workspaces.lock().await.push(sample_status(
                                "ws-302-failed",
                                ScorpioMountState::Failed,
                                false,
                                format!("{TEST_STORE_ROOT}/workspaces-v3/ws-302-failed/mount"),
                            ));
                            Response::builder()
                                .status(StatusCode::FOUND)
                                .header(header::LOCATION, HeaderValue::from_static("/elsewhere"))
                                .body(Body::empty())
                                .expect("resp")
                        }
                    }
                }),
            )
            .route(
                "/v3/workspaces/{id}/destroy",
                post(
                    |State(st): State<AppState>,
                     AxumPath(id): AxumPath<String>,
                     Json(body): Json<Value>| async move {
                        let discard = body
                            .get("discard_dirty")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        st.destroyed.lock().await.push((id.clone(), discard));
                        st.workspaces
                            .lock()
                            .await
                            .retain(|ws| ws.workspace_id != id);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(stream_err_state.clone());
    let (se_url, se_handle) = spawn_router(stream_err_router).await;
    let se_work_dir = tempfile::tempdir().expect("tempdir");
    let se_provider = ScorpioWorkspaceProvider::new(se_url, TEST_STORE_ROOT)
        .expect("provider")
        .with_work_root(se_work_dir.path())
        .expect("work_root");

    let e500 = se_provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("500 with broken body stream must fail");
    assert!(
        matches!(
            e500,
            ScorpioError::Transport {
                response_status: Some(500),
                ..
            }
        ),
        "expected Transport with response_status=Some(500), got {e500:?}"
    );
    let e302 = se_provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("302 on create must fail");
    assert!(matches!(
        e302,
        ScorpioError::RedirectNotAllowed { status: 302, .. }
    ));
    assert_eq!(
        *stream_err_state.destroyed.lock().await,
        vec![
            ("ws-500-truncated".to_owned(), true),
            ("ws-302-failed".to_owned(), true),
        ]
    );
    se_handle.abort();
    handle.abort();
}

#[tokio::test]
async fn destroy_workspace_http_accepts_204_and_404_and_rejects_500() {
    let router = Router::new().route(
        "/v3/workspaces/{id}/destroy",
        post(|AxumPath(id): AxumPath<String>| async move {
            match id.as_str() {
                "ws-ok" => StatusCode::NO_CONTENT.into_response(),
                "ws-gone" => (
                    StatusCode::NOT_FOUND,
                    Json(json!({"code": "WORKSPACE_NOT_FOUND", "message": "gone"})),
                )
                    .into_response(),
                _ => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"code": "WORKSPACE_IO", "message": "disk error"})),
                )
                    .into_response(),
            }
        }),
    );
    let (url, handle) = spawn_router(router).await;
    let _work_dir = tempfile::tempdir().expect("tempdir");
    let provider = ScorpioWorkspaceProvider::new(url, TEST_STORE_ROOT)
        .expect("provider")
        .with_work_root(_work_dir.path())
        .expect("work_root");

    provider
        .destroy_workspace_http("ws-ok", true)
        .await
        .expect("204 ok");
    provider
        .destroy_workspace_http("ws-gone", true)
        .await
        .expect("404 ok");
    let err = provider
        .destroy_workspace_http("ws-err", true)
        .await
        .expect_err("500 must fail");
    assert!(matches!(err, ScorpioError::HttpStatus { status: 500, .. }));
    assert_eq!(err.error_code(), Some("WORKSPACE_IO"));
    handle.abort();
}
