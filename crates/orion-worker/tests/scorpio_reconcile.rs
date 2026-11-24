use std::fs;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use orion_contracts::TaskSourceRef;
use orion_worker::scorpio::{MountProbe, MountProbeResult};
use orion_worker::{
    SCORPIO_WORKSPACES_SUBDIR, ScorpioDirtyState, ScorpioError, ScorpioHydrationState,
    ScorpioLeaseState, ScorpioMountState, ScorpioPinState, ScorpioWorkspaceProvider,
    ScorpioWorkspaceStatus, WorkspaceBackend, WorkspaceManager,
};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use url::Url;

const TEST_COMMIT_SHA: &str = "0123456789abcdef0123456789abcdef01234567";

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
    store_root: &Path,
) -> ScorpioWorkspaceStatus {
    ScorpioWorkspaceStatus {
        workspace_id: id.to_owned(),
        generation: "1".to_owned(),
        snapshot_id: Some("sha256:snap".to_owned()),
        mountpoint: store_root
            .join(SCORPIO_WORKSPACES_SUBDIR)
            .join(id)
            .join("mount")
            .to_string_lossy()
            .into_owned(),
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
async fn ambiguous_create_bounds_blocked_list_and_degrades() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_root = dir.path().join("store");
    let work_root = dir.path().join("work");

    let list_calls = Arc::new(AtomicUsize::new(0));
    let list_calls_handler = Arc::clone(&list_calls);
    let dirty_marker_exists_before_sweep_returns =
        Arc::new(std::sync::atomic::AtomicBool::new(false));
    let marker_check_flag = Arc::clone(&dirty_marker_exists_before_sweep_returns);
    let marker_path_for_handler = work_root.join("auth/.worker_dirty_workspaces.json");

    let router = Router::new().route(
        "/v3/workspaces",
        get(move || {
            let call_idx = list_calls_handler.fetch_add(1, Ordering::SeqCst);
            let flag = Arc::clone(&marker_check_flag);
            let mp = marker_path_for_handler.clone();
            async move {
                if call_idx == 0 {
                    // Pre-create snapshot succeeds immediately.
                    Json(Vec::<ScorpioWorkspaceStatus>::new())
                } else {
                    // Dirty marker MUST ALREADY be durably persisted on disk BEFORE the sweep waits!
                    flag.store(mp.exists(), Ordering::SeqCst);
                    // Post-timeout list simulates scorpiofs `list()` blocked on `workspace.runtime.lock()`!
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    Json(Vec::<ScorpioWorkspaceStatus>::new())
                }
            }
        })
        .post(|| async move {
            // POST hangs past http_timeout (120ms).
            tokio::time::sleep(Duration::from_secs(5)).await;
            StatusCode::OK
        }),
    );

    let (url, handle) = spawn_router(router).await;
    let provider =
        ScorpioWorkspaceProvider::with_timeout(url, &store_root, Duration::from_millis(120))
            .expect("provider")
            .with_reconcile_deadline(Duration::from_millis(180))
            .expect("deadline")
            .with_work_root(&work_root)
            .expect("work_root");

    let start = Instant::now();
    let err = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("timed-out POST must fail");
    let elapsed = start.elapsed();

    assert!(matches!(
        err,
        ScorpioError::Transport {
            is_timeout: true,
            response_status: None,
            ..
        }
    ));
    // Must complete promptly bounded by http_timeout (120ms) + reconcile_deadline (180ms),
    // never blocking for the 5s simulated runtime.lock() hang!
    assert!(
        elapsed < Duration::from_secs(2),
        "blocked list must be bounded by reconcile_deadline, took {elapsed:?}"
    );
    assert!(provider.is_degraded());
    assert!(
        list_calls.load(Ordering::SeqCst) >= 2,
        "provider should have attempted deadline-bounded list sweep"
    );
    assert!(
        dirty_marker_exists_before_sweep_returns.load(Ordering::SeqCst),
        "dirty marker must be persisted on disk BEFORE the ambiguous sweep starts"
    );

    // Subsequent create_workspace MUST immediately fail closed with Degraded!
    let next_err = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("degraded provider must reject new creates");
    assert!(matches!(next_err, ScorpioError::Degraded { .. }));
    handle.abort();
}

#[tokio::test]
async fn concurrent_calls_serialize_without_destroying_live_workspace() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_root = dir.path().join("store");

    #[derive(Clone)]
    struct AppState {
        store_root: PathBuf,
        workspaces: Arc<Mutex<Vec<ScorpioWorkspaceStatus>>>,
        destroyed: Arc<Mutex<Vec<String>>>,
        post_count: Arc<AtomicUsize>,
        in_flight: Arc<AtomicUsize>,
        max_in_flight: Arc<AtomicUsize>,
    }

    use std::path::PathBuf;

    let state = AppState {
        store_root: store_root.clone(),
        workspaces: Arc::new(Mutex::new(Vec::new())),
        destroyed: Arc::new(Mutex::new(Vec::new())),
        post_count: Arc::new(AtomicUsize::new(0)),
        in_flight: Arc::new(AtomicUsize::new(0)),
        max_in_flight: Arc::new(AtomicUsize::new(0)),
    };

    let router = Router::new()
        .route(
            "/v3/workspaces",
            get(|State(st): State<AppState>| async move {
                let cur = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                st.max_in_flight.fetch_max(cur, Ordering::SeqCst);
                let list = st.workspaces.lock().await.clone();
                st.in_flight.fetch_sub(1, Ordering::SeqCst);
                Json(list)
            })
            .post(|State(st): State<AppState>| async move {
                let cur = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                st.max_in_flight.fetch_max(cur, Ordering::SeqCst);
                let idx = st.post_count.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(60)).await;
                let resp = if idx == 0 {
                    let ws = sample_status(
                        "ws-live-1",
                        ScorpioMountState::Mounted,
                        true,
                        &st.store_root,
                    );
                    st.workspaces.lock().await.push(ws.clone());
                    (StatusCode::OK, Json(ws)).into_response()
                } else {
                    let failed = sample_status(
                        "ws-failed-2",
                        ScorpioMountState::Failed,
                        false,
                        &st.store_root,
                    );
                    st.workspaces.lock().await.push(failed);
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"code": "SNAPSHOT_ERROR", "message": "not found"})),
                    )
                        .into_response()
                };
                st.in_flight.fetch_sub(1, Ordering::SeqCst);
                resp
            }),
        )
        .route(
            "/v3/workspaces/{id}/destroy",
            post(
                |State(st): State<AppState>, AxumPath(id): AxumPath<String>| async move {
                    let cur = st.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    st.max_in_flight.fetch_max(cur, Ordering::SeqCst);
                    st.destroyed.lock().await.push(id.clone());
                    st.workspaces
                        .lock()
                        .await
                        .retain(|ws| ws.workspace_id != id);
                    st.in_flight.fetch_sub(1, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .with_state(state.clone());

    let (url, handle) = spawn_router(router).await;
    let provider = Arc::new(
        ScorpioWorkspaceProvider::new(url, &store_root)
            .expect("provider")
            .with_work_root(dir.path().join("work"))
            .expect("work_root"),
    );

    let p1 = Arc::clone(&provider);
    let p2 = Arc::clone(&provider);
    let (r1, r2) = tokio::join!(
        async move { p1.create_workspace(Some(&sample_source())).await },
        async move { p2.create_workspace(Some(&sample_source())).await },
    );

    // Exactly one succeeded (ws-live-1) and one failed with SNAPSHOT_ERROR (ws-failed-2).
    let (ok_res, err_res) = match (r1, r2) {
        (Ok(ok), Err(err)) | (Err(err), Ok(ok)) => (ok, err),
        other => panic!("expected one Ok and one Err, got {other:?}"),
    };
    assert_eq!(ok_res.workspace_id, "ws-live-1");
    assert_eq!(err_res.error_code(), Some("SNAPSHOT_ERROR"));

    // Exclusive control mutex ensured max_in_flight == 1 and ONLY ws-failed-2 was destroyed!
    assert_eq!(state.max_in_flight.load(Ordering::SeqCst), 1);
    assert_eq!(
        *state.destroyed.lock().await,
        vec!["ws-failed-2".to_owned()]
    );
    let remaining: Vec<String> = state
        .workspaces
        .lock()
        .await
        .iter()
        .map(|w| w.workspace_id.clone())
        .collect();
    assert_eq!(remaining, vec!["ws-live-1".to_owned()]);
    handle.abort();
}

#[tokio::test]
async fn connection_reset_followed_by_empty_list_still_degrades_fail_closed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_root = dir.path().join("store");
    let work_root = dir.path().join("work");

    // Raw TCP mock server: responds `[]` to GET /v3/workspaces, abruptly closes socket (EOF)
    // on POST /v3/workspaces to simulate a connection reset before delayed server-side insert!
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            if req.starts_with("GET /v3/workspaces") {
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]";
                let _ = stream.write_all(resp.as_bytes()).await;
            } else {
                // Abruptly close socket on POST without writing any status (EOF).
                drop(stream);
            }
        }
    });

    let url = Url::parse(&format!("http://{addr}")).expect("url");
    let provider = ScorpioWorkspaceProvider::new(url, &store_root)
        .expect("provider")
        .with_reconcile_deadline(Duration::from_secs(2))
        .expect("deadline")
        .with_work_root(&work_root)
        .expect("work_root");

    let err = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("EOF on POST must fail");
    assert!(matches!(
        err,
        ScorpioError::Transport {
            response_status: None,
            ..
        }
    ));
    // Even though best-effort GET /v3/workspaces returned `[]`, provider MUST still enter Degraded!
    assert!(provider.is_degraded());
    let next_err = provider
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("must reject subsequent tasks when degraded");
    assert!(matches!(next_err, ScorpioError::Degraded { .. }));
    server.abort();
}

