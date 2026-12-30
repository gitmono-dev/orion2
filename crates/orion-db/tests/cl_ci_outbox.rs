use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{TimeDelta, TimeZone, Utc};
use orion_contracts::{ErrorEnvelope, TaskSourceRef};
use orion_db::{
    AcceptClWebhook, AcceptClWebhookOutcome, CancelTask, Clock, CompleteAttempt, FrozenClock,
    OrionDb, RandomIdGenerator, RegisterSession, RetryTask, STALE_HEAD_REVISION_CODE, SubmitClTask,
    SubmitTask, connect, migrate,
};
use orion_test_support::InfraSession;
use sqlx::PgPool;
use tokio::sync::OnceCell;

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SHA_C: &str = "cccccccccccccccccccccccccccccccccccccccc";
const BODY_SHA_1: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const BODY_SHA_2: &str = "2222222222222222222222222222222222222222222222222222222222222222";
const BODY_SHA_3: &str = "3333333333333333333333333333333333333333333333333333333333333333";

static MIGRATED: OnceCell<()> = OnceCell::const_new();
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn unique(prefix: &str) -> String {
    let n = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("unix time")
        .as_nanos();
    format!("clb03{prefix}{n:06}{nanos}")
}

async fn ensure_migrated() {
    MIGRATED
        .get_or_init(|| async {
            let session = InfraSession::from_env().expect("test infra must be ready");
            let url = session
                .postgres_connect_url()
                .expect("postgres connect url")
                .as_url();
            let pool = connect(&url).await.expect("connect");
            migrate(&pool).await.expect("migrate v1..v4");
            pool.close().await;
        })
        .await;
}

async fn make_db() -> OrionDb<FrozenClock, RandomIdGenerator> {
    ensure_migrated().await;
    let session = InfraSession::from_env().expect("test infra must be ready");
    let url = session
        .postgres_connect_url()
        .expect("postgres connect url")
        .as_url();
    let pool: PgPool = connect(&url).await.expect("connect");
    let now = Utc.with_ymd_and_hms(2026, 11, 24, 12, 0, 0).unwrap();
    OrionDb::new(pool, FrozenClock::new(now), RandomIdGenerator)
}

fn cl_source(cl_link: &str, commit_sha: &str, head_revision: i64) -> TaskSourceRef {
    TaskSourceRef {
        repo_path: "/project/orion2".to_owned(),
        commit_sha: commit_sha.to_owned(),
        cl_link: Some(cl_link.to_owned()),
        ref_name: Some(format!("refs/cl/{cl_link}")),
        head_revision: Some(head_revision),
    }
}

