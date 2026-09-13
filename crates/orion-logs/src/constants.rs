//! Capacity and retry constants frozen by PT-03.

pub const MAX_CHUNK_BYTES: usize = 65536;
pub const MAX_CHUNKS_PER_ATTEMPT: u32 = 10000;
pub const LOG_READ_LIMIT_DEFAULT: u32 = 50;
pub const LOG_READ_LIMIT_MIN: u32 = 1;
pub const LOG_READ_LIMIT_MAX: u32 = 100;
pub const HUB_CAPACITY: usize = 256;
pub const PUT_TIMEOUT_MS: u64 = 5000;
pub const RETRY_MAX: u32 = 3;
pub const RETRY_BACKOFF_MS: [u64; 3] = [50, 100, 200];
