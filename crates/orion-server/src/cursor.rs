use orion_contracts::{ErrorEnvelope, Result};
use orion_db::{Clock, IdGenerator, OrionDb};

pub(crate) async fn ensure_log_cursor<C: Clock, G: IdGenerator>(
    db: &OrionDb<C, G>,
    environment_id: &str,
    attempt_id: &str,
) -> Result<()> {
    match db.get_log_cursor(environment_id, attempt_id).await {
        Ok(_) => return Ok(()),
        Err(err) if err.code() != ErrorEnvelope::NOT_FOUND => return Err(err),
        Err(_) => {}
    }
    match db.init_log_cursor(environment_id, attempt_id).await {
        Ok(()) => Ok(()),
        Err(err) if err.code() == ErrorEnvelope::CONFLICT => Ok(()),
        Err(err) => Err(err),
    }
}
