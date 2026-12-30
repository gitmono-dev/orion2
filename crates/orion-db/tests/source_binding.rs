use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{TimeZone, Utc};
use orion_contracts::{ErrorEnvelope, TaskSourceRef};
use orion_db::{FrozenClock, OrionDb, RandomIdGenerator, SubmitTask, connect, migrate};
use orion_test_support::{InfraSession, postgres_connect_url};
use sqlx::PgPool;
use tokio::sync::{Mutex, OnceCell};

const SCHEMA_V1: &str = include_str!("../migrations/0001_schema_v1.sql");
const SCHEMA_V2: &str = include_str!("../migrations/0002_forward_worker_protocol.sql");
const SCHEMA_V3: &str = include_str!("../migrations/0003_source_binding.sql");
const TS: &str = "2026-11-21T00:00:00Z";
const SHA40_A: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA40_B: &str = "fedcba9876543210fedcba9876543210fedcba98";
const SHA64_A: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static FWD_LOCK: Mutex<()> = Mutex::const_new(());

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("src{prefix}{n:06}{nanos}")
}

fn forward_v3_db_name(run_id: &str) -> String {
    let stripped: String = run_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let mut name = format!("orion2fwd3{stripped}");
    name.truncate(63);
    name
}

struct ForwardDbGuard {
    admin_url: String,
    name: String,
}

impl Drop for ForwardDbGuard {
    fn drop(&mut self) {
        let admin_url = self.admin_url.clone();
        let name = self.name.clone();
        let _ = std::thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async {
                if let Ok(pool) = connect(&admin_url).await {
                    let drop = format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)");
                    let _ = sqlx::query(&drop).execute(&pool).await;
                    pool.close().await;
                }
            });
        })
        .join();
    }
}

async fn migrated_db() -> OrionDb<FrozenClock, RandomIdGenerator> {
    let session = InfraSession::from_env().expect("test infra must be ready");
    let url = session
        .postgres_connect_url()
        .expect("postgres connect url")
        .as_url();
    MIGRATED
        .get_or_init(|| async {
            let pool = connect(&url).await.expect("connect");
            migrate(&pool).await.expect("migrate v1+v2+v3");
            pool.close().await;
        })
        .await;
    let pool = connect(&url).await.expect("connect");
    let now = Utc.with_ymd_and_hms(2026, 11, 21, 0, 0, 0).unwrap();
    OrionDb::new(pool, FrozenClock::new(now), RandomIdGenerator)
}

