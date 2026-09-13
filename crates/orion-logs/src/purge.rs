//! Delete committed chunk objects and the manifest. Does not delete the DB cursor.

use orion_contracts::error::{ErrorEnvelope, Result};
use orion_contracts::ids::validate_id;
use orion_contracts::{LogManifestObjectKey, LogObjectKey};
use orion_db::{Clock, IdGenerator};

use crate::LogService;
use crate::store::ObjectStore;

impl<C: Clock, G: IdGenerator, S: ObjectStore> LogService<C, G, S> {
    pub async fn purge_logs(&self, environment_id: &str, attempt_id: &str) -> Result<()> {
        validate_id("environment_id", environment_id)?;
        validate_id("attempt_id", attempt_id)?;
        let cursor = self.db.get_log_cursor(environment_id, attempt_id).await?;
        let committed = u64::try_from(cursor.latest_committed_sequence).map_err(|_| {
            ErrorEnvelope::new(
                ErrorEnvelope::INVALID_REQUEST,
                "committed sequence does not fit the log integer range",
            )
        })?;
        let mut sequence = 1_u64;
        while sequence <= committed {
            let key = LogObjectKey {
                environment_id: environment_id.to_owned(),
                attempt_id: attempt_id.to_owned(),
                sequence,
            }
            .to_key();
            self.store.delete(&key).await?;
            sequence = sequence.saturating_add(1);
        }
        let manifest = LogManifestObjectKey {
            environment_id: environment_id.to_owned(),
            attempt_id: attempt_id.to_owned(),
        }
        .to_key();
        self.store.delete(&manifest).await?;
        Ok(())
    }
}
