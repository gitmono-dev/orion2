use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::put;
use chrono::Utc;
use orion_contracts::{JwtClaims, SERVER_HTTP_JWT_POLICY, TaskCreateRequest, TaskSourceRef};
use orion_db::{OrionDb, RandomIdGenerator, SubmitClTask, SystemClock};
use orion_server::ci_callback::{
    CI_CALLBACK_MAX_ATTEMPTS, CiCallbackDispatcher, CiCallbackPayload, generate_lease_owner,
};
use orion_server::mega2_webhook::{sha256_hex, verify_canonical_v2_signature};
use orion_server::{AppState, Mega2CallbackConfig};
use orion_test_support::{InfraSession, encode_test_jwt};
use tokio::sync::{Barrier, Mutex, oneshot};

const CALLBACK_SECRET: &str = "orion2-clb07-test-mega2-callback-secret-32b";
const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

static TEST_LOCK: Mutex<()> = Mutex::const_new(());
static UNIQUE_SEQ: AtomicU64 = AtomicU64::new(0);

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    let seq = UNIQUE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{nanos}-{seq}")
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix time")
        .as_secs() as i64
}

fn http_token(secret: &str, environment_id: &str, scope: &str) -> String {
    let now = unix_now();
    encode_test_jwt(
        secret,
        &JwtClaims {
            iss: SERVER_HTTP_JWT_POLICY.iss.to_owned(),
            aud: vec![SERVER_HTTP_JWT_POLICY.aud.to_owned()],
            sub: "service01".to_owned(),
            environment_id: environment_id.to_owned(),
            scope: scope.to_owned(),
            exp: now + 60,
            nbf: now,
            jti: unique("jti-clb07"),
        },
    )
    .expect("http jwt")
}

async fn clear_pending_outbox(pool: &sqlx::PgPool) {
    sqlx::query("UPDATE ci_callback_outbox SET state = 'delivered' WHERE state = 'pending'")
        .execute(pool)
        .await
        .expect("clear pending outbox rows from prior tests");
}

#[derive(Debug, Clone)]
struct RecordedRequest {
    cl_link: String,
    timestamp: i64,
    nonce: String,
    signature_v2: String,
    raw_body: Vec<u8>,
    payload: CiCallbackPayload,
}

type ArrivedSender = Arc<Mutex<Option<oneshot::Sender<()>>>>;
type ReleaseReceiver = Arc<Mutex<Option<oneshot::Receiver<(StatusCode, String)>>>>;

#[derive(Clone)]
enum MockAction {
    Respond(StatusCode, String),
    WaitBarrierThenOk(Arc<Barrier>),
    HoldUntilRelease(ArrivedSender, ReleaseReceiver),
}

#[derive(Clone, Default)]
struct MockMega2State {
    secret: String,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    /// Per `cl_link` queue of scripted responses; falls back to 200 OK when empty.
    scripts: Arc<Mutex<HashMap<String, Vec<MockAction>>>>,
}

