use std::time::{SystemTime, UNIX_EPOCH};

use orion_contracts::error::ErrorEnvelope;
use orion_logs::{GcsConfig, GcsStore, ObjectStore, PutOutcome};

fn required_gcs_bucket() -> String {
    match std::env::var("ORION_TEST_GCS_BUCKET") {
        Ok(bucket) if !bucket.trim().is_empty() => bucket.trim().to_owned(),
        _ => panic!("ORION_TEST_GCS_BUCKET is required"),
    }
}

fn contract_run_id() -> String {
    if let Ok(run_id) = std::env::var("RUN_ID") {
        let trimmed = run_id.trim();
        if !trimmed.is_empty() {
            assert!(
                trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
                "RUN_ID contains unsupported characters"
            );
            return trimmed.to_owned();
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix clock")
        .as_nanos();
    format!("gcs-contract-{}-{nanos}", std::process::id())
}

#[tokio::test]
#[ignore = "requires real GCS bucket via ORION_TEST_GCS_BUCKET"]
async fn gcs_contract_create_exists_read_head_delete_and_cleanup() {
    let bucket = required_gcs_bucket();
    let run_id = contract_run_id();
    let key = format!("gcs-contract/{run_id}/chunk-1.json");
    let first_body = format!("{{\"run_id\":\"{run_id}\",\"seq\":1}}\n").into_bytes();
    let second_body = format!("{{\"run_id\":\"{run_id}\",\"seq\":2}}\n").into_bytes();

    let store = GcsStore::new(GcsConfig { bucket }).expect("construct production GcsStore");

    // Pre-cleanup any leftover from an abnormal previous attempt using the same RUN_ID.
    let _ = store.delete(&key).await;

    let outcome: Result<(), String> = async {
        let created = store
            .put_if_absent(&key, &first_body)
            .await
            .map_err(|err| format!("first put_if_absent failed: {}", err.code()))?;
        if created != PutOutcome::Created {
            return Err(format!("expected Created on first put, got {created:?}"));
        }

        let exists = store
            .put_if_absent(&key, &second_body)
            .await
            .map_err(|err| format!("second put_if_absent failed: {}", err.code()))?;
        if exists != PutOutcome::Exists {
            return Err(format!("expected Exists on second put, got {exists:?}"));
        }

        store
            .head_object(&key)
            .await
            .map_err(|err| format!("head_object failed: {}", err.code()))?;

        let read_back = store
            .get(&key)
            .await
            .map_err(|err| format!("get failed: {}", err.code()))?;
        if read_back != first_body {
            return Err("second put_if_absent overwrote original object bytes".to_owned());
        }

        store
            .delete(&key)
            .await
            .map_err(|err| format!("delete failed: {}", err.code()))?;

        match store.get(&key).await {
            Err(err) if err.code() == ErrorEnvelope::NOT_FOUND => {}
            other => {
                return Err(format!(
                    "expected NOT_FOUND after delete on get, got {other:?}"
                ));
            }
        }
        match store.head_object(&key).await {
            Err(err) if err.code() == ErrorEnvelope::NOT_FOUND => {}
            other => {
                return Err(format!(
                    "expected NOT_FOUND after delete on head_object, got {other:?}"
                ));
            }
        }
        store
            .delete(&key)
            .await
            .map_err(|err| format!("idempotent delete failed: {}", err.code()))?;

        Ok(())
    }
    .await;

    // Best-effort cleanup even if an intermediate assertion failed.
    let cleanup = store.delete(&key).await;
    if let Err(failure) = outcome {
        panic!("gcs_contract failed for run_id={run_id}: {failure}");
    }
    cleanup.expect("cleanup delete for gcs_contract");
}
