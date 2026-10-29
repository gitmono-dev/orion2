/// Lease time-to-live in seconds. Callers must not pass a TTL.
pub const LEASE_TTL_SECS: i64 = 60;

/// A worker may hold at most one claimed or acked lease.
pub const MAX_ACTIVE_LEASES_PER_WORKER: u32 = 1;

/// Maximum unique targets stored for one task after first-seen dedupe.
pub const MAX_TARGETS_PER_TASK: u32 = 256;

/// Maximum pending attempts queued in one environment.
pub const MAX_PENDING_ATTEMPTS_PER_ENVIRONMENT: u32 = 100;

/// Default `expire_leases` batch size.
pub const EXPIRE_LEASES_LIMIT_DEFAULT: u32 = 100;

/// Minimum accepted `expire_leases` limit.
pub const EXPIRE_LEASES_LIMIT_MIN: u32 = 1;

/// Maximum accepted `expire_leases` limit.
pub const EXPIRE_LEASES_LIMIT_MAX: u32 = 100;

/// Prefixes `IdGenerator` may emit. Callers must pass one of these.
pub const ID_PREFIXES: &[&str] = &[
    "task", "att", "lease", "sess", "tgt", "tst", "evt", "aud", "img",
];
