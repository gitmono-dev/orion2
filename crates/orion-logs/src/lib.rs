//! Object-storage-only build logs for orion2.
//!
//! This crate does not implement HTTP/WS/SSE servers, JWT middleware, or
//! Mega local-file log stores. Chunk bytes live in an [`ObjectStore`].

#![deny(unsafe_code)]

pub mod constants;
pub mod store;

pub use constants::{
    HUB_CAPACITY, LOG_READ_LIMIT_DEFAULT, LOG_READ_LIMIT_MAX, LOG_READ_LIMIT_MIN, MAX_CHUNK_BYTES,
    MAX_CHUNKS_PER_ATTEMPT, PUT_TIMEOUT_MS, RETRY_BACKOFF_MS, RETRY_MAX,
};
pub use store::{MemoryObjectStore, ObjectStore, PutOutcome};
