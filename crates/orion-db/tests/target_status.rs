use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{TimeDelta, TimeZone, Utc};
use orion_contracts::ErrorEnvelope;
use orion_db::{
    Clock, ExpireLeasesQuery, FrozenClock, LEASE_TTL_SECS, OrionDb, RandomIdGenerator,
    RegisterSession, SubmitTask, TargetStatusListQuery, UpsertTargetStatus, connect, migrate,
};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::{Mutex, OnceCell};

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static TEST_LOCK: Mutex<()> = Mutex::const_new(());

struct Fixture {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    db: OrionDb<FrozenClock, RandomIdGenerator>,
}

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("pt05{prefix}{n:06}{nanos}")
}

async fn ensure_migrated() {
    MIGRATED
        .get_or_init(|| async {
            let session = InfraSession::from_env().expect("test infra must be ready");
            let pool = open_pool(&session).await;
            migrate(&pool).await.expect("apply schema v1");
            pool.close().await;
        })
        .await;
}

async fn open_pool(session: &InfraSession) -> PgPool {
    let url = session
        .postgres_connect_url()
        .expect("postgres connect url");
    connect(&url.as_url())
        .await
        .expect("connect to test postgres")
}

fn make_db(pool: PgPool) -> OrionDb<FrozenClock, RandomIdGenerator> {
    let clock = FrozenClock::new(
        Utc.with_ymd_and_hms(2026, 9, 13, 12, 0, 0)
            .single()
            .expect("fixed time"),
    );
    OrionDb::new(pool, clock, RandomIdGenerator)
}

async fn store() -> Fixture {
    let guard = TEST_LOCK.lock().await;
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    Fixture {
        _guard: guard,
        db: make_db(open_pool(&session).await),
    }
}

async fn claimed(
    db: &OrionDb<FrozenClock, RandomIdGenerator>,
    environment_id: &str,
    worker_id: &str,
) -> orion_db::ClaimResult {
    db.submit_task(SubmitTask {
        operation: Default::default(),
        environment_id: environment_id.to_owned(),
        idempotency_key: unique("idem"),
        targets: vec!["//app:lib".to_owned()],
        source: None,
        request_id: unique("req"),
        actor: unique("actor"),
    })
    .await
    .expect("submit");
    db.register_session(RegisterSession {
        environment_id: environment_id.to_owned(),
        worker_id: worker_id.to_owned(),
        hostname: unique("host"),
        credential_id: unique("cred"),
        request_id: unique("req"),
        actor: unique("actor"),
    })
    .await
    .expect("register");
    db.claim_next_pending_attempt(environment_id, worker_id, db.clock().now())
        .await
        .expect("claim")
        .expect("work")
}

fn upsert(
    environment_id: &str,
    claimed: &orion_db::ClaimResult,
    worker_id: &str,
    target_path: &str,
    status: &str,
) -> UpsertTargetStatus {
    UpsertTargetStatus {
        environment_id: environment_id.to_owned(),
        attempt_id: claimed.attempt_id.clone(),
        lease_id: claimed.lease_id.clone(),
        worker_id: worker_id.to_owned(),
        target_path: target_path.to_owned(),
        target_package: "//app".to_owned(),
        target_name: "lib".to_owned(),
        target_configuration: String::new(),
        category: "compile".to_owned(),
        identifier: "app:lib".to_owned(),
        action: "build".to_owned(),
        status: status.to_owned(),
    }
}

