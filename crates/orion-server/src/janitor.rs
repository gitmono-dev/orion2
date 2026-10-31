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

impl Janitor {
    pub(crate) async fn stop(mut self) {
        if self.task.is_finished() {
            return;
        }
        self.task.abort();
        let _ = (&mut self.task).await;
    }
}

pub(crate) fn spawn(state: AppState) -> Janitor {
    Janitor {
        task: tokio::spawn(async move {
            let shutdown = state.shutdown().clone();
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = interval.tick() => {
                        tokio::select! {
                            _ = shutdown.cancelled() => break,
                            result = tick(&state) => {
                                if result.is_err() {
                                    break;
                                }
                            }
                        }
                    }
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