#[tokio::test]
async fn release_workspace_unconfirmed_persists_dirty_skips_destroy_and_survives_restart_reconcile()
{
    let dir = tempfile::tempdir().expect("tempdir");
    let store_root = dir.path().join("store");
    let work_root = dir.path().join("work");
    let cache_root = dir.path().join("cache");
    let ws_disk_dir = store_root.join(SCORPIO_WORKSPACES_SUBDIR).join("ws-busy-1");
    fs::create_dir_all(ws_disk_dir.join("mount")).expect("seed disk dir");

    let destroy_calls = Arc::new(AtomicUsize::new(0));
    let destroy_calls_handler = Arc::clone(&destroy_calls);
    let router = Router::new()
        .route(
            "/v3/workspaces",
            get(|| async { Json(Vec::<ScorpioWorkspaceStatus>::new()) }),
        )
        .route(
            "/v3/workspaces/{id}/destroy",
            post(move || {
                let calls = Arc::clone(&destroy_calls_handler);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    StatusCode::NO_CONTENT
                }
            }),
        );
    let (url, handle) = spawn_router(router).await;

    let ws_mgr = Arc::new(
        WorkspaceManager::new(&work_root, &cache_root, WorkspaceBackend::ScorpioFs)
            .expect("ws_mgr"),
    );
    let provider1 = ScorpioWorkspaceProvider::new(url.clone(), &store_root)
        .expect("provider1")
        .with_workspace_manager(Arc::clone(&ws_mgr))
        .expect("ws_mgr");

    // Unconfirmed release (UnconfirmedStop / CleanupFailedDegraded): MUST skip `/destroy`,
    // persist `.worker_dirty_workspaces.json`, and degrade!
    let err = provider1
        .release_workspace("ws-busy-1", false)
        .await
        .expect_err("unconfirmed release must degrade");
    assert!(matches!(err, ScorpioError::Degraded { .. }));
    assert!(provider1.is_degraded());
    assert_eq!(destroy_calls.load(Ordering::SeqCst), 0);
    assert!(ws_disk_dir.exists());

    let record = ws_mgr
        .read_dirty_record()
        .expect("read dirty")
        .expect("dirty record must be persisted");
    assert_eq!(record.entries[0].attempt_id, "ws-busy-1");
    assert_eq!(record.entries[0].backend, "scorpiofs");

    // Simulate worker restart with a brand new provider instance: even with `agent_confirmed=true`,
    // `reconcile_startup` sees persisted scorpiofs dirty marker -> preserves API & disk & stays Degraded!
    let provider2 = ScorpioWorkspaceProvider::new(url.clone(), &store_root)
        .expect("provider2")
        .with_workspace_manager(Arc::clone(&ws_mgr))
        .expect("ws_mgr");
    let restart_err = provider2
        .reconcile_startup(true, None)
        .await
        .expect_err("restart with dirty scorpiofs record must stay Degraded");
    assert!(matches!(restart_err, ScorpioError::Degraded { .. }));
    assert!(provider2.is_degraded());
    assert_eq!(destroy_calls.load(Ordering::SeqCst), 0);
    assert!(ws_disk_dir.exists());

    // Passing an absent alternate dirty_marker path MUST NOT bypass the real configured marker!
    let provider3 = ScorpioWorkspaceProvider::new(url, &store_root)
        .expect("provider3")
        .with_workspace_manager(Arc::clone(&ws_mgr))
        .expect("ws_mgr");
    let absent_marker = dir.path().join("absent-marker.json");
    let bypass_err = provider3
        .reconcile_startup(true, Some(&absent_marker))
        .await
        .expect_err("absent extra dirty_marker must NOT bypass real persisted dirty marker");
    assert!(matches!(bypass_err, ScorpioError::Degraded { .. }));
    assert!(provider3.is_degraded());
    assert_eq!(destroy_calls.load(Ordering::SeqCst), 0);
    assert!(ws_disk_dir.exists());
    handle.abort();
}

