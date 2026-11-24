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

const JANITOR_TICK_TIMEOUT: Duration = Duration::from_secs(2);
const JANITOR_BACKOFF_INITIAL: Duration = Duration::from_millis(100);
const JANITOR_BACKOFF_MAX: Duration = Duration::from_secs(5);

fn next_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(JANITOR_BACKOFF_MAX)
}

pub(crate) fn spawn(state: AppState) -> Janitor {
    Janitor {
        task: tokio::spawn(async move {
            let shutdown = state.shutdown().clone();
            let mut interval = tokio::time::interval(Duration::from_secs(1));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut backoff = JANITOR_BACKOFF_INITIAL;
            loop {
                tokio::select! {
                    _ = shutdown.cancelled() => break,
                    _ = interval.tick() => {
                        tokio::select! {
                            _ = shutdown.cancelled() => break,
                            result = tokio::time::timeout(JANITOR_TICK_TIMEOUT, tick(&state)) => {
                                match result {
                                    Ok(Ok(())) => backoff = JANITOR_BACKOFF_INITIAL,
                                    _ => {
                                        tokio::select! {
                                            _ = shutdown.cancelled() => break,
                                            _ = tokio::time::sleep(backoff) => {}
                                        }
                                        backoff = next_backoff(backoff);
                                    }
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
        if result.expired > 0 {
            state.notify_ci_outbox();
        }
        if !result.has_more {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{JANITOR_BACKOFF_INITIAL, JANITOR_BACKOFF_MAX, next_backoff};

    #[test]
    fn prd57_backoff_is_bounded() {
        let mut observed = Vec::new();
        let mut current = JANITOR_BACKOFF_INITIAL;
        for _ in 0..8 {
            observed.push(current);
            current = next_backoff(current);
        }
        assert_eq!(
            observed,
            [
                std::time::Duration::from_millis(100),
                std::time::Duration::from_millis(200),
                std::time::Duration::from_millis(400),
                std::time::Duration::from_millis(800),
                std::time::Duration::from_millis(1600),
                std::time::Duration::from_millis(3200),
                JANITOR_BACKOFF_MAX,
                JANITOR_BACKOFF_MAX,
            ]
        );
    }
}
