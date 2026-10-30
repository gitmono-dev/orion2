use std::time::Duration;

use orion_contracts::ErrorEnvelope;
use orion_db::{Clock, EXPIRE_LEASES_LIMIT_DEFAULT, ExpireLeasesQuery, SystemClock};

use crate::AppState;

pub(crate) struct Janitor {
    pub(crate) task: tokio::task::JoinHandle<()>,
}

impl Drop for Janitor {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn spawn(state: AppState) -> Janitor {
    Janitor {
        task: tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                interval.tick().await;
                if tick(&state).await.is_err() {
                    return;
                }
            }
        }),
    }
}

pub async fn tick(state: &AppState) -> Result<(), ErrorEnvelope> {
    loop {
        let result = state
            .db()
            .expire_leases(
                SystemClock.now(),
                ExpireLeasesQuery {
                    limit: Some(EXPIRE_LEASES_LIMIT_DEFAULT),
                },
            )
            .await?;
        if !result.has_more {
            return Ok(());
        }
    }
}
