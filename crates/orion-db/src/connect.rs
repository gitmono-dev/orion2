use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, PgPool};

/// Connect to PostgreSQL using a caller-provided URL.
///
/// This function does not read files and does not log the URL.
pub async fn connect(url: &str) -> Result<PgPool, sqlx::Error> {
    connect_with_max_connections(url, 10).await
}

pub async fn connect_with_max_connections(
    url: &str,
    max_connections: u32,
) -> Result<PgPool, sqlx::Error> {
    PgPoolOptions::new()
        .max_connections(max_connections)
        .connect(url)
        .await
}

#[derive(Debug)]
pub struct AdvisoryLockError(&'static str);

impl AdvisoryLockError {
    fn new(message: &'static str) -> Self {
        Self(message)
    }
}

impl std::fmt::Display for AdvisoryLockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for AdvisoryLockError {}

pub struct AdvisoryLock {
    connection: PgConnection,
    key: i64,
}

pub fn advisory_lock_key(deployment: &str) -> i64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in deployment.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash as i64
}

pub async fn acquire_advisory_lock(
    url: &str,
    key: i64,
    acquisition_timeout: std::time::Duration,
) -> Result<AdvisoryLock, AdvisoryLockError> {
    let mut connection = tokio::time::timeout(acquisition_timeout, PgConnection::connect(url))
        .await
        .map_err(|_| AdvisoryLockError::new("advisory lock acquisition timed out"))?
        .map_err(|_| AdvisoryLockError::new("advisory lock connection failed"))?;
    let acquired = tokio::time::timeout(
        acquisition_timeout,
        sqlx::query_scalar::<_, bool>("SELECT pg_try_advisory_lock($1)")
            .bind(key)
            .fetch_one(&mut connection),
    )
    .await
    .map_err(|_| AdvisoryLockError::new("advisory lock acquisition timed out"))?
    .map_err(|_| AdvisoryLockError::new("advisory lock acquisition failed"))?;
    if !acquired {
        return Err(AdvisoryLockError::new(
            "advisory lock is held by another process",
        ));
    }
    Ok(AdvisoryLock { connection, key })
}

impl AdvisoryLock {
    pub async fn is_held(&mut self) -> Result<bool, AdvisoryLockError> {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (
                 SELECT 1 FROM pg_locks
                 WHERE locktype = 'advisory' AND pid = pg_backend_pid()
                   AND ((classid::bigint << 32) | objid::bigint) = $1
                 )",
            )
            .bind(self.key)
            .fetch_one(&mut self.connection),
        )
        .await
        .map_err(|_| AdvisoryLockError::new("advisory lock probe timed out"))?
        .map_err(|_| AdvisoryLockError::new("advisory lock probe failed"))
    }

    pub async fn release(mut self) {
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            sqlx::query("SELECT pg_advisory_unlock($1)")
                .bind(self.key)
                .execute(&mut self.connection),
        )
        .await;
        let _ = self.connection.close().await;
    }
}
