use sqlx::PgPool;
use sqlx::migrate::MigrateError;

/// Apply forward-only SQL migrations embedded from `./migrations`.
///
/// This crate currently embeds `0001_schema_v1.sql` and
/// `0002_forward_worker_protocol.sql`. Queries stay on runtime
/// `sqlx::query` / `query_as`; compile-time query macros are forbidden.
pub async fn migrate(pool: &PgPool) -> Result<(), MigrateError> {
    sqlx::migrate!("./migrations").run(pool).await
}
