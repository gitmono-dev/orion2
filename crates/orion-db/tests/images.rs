use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{TimeDelta, TimeZone, Utc};
use orion_contracts::{ErrorEnvelope, ImageObjectKey};
use orion_db::{
    FrozenClock, ImageListQuery, OrionDb, RandomIdGenerator, RegisterImage, connect, migrate,
};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::OnceCell;

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("pt06{prefix}{n:06}{nanos}")
}

fn sha_digest(seed: u8) -> String {
    format!("sha256:{seed:02x}{}", "ab".repeat(31))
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
        Utc.with_ymd_and_hms(2026, 9, 13, 15, 0, 0)
            .single()
            .expect("fixed time"),
    );
    OrionDb::new(pool, clock, RandomIdGenerator)
}

async fn store() -> OrionDb<FrozenClock, RandomIdGenerator> {
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    make_db(open_pool(&session).await)
}

fn register(environment_id: &str, digest: &str) -> RegisterImage {
    RegisterImage {
        environment_id: environment_id.to_owned(),
        digest: digest.to_owned(),
        size_bytes: Some(1024),
        request_id: unique("req"),
        actor: unique("actor"),
    }
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn register_image_writes_grammar_key() {
    let db = store().await;
    let environment_id = unique("env");
    let digest = sha_digest(1);
    let registered = db
        .register_image(register(&environment_id, &digest))
        .await
        .expect("register");
    let parsed = ImageObjectKey::parse(&registered.object_key).expect("parse");
    assert_eq!(parsed.environment_id, environment_id);
    assert_eq!(parsed.image_id, registered.image_id);
    assert_eq!(parsed.digest(), digest);
    assert_eq!(parsed.to_key(), registered.object_key);
    let listed = db
        .list_images(
            &environment_id,
            ImageListQuery {
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect("list");
    assert_eq!(listed.items.len(), 1);
    assert!(!listed.items[0].enabled);
    assert_eq!(listed.items[0].image_id, registered.image_id);
    assert_eq!(listed.items[0].digest, digest);
    assert_eq!(listed.items[0].size_bytes, Some(1024));
    assert!(listed.next_cursor.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn illegal_digest_is_rejected() {
    let db = store().await;
    let err = db
        .register_image(register(&unique("env"), "md5:deadbeef"))
        .await
        .expect_err("digest");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn traversal_environment_is_rejected() {
    let db = store().await;
    let err = db
        .register_image(register("env..bad", &sha_digest(2)))
        .await
        .expect_err("traversal");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn list_is_environment_isolated() {
    let db = store().await;
    let environment_id = unique("env");
    db.register_image(register(&environment_id, &sha_digest(3)))
        .await
        .expect("register");
    let other = unique("env");
    let listed = db
        .list_images(
            &other,
            ImageListQuery {
                limit: Some(10),
                cursor: None,
            },
        )
        .await
        .expect("list");
    assert!(listed.items.is_empty());
    assert!(listed.next_cursor.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn list_keyset_limit_two_puts_third_on_second_page() {
    let db = store().await;
    let environment_id = unique("env");
    let first = db
        .register_image(register(&environment_id, &sha_digest(4)))
        .await
        .expect("first");
    db.clock().advance(TimeDelta::seconds(1));
    let second = db
        .register_image(register(&environment_id, &sha_digest(5)))
        .await
        .expect("second");
    db.clock().advance(TimeDelta::seconds(1));
    let third = db
        .register_image(register(&environment_id, &sha_digest(6)))
        .await
        .expect("third");
    let page1 = db
        .list_images(
            &environment_id,
            ImageListQuery {
                limit: Some(2),
                cursor: None,
            },
        )
        .await
        .expect("page1");
    assert_eq!(
        page1
            .items
            .iter()
            .map(|item| item.image_id.clone())
            .collect::<Vec<_>>(),
        vec![third.image_id.clone(), second.image_id.clone()]
    );
    let cursor = page1.next_cursor.expect("next cursor");
    let page2 = db
        .list_images(
            &environment_id,
            ImageListQuery {
                limit: Some(2),
                cursor: Some(cursor),
            },
        )
        .await
        .expect("page2");
    assert_eq!(page2.items.len(), 1);
    assert_eq!(page2.items[0].image_id, first.image_id);
    assert!(page2.next_cursor.is_none());
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn list_limit_out_of_range_is_invalid() {
    let db = store().await;
    let environment_id = unique("env");
    let err = db
        .list_images(
            &environment_id,
            ImageListQuery {
                limit: Some(0),
                cursor: None,
            },
        )
        .await
        .expect_err("zero");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    let err = db
        .list_images(
            &environment_id,
            ImageListQuery {
                limit: Some(101),
                cursor: None,
            },
        )
        .await
        .expect_err("101");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn illegal_cursor_is_invalid() {
    let db = store().await;
    let environment_id = unique("env");
    let err = db
        .list_images(
            &environment_id,
            ImageListQuery {
                limit: Some(2),
                cursor: Some("not-a-cursor".to_owned()),
            },
        )
        .await
        .expect_err("malformed");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn set_image_enabled_is_environment_isolated() {
    let db = store().await;
    let environment_id = unique("env");
    let registered = db
        .register_image(register(&environment_id, &sha_digest(7)))
        .await
        .expect("register");
    db.set_image_enabled(&environment_id, &registered.image_id, true)
        .await
        .expect("enable");
    let err = db
        .set_image_enabled(&unique("env"), &registered.image_id, false)
        .await
        .expect_err("cross env");
    assert_eq!(err.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn duplicate_digest_in_same_environment_conflicts() {
    let db = store().await;
    let environment_id = unique("env");
    let digest = sha_digest(8);
    db.register_image(register(&environment_id, &digest))
        .await
        .expect("first");
    let err = db
        .register_image(register(&environment_id, &digest))
        .await
        .expect_err("duplicate digest");
    assert_eq!(err.code(), ErrorEnvelope::CONFLICT);
    let other = unique("env");
    db.register_image(register(&other, &digest))
        .await
        .expect("same digest in another environment");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn register_image_in_txn_rollback_leaves_no_row() {
    let db = store().await;
    let environment_id = unique("env");
    let digest = sha_digest(9);
    let mut txn = db.begin().await.expect("begin");
    let registered = db
        .register_image_in_txn(&mut txn, register(&environment_id, &digest))
        .await
        .expect("in txn");
    txn.rollback().await.expect("rollback");
    let listed = db
        .list_images(
            &environment_id,
            ImageListQuery {
                limit: Some(10),
                cursor: None,
            },
        )
        .await
        .expect("list");
    assert!(listed.items.is_empty());
    let image_count: i64 = sqlx::query_scalar("SELECT count(*) FROM vm_images WHERE image_id = $1")
        .bind(&registered.image_id)
        .fetch_one(db.pool())
        .await
        .expect("images");
    assert_eq!(image_count, 0);
    let env_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM environments WHERE environment_id = $1")
            .bind(&environment_id)
            .fetch_one(db.pool())
            .await
            .expect("env");
    assert_eq!(env_count, 0);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn register_image_is_visible_on_a_new_pool() {
    let first = store().await;
    let environment_id = unique("env");
    let registered = first
        .register_image(register(&environment_id, &sha_digest(10)))
        .await
        .expect("register");
    let session = InfraSession::from_env().expect("test infra must be ready");
    let other = make_db(open_pool(&session).await);
    let listed = other
        .list_images(
            &environment_id,
            ImageListQuery {
                limit: Some(10),
                cursor: None,
            },
        )
        .await
        .expect("reconnect");
    assert_eq!(listed.items.len(), 1);
    assert_eq!(listed.items[0].image_id, registered.image_id);
    assert_eq!(listed.items[0].object_key, registered.object_key);
}