async fn mock_ci_check_handler(
    State(state): State<MockMega2State>,
    Path(cl_link): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, String) {
    let ts_str = headers
        .get("x-orion-timestamp")
        .and_then(|v| v.to_str().ok())
        .expect("missing X-Orion-Timestamp");
    let nonce = headers
        .get("x-orion-nonce")
        .and_then(|v| v.to_str().ok())
        .expect("missing X-Orion-Nonce")
        .to_owned();
    let sig = headers
        .get("x-orion-signature-v2")
        .and_then(|v| v.to_str().ok())
        .expect("missing X-Orion-Signature-V2")
        .to_owned();

    let path = format!("/api/v1/cl/{cl_link}/checks/ci");
    assert!(
        verify_canonical_v2_signature(
            &state.secret,
            "PUT",
            &path,
            ts_str,
            &nonce,
            "",
            &sha256_hex(&body),
            &sig,
        ),
        "canonical V2 signature failed for {path}"
    );
    let timestamp = ts_str.parse::<i64>().expect("numeric timestamp");
    let payload: CiCallbackPayload = serde_json::from_slice(&body).expect("callback json");

    state.recorded.lock().await.push(RecordedRequest {
        cl_link: cl_link.clone(),
        timestamp,
        nonce,
        signature_v2: sig,
        raw_body: body.to_vec(),
        payload,
    });

    let action = {
        let mut scripts = state.scripts.lock().await;
        scripts
            .get_mut(&cl_link)
            .and_then(|queue| (!queue.is_empty()).then(|| queue.remove(0)))
    };

    match action {
        Some(MockAction::Respond(code, resp_body)) => (code, resp_body),
        Some(MockAction::WaitBarrierThenOk(barrier)) => {
            barrier.wait().await;
            (StatusCode::OK, r#"{"applied":true}"#.to_owned())
        }
        Some(MockAction::HoldUntilRelease(arrived_tx, release_rx)) => {
            if let Some(tx) = arrived_tx.lock().await.take() {
                let _ = tx.send(());
            }
            let rx = release_rx
                .lock()
                .await
                .take()
                .expect("release receiver present");
            rx.await.expect("release signal")
        }
        None => (StatusCode::OK, r#"{"applied":true}"#.to_owned()),
    }
}

async fn spawn_mock_mega2(state: MockMega2State) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock mega2");
    let addr = listener.local_addr().expect("mock addr");
    let router = Router::new()
        .route("/api/v1/cl/{link}/checks/ci", put(mock_ci_check_handler))
        .with_state(state);
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve mock");
    });
    (addr, handle)
}

