//! Object-storage-only build logs for orion2.
//!
//! This crate does not implement HTTP/WS/SSE servers, JWT middleware, or
//! Mega local-file log stores. Chunk bytes live in an [`ObjectStore`].

#![deny(unsafe_code)]

pub mod append;
pub mod constants;
pub mod finalize;
pub mod gcs;
pub mod hub;
pub mod purge;
pub mod reader;
pub mod retry;
pub mod s3;
pub mod store;

use orion_db::OrionDb;

pub use append::{AppendChunk, Appended};
pub use constants::{
    HUB_CAPACITY, LOG_READ_LIMIT_DEFAULT, LOG_READ_LIMIT_MAX, LOG_READ_LIMIT_MIN, MAX_CHUNK_BYTES,
    MAX_CHUNKS_PER_ATTEMPT, PUT_TIMEOUT_MS, RETRY_BACKOFF_MS, RETRY_MAX,
};
pub use finalize::{FinalizeLogs, FinalizeResult};
pub use gcs::{GcsConfig, GcsStore, validate_gcs_bucket};
pub use hub::LogHub;
pub use reader::{LogPage, LogReadQuery};
pub use retry::{RetryingStore, STORE_TIMEOUT_MESSAGE, StoreRetryClass, classify_store_retry};
pub use s3::{AwsS3Config, AwsS3Store};
pub use store::{MemoryObjectStore, ObjectStore, PutOutcome};

pub const READINESS_SENTINEL_KEY: &str = ".readiness/sentinel";

/// Build-log library entry point. PT-04 HTTP servers call this, not ObjectStore directly.
pub struct LogService<C, G, S> {
    pub(crate) db: OrionDb<C, G>,
    pub(crate) store: S,
    pub(crate) hub: LogHub,
}

impl<C, G, S> LogService<C, G, S> {
    pub fn new(db: OrionDb<C, G>, store: S) -> Self {
        Self {
            db,
            store,
            hub: LogHub::new(),
        }
    }

    pub fn db(&self) -> &OrionDb<C, G> {
        &self.db
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    pub fn hub(&self) -> &LogHub {
        &self.hub
    }
}