fn db_code(err: &sqlx::Error) -> Option<String> {
    match err {
        sqlx::Error::Database(db) => db.code().map(|code| code.to_string()),
        _ => None,
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn forward_upgrade_v2_to_v3_preserves_existing_tasks_and_enforces_checks() {
    let _lock = FWD_LOCK.lock().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    let name = forward_v3_db_name(session.run_id());
    assert_ne!(name, session.postgres_database());

    let admin_url = session
        .postgres_connect_url()
        .expect("postgres connect url")
        .as_url();
    let admin = connect(&admin_url).await.expect("admin pool");
    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .execute(&admin)
        .await;
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .expect("create isolated v3 upgrade db");
    let guard = ForwardDbGuard {
        admin_url: admin_url.clone(),
        name: name.clone(),
    };

    let fwd_url = postgres_connect_url(
        session.postgres_host(),
        session.postgres_port(),
        &name,
        session.postgres_user(),
        &session.postgres_password().expect("password"),
    )
    .expect("fwd url")
    .as_url();
    let pool: PgPool = connect(&fwd_url).await.expect("connect fwd db");

    // Apply v1 + v2 and seed a non-empty task row prior to v3 upgrade.
    sqlx::raw_sql(SCHEMA_V1)
        .execute(&pool)
        .await
        .expect("apply v1");
    sqlx::raw_sql(SCHEMA_V2)
        .execute(&pool)
        .await
        .expect("apply v2");
    sqlx::query(
        "INSERT INTO environments (environment_id, created_at) VALUES ('env-v2', $1::timestamptz)",
    )
    .bind(TS)
    .execute(&pool)
    .await
    .expect("seed env");
    sqlx::query(
        "INSERT INTO tasks (
            task_id, environment_id, idempotency_key, status, request_targets, created_at, updated_at
         ) VALUES ('task-v2', 'env-v2', 'idem-v2', 'accepted', '[\"//app:server\"]'::jsonb, $1::timestamptz, $1::timestamptz)",
    )
    .bind(TS)
    .execute(&pool)
    .await
    .expect("seed v2 task");

    // Forward-upgrade non-empty v2 DB to v3 and confirm legacy v2 row is intact with NULL source cols.
    sqlx::raw_sql(SCHEMA_V3)
        .execute(&pool)
        .await
        .expect("apply v3");

    let (stored_targets, repo_path, commit_sha, cl_link, ref_name): (
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT request_targets::text, repo_path, commit_sha, cl_link, ref_name
         FROM tasks
         WHERE environment_id = 'env-v2' AND task_id = 'task-v2'",
    )
    .fetch_one(&pool)
    .await
    .expect("get v2 task");
    assert_eq!(stored_targets, "[\"//app:server\"]");
    assert_eq!(
        (repo_path, commit_sha, cl_link, ref_name),
        (None, None, None, None)
    );

    // Verify paired CHECK constraint rejects orphaned repo_path without commit_sha.
    let orphan_repo = sqlx::query(
        "INSERT INTO tasks (
            task_id, environment_id, idempotency_key, status, request_targets,
            repo_path, commit_sha, created_at, updated_at
         ) VALUES ('task-bad-1', 'env-v2', 'idem-bad-1', 'accepted', '[]'::jsonb,
                   '/project/orion2', NULL, $1::timestamptz, $1::timestamptz)",
    )
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("orphan repo_path must fail CHECK");
    assert_eq!(db_code(&orphan_repo).as_deref(), Some("23514"));

    // Verify paired CHECK constraint rejects cl_link without repo_path/commit_sha.
    let orphan_cl = sqlx::query(
        "INSERT INTO tasks (
            task_id, environment_id, idempotency_key, status, request_targets,
            cl_link, created_at, updated_at
         ) VALUES ('task-bad-2', 'env-v2', 'idem-bad-2', 'accepted', '[]'::jsonb,
                   'cl01', $1::timestamptz, $1::timestamptz)",
    )
    .bind(TS)
    .execute(&pool)
    .await
    .expect_err("orphan cl_link must fail CHECK");
    assert_eq!(db_code(&orphan_cl).as_deref(), Some("23514"));

    // Verify locale-independent SQL CHECK rejects Unicode whitespace, C1 controls, and BOM in ref_name.
    for (idx, bad_ref) in [
        "refs/heads/\u{00A0}main",
        "refs/heads/\u{3000}main",
        "refs/heads/\u{0085}main",
        "refs/heads/\u{FEFF}main",
    ]
    .into_iter()
    .enumerate()
    {
        let err = sqlx::query(
            "INSERT INTO tasks (
                task_id, environment_id, idempotency_key, status, request_targets,
                repo_path, commit_sha, ref_name, created_at, updated_at
             ) VALUES ($1, 'env-v2', $2, 'accepted', '[]'::jsonb,
                       '/project/orion2', $3, $4, $5::timestamptz, $5::timestamptz)",
        )
        .bind(format!("task-bad-ref-{idx}"))
        .bind(format!("idem-bad-ref-{idx}"))
        .bind(SHA40_A)
        .bind(bad_ref)
        .bind(TS)
        .execute(&pool)
        .await
        .expect_err("Unicode whitespace/control/BOM ref_name must fail SQL CHECK");
        assert_eq!(db_code(&err).as_deref(), Some("23514"));
    }

    // Verify both composite indexes exist.
    let indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes
         WHERE schemaname = 'public'
           AND indexname IN ('idx_tasks_env_cl_created', 'idx_tasks_env_repo_commit_created')
         ORDER BY indexname",
    )
    .fetch_all(&pool)
    .await
    .expect("query indexes");
    assert_eq!(
        indexes,
        vec![
            "idx_tasks_env_cl_created".to_owned(),
            "idx_tasks_env_repo_commit_created".to_owned()
        ]
    );

    pool.close().await;
    drop(guard);
    admin.close().await;
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_and_get_task_roundtrips_with_and_without_source() {
    let db = migrated_db().await;
    let env_id = unique("env");

    // 1. source = None keeps legacy behavior intact.
    let res_none = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:legacy".to_owned()],
            source: None,
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit without source");
    let rec_none = db
        .get_task(&env_id, &res_none.task_id)
        .await
        .expect("get without source");
    assert_eq!(rec_none.source, None);

    // 2. source = Some(...) with 40-char SHA, cl_link, ref_name, head_revision.
    let source_full = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: SHA40_A.to_owned(),
        cl_link: Some("cl-42".to_owned()),
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: Some(1),
    };
    let res_full = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: Some(source_full.clone()),
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit full source");
    let rec_full = db
        .get_task(&env_id, &res_full.task_id)
        .await
        .expect("get full source");
    assert_eq!(rec_full.source, Some(source_full));

    // 3. source = Some(...) with 64-char SHA and optional cl_link/ref_name/head_revision = None.
    let source_sha64 = TaskSourceRef {
        repo_path: "/".to_owned(),
        commit_sha: SHA64_A.to_owned(),
        cl_link: None,
        ref_name: None,
        head_revision: None,
    };
    let res_sha64 = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:worker".to_owned()],
            source: Some(source_sha64.clone()),
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("submit sha64 source");
    let rec_sha64 = db
        .get_task(&env_id, &res_sha64.task_id)
        .await
        .expect("get sha64 source");
    assert_eq!(rec_sha64.source, Some(source_sha64));
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_task_idempotency_replays_identical_source_and_conflicts_on_mismatch() {
    let db = migrated_db().await;
    let env_id = unique("env");
    let idem_key = unique("idem");

    let source_a = TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: SHA40_A.to_owned(),
        cl_link: Some("cl01".to_owned()),
        ref_name: Some("refs/heads/main".to_owned()),
        head_revision: Some(1),
    };

    let first = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: idem_key.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(source_a.clone()),
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("first submit");

    // Exact replay returns same task_id and attempt_id.
    let replay = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: idem_key.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(source_a.clone()),
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect("identical replay");
    assert_eq!(replay, first);

    // Different commit_sha -> Conflict, zero new rows.
    let diff_sha = TaskSourceRef {
        commit_sha: SHA40_B.to_owned(),
        ..source_a.clone()
    };
    let err = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: idem_key.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(diff_sha),
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect_err("different commit_sha must conflict");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);

    // Different cl_link -> Conflict.
    let diff_cl = TaskSourceRef {
        cl_link: Some("cl02".to_owned()),
        ..source_a.clone()
    };
    let err = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: idem_key.clone(),
            targets: vec!["//app:server".to_owned()],
            source: Some(diff_cl),
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect_err("different cl_link must conflict");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);

    // Omitting source when originally bound -> Conflict.
    let err = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: idem_key.clone(),
            targets: vec!["//app:server".to_owned()],
            source: None,
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect_err("None vs Some source must conflict");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
        .bind(&env_id)
        .fetch_one(db.pool())
        .await
        .expect("count tasks");
    assert_eq!(count, 1, "conflicting submits must not insert new tasks");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_task_rejects_invalid_source_without_writing_rows() {
    let db = migrated_db().await;
    let env_id = unique("env");

    let bad = TaskSourceRef {
        repo_path: "/project/../escape".to_owned(),
        commit_sha: SHA40_A.to_owned(),
        cl_link: None,
        ref_name: None,
        head_revision: None,
    };
    let err = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: Some(bad),
            request_id: unique("req"),
            actor: "service01".to_owned(),
        })
        .await
        .expect_err("invalid source must fail validation");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);

    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE environment_id = $1")
        .bind(&env_id)
        .fetch_one(db.pool())
        .await
        .expect("count tasks");
    assert_eq!(count, 0);
}
