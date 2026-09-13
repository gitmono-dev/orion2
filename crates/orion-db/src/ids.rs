use std::sync::Mutex;

use crate::constants::ID_PREFIXES;

/// Allocates TEXT IDs of the form `{prefix}-` + 32 lowercase hex digits.
pub trait IdGenerator: Send + Sync {
    fn next(&self, prefix: &'static str) -> String;
}

/// Monotonic u128 counter encoded as 32 hex digits. Intended for tests.
pub struct SeqIdGenerator {
    next: Mutex<u128>,
}

impl SeqIdGenerator {
    pub fn new() -> Self {
        Self {
            next: Mutex::new(0),
        }
    }

    /// Test hook: start the counter at `next`. Exhaustion (`u128::MAX`) fails closed.
    pub fn with_next(next: u128) -> Self {
        Self {
            next: Mutex::new(next),
        }
    }
}

impl Default for SeqIdGenerator {
    fn default() -> Self {
        Self::new()
    }
}

impl IdGenerator for SeqIdGenerator {
    fn next(&self, prefix: &'static str) -> String {
        let mut guard = self
            .next
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let value = *guard;
        *guard = value
            .checked_add(1)
            .expect("SeqIdGenerator exhausted the 128-bit ID space");
        format_id(prefix, value)
    }
}

/// 128-bit IDs from 16 OS-random bytes.
pub struct RandomIdGenerator;

impl IdGenerator for RandomIdGenerator {
    fn next(&self, prefix: &'static str) -> String {
        let mut bytes = [0u8; 16];
        // Process-level invariant: without OS entropy we cannot allocate IDs.
        getrandom::getrandom(&mut bytes)
            .expect("OS random number generator is required to allocate IDs");
        let mut value = 0u128;
        for byte in bytes {
            value = (value << 8) | u128::from(byte);
        }
        format_id(prefix, value)
    }
}

fn format_id(prefix: &str, value: u128) -> String {
    if !ID_PREFIXES.contains(&prefix) {
        panic!("IdGenerator prefix {prefix:?} is not in ID_PREFIXES");
    }
    format!("{prefix}-{value:032x}")
}
