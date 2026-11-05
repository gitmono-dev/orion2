//! Bounded timeout and retry wrapper around an [`ObjectStore`].

use std::future::Future;
use std::time::Duration;

use async_trait::async_trait;
use orion_contracts::error::{ErrorEnvelope, Result};

use crate::constants::{PUT_TIMEOUT_MS, RETRY_BACKOFF_MS, RETRY_MAX};
use crate::store::{ObjectStore, PutOutcome};

/// Canonical timeout envelope message. Inner adapters must emit this for timeouts.
pub const STORE_TIMEOUT_MESSAGE: &str = "object store operation timed out";
const STORE_EXHAUSTED_MESSAGE: &str = "object store retries exhausted";

/// Retry class for object-store envelopes. Only timeout and HTTP 5xx are retried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreRetryClass {
    Timeout,
    Http5xx,
    NoRetry,
}

/// Wraps an inner store with a bounded operation timeout and retry of timeout/5xx only.
pub struct RetryingStore<S> {
    inner: S,
    timeout: Duration,
}

impl<S> RetryingStore<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            timeout: Duration::from_millis(PUT_TIMEOUT_MS),
        }
    }

    pub fn with_timeout(inner: S, timeout: Duration) -> Self {
        Self { inner, timeout }
    }

    pub fn inner(&self) -> &S {
        &self.inner
    }
}

impl<S: ObjectStore> RetryingStore<S> {
    async fn with_retry<T, F, Fut>(&self, op: F) -> Result<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let mut attempt: u32 = 0;
        loop {
            let timed = tokio::time::timeout(self.timeout, op()).await;
            let outcome = match timed {
                Ok(result) => result,
                Err(_) => Err(timeout_envelope()),
            };
            match outcome {
                Ok(value) => return Ok(value),
                Err(err) => {
                    if !is_retryable(&err) {
                        return Err(err);
                    }
                    let idx = backoff_index(attempt);
                    tokio::time::sleep(Duration::from_millis(RETRY_BACKOFF_MS[idx])).await;
                    attempt += 1;
                    if attempt >= RETRY_MAX {
                        return Err(ErrorEnvelope::new(
                            ErrorEnvelope::UNAVAILABLE,
                            STORE_EXHAUSTED_MESSAGE,
                        ));
                    }
                }
            }
        }
    }
}

fn timeout_envelope() -> ErrorEnvelope {
    ErrorEnvelope::new(ErrorEnvelope::UNAVAILABLE, STORE_TIMEOUT_MESSAGE)
}

/// Classifies an inner or wrapper envelope. HTTP status is parsed from `http {status}`.
pub fn classify_store_retry(err: &ErrorEnvelope) -> StoreRetryClass {
    if err.code() == ErrorEnvelope::UNAVAILABLE && err.error.message == STORE_TIMEOUT_MESSAGE {
        return StoreRetryClass::Timeout;
    }
    match http_status_from_message(&err.error.message) {
        Some(status) if (500..600).contains(&status) => StoreRetryClass::Http5xx,
        Some(_) | None => StoreRetryClass::NoRetry,
    }
}

fn is_retryable(err: &ErrorEnvelope) -> bool {
    match classify_store_retry(err) {
        StoreRetryClass::Timeout | StoreRetryClass::Http5xx => true,
        StoreRetryClass::NoRetry => false,
    }
}

fn http_status_from_message(message: &str) -> Option<u16> {
    let rest = message.strip_prefix("http ")?;
    let mut digits = String::new();
    for c in rest.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else {
            break;
        }
    }
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

fn backoff_index(attempt: u32) -> usize {
    let idx = usize::try_from(attempt).unwrap_or_else(|_| RETRY_BACKOFF_MS.len().saturating_sub(1));
    if idx < RETRY_BACKOFF_MS.len() {
        idx
    } else {
        RETRY_BACKOFF_MS.len().saturating_sub(1)
    }
}

#[async_trait]
impl<S: ObjectStore> ObjectStore for RetryingStore<S> {
    async fn put_if_absent(&self, key: &str, body: &[u8]) -> Result<PutOutcome> {
        self.with_retry(|| self.inner.put_if_absent(key, body))
            .await
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>> {
        self.with_retry(|| self.inner.get(key)).await
    }

    async fn head_object(&self, key: &str) -> Result<()> {
        self.with_retry(|| self.inner.head_object(key)).await
    }

    async fn delete(&self, key: &str) -> Result<()> {
        self.with_retry(|| self.inner.delete(key)).await
    }
}