async fn seed_legacy_unversioned_cl_task(
    db: &OrionDb<FrozenClock, RandomIdGenerator>,
    env_id: &str,
    cl_link: &str,
    commit_sha: &str,
) -> (String, String) {
    db.ensure_environment(env_id).await.expect("ensure env");
    let task_id = unique("task");
    let attempt_id = unique("att");
    let now = db.clock().now();
    sqlx::query(
        "INSERT INTO tasks (
            task_id, environment_id, idempotency_namespace, idempotency_key,
            status, request_targets, repo_path, commit_sha, cl_link, ref_name,
            cl_head_revision, created_at, updated_at
         ) VALUES (
            $1, $2, 'create_task', $3,
            'accepted', '[\"//app:server\"]'::jsonb, '/project/orion2', $4, $5, $6,
            NULL, $7, $7
         )",
    )
    .bind(&task_id)
    .bind(env_id)
    .bind(unique("idem"))
    .bind(commit_sha)
    .bind(cl_link)
    .bind(format!("refs/cl/{cl_link}"))
    .bind(now)
    .execute(db.pool())
    .await
    .expect("seed legacy v3 task");
    sqlx::query(
        "INSERT INTO build_attempts (
            attempt_id, task_id, environment_id, attempt_number, status,
            created_at, updated_at
         ) VALUES ($1, $2, $3, 1, 'pending', $4, $4)",
    )
    .bind(&attempt_id)
    .bind(&task_id)
    .bind(env_id)
    .bind(now)
    .execute(db.pool())
    .await
    .expect("seed legacy v3 attempt");
    (task_id, attempt_id)
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn submit_cl_task_watermark_init_advance_stale_conflict_and_lifecycle_outbox() {
    let db = make_db().await;
    let env_id = unique("env");
    let cl_link = unique("cl");
    let worker_id = unique("wrk");

    // 1. Initialize watermark on first CL submission (rev = 1).
    let idem1 = unique("idem");
    let first = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: idem1.clone(),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_A, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("submit rev 1");
    assert!(!first.deduplicated);
    assert!(first.cancelled_leases.is_empty());
    assert_eq!(first.head_revision, 1);
    assert!(first.ci_generation > 0);
    assert_eq!(
        db.get_cl_head_watermark(&env_id, &cl_link)
            .await
            .expect("watermark"),
        Some((1, SHA_A.to_owned()))
    );

    // 2. Idempotent replay with identical key/payload returns original task with zero extra outbox row.
    let replay = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: idem1.clone(),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_A, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("idempotent replay");
    assert!(replay.deduplicated);
    assert_eq!(replay.task_id, first.task_id);
    assert_eq!(replay.attempt_id, first.attempt_id);

    // 3. Same idempotency key with different commit returns conflict.
    let key_conflict = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: idem1,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect_err("key reuse conflict");
    assert_eq!(key_conflict.code(), ErrorEnvelope::CONFLICT);

    // 4. Same head_revision with different commit_sha returns conflict.
    let sha_conflict = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect_err("same rev commit mismatch");
    assert_eq!(sha_conflict.code(), ErrorEnvelope::CONFLICT);

    // 5. Claim + ack rev 1 task -> enqueues 'running' outbox row.
    db.register_session(RegisterSession {
        environment_id: env_id.clone(),
        worker_id: worker_id.clone(),
        hostname: "host-1".to_owned(),
        credential_id: unique("cred"),
        request_id: unique("req"),
        actor: "worker".to_owned(),
    })
    .await
    .expect("register worker");
    let claim1 = db
        .claim_next_pending_attempt(&env_id, &worker_id, db.clock().now())
        .await
        .expect("claim1")
        .expect("attempt1");
    assert_eq!(claim1.attempt_id, first.attempt_id);
    db.ack_lease(
        &env_id,
        &worker_id,
        &claim1.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack1");
    let outbox1 = db
        .list_ci_callback_outbox_for_task(&env_id, &first.task_id, Some(50))
        .await
        .expect("outbox1");
    assert_eq!(
        outbox1
            .iter()
            .map(|r| r.status.as_str())
            .collect::<Vec<_>>(),
        vec!["pending", "running"]
    );

    // 5b. Add a second concurrent manual CL task at rev = 1 so advancing to rev = 2 cancels
    //     multiple active tasks in strict global table-lock order (tasks < build_attempts < dispatch_leases).
    let first_b = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_A, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("submit second rev 1 task");

    // 6. Advance head_revision to 2 -> atomically cancels BOTH rev 1 active tasks, releases lease,
    //    enqueues rev 1 'cancelled' and rev 2 'pending'.
    let second = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 2),
            head_revision: 2,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("submit rev 2");
    assert!(!second.deduplicated);
    assert_eq!(second.head_revision, 2);
    assert!(second.ci_generation > first.ci_generation);
    assert_eq!(second.cancelled_leases.len(), 1);
    assert_eq!(second.cancelled_leases[0].worker_id, worker_id);
    assert_eq!(second.cancelled_leases[0].attempt_id, first.attempt_id);
    assert_eq!(second.cancelled_leases[0].lease_id, claim1.lease_id);
    assert_eq!(
        db.get_task(&env_id, &first.task_id)
            .await
            .expect("rev1 task")
            .status,
        "cancelled"
    );
    assert_eq!(
        db.get_task(&env_id, &first_b.task_id)
            .await
            .expect("rev1 second task")
            .status,
        "cancelled"
    );
    assert_eq!(
        db.get_cl_head_watermark(&env_id, &cl_link)
            .await
            .expect("watermark"),
        Some((2, SHA_B.to_owned()))
    );
    let outbox1_after = db
        .list_ci_callback_outbox_for_task(&env_id, &first.task_id, Some(50))
        .await
        .expect("outbox1 after cancel");
    assert_eq!(
        outbox1_after
            .iter()
            .map(|r| r.status.as_str())
            .collect::<Vec<_>>(),
        vec!["pending", "running", "cancelled"]
    );
    let outbox1b_after = db
        .list_ci_callback_outbox_for_task(&env_id, &first_b.task_id, Some(50))
        .await
        .expect("outbox1b after cancel");
    assert_eq!(
        outbox1b_after
            .iter()
            .map(|r| r.status.as_str())
            .collect::<Vec<_>>(),
        vec!["pending", "cancelled"]
    );

    // 7. Stale head_revision (1 < 2) rejected with stale_head_revision; rev 2 untouched.
    let stale = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_A, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect_err("stale head_revision must fail");
    assert_eq!(stale.code(), STALE_HEAD_REVISION_CODE);
    assert_eq!(
        db.get_task(&env_id, &second.task_id)
            .await
            .expect("rev2 still accepted")
            .status,
        "accepted"
    );

    // 8. Complete rev 2 as failed -> 'failed' outbox; retry -> new attempt with higher ci_generation + 'pending';
    //    then advance to rev 3 and verify retrying failed rev 2 task is rejected with stale_head_revision.
    let claim2 = db
        .claim_next_pending_attempt(&env_id, &worker_id, db.clock().now())
        .await
        .expect("claim2")
        .expect("attempt2");
    assert_eq!(claim2.attempt_id, second.attempt_id);
    db.ack_lease(
        &env_id,
        &worker_id,
        &claim2.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack2");
    db.complete_attempt(CompleteAttempt {
        environment_id: env_id.clone(),
        worker_id: worker_id.clone(),
        lease_id: claim2.lease_id,
        success: false,
        exit_code: Some(1),
        request_id: unique("req"),
        actor: "worker".to_owned(),
        now: db.clock().now(),
    })
    .await
    .expect("complete failed");

    let retried = db
        .retry_task(RetryTask {
            environment_id: env_id.clone(),
            task_id: second.task_id.clone(),
            idempotency_key: None,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("retry rev 2");
    let claim3 = db
        .claim_next_pending_attempt(&env_id, &worker_id, db.clock().now())
        .await
        .expect("claim3")
        .expect("attempt3");
    assert_eq!(claim3.attempt_id, retried.attempt_id);
    db.ack_lease(
        &env_id,
        &worker_id,
        &claim3.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack3");
    db.complete_attempt(CompleteAttempt {
        environment_id: env_id.clone(),
        worker_id: worker_id.clone(),
        lease_id: claim3.lease_id,
        success: false,
        exit_code: Some(2),
        request_id: unique("req"),
        actor: "worker".to_owned(),
        now: db.clock().now(),
    })
    .await
    .expect("complete retry failed");

    // Advance watermark to rev 3; retrying failed rev 2 must fail with stale_head_revision.
    let _third = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_C, 3),
            head_revision: 3,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("submit rev 3");
    let stale_retry = db
        .retry_task(RetryTask {
            environment_id: env_id.clone(),
            task_id: second.task_id.clone(),
            idempotency_key: None,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect_err("retrying stale rev 2 task after rev 3 must fail");
    assert_eq!(stale_retry.code(), STALE_HEAD_REVISION_CODE);
    assert_eq!(
        db.get_latest_attempt(&env_id, &second.task_id)
            .await
            .expect("latest attempt unchanged")
            .attempt_id,
        retried.attempt_id
    );

    let outbox2 = db
        .list_ci_callback_outbox_for_task(&env_id, &second.task_id, Some(50))
        .await
        .expect("outbox2");
    assert_eq!(
        outbox2
            .iter()
            .map(|r| r.status.as_str())
            .collect::<Vec<_>>(),
        vec![
            "pending", "running", "failed", "pending", "running", "failed"
        ]
    );
    assert!(outbox2[3].ci_generation > outbox2[0].ci_generation);

    // 9. Plain non-CL task produces zero CI callback outbox rows across submit and cancel.
    let plain = db
        .submit_task(SubmitTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:plain".to_owned()],
            source: None,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("plain submit");
    db.cancel_task(CancelTask {
        environment_id: env_id.clone(),
        task_id: plain.task_id.clone(),
        request_id: unique("req"),
        actor: "tester".to_owned(),
    })
    .await
    .expect("plain cancel");
    assert!(
        db.list_ci_callback_outbox_for_task(&env_id, &plain.task_id, None)
            .await
            .expect("plain outbox")
            .is_empty()
    );
    assert_eq!(
        db.list_ci_callback_outbox_for_task(&env_id, &plain.task_id, Some(0))
            .await
            .expect_err("list limit 0")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
    assert_eq!(
        db.list_ci_callback_outbox_for_task(&env_id, &plain.task_id, Some(101))
            .await
            .expect_err("list limit 101")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn accept_cl_webhook_replay_conflict_post_expiry_dedupe_and_out_of_order_watermark() {
    let db = make_db().await;
    let env_id = unique("env");
    let cl_link = unique("cl");
    let evt_rev2 = unique("evt");
    let evt_rev1 = unique("evt");
    let evt_rev3 = unique("evt");

    // 1. Out-of-order delivery: rev 2 arrives first.
    let created = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: evt_rev2.clone(),
            event_type: "cl.updated".to_owned(),
            body_sha256: BODY_SHA_2.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 2),
            head_revision: 2,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect("accept rev 2");
    assert_eq!(created.outcome, AcceptClWebhookOutcome::Created);
    let rev2_task_id = created.task_id.clone().expect("task_id");
    let rev2_attempt_id = created.attempt_id.clone().expect("attempt_id");

    // 2. Exact replay of evt_rev2 -> Deduplicated with original (task_id, attempt_id).
    let replay = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: evt_rev2.clone(),
            event_type: "cl.updated".to_owned(),
            body_sha256: BODY_SHA_2.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 2),
            head_revision: 2,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect("exact replay");
    assert_eq!(replay.outcome, AcceptClWebhookOutcome::Deduplicated);
    assert_eq!(replay.task_id.as_deref(), Some(rev2_task_id.as_str()));
    assert_eq!(replay.attempt_id.as_deref(), Some(rev2_attempt_id.as_str()));

    // 3. Same event_id with tampered body_sha256 or event_type -> Conflict.
    let body_conflict = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: evt_rev2.clone(),
            event_type: "cl.updated".to_owned(),
            body_sha256: BODY_SHA_3.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 2),
            head_revision: 2,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect_err("tampered body replay must conflict");
    assert_eq!(body_conflict.code(), ErrorEnvelope::CONFLICT);

    let type_conflict = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: evt_rev2.clone(),
            event_type: "cl.created".to_owned(),
            body_sha256: BODY_SHA_2.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 2),
            head_revision: 2,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect_err("tampered event_type replay must conflict");
    assert_eq!(type_conflict.code(), ErrorEnvelope::CONFLICT);

    // 4. Stale rev 1 arrives after rev 2 -> IgnoredStaleRevision, rev 2 untouched.
    let stale = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: evt_rev1.clone(),
            event_type: "cl.created".to_owned(),
            body_sha256: BODY_SHA_1.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_A, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect("stale rev 1 ignored");
    assert_eq!(stale.outcome, AcceptClWebhookOutcome::IgnoredStaleRevision);
    assert!(stale.task_id.is_none());
    assert_eq!(stale.accepted_head_revision, 2);
    assert_eq!(
        db.get_task(&env_id, &rev2_task_id)
            .await
            .expect("rev2 intact")
            .status,
        "accepted"
    );

    // 5. Simulate replay-table expiry & purge, then ack-loss redrive of rev 2.
    let purged = db
        .purge_expired_webhook_replay_events(db.clock().now() + TimeDelta::seconds(7200), 100)
        .await
        .expect("purge expired replays");
    assert!(purged >= 2);
    let post_purge_redrive = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: evt_rev2,
            event_type: "cl.updated".to_owned(),
            body_sha256: BODY_SHA_2.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 2),
            head_revision: 2,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect("post-purge ack-loss redrive");
    assert_eq!(
        post_purge_redrive.outcome,
        AcceptClWebhookOutcome::Deduplicated
    );
    assert_eq!(
        post_purge_redrive.task_id.as_deref(),
        Some(rev2_task_id.as_str())
    );
    assert_eq!(
        post_purge_redrive.attempt_id.as_deref(),
        Some(rev2_attempt_id.as_str())
    );

    // 6. Revert A -> B -> A at rev = 3 advances watermark and cancels active rev 2 task.
    let worker_id = unique("wrk");
    db.register_session(RegisterSession {
        environment_id: env_id.clone(),
        worker_id: worker_id.clone(),
        hostname: "host-wh".to_owned(),
        credential_id: unique("cred"),
        request_id: unique("req"),
        actor: "worker".to_owned(),
    })
    .await
    .expect("register worker");
    let claim_rev2 = db
        .claim_next_pending_attempt(&env_id, &worker_id, db.clock().now())
        .await
        .expect("claim rev2")
        .expect("lease rev2");
    assert_eq!(claim_rev2.attempt_id, rev2_attempt_id);

    let rev3 = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: evt_rev3,
            event_type: "cl.updated".to_owned(),
            body_sha256: BODY_SHA_3.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_A, 3),
            head_revision: 3,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect("accept rev 3 revert");
    assert_eq!(rev3.outcome, AcceptClWebhookOutcome::Created);
    assert_eq!(rev3.accepted_head_revision, 3);
    assert_eq!(rev3.cancelled_leases.len(), 1);
    assert_eq!(rev3.cancelled_leases[0].lease_id, claim_rev2.lease_id);
    assert_eq!(
        db.get_task(&env_id, &rev2_task_id)
            .await
            .expect("rev2 cancelled")
            .status,
        "cancelled"
    );
    assert_eq!(
        db.get_cl_head_watermark(&env_id, &cl_link)
            .await
            .expect("watermark rev 3"),
        Some((3, SHA_A.to_owned()))
    );

    // 7. Post-purge ack-loss redrive of rev 2 AFTER head advanced to rev 3 must return
    //    IgnoredStaleRevision (not Deduplicated), per ADR-CLB-02, with zero duplicate task.
    db.purge_expired_webhook_replay_events(db.clock().now() + TimeDelta::seconds(7200), 100)
        .await
        .expect("purge expired replays again");
    let post_purge_stale = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: unique("evt"),
            event_type: "cl.updated".to_owned(),
            body_sha256: BODY_SHA_2.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_link, SHA_B, 2),
            head_revision: 2,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect("post-purge stale redrive");
    assert_eq!(
        post_purge_stale.outcome,
        AcceptClWebhookOutcome::IgnoredStaleRevision
    );
    assert!(post_purge_stale.task_id.is_none());
    assert_eq!(post_purge_stale.accepted_head_revision, 3);
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn outbox_claim_lease_epoch_fencing_and_bounded_redrive() {
    let db = make_db().await;
    let env_a = unique("enva");
    let env_b = unique("envb");
    let cl_a = unique("cla");
    let cl_b = unique("clb");
    let t0 = db.clock().now();

    // Validate claim & redrive limit bounds.
    assert_eq!(
        db.claim_due_ci_callbacks(0, "disp-1", 45, t0)
            .await
            .expect_err("limit 0")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
    assert_eq!(
        db.claim_due_ci_callbacks(17, "disp-1", 45, t0)
            .await
            .expect_err("limit 17")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
    assert_eq!(
        db.redrive_dead_letter_ci_callbacks(&env_a, 0, 3600, t0)
            .await
            .expect_err("redrive limit 0")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
    assert_eq!(
        db.redrive_dead_letter_ci_callbacks(&env_a, 101, 3600, t0)
            .await
            .expect_err("redrive limit 101")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
    assert_eq!(
        db.redrive_dead_letter_ci_callbacks(&env_a, 10, 3599, t0)
            .await
            .expect_err("max_age_secs below 3600")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );
    assert_eq!(
        db.redrive_dead_letter_ci_callbacks(&env_a, 10, 604_801, t0)
            .await
            .expect_err("max_age_secs above 604800")
            .code(),
        ErrorEnvelope::INVALID_REQUEST
    );

    // Seed two tasks in env_a (one fresh, one will be aged beyond max_age) and one in env_b.
    let task_fresh = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_a.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:fresh".to_owned()],
            source: cl_source(&cl_a, SHA_A, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("fresh task");
    let task_expired = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_a.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:old".to_owned()],
            source: cl_source(&cl_a, SHA_B, 2),
            head_revision: 2,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("expired task");
    let task_other_env = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_b.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:other".to_owned()],
            source: cl_source(&cl_b, SHA_C, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("other env task");

    // Pick the exact pending outbox row for task_fresh and test lease_epoch fencing.
    let rows_fresh = db
        .list_ci_callback_outbox_for_task(&env_a, &task_fresh.task_id, Some(50))
        .await
        .expect("fresh outbox");
    let fresh_row = rows_fresh
        .iter()
        .find(|r| r.status == "pending")
        .expect("pending row")
        .clone();
    let original_nonce = fresh_row.nonce.clone();

    // Claim batch with disp-a at t0.
    let claimed_a = db
        .claim_due_ci_callbacks(16, "disp-a", 45, t0)
        .await
        .expect("claim a");
    let claimed_fresh_a = claimed_a
        .iter()
        .find(|r| r.id == fresh_row.id)
        .expect("disp-a claimed fresh row");
    assert_eq!(claimed_fresh_a.lease_owner.as_deref(), Some("disp-a"));
    assert_eq!(claimed_fresh_a.lease_epoch, 1);

    // After lease expires (t1 = t0 + 50s), disp-b reclaims -> lease_epoch increments to 2.
    let t1 = t0 + TimeDelta::seconds(50);
    let claimed_b = db
        .claim_due_ci_callbacks(16, "disp-b", 45, t1)
        .await
        .expect("claim b");
    let claimed_fresh_b = claimed_b
        .iter()
        .find(|r| r.id == fresh_row.id)
        .expect("disp-b reclaimed fresh row");
    assert_eq!(claimed_fresh_b.lease_owner.as_deref(), Some("disp-b"));
    assert_eq!(claimed_fresh_b.lease_epoch, 2);

    // Stale disp-a (epoch 1) cannot deliver, reschedule, or dead-letter!
    assert!(
        !db.mark_ci_callback_delivered(fresh_row.id, "disp-a", 1, None, t1)
            .await
            .expect("stale deliver")
    );
    assert!(
        !db.reschedule_ci_callback(
            fresh_row.id,
            "disp-a",
            1,
            t1 + TimeDelta::seconds(10),
            "stale error",
            t1,
        )
        .await
        .expect("stale reschedule")
    );
    assert!(
        !db.mark_ci_callback_dead_letter(fresh_row.id, "disp-a", 1, "stale dlq", t1)
            .await
            .expect("stale dlq")
    );

    // Active disp-b (epoch 2) reschedules -> succeeds and increments attempt_count to 1.
    let retry_at = t1 + TimeDelta::seconds(15);
    assert!(
        db.reschedule_ci_callback(fresh_row.id, "disp-b", 2, retry_at, "503 upstream", t1)
            .await
            .expect("active reschedule")
    );
    let after_reschedule = db
        .list_ci_callback_outbox_for_task(&env_a, &task_fresh.task_id, Some(50))
        .await
        .expect("after reschedule")
        .into_iter()
        .find(|r| r.id == fresh_row.id)
        .expect("row");
    assert_eq!(after_reschedule.attempt_count, 1);
    assert_eq!(after_reschedule.state, "pending");
    assert_eq!(after_reschedule.lease_owner, None);

    // Claim again at retry_at (epoch 3) and transition to dead_letter.
    let claimed_c = db
        .claim_due_ci_callbacks(16, "disp-b", 45, retry_at)
        .await
        .expect("claim c");
    let claimed_fresh_c = claimed_c
        .iter()
        .find(|r| r.id == fresh_row.id)
        .expect("claimed at retry_at");
    assert_eq!(claimed_fresh_c.lease_epoch, 3);
    assert!(
        db.mark_ci_callback_dead_letter(fresh_row.id, "disp-b", 3, "exhausted retries", retry_at,)
            .await
            .expect("mark dlq")
    );

    // Put task_expired's row into dead_letter with old created_at (8 days ago),
    // and task_other_env's row into dead_letter to verify env isolation.
    let old_row = db
        .list_ci_callback_outbox_for_task(&env_a, &task_expired.task_id, Some(50))
        .await
        .expect("old outbox")
        .into_iter()
        .find(|r| r.status == "pending")
        .expect("old pending");
    let other_row = db
        .list_ci_callback_outbox_for_task(&env_b, &task_other_env.task_id, Some(50))
        .await
        .expect("other outbox")
        .into_iter()
        .find(|r| r.status == "pending")
        .expect("other pending");
    sqlx::query(
        "UPDATE ci_callback_outbox
         SET state = 'dead_letter', lease_owner = NULL, lease_expires_at = NULL,
             created_at = $2
         WHERE id = $1",
    )
    .bind(old_row.id)
    .bind(retry_at - TimeDelta::days(8))
    .execute(db.pool())
    .await
    .expect("age old dead_letter row");
    sqlx::query(
        "UPDATE ci_callback_outbox
         SET state = 'dead_letter', lease_owner = NULL, lease_expires_at = NULL
         WHERE id = $1",
    )
    .bind(other_row.id)
    .execute(db.pool())
    .await
    .expect("mark other env dead_letter");

    // Redrive env_a with max_age_secs = 7 days (604800): redrives fresh_row, skips old_row, ignores env_b.
    let redrive_now = retry_at + TimeDelta::seconds(5);
    let redriven = db
        .redrive_dead_letter_ci_callbacks(&env_a, 100, 604_800, redrive_now)
        .await
        .expect("redrive env_a");
    assert_eq!(redriven.redriven_count, 1);
    assert_eq!(redriven.skipped_expired_count, 1);

    let fresh_after_redrive = db
        .list_ci_callback_outbox_for_task(&env_a, &task_fresh.task_id, Some(50))
        .await
        .expect("fresh after redrive")
        .into_iter()
        .find(|r| r.id == fresh_row.id)
        .expect("fresh row");
    assert_eq!(fresh_after_redrive.state, "pending");
    assert_eq!(fresh_after_redrive.attempt_count, 0);
    assert_eq!(fresh_after_redrive.nonce, original_nonce);

    // Other environment's dead_letter row must remain untouched.
    let other_after = db
        .list_ci_callback_outbox_for_task(&env_b, &task_other_env.task_id, Some(50))
        .await
        .expect("other after redrive")
        .into_iter()
        .find(|r| r.id == other_row.id)
        .expect("other row");
    assert_eq!(other_after.state, "dead_letter");

    // Claim redriven row (epoch 4) and deliver cleanly.
    let claimed_final = db
        .claim_due_ci_callbacks(16, "disp-c", 45, redrive_now)
        .await
        .expect("claim final");
    let final_fresh = claimed_final
        .iter()
        .find(|r| r.id == fresh_row.id)
        .expect("claimed redriven row");
    assert_eq!(final_fresh.lease_epoch, 4);
    assert!(
        db.mark_ci_callback_delivered(fresh_row.id, "disp-c", 4, None, redrive_now)
            .await
            .expect("deliver final")
    );
    let delivered_row = db
        .list_ci_callback_outbox_for_task(&env_a, &task_fresh.task_id, Some(50))
        .await
        .expect("delivered")
        .into_iter()
        .find(|r| r.id == fresh_row.id)
        .expect("row");
    assert_eq!(delivered_row.state, "delivered");
}

#[tokio::test]
#[ignore = "requires test infrastructure"]
async fn legacy_unversioned_cl_tasks_cancelled_on_first_watermark_and_blocked_from_retry() {
    let db = make_db().await;
    let env_id = unique("env");
    let cl_manual = unique("clm");
    let cl_webhook = unique("clw");
    let cl_retry = unique("clr");
    let worker_id = unique("wrk");

    // 1. Seed a legacy pre-0004 active CL task (`cl_head_revision = NULL`) and lease it to a worker.
    let (legacy_manual_task_id, legacy_manual_attempt_id) =
        seed_legacy_unversioned_cl_task(&db, &env_id, &cl_manual, SHA_A).await;
    db.register_session(RegisterSession {
        environment_id: env_id.clone(),
        worker_id: worker_id.clone(),
        hostname: "host-legacy".to_owned(),
        credential_id: unique("cred"),
        request_id: unique("req"),
        actor: "worker".to_owned(),
    })
    .await
    .expect("register worker");
    let claim_legacy = db
        .claim_next_pending_attempt(&env_id, &worker_id, db.clock().now())
        .await
        .expect("claim legacy")
        .expect("lease legacy");
    assert_eq!(claim_legacy.attempt_id, legacy_manual_attempt_id);
    db.ack_lease(
        &env_id,
        &worker_id,
        &claim_legacy.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack legacy");

    // First watermark via submit_cl_task_with_watermark must cancel the legacy active CL task and return its lease.
    let first_manual = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_id.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_manual, SHA_B, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("first manual watermark");
    assert_eq!(first_manual.cancelled_leases.len(), 1);
    assert_eq!(
        first_manual.cancelled_leases[0].task_id,
        legacy_manual_task_id
    );
    assert_eq!(
        first_manual.cancelled_leases[0].lease_id,
        claim_legacy.lease_id
    );
    assert_eq!(
        db.get_task(&env_id, &legacy_manual_task_id)
            .await
            .expect("legacy manual cancelled")
            .status,
        "cancelled"
    );

    // 2. Seed a legacy active CL task for cl_webhook, then initialize watermark via accept_cl_webhook.
    let (legacy_webhook_task_id, _) =
        seed_legacy_unversioned_cl_task(&db, &env_id, &cl_webhook, SHA_A).await;
    let first_webhook = db
        .accept_cl_webhook(AcceptClWebhook {
            environment_id: env_id.clone(),
            event_id: unique("evt"),
            event_type: "cl.created".to_owned(),
            body_sha256: BODY_SHA_1.to_owned(),
            replay_retention_secs: 3600,
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_webhook, SHA_B, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "mega2-webhook".to_owned(),
        })
        .await
        .expect("first webhook watermark");
    assert_eq!(first_webhook.outcome, AcceptClWebhookOutcome::Created);
    assert_eq!(
        db.get_task(&env_id, &legacy_webhook_task_id)
            .await
            .expect("legacy webhook cancelled")
            .status,
        "cancelled"
    );

    // 3. Seed a failed legacy unversioned CL task (`cl_head_revision = NULL`) and verify retry fails closed
    //    both before AND after a watermark is created.
    let env_retry = unique("envr");
    let worker_retry = unique("wrkr");
    let (legacy_failed_task_id, legacy_failed_attempt_id) =
        seed_legacy_unversioned_cl_task(&db, &env_retry, &cl_retry, SHA_A).await;
    db.register_session(RegisterSession {
        environment_id: env_retry.clone(),
        worker_id: worker_retry.clone(),
        hostname: "host-retry".to_owned(),
        credential_id: unique("cred"),
        request_id: unique("req"),
        actor: "worker".to_owned(),
    })
    .await
    .expect("register retry worker");
    let claim_fail = db
        .claim_next_pending_attempt(&env_retry, &worker_retry, db.clock().now())
        .await
        .expect("claim fail")
        .expect("lease fail");
    db.ack_lease(
        &env_retry,
        &worker_retry,
        &claim_fail.lease_id,
        true,
        db.clock().now(),
    )
    .await
    .expect("ack fail");
    db.complete_attempt(CompleteAttempt {
        environment_id: env_retry.clone(),
        worker_id: worker_retry,
        lease_id: claim_fail.lease_id,
        success: false,
        exit_code: Some(1),
        request_id: unique("req"),
        actor: "worker".to_owned(),
        now: db.clock().now(),
    })
    .await
    .expect("complete legacy failed");

    let err_no_wm = db
        .retry_task(RetryTask {
            environment_id: env_retry.clone(),
            task_id: legacy_failed_task_id.clone(),
            idempotency_key: None,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect_err("unversioned CL task retry must fail closed even before watermark");
    assert_eq!(err_no_wm.code(), STALE_HEAD_REVISION_CODE);
    assert_eq!(
        db.get_latest_attempt(&env_retry, &legacy_failed_task_id)
            .await
            .expect("attempt unchanged")
            .attempt_id,
        legacy_failed_attempt_id
    );

    // Initialize watermark for cl_retry and confirm retry still fails closed.
    let _wm_task = db
        .submit_cl_task_with_watermark(SubmitClTask {
            operation: Default::default(),
            environment_id: env_retry.clone(),
            idempotency_key: unique("idem"),
            targets: vec!["//app:server".to_owned()],
            source: cl_source(&cl_retry, SHA_B, 1),
            head_revision: 1,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect("watermark task");
    let err_with_wm = db
        .retry_task(RetryTask {
            environment_id: env_retry.clone(),
            task_id: legacy_failed_task_id.clone(),
            idempotency_key: None,
            request_id: unique("req"),
            actor: "tester".to_owned(),
        })
        .await
        .expect_err("unversioned CL task retry must fail closed after watermark");
    assert_eq!(err_with_wm.code(), STALE_HEAD_REVISION_CODE);
    assert_eq!(
        db.get_latest_attempt(&env_retry, &legacy_failed_task_id)
            .await
            .expect("attempt still unchanged")
            .attempt_id,
        legacy_failed_attempt_id
    );
}