#[tokio::test]
async fn destroy_workspace_handles_204_404_and_degrades_on_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_root = dir.path().join("store");
    let work_root = dir.path().join("work");

    let router = Router::new().route(
        "/v3/workspaces/{id}/destroy",
        post(|AxumPath(id): AxumPath<String>| async move {
            match id.as_str() {
                "ws-204" => StatusCode::NO_CONTENT.into_response(),
                "ws-404" => StatusCode::NOT_FOUND.into_response(),
                _ => (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"code": "WORKSPACE_IO", "message": "umount busy"})),
                )
                    .into_response(),
            }
        }),
    );
    let (url, handle) = spawn_router(router).await;
    let provider = ScorpioWorkspaceProvider::new(url, &store_root)
        .expect("provider")
        .with_work_root(&work_root)
        .expect("work_root");

    provider
        .release_workspace("ws-204", true)
        .await
        .expect("204 ok");
    provider.destroy_workspace("ws-404").await.expect("404 ok");
    assert!(!provider.is_degraded());

    let err = provider
        .destroy_workspace("ws-500")
        .await
        .expect_err("500 must degrade");
    assert!(matches!(err, ScorpioError::Degraded { .. }));
    assert!(provider.is_degraded());
    assert!(
        work_root
            .join("auth/.worker_dirty_workspaces.json")
            .exists()
    );
    handle.abort();
}

