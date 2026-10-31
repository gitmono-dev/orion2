use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use orion_contracts::ErrorEnvelope;
use orion_logs::{
    MemoryObjectStore, ObjectStore, PutOutcome, RetryingStore, STORE_TIMEOUT_MESSAGE,
    StoreRetryClass, classify_store_retry,
};

struct Injected {
    inner: MemoryObjectStore,
    remaining_failures: AtomicU32,
    error: ErrorEnvelope,
    calls: AtomicU32,
}

impl Injected {
    fn new(failures: u32, error: ErrorEnvelope) -> Self {
        Self {
            inner: MemoryObjectStore::new(),
            remaining_failures: AtomicU32::new(failures),
            error,
            calls: AtomicU32::new(0),
        }
    }

    fn calls(&self) -> u32 {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl ObjectStore for Injected {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> orion_contracts::Result<PutOutcome> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.remaining_failures.load(Ordering::SeqCst) > 0 {
            self.remaining_failures.fetch_sub(1, Ordering::SeqCst);
            return Err(self.error.clone());
        }
        self.inner.put_if_absent(key, body).await
    }

    async fn get(&self, key: &str) -> orion_contracts::Result<Vec<u8>> {
        self.inner.get(key).await
    }

    async fn head_object(&self, key: &str) -> orion_contracts::Result<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.remaining_failures.load(Ordering::SeqCst) > 0 {
            self.remaining_failures.fetch_sub(1, Ordering::SeqCst);
            return Err(self.error.clone());
        }
        self.inner.head_object(key).await
    }

    async fn delete(&self, key: &str) -> orion_contracts::Result<()> {
        self.inner.delete(key).await
    }
}

fn timeout_err() -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, STORE_TIMEOUT_MESSAGE)
}

fn server_err() -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "http 503")
}

fn client_err() -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "http 400")
}

fn unrelated_unavailable() -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, "storage quota exceeded")
}

#[tokio::test]
async fn timeout_then_success_creates_object() {
    assert_eq!(
        classify_store_retry(&timeout_err()),
        StoreRetryClass::Timeout
    );
    let inner = Injected::new(1, timeout_err());
    let store = RetryingStore::new(inner);
    let outcome = store
        .put_if_absent("k", b"v")
        .await
        .expect("timeout then success");
    assert_eq!(outcome, PutOutcome::Created);
    assert_eq!(store.inner().calls(), 2);
    assert_eq!(store.get("k").await.expect("get"), b"v");
}

#[tokio::test]
async fn http_5xx_then_success_creates_object() {
    assert_eq!(
        classify_store_retry(&server_err()),
        StoreRetryClass::Http5xx
    );
    let inner = Injected::new(1, server_err());
    let store = RetryingStore::new(inner);
    let outcome = store
        .put_if_absent("k", b"v")
        .await
        .expect("5xx then success");
    assert_eq!(outcome, PutOutcome::Created);
    assert_eq!(store.inner().calls(), 2);
}

#[tokio::test]
async fn exhausted_retries_are_unavailable() {
    let inner = Injected::new(u32::MAX, timeout_err());
    let store = RetryingStore::new(inner);
    let err = store.put_if_absent("k", b"v").await.expect_err("exhausted");
    assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
    assert!(err.error.message.contains("exhausted"));
    assert_eq!(store.inner().calls(), 3);
}

#[tokio::test]
async fn partial_failure_leaves_get_not_found() {
    let inner = Injected::new(u32::MAX, timeout_err());
    let store = RetryingStore::new(inner);
    let err = store
        .put_if_absent("k", b"v")
        .await
        .expect_err("partial put");
    assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
    let get_err = store.get("k").await.expect_err("missing");
    assert_eq!(get_err.code(), ErrorEnvelope::NOT_FOUND);
}

#[tokio::test]
async fn http_4xx_is_not_retried() {
    assert_eq!(
        classify_store_retry(&client_err()),
        StoreRetryClass::NoRetry
    );
    let inner = Injected::new(u32::MAX, client_err());
    let store = RetryingStore::new(inner);
    let err = store.put_if_absent("k", b"v").await.expect_err("4xx");
    assert_eq!(err.code(), ErrorEnvelope::INVALID_REQUEST);
    assert_eq!(store.inner().calls(), 1);
}

#[tokio::test]
async fn unrelated_unavailable_is_not_retried() {
    assert_eq!(
        classify_store_retry(&unrelated_unavailable()),
        StoreRetryClass::NoRetry
    );
    let inner = Injected::new(u32::MAX, unrelated_unavailable());
    let store = RetryingStore::new(inner);
    let err = store.put_if_absent("k", b"v").await.expect_err("unrelated");
    assert_eq!(err.code(), ErrorEnvelope::UNAVAILABLE);
    assert_eq!(store.inner().calls(), 1);
}

#[tokio::test]
async fn prd04_head_object_preserves_missing_and_authorization_semantics() {
    let memory = MemoryObjectStore::new();
    memory.put_if_absent("present", b"v").await.expect("seed");
    memory.head_object("present").await.expect("present");
    let missing = memory.head_object("missing").await.expect_err("missing");
    let retry_missing = RetryingStore::new(MemoryObjectStore::new())
        .head_object("missing")
        .await
        .expect_err("retry missing");
    assert_eq!(missing, retry_missing);

    let expected = ErrorEnvelope::new(ErrorEnvelope::INVALID_REQUEST, "http 403");
    memory.set_head_error(Some(expected.clone()));
    let memory_error = memory.head_object("present").await.expect_err("denied");
    let retry = RetryingStore::new(Injected::new(u32::MAX, expected.clone()));
    let retry_error = retry.head_object("present").await.expect_err("denied");
    assert_eq!(memory_error, expected);
    assert_eq!(retry_error, expected);
    assert_eq!(retry.inner().calls(), 1);
}