async fn drain_expired_leases(db: &OrionDb<FrozenClock, RandomIdGenerator>) {
    let far_future = Utc
        .with_ymd_and_hms(2099, 1, 1, 0, 0, 0)
        .single()
        .expect("drain time");
    loop {
        let result = db
            .expire_leases(far_future, ExpireLeasesQuery { limit: Some(100) })
            .await
            .expect("drain");
        if result.expired == 0 && !result.has_more {
            break;
        }
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn upsert_after_claim_writes_submit_target() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    db.upsert_target_status(upsert(
        &environment_id,
        &claimed,
        &worker_id,
        "//app:lib",
        "running",
    ))
    .await
    .expect("upsert");
    let row = db
        .get_target_status(
            &environment_id,
            &claimed.attempt_id,
            "//app:lib",
            "compile",
            "app:lib",
            "build",
        )
        .await
        .expect("get")
        .expect("row");
    assert_eq!(row.task_id, claimed.task_id);
    assert_eq!(row.status, "running");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn unknown_target_path_is_not_found() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    let err = db
        .upsert_target_status(upsert(
            &environment_id,
            &claimed,
            &worker_id,
            "//app:missing",
            "running",
        ))
        .await
        .expect_err("unknown path");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn same_identity_upsert_updates_status() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    db.upsert_target_status(upsert(
        &environment_id,
        &claimed,
        &worker_id,
        "//app:lib",
        "pending",
    ))
    .await
    .expect("first");
    let first = db
        .get_target_status(
            &environment_id,
            &claimed.attempt_id,
            "//app:lib",
            "compile",
            "app:lib",
            "build",
        )
        .await
        .expect("get1")
        .expect("row");
    db.clock().advance(TimeDelta::seconds(1));
    let mut again = upsert(
        &environment_id,
        &claimed,
        &worker_id,
        "//app:lib",
        "success",
    );
    again.target_package = "//app/lib".to_owned();
    again.target_name = "lib_success".to_owned();
    again.target_configuration = "opt".to_owned();
    db.upsert_target_status(again).await.expect("second");
    let second = db
        .get_target_status(
            &environment_id,
            &claimed.attempt_id,
            "//app:lib",
            "compile",
            "app:lib",
            "build",
        )
        .await
        .expect("get2")
        .expect("row");
    assert_eq!(second.status_id, first.status_id);
    assert_eq!(second.status, "success");
    assert_eq!(second.target_package, "//app/lib");
    assert_eq!(second.target_name, "lib_success");
    assert_eq!(second.target_configuration, "opt");
    assert!(second.updated_at > first.updated_at);
    assert_eq!(second.created_at, first.created_at);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn get_is_environment_isolated() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    db.upsert_target_status(upsert(
        &environment_id,
        &claimed,
        &worker_id,
        "//app:lib",
        "running",
    ))
    .await
    .expect("upsert");
    let other = unique("env");
    db.ensure_environment(&other).await.expect("other env");
    let err = db
        .get_target_status(
            &other,
            &claimed.attempt_id,
            "//app:lib",
            "compile",
            "app:lib",
            "build",
        )
        .await
        .expect_err("cross env");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn wrong_and_expired_lease_are_stale_and_leave_row() {
    let fx = store().await;
    let db = &fx.db;
    drain_expired_leases(db).await;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    db.upsert_target_status(upsert(
        &environment_id,
        &claimed,
        &worker_id,
        "//app:lib",
        "running",
    ))
    .await
    .expect("upsert");
    let mut wrong = upsert(&environment_id, &claimed, &worker_id, "//app:lib", "failed");
    wrong.lease_id = unique("lease");
    let err = db
        .upsert_target_status(wrong)
        .await
        .expect_err("wrong lease");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
    db.clock().advance(TimeDelta::seconds(LEASE_TTL_SECS + 1));
    db.expire_leases(db.clock().now(), ExpireLeasesQuery { limit: Some(10) })
        .await
        .expect("expire");
    let err = db
        .upsert_target_status(upsert(
            &environment_id,
            &claimed,
            &worker_id,
            "//app:lib",
            "failed",
        ))
        .await
        .expect_err("expired lease");
    assert_eq!(err.code(), ErrorEnvelope::STALE_LEASE);
    let row = db
        .get_target_status(
            &environment_id,
            &claimed.attempt_id,
            "//app:lib",
            "compile",
            "app:lib",
            "build",
        )
        .await
        .expect("get")
        .expect("row");
    assert_eq!(row.status, "running");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn upsert_in_txn_rollback_leaves_no_row() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    let mut txn = db.begin().await.expect("begin");
    db.upsert_target_status_in_txn(
        &mut txn,
        upsert(
            &environment_id,
            &claimed,
            &worker_id,
            "//app:lib",
            "running",
        ),
    )
    .await
    .expect("in txn");
    txn.rollback().await.expect("rollback");
    let missing = db
        .get_target_status(
            &environment_id,
            &claimed.attempt_id,
            "//app:lib",
            "compile",
            "app:lib",
            "build",
        )
        .await
        .expect("get");
    assert!(missing.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn upsert_is_visible_on_a_new_pool() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    db.upsert_target_status(upsert(
        &environment_id,
        &claimed,
        &worker_id,
        "//app:lib",
        "running",
    ))
    .await
    .expect("upsert");
    let session = InfraSession::from_env().expect("test infra must be ready");
    let reconnect = make_db(open_pool(&session).await);
    let row = reconnect
        .get_target_status(
            &environment_id,
            &claimed.attempt_id,
            "//app:lib",
            "compile",
            "app:lib",
            "build",
        )
        .await
        .expect("reconnect")
        .expect("row");
    assert_eq!(row.task_id, claimed.task_id);
    assert_eq!(row.status, "running");
}

async fn seed_statuses(
    db: &OrionDb<FrozenClock, RandomIdGenerator>,
    environment_id: &str,
    claimed: &orion_db::ClaimResult,
    worker_id: &str,
    count: usize,
) {
    for index in 0..count {
        let mut request = upsert(environment_id, claimed, worker_id, "//app:lib", "running");
        request.identifier = format!("app:lib:{index}");
        db.upsert_target_status(request).await.expect("seed status");
        db.clock().advance(TimeDelta::milliseconds(1));
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn list_defaults_to_50_and_cursor_reads_every_status_without_overlap() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    seed_statuses(db, &environment_id, &claimed, &worker_id, 55).await;

    let first = db
        .list_target_statuses(
            &environment_id,
            &claimed.attempt_id,
            TargetStatusListQuery {
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect("first page");
    assert_eq!(first.items.len(), 50);
    assert!(first.next_cursor.is_some());
    let first_ids: std::collections::BTreeSet<String> = first
        .items
        .iter()
        .map(|item| item.status_id.clone())
        .collect();

    let second = db
        .list_target_statuses(
            &environment_id,
            &claimed.attempt_id,
            TargetStatusListQuery {
                limit: None,
                cursor: first.next_cursor.clone(),
            },
        )
        .await
        .expect("second page");
    assert_eq!(second.items.len(), 5);
    assert_eq!(second.next_cursor, None);
    let second_ids: std::collections::BTreeSet<String> = second
        .items
        .iter()
        .map(|item| item.status_id.clone())
        .collect();
    assert!(first_ids.is_disjoint(&second_ids));
    let seen: std::collections::BTreeSet<String> = first_ids
        .into_iter()
        .chain(second_ids.into_iter())
        .collect();
    assert_eq!(seen.len(), 55);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn list_rejects_invalid_limit_and_cursor() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    for limit in [0, 101] {
        let err = db
            .list_target_statuses(
                &environment_id,
                &claimed.attempt_id,
                TargetStatusListQuery {
                    limit: Some(limit),
                    cursor: None,
                },
            )
            .await
            .expect_err("invalid limit");
        assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    }
    let err = db
        .list_target_statuses(
            &environment_id,
            &claimed.attempt_id,
            TargetStatusListQuery {
                limit: None,
                cursor: Some("not-a-cursor".to_owned()),
            },
        )
        .await
        .expect_err("invalid cursor");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn list_is_attempt_and_environment_isolated() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    let err = db
        .list_target_statuses(
            &environment_id,
            &unique("att"),
            TargetStatusListQuery {
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect_err("missing attempt");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
    let err = db
        .list_target_statuses(
            &unique("env"),
            &claimed.attempt_id,
            TargetStatusListQuery {
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect_err("cross environment attempt");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn list_orders_by_time_then_status_id_and_cursor_points_to_next_row() {
    let fx = store().await;
    let db = &fx.db;
    let environment_id = unique("env");
    let worker_id = unique("worker");
    let claimed = claimed(db, &environment_id, &worker_id).await;
    for index in 0..4 {
        let mut request = upsert(
            &environment_id,
            &claimed,
            &worker_id,
            "//app:lib",
            "running",
        );
        request.identifier = format!("app:lib:{index}");
        db.upsert_target_status(request).await.expect("seed status");
        if index == 1 {
            db.clock().advance(TimeDelta::milliseconds(1));
        }
    }

    let first = db
        .list_target_statuses(
            &environment_id,
            &claimed.attempt_id,
            TargetStatusListQuery {
                limit: Some(2),
                cursor: None,
            },
        )
        .await
        .expect("first page");
    assert_eq!(first.items.len(), 2);
    assert_eq!(first.items[0].updated_at, first.items[1].updated_at);
    assert!(first.items[0].status_id <= first.items[1].status_id);

    let second = db
        .list_target_statuses(
            &environment_id,
            &claimed.attempt_id,
            TargetStatusListQuery {
                limit: Some(2),
                cursor: first.next_cursor.clone(),
            },
        )
        .await
        .expect("second page");
    assert_eq!(second.items.len(), 2);
    assert_eq!(second.next_cursor, None);
    assert_eq!(second.items[0].updated_at, second.items[1].updated_at);
    assert!(second.items[0].status_id <= second.items[1].status_id);
    let expected_cursor = format!(
        "{}|{}",
        second.items[0]
            .updated_at
            .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        second.items[0].status_id
    );
    assert_eq!(first.next_cursor, Some(expected_cursor));

    let rows: Vec<_> = first.items.iter().chain(second.items.iter()).collect();
    for pair in rows.windows(2) {
        assert!(pair[0].updated_at <= pair[1].updated_at);
        if pair[0].updated_at == pair[1].updated_at {
            assert!(pair[0].status_id <= pair[1].status_id);
        }
    }
}