#[tokio::test]
async fn reconcile_startup_unconfirmed_preserves_state_and_confirmed_cleans_api_and_disk_and_detects_fuse()
 {
    struct FixedMountProbe {
        result: MountProbeResult,
    }
    impl MountProbe for FixedMountProbe {
        fn probe(&self, _path: &Path) -> Result<MountProbeResult, io::Error> {
            Ok(self.result)
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let store_root = dir.path().join("store");
    let work_root = dir.path().join("work");
    let orphan_dir = store_root
        .join(SCORPIO_WORKSPACES_SUBDIR)
        .join("ws-disk-orphan");
    fs::create_dir_all(orphan_dir.join("mount")).expect("seed orphan dir");
    fs::write(orphan_dir.join("mount/file.txt"), b"leftover").expect("seed file");

    let destroyed = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
    let destroyed_handler = Arc::clone(&destroyed);
    let store_for_router = store_root.clone();
    let router = Router::new()
        .route(
            "/v3/workspaces",
            get(move || {
                let sr = store_for_router.clone();
                async move {
                    Json(vec![
                        sample_status("ws-api-1", ScorpioMountState::Mounted, true, &sr),
                        sample_status("ws-api-2", ScorpioMountState::Failed, false, &sr),
                    ])
                }
            }),
        )
        .route(
            "/v3/workspaces/{id}/destroy",
            post(
                move |AxumPath(id): AxumPath<String>, Json(body): Json<Value>| {
                    let d = Arc::clone(&destroyed_handler);
                    async move {
                        let discard = body
                            .get("discard_dirty")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        d.lock().await.push((id, discard));
                        StatusCode::NO_CONTENT
                    }
                },
            ),
        );
    let (url, handle) = spawn_router(router).await;

    // 1. reconcile_startup(false) preserves both API and disk residuals and enters Degraded.
    let provider_unconf = ScorpioWorkspaceProvider::new(url.clone(), &store_root)
        .expect("provider")
        .with_work_root(&work_root)
        .expect("work_root");
    let err_unconf = provider_unconf
        .reconcile_startup(false, None)
        .await
        .expect_err("unconfirmed startup must fail closed");
    assert!(matches!(err_unconf, ScorpioError::Degraded { .. }));
    assert!(provider_unconf.is_degraded());
    assert!(destroyed.lock().await.is_empty());
    assert!(orphan_dir.exists());

    // 2. reconcile_startup(true) with clean work_root destroys API entries and removes unmounted disk residuals.
    let provider_ok = ScorpioWorkspaceProvider::new(url.clone(), &store_root)
        .expect("provider_ok")
        .with_work_root(dir.path().join("clean_work"))
        .expect("clean_work");
    let report = provider_ok
        .reconcile_startup(true, None)
        .await
        .expect("confirmed startup reconcile must succeed");
    assert_eq!(
        report.destroyed_api_workspaces,
        vec!["ws-api-1".to_owned(), "ws-api-2".to_owned()]
    );
    assert_eq!(
        report.removed_disk_residuals,
        vec!["ws-disk-orphan".to_owned()]
    );
    assert_eq!(
        *destroyed.lock().await,
        vec![("ws-api-1".to_owned(), true), ("ws-api-2".to_owned(), true),]
    );
    assert!(!orphan_dir.exists());
    assert!(!provider_ok.is_degraded());

    // 2b. Non-UTF-8 directory name under `workspaces-v3` must be probed and removed using its
    // exact raw `OsString` path (never mangled via `to_string_lossy()`).
    {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let raw_name = OsStr::from_bytes(b"ws-nonutf8-\xff\xfe");
        let non_utf8_dir = store_root.join(SCORPIO_WORKSPACES_SUBDIR).join(raw_name);
        fs::create_dir_all(non_utf8_dir.join("mount")).expect("seed non-utf8 dir");
        assert!(non_utf8_dir.exists());
        let provider_non_utf8 = ScorpioWorkspaceProvider::new(url.clone(), &store_root)
            .expect("provider_non_utf8")
            .with_work_root(dir.path().join("non_utf8_work"))
            .expect("non_utf8_work");
        let report_raw = provider_non_utf8
            .reconcile_startup(true, None)
            .await
            .expect("non-utf8 residual must be removed cleanly");
        assert_eq!(report_raw.removed_disk_residuals.len(), 1);
        assert!(
            !non_utf8_dir.exists(),
            "raw non-UTF-8 directory must actually be removed on disk"
        );
    }

    // 3. Active FUSE mount (`0x65735546`) detected -> MUST preserve dir and fail closed into Degraded!
    let fuse_dir = store_root
        .join(SCORPIO_WORKSPACES_SUBDIR)
        .join("ws-fuse-live");
    fs::create_dir_all(fuse_dir.join("mount")).expect("seed fuse_dir");
    let provider_fuse = ScorpioWorkspaceProvider::new(url.clone(), &store_root)
        .expect("provider_fuse")
        .with_work_root(dir.path().join("fuse_work"))
        .expect("fuse_work")
        .with_mount_probe(Arc::new(FixedMountProbe {
            result: MountProbeResult::ActiveFuseMount,
        }));
    let err_fuse = provider_fuse
        .reconcile_startup(true, None)
        .await
        .expect_err("active FUSE mount must degrade");
    assert!(matches!(err_fuse, ScorpioError::Degraded { .. }));
    assert!(provider_fuse.is_degraded());
    assert!(fuse_dir.exists());

    // 4. Stale FUSE mount (`ENOTCONN`) detected -> MUST preserve dir and fail closed into Degraded!
    let provider_stale = ScorpioWorkspaceProvider::new(url, &store_root)
        .expect("provider_stale")
        .with_work_root(dir.path().join("stale_work"))
        .expect("stale_work")
        .with_mount_probe(Arc::new(FixedMountProbe {
            result: MountProbeResult::StaleFuseMount,
        }));
    let err_stale = provider_stale
        .reconcile_startup(true, None)
        .await
        .expect_err("stale FUSE mount ENOTCONN must degrade");
    assert!(matches!(err_stale, ScorpioError::Degraded { .. }));
    assert!(provider_stale.is_degraded());
    assert!(fuse_dir.exists());
    handle.abort();
}

#[tokio::test]
async fn unconfigured_dirty_store_disk_stat_error_and_failed_cleanup_all_degrade() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let store_root = dir.path().join("store");
    let work_root = dir.path().join("work");

    let list_calls = Arc::new(AtomicUsize::new(0));
    let list_calls_h = Arc::clone(&list_calls);
    let sr = store_root.clone();
    let router = Router::new()
        .route(
            "/v3/workspaces",
            get(move || {
                let n = list_calls_h.fetch_add(1, Ordering::SeqCst);
                let sr = sr.clone();
                async move {
                    if n == 0 {
                        Json(Vec::<ScorpioWorkspaceStatus>::new())
                    } else {
                        Json(vec![sample_status(
                            "ws-uncleanable-failed",
                            ScorpioMountState::Failed,
                            false,
                            &sr,
                        )])
                    }
                }
            })
            .post(|| async {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"code": "SNAPSHOT_ERROR", "message": "missing view"})),
                )
            }),
        )
        .route(
            "/v3/workspaces/{id}/destroy",
            post(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
    let (url, handle) = spawn_router(router).await;

    // 1. Missing dirty_store on create_workspace / release_workspace / reconcile_startup fails closed!
    let provider_no_store_create =
        ScorpioWorkspaceProvider::new(url.clone(), &store_root).expect("provider");
    assert!(matches!(
        provider_no_store_create
            .create_workspace(Some(&sample_source()))
            .await,
        Err(ScorpioError::Degraded { .. })
    ));
    assert!(provider_no_store_create.is_degraded());

    let provider_no_store =
        ScorpioWorkspaceProvider::new(url.clone(), &store_root).expect("provider");
    assert!(matches!(
        provider_no_store.release_workspace("ws-1", false).await,
        Err(ScorpioError::Degraded { .. })
    ));
    assert!(provider_no_store.is_degraded());

    // 2. Failed destroy during deterministic 500 SNAPSHOT_ERROR cleanup degrades + persists dirty!
    let provider_cleanup_fail = ScorpioWorkspaceProvider::new(url.clone(), &store_root)
        .expect("provider")
        .with_work_root(&work_root)
        .expect("work_root");
    let err = provider_cleanup_fail
        .create_workspace(Some(&sample_source()))
        .await
        .expect_err("500 must fail");
    assert!(matches!(err, ScorpioError::CreateFailed { .. }));
    assert!(
        provider_cleanup_fail.is_degraded(),
        "failed cleanup of newly-failed entry must degrade provider"
    );
    assert!(
        work_root
            .join("auth/.worker_dirty_workspaces.json")
            .exists()
    );

    // 3. Non-NotFound stat error on `<store_root>/workspaces-v3` (e.g., unreadable parent 0o000)
    // must fail closed into Degraded instead of being treated as a clean startup!
    let locked_store = dir.path().join("locked_store");
    fs::create_dir_all(locked_store.join(SCORPIO_WORKSPACES_SUBDIR)).expect("locked_store");
    let empty_router = Router::new().route(
        "/v3/workspaces",
        get(|| async { Json(Vec::<ScorpioWorkspaceStatus>::new()) }),
    );
    let (empty_url, empty_handle) = spawn_router(empty_router).await;
    let provider_locked = ScorpioWorkspaceProvider::new(empty_url, &locked_store)
        .expect("provider_locked")
        .with_work_root(dir.path().join("locked_work"))
        .expect("locked_work");
    fs::set_permissions(&locked_store, fs::Permissions::from_mode(0o000)).expect("chmod 000");
    let res = provider_locked.reconcile_startup(true, None).await;
    let _ = fs::set_permissions(&locked_store, fs::Permissions::from_mode(0o700));
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        assert!(
            matches!(res, Err(ScorpioError::Degraded { .. })),
            "EACCES on workspaces-v3 stat must fail closed into Degraded, got {res:?}"
        );
        assert!(provider_locked.is_degraded());
    }

    empty_handle.abort();
    handle.abort();
}