async fn seed_cl_task(
    db: &OrionDb<SystemClock, RandomIdGenerator>,
    env_id: &str,
    cl_link: &str,
    head_revision: i64,
) -> (String, String) {
    let submitted = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.to_owned(),
            idempotency_key: unique("idem-cb"),
            targets: vec!["//app:server".to_owned()],
            source: TaskSourceRef {
                repo_path: "/project/orion2".to_owned(),
                commit_sha: SHA_A.to_owned(),
                cl_link: Some(cl_link.to_owned()),
                ref_name: Some(format!("refs/cl/{cl_link}")),
                head_revision: Some(head_revision),
            },
            head_revision,
            request_id: unique("req-cb"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("seed cl task");
    (submitted.task_id, submitted.attempt_id)
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb07_canonical_v2_signature_bounded_concurrent_batch_and_fresh_retry_timestamp() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    clear_pending_outbox(&pool).await;

    let db = Arc::new(OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator));
    let env_id = unique("env-clb07-batch");

    let mock_state = MockMega2State {
        secret: CALLBACK_SECRET.to_owned(),
        recorded: Arc::new(Mutex::new(Vec::new())),
        scripts: Arc::new(Mutex::new(HashMap::new())),
    };

    // 1. Bounded concurrent JoinSet dispatch: seed 4 rows with max_in_flight = 4 and synchronize
    //    all 4 inside the mock handler with a Barrier(4). Serial dispatch would deadlock/timeout.
    let barrier = Arc::new(Barrier::new(4));
    let mut links = Vec::new();
    for idx in 0..4 {
        let cl_link = unique(&format!("cl-conc-{idx}"));
        mock_state.scripts.lock().await.insert(
            cl_link.clone(),
            vec![MockAction::WaitBarrierThenOk(Arc::clone(&barrier))],
        );
        seed_cl_task(&db, &env_id, &cl_link, 1).await;
        links.push(cl_link);
    }

    let (mock_addr, mock_handle) = spawn_mock_mega2(mock_state.clone()).await;
    let cfg = Mega2CallbackConfig::new(
        format!("http://{mock_addr}"),
        CALLBACK_SECRET.to_owned(),
        Some("http://127.0.0.1:7001".to_owned()),
        10,
        45,
        4,
        false,
    )
    .expect("callback cfg");
    let dispatcher =
        CiCallbackDispatcher::new(Arc::clone(&db), cfg.clone(), generate_lease_owner())
            .expect("dispatcher");

    let claimed = tokio::time::timeout(Duration::from_secs(5), dispatcher.dispatch_once())
        .await
        .expect("concurrent JoinSet dispatch must not block serially")
        .expect("dispatch_once ok");
    assert_eq!(claimed, 4);

    let recorded = mock_state.recorded.lock().await.clone();
    assert_eq!(recorded.len(), 4);
    for rec in &recorded {
        assert!(links.contains(&rec.cl_link));
        assert_eq!(rec.payload.status, "pending");
        assert_eq!(rec.payload.head_revision, 1);
        assert!(
            rec.payload
                .details_url
                .as_deref()
                .is_some_and(|u| u.starts_with("http://127.0.0.1:7001/workspace/cls/"))
        );
    }

    // 2. Retry with fresh timestamp & unchanged nonce/body: 503 -> reschedule -> 200 delivered.
    let retry_link = unique("cl-retry-ts");
    mock_state.scripts.lock().await.insert(
        retry_link.clone(),
        vec![
            MockAction::Respond(
                StatusCode::SERVICE_UNAVAILABLE,
                r#"{"code":"unavailable"}"#.to_owned(),
            ),
            MockAction::Respond(StatusCode::OK, r#"{"applied":true}"#.to_owned()),
        ],
    );
    let (retry_task_id, _) = seed_cl_task(&db, &env_id, &retry_link, 1).await;

    let c1 = dispatcher.dispatch_once().await.expect("attempt 1");
    assert_eq!(c1, 1);
    let (state1, attempts1, err1): (String, i32, Option<String>) = sqlx::query_as(
        "SELECT state, attempt_count, last_error FROM ci_callback_outbox WHERE task_id = $1",
    )
    .bind(&retry_task_id)
    .fetch_one(&pool)
    .await
    .expect("row after 503");
    assert_eq!(state1, "pending");
    assert_eq!(attempts1, 1);
    assert_eq!(err1.as_deref(), Some("retryable_http_503"));

    // Make due immediately and wait >1s so Unix second timestamp strictly advances.
    // Simulate a restart with a CHANGED `ORION_MEGA2_DETAILS_URL_BASE`: frozen `payload_json`
    // must keep raw body bytes 100% identical across retries for the same immutable nonce!
    tokio::time::sleep(Duration::from_millis(1100)).await;
    sqlx::query("UPDATE ci_callback_outbox SET next_retry_at = NOW() - INTERVAL '1 second' WHERE task_id = $1")
        .bind(&retry_task_id)
        .execute(&pool)
        .await
        .expect("rewind next_retry_at");

    let cfg_changed_details = Mega2CallbackConfig::new(
        format!("http://{mock_addr}"),
        CALLBACK_SECRET.to_owned(),
        Some("https://changed-megaui.example".to_owned()),
        10,
        45,
        4,
        false,
    )
    .expect("changed details cfg");
    let restarted_dispatcher =
        CiCallbackDispatcher::new(Arc::clone(&db), cfg_changed_details, generate_lease_owner())
            .expect("restarted dispatcher");

    let c2 = restarted_dispatcher
        .dispatch_once()
        .await
        .expect("attempt 2");
    assert_eq!(c2, 1);
    let state2: String =
        sqlx::query_scalar("SELECT state FROM ci_callback_outbox WHERE task_id = $1")
            .bind(&retry_task_id)
            .fetch_one(&pool)
            .await
            .expect("row after 200");
    assert_eq!(state2, "delivered");

    let retry_reqs: Vec<RecordedRequest> = mock_state
        .recorded
        .lock()
        .await
        .iter()
        .filter(|r| r.cl_link == retry_link)
        .cloned()
        .collect();
    assert_eq!(retry_reqs.len(), 2);
    assert_eq!(retry_reqs[0].nonce, retry_reqs[1].nonce);
    assert_eq!(retry_reqs[0].raw_body, retry_reqs[1].raw_body);
    assert!(
        retry_reqs[1].timestamp > retry_reqs[0].timestamp,
        "retry must generate fresh timestamp"
    );
    assert_ne!(
        retry_reqs[0].signature_v2, retry_reqs[1].signature_v2,
        "retry must recompute V2 signature over fresh timestamp"
    );

    // 3. Exhausting CI_CALLBACK_MAX_ATTEMPTS transitions retryable failure to dead_letter.
    let dl_link = unique("cl-dead-letter");
    mock_state.scripts.lock().await.insert(
        dl_link.clone(),
        vec![MockAction::Respond(
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"code":"internal"}"#.to_owned(),
        )],
    );
    let (dl_task_id, _) = seed_cl_task(&db, &env_id, &dl_link, 1).await;
    sqlx::query("UPDATE ci_callback_outbox SET attempt_count = $2 WHERE task_id = $1")
        .bind(&dl_task_id)
        .bind(CI_CALLBACK_MAX_ATTEMPTS - 1)
        .execute(&pool)
        .await
        .expect("set attempt_count = 19");
    let c3 = dispatcher
        .dispatch_once()
        .await
        .expect("dead letter attempt");
    assert_eq!(c3, 1);
    let (dl_state, dl_attempts): (String, i32) =
        sqlx::query_as("SELECT state, attempt_count FROM ci_callback_outbox WHERE task_id = $1")
            .bind(&dl_task_id)
            .fetch_one(&pool)
            .await
            .expect("dl row");
    assert_eq!(dl_state, "dead_letter");
    assert_eq!(dl_attempts, CI_CALLBACK_MAX_ATTEMPTS);

    mock_handle.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb07_permanent_409_and_404_stop_retry_and_stale_lease_epoch_cannot_ack_409() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    clear_pending_outbox(&pool).await;

    let db = Arc::new(OrionDb::new(pool.clone(), SystemClock, RandomIdGenerator));
    let env_id = unique("env-clb07-perm");

    let mock_state = MockMega2State {
        secret: CALLBACK_SECRET.to_owned(),
        recorded: Arc::new(Mutex::new(Vec::new())),
        scripts: Arc::new(Mutex::new(HashMap::new())),
    };

    // 1. Permanent 409 (stale_head_revision, cl_not_open) and 404 (cl_not_found) stop retrying cleanly.
    let cases = [
        (
            unique("cl-409-stale"),
            StatusCode::CONFLICT,
            r#"{"code":"stale_head_revision"}"#,
            "permanent_http_409:stale_head_revision",
        ),
        (
            unique("cl-409-closed"),
            StatusCode::CONFLICT,
            r#"{"code":"cl_not_open"}"#,
            "permanent_http_409:cl_not_open",
        ),
        (
            unique("cl-404-missing"),
            StatusCode::NOT_FOUND,
            r#"{"code":"cl_not_found"}"#,
            "permanent_http_404:cl_not_found",
        ),
    ];
    let mut task_ids = Vec::new();
    for (link, code, body, _) in &cases {
        mock_state.scripts.lock().await.insert(
            link.clone(),
            vec![MockAction::Respond(*code, (*body).to_owned())],
        );
        let (tid, _) = seed_cl_task(&db, &env_id, link, 1).await;
        task_ids.push(tid);
    }

    let (mock_addr, mock_handle) = spawn_mock_mega2(mock_state.clone()).await;
    let cfg = Mega2CallbackConfig::new(
        format!("http://{mock_addr}"),
        CALLBACK_SECRET.to_owned(),
        None,
        10,
        45,
        8,
        false,
    )
    .expect("cfg");
    let d1 =
        CiCallbackDispatcher::new(Arc::clone(&db), cfg.clone(), unique("disp-one")).expect("d1");
    let d2 =
        CiCallbackDispatcher::new(Arc::clone(&db), cfg.clone(), unique("disp-two")).expect("d2");

    assert_eq!(d1.dispatch_once().await.expect("perm dispatch"), 3);
    // Second poll claims 0 rows (stopped retrying!).
    assert_eq!(d1.dispatch_once().await.expect("no retry"), 0);

    for ((link, _, _, expected_reason), tid) in cases.iter().zip(task_ids.iter()) {
        let (st, reason): (String, Option<String>) =
            sqlx::query_as("SELECT state, last_error FROM ci_callback_outbox WHERE task_id = $1")
                .bind(tid)
                .fetch_one(&pool)
                .await
                .expect("perm row");
        assert_eq!(st, "delivered");
        assert_eq!(reason.as_deref(), Some(*expected_reason));
        let hit_count = mock_state
            .recorded
            .lock()
            .await
            .iter()
            .filter(|r| r.cl_link == *link)
            .count();
        assert_eq!(hit_count, 1, "permanent error must not be retried");
    }

    // 1b. Unrecognized 404 (e.g., proxy HTML 404) and unrecognized 409 code MUST NOT be discarded;
    //     they must remain `pending` with incremented attempt_count for retry / dead-lettering.
    let retryable_edge_cases = [
        (
            unique("cl-proxy-404"),
            StatusCode::NOT_FOUND,
            "<html>404 Not Found</html>",
            "retryable_http_404",
        ),
        (
            unique("cl-unknown-409"),
            StatusCode::CONFLICT,
            r#"{"code":"transient_lock_conflict"}"#,
            "retryable_http_409",
        ),
    ];
    let mut edge_task_ids = Vec::new();
    for (link, code, body, _) in &retryable_edge_cases {
        mock_state.scripts.lock().await.insert(
            link.clone(),
            vec![MockAction::Respond(*code, (*body).to_owned())],
        );
        let (tid, _) = seed_cl_task(&db, &env_id, link, 1).await;
        edge_task_ids.push(tid);
    }
    assert_eq!(d1.dispatch_once().await.expect("edge dispatch"), 2);
    for ((_, _, _, expected_err), tid) in retryable_edge_cases.iter().zip(edge_task_ids.iter()) {
        let (st, attempts, err): (String, i32, Option<String>) = sqlx::query_as(
            "SELECT state, attempt_count, last_error FROM ci_callback_outbox WHERE task_id = $1",
        )
        .bind(tid)
        .fetch_one(&pool)
        .await
        .expect("edge row");
        assert_eq!(st, "pending", "unrecognized 404/409 must NOT be discarded");
        assert_eq!(attempts, 1);
        assert_eq!(err.as_deref(), Some(*expected_err));
    }
    clear_pending_outbox(&pool).await;

    // 2. Stale lease_epoch fencing on late permanent 409:
    //    Dispatcher 1 claims row (lease_epoch=1) and blocks on mock HTTP;
    //    lease expires and Dispatcher 2 takes over (lease_epoch=2);
    //    Dispatcher 1 then receives 409 stale_head_revision -> MUST update 0 rows and leave
    //    Dispatcher 2's lease untouched; Dispatcher 2 then delivers 200 OK cleanly!
    let race_link = unique("cl-lease-409");
    let (arrived_tx, arrived_rx) = oneshot::channel::<()>();
    let (release_tx, release_rx) = oneshot::channel::<(StatusCode, String)>();
    mock_state.scripts.lock().await.insert(
        race_link.clone(),
        vec![
            MockAction::HoldUntilRelease(
                Arc::new(Mutex::new(Some(arrived_tx))),
                Arc::new(Mutex::new(Some(release_rx))),
            ),
            MockAction::Respond(StatusCode::OK, r#"{"applied":true}"#.to_owned()),
        ],
    );
    let (race_task_id, _) = seed_cl_task(&db, &env_id, &race_link, 1).await;

    let claimed1 = db
        .claim_due_ci_callbacks(1, d1.lease_owner(), 45, Utc::now())
        .await
        .expect("d1 claim");
    assert_eq!(claimed1.len(), 1);
    let row1 = claimed1[0].clone();
    assert_eq!(row1.lease_epoch, 1);

    let d1_clone = d1.clone();
    let row1_clone = row1.clone();
    let d1_handle = tokio::spawn(async move { d1_clone.deliver_claimed_row(&row1_clone).await });

    // Wait until Dispatcher 1's HTTP request has arrived at mock server.
    tokio::time::timeout(Duration::from_secs(5), arrived_rx)
        .await
        .expect("d1 request arrived timeout")
        .expect("d1 arrived");

    // Simulate lease expiration while d1 is slow, then d2 claims with lease_epoch=2.
    sqlx::query(
        "UPDATE ci_callback_outbox
         SET lease_expires_at = NOW() - INTERVAL '5 seconds'
         WHERE id = $1",
    )
    .bind(row1.id)
    .execute(&pool)
    .await
    .expect("expire d1 lease");

    let claimed2 = db
        .claim_due_ci_callbacks(1, d2.lease_owner(), 45, Utc::now())
        .await
        .expect("d2 claim");
    assert_eq!(claimed2.len(), 1);
    let row2 = claimed2[0].clone();
    assert_eq!(row2.id, row1.id);
    assert_eq!(row2.lease_epoch, 2);

    // Release d1 with permanent 409 -> fenced by lease_epoch=1, must NOT finalize or overwrite d2!
    release_tx
        .send((
            StatusCode::CONFLICT,
            r#"{"code":"stale_head_revision"}"#.to_owned(),
        ))
        .expect("release d1");
    d1_handle
        .await
        .expect("join d1")
        .expect("d1 deliver returned ok (0 rows affected)");

    let (mid_state, mid_owner, mid_epoch, mid_err): (String, Option<String>, i64, Option<String>) =
        sqlx::query_as(
            "SELECT state, lease_owner, lease_epoch, last_error
             FROM ci_callback_outbox WHERE id = $1",
        )
        .bind(row1.id)
        .fetch_one(&pool)
        .await
        .expect("mid row");
    assert_eq!(mid_state, "pending");
    assert_eq!(mid_owner.as_deref(), Some(d2.lease_owner()));
    assert_eq!(mid_epoch, 2);
    assert_eq!(mid_err, None);

    // Now d2 delivers 200 OK and finalizes the row cleanly.
    d2.deliver_claimed_row(&row2).await.expect("d2 deliver ok");
    let (final_state, final_err): (String, Option<String>) =
        sqlx::query_as("SELECT state, last_error FROM ci_callback_outbox WHERE task_id = $1")
            .bind(&race_task_id)
            .fetch_one(&pool)
            .await
            .expect("final row");
    assert_eq!(final_state, "delivered");
    assert_eq!(final_err, None);

    mock_handle.abort();
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn clb07_notify_wakeup_and_graceful_shutdown() {
    let _guard = TEST_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra");
    let url = session
        .postgres_connect_url()
        .expect("postgres url")
        .as_url();
    let pool = orion_db::connect(&url).await.expect("pg pool");
    orion_db::migrate(&pool).await.expect("migrate");
    clear_pending_outbox(&pool).await;

    let mock_state = MockMega2State {
        secret: CALLBACK_SECRET.to_owned(),
        recorded: Arc::new(Mutex::new(Vec::new())),
        scripts: Arc::new(Mutex::new(HashMap::new())),
    };
    let (mock_addr, mock_handle) = spawn_mock_mega2(mock_state.clone()).await;

    let cfg = Mega2CallbackConfig::new(
        format!("http://{mock_addr}"),
        CALLBACK_SECRET.to_owned(),
        None,
        10,
        45,
        8,
        false,
    )
    .expect("cfg");
    let state = AppState::connect(&url, session.jwt_hmac_secret())
        .await
        .expect("app state")
        .with_mega2_callback(cfg);
    let shutdown = state.shutdown().clone();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind server");
    let server_addr = listener.local_addr().expect("server addr");
    let server_handle = tokio::spawn(async move { orion_server::serve(listener, state).await });

    // Submit a CL task via HTTP POST /v1/tasks -> Notify should wake dispatcher promptly (< 1s).
    let env_id = unique("env-clb07-live");
    let cl_link = unique("cl-notify");
    let token = http_token(session.jwt_hmac_secret(), &env_id, "task.write");
    let req_body = serde_json::to_string(&TaskCreateRequest {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env_id.clone(),
        targets: vec!["//app:server".to_owned()],
        source: Some(TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: SHA_A.to_owned(),
            cl_link: Some(cl_link.clone()),
            ref_name: Some(format!("refs/cl/{cl_link}")),
            head_revision: Some(1),
        }),
    })
    .expect("create json");
    let req_raw = format!(
        "POST /v1/tasks HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {}\r\nx-request-id: {}\r\nidempotency-key: {}\r\n\r\n{}",
        req_body.len(),
        token,
        unique("req-live"),
        unique("idem-live"),
        req_body
    );
    let resp = tokio::task::spawn_blocking(move || {
        let mut s = TcpStream::connect(server_addr).expect("connect");
        s.write_all(req_raw.as_bytes()).expect("write");
        let mut out = String::new();
        s.read_to_string(&mut out).expect("read");
        out
    })
    .await
    .expect("join http");
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");

    let mut delivered = false;
    for _ in 0..40 {
        let hits = mock_state.recorded.lock().await;
        if hits
            .iter()
            .any(|r| r.cl_link == cl_link && r.payload.status == "pending")
        {
            delivered = true;
            break;
        }
        drop(hits);
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        delivered,
        "CI callback dispatcher did not deliver pending callback promptly via Notify"
    );

    // Trigger a second CL task whose callback is HELD in-flight at mock Mega2, then cancel
    // shutdown WHILE the request is active to verify bounded in-flight cancellation, pool
    // closure, and lease recoverability (row stays `pending`, never corrupted to delivered/DL).
    let inflight_link = unique("cl-inflight-shutdown");
    let (arrived_tx, arrived_rx) = oneshot::channel::<()>();
    let (_release_tx, release_rx) = oneshot::channel::<(StatusCode, String)>();
    mock_state.scripts.lock().await.insert(
        inflight_link.clone(),
        vec![MockAction::HoldUntilRelease(
            Arc::new(Mutex::new(Some(arrived_tx))),
            Arc::new(Mutex::new(Some(release_rx))),
        )],
    );
    let inflight_body = serde_json::to_string(&TaskCreateRequest {
        operation: Default::default(),
        namespace: "orion.v1".to_owned(),
        version: 1,
        environment_id: env_id.clone(),
        targets: vec!["//app:server".to_owned()],
        source: Some(TaskSourceRef {
            repo_path: "/project/orion2".to_owned(),
            commit_sha: SHA_A.to_owned(),
            cl_link: Some(inflight_link.clone()),
            ref_name: Some(format!("refs/cl/{inflight_link}")),
            head_revision: Some(1),
        }),
    })
    .expect("inflight create json");
    let inflight_raw = format!(
        "POST /v1/tasks HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\ncontent-type: application/json\r\ncontent-length: {}\r\nauthorization: Bearer {}\r\nx-request-id: {}\r\nidempotency-key: {}\r\n\r\n{}",
        inflight_body.len(),
        token,
        unique("req-inflight"),
        unique("idem-inflight"),
        inflight_body
    );
    let resp2 = tokio::task::spawn_blocking(move || {
        let mut s = TcpStream::connect(server_addr).expect("connect 2");
        s.write_all(inflight_raw.as_bytes()).expect("write 2");
        let mut out = String::new();
        s.read_to_string(&mut out).expect("read 2");
        out
    })
    .await
    .expect("join http 2");
    assert!(resp2.starts_with("HTTP/1.1 200"), "{resp2}");

    tokio::time::timeout(Duration::from_secs(5), arrived_rx)
        .await
        .expect("inflight callback should arrive at mock server")
        .expect("arrived");

    // Cancel shutdown while the HTTP callback is actively held in-flight (timeout is 10s, so
    // finishing in < 2s proves active cancellation before DB pool close).
    shutdown.cancel();
    let serve_res = tokio::time::timeout(Duration::from_secs(2), server_handle)
        .await
        .expect("in-flight graceful shutdown must complete well under 10s HTTP timeout")
        .expect("join server");
    assert!(serve_res.is_ok(), "serve returned error: {serve_res:?}");

    // Verify in-flight outbox row remains `pending` (with frozen payload_json and lease intact
    // for lease-expiry recovery on restart, never corrupted to delivered or dead_letter).
    let (inflight_state, inflight_payload): (String, Option<String>) =
        sqlx::query_as("SELECT state, payload_json FROM ci_callback_outbox WHERE cl_link = $1")
            .bind(&inflight_link)
            .fetch_one(&pool)
            .await
            .expect("inflight row");
    assert_eq!(inflight_state, "pending");
    assert!(
        inflight_payload.is_some(),
        "payload_json must be frozen before HTTP send"
    );

    mock_handle.abort();
}