#[tokio::test]
async fn ambiguous_create_best_effort_destroys_only_newly_inserted_entry_and_degrades() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store_root = dir.path().join("store");
    let work_root = dir.path().join("work");

    #[derive(Clone)]
    struct AppState {
        store_root: std::path::PathBuf,
        workspaces: Arc<Mutex<Vec<ScorpioWorkspaceStatus>>>,
        destroyed: Arc<Mutex<Vec<String>>>,
    }

    let state = AppState {
        store_root: store_root.clone(),
        workspaces: Arc::new(Mutex::new(vec![sample_status(
            "ws-preexisting",
            ScorpioMountState::Mounted,
            true,
            &store_root,
        )])),
        destroyed: Arc::new(Mutex::new(Vec::new())),
    };

    let router =
        Router::new()
            .route(
                "/v3/workspaces",
                get(|State(st): State<AppState>| async move {
                    Json(st.workspaces.lock().await.clone())
                })
                .post(|State(st): State<AppState>| async move {
                    // Server inserts new workspace, then hangs past client timeout!
                    st.workspaces.lock().await.push(sample_status(
                        "ws-ambig-new",
                        ScorpioMountState::Mounted,
                        true,
                        &st.store_root,
                    ));
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    StatusCode::OK
                }),
            )
            .route(
                "/v3/workspaces/{id}/destroy",
                post(
                    |State(st): State<AppState>, AxumPath(id): AxumPath<String>| async move {
                        st.destroyed.lock().await.push(id.clone());
                        st.workspaces.lock().await.retain(|w| w.workspace_id != id);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .with_state(state.clone());

    let (url, handle) = spawn_router(router).await;
    let provider =
        ScorpioWorkspaceProvider::with_timeout(url, &store_root, Duration::from_millis(100))
            .expect("provider")
            .with_reconcile_deadline(Duration::from_secs(2))
            .expect("deadline")
            .with_work_root(&work_root)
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
    assert!(provider.is_degraded());
    assert_eq!(
        *state.destroyed.lock().await,
        vec!["ws-ambig-new".to_owned()]
    );
    let remaining: Vec<String> = state
        .workspaces
        .lock()
        .await
        .iter()
        .map(|w| w.workspace_id.clone())
        .collect();
    assert_eq!(remaining, vec!["ws-preexisting".to_owned()]);
    handle.abort();
}
