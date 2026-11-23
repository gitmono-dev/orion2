use std::time::Duration;

use async_trait::async_trait;
use orion_contracts::ids::validate_target;
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::config::{ExecutorKind, WorkerConfig};
use crate::coordinator::TargetStatusUpdate;
use crate::executor::{
    BuildExecutor, ExecError, ExecutionEvent, ExecutionOutcome, ExecutionRequest,
};
use crate::libra::CancellationToken;

/// Configuration for deterministic [`FakeBuck2Executor`] output generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeBuck2Config {
    /// Deterministic delay between emitted events for each target.
    pub step_delay: Duration,
    /// Number of non-empty log chunks emitted per target (`>= 1`).
    pub chunks_per_target: usize,
    /// Optional target suffix (default `Some(":fail")`) that deterministically marks a target as
    /// `"failed"` and exits with code `1`.
    pub fail_target_suffix: Option<String>,
}

impl Default for FakeBuck2Config {
    fn default() -> Self {
        Self {
            step_delay: Duration::from_millis(5),
            chunks_per_target: 2,
            fail_target_suffix: Some(":fail".to_owned()),
        }
    }
}

/// Deterministic fake build executor for control-plane/SSE/coordinator testing (`WK-08`).
///
/// Can ONLY be constructed when `ORION_WORKER_EXECUTOR=fake` (`ExecutorKind::Fake`) is explicitly
/// requested — silent downgrade from `ExecutorKind::Buck2` is forbidden at construction time.
#[derive(Debug, Clone)]
pub struct FakeBuck2Executor {
    config: FakeBuck2Config,
}

impl FakeBuck2Executor {
    /// Constructs a [`FakeBuck2Executor`] ONLY when `kind == ExecutorKind::Fake`.
    pub fn from_executor_kind(
        kind: ExecutorKind,
        config: FakeBuck2Config,
    ) -> Result<Self, ExecError> {
        if kind != ExecutorKind::Fake {
            return Err(ExecError::InvalidRequest {
                reason: format!(
                    "FakeBuck2Executor requires explicit ORION_WORKER_EXECUTOR=fake (refusing silent fallback for '{}')",
                    kind.as_str()
                ),
            });
        }
        if config.chunks_per_target == 0 {
            return Err(ExecError::InvalidRequest {
                reason: "FakeBuck2Config::chunks_per_target must be >= 1".to_owned(),
            });
        }
        Ok(Self { config })
    }

    /// Constructs a [`FakeBuck2Executor`] from [`WorkerConfig`], rejecting non-`fake` configs.
    pub fn from_worker_config(
        worker_config: &WorkerConfig,
        config: FakeBuck2Config,
    ) -> Result<Self, ExecError> {
        Self::from_executor_kind(worker_config.executor, config)
    }
}

#[async_trait]
impl BuildExecutor for FakeBuck2Executor {
    async fn execute(
        &self,
        request: ExecutionRequest,
        event_tx: mpsc::Sender<ExecutionEvent>,
        cancel: CancellationToken,
    ) -> Result<ExecutionOutcome, ExecError> {
        if request.targets.is_empty() {
            return Err(ExecError::InvalidRequest {
                reason: "execution request must specify at least one target".to_owned(),
            });
        }
        for target in &request.targets {
            validate_target(target).map_err(|err| ExecError::InvalidRequest {
                reason: format!("invalid target '{target}': {err}"),
            })?;
        }
        if request.timeout.is_zero() {
            return Ok(ExecutionOutcome {
                success: false,
                exit_code: None,
                cancelled: true,
                timed_out: true,
            });
        }

        let deadline = Instant::now() + request.timeout;
        if cancel.is_cancelled() {
            return Ok(ExecutionOutcome {
                success: false,
                exit_code: None,
                cancelled: true,
                timed_out: false,
            });
        }

        let mut any_failed = false;

        for (target_idx, target) in request.targets.iter().enumerate() {
            let (pkg, name) = split_target_label(target);
            let identifier = format!("fake-action-{target_idx}");

            let running = TargetStatusUpdate {
                target_path: target.clone(),
                target_package: pkg.clone(),
                target_name: name.clone(),
                target_configuration: "fake-linux-x86_64".to_owned(),
                category: "build".to_owned(),
                identifier: identifier.clone(),
                action: "compile".to_owned(),
                status: "running".to_owned(),
            };
            if let Some(outcome) = send_event_or_abort(
                &event_tx,
                ExecutionEvent::TargetProgress(running),
                &cancel,
                deadline,
            )
            .await
            {
                return Ok(outcome);
            }

            let target_fails = self
                .config
                .fail_target_suffix
                .as_deref()
                .is_some_and(|suffix| !suffix.is_empty() && target.ends_with(suffix));

            for chunk_idx in 1..=self.config.chunks_per_target {
                if !self.config.step_delay.is_zero()
                    && let Some(outcome) =
                        sleep_or_abort(self.config.step_delay, &cancel, deadline).await
                {
                    return Ok(outcome);
                }

                let line = if target_fails && chunk_idx == self.config.chunks_per_target {
                    format!(
                        "[fake-buck2] attempt={} target={} step={}/{} FAILED\n",
                        request.attempt_id, target, chunk_idx, self.config.chunks_per_target
                    )
                } else {
                    format!(
                        "[fake-buck2] attempt={} target={} step={}/{} ok\n",
                        request.attempt_id, target, chunk_idx, self.config.chunks_per_target
                    )
                };
                if let Some(outcome) = send_event_or_abort(
                    &event_tx,
                    ExecutionEvent::OutputChunk(line),
                    &cancel,
                    deadline,
                )
                .await
                {
                    return Ok(outcome);
                }
            }

            let final_status = if target_fails {
                any_failed = true;
                "failed"
            } else {
                "success"
            };
            let terminal = TargetStatusUpdate {
                target_path: target.clone(),
                target_package: pkg,
                target_name: name,
                target_configuration: "fake-linux-x86_64".to_owned(),
                category: "build".to_owned(),
                identifier,
                action: "compile".to_owned(),
                status: final_status.to_owned(),
            };
            if let Some(outcome) = send_event_or_abort(
                &event_tx,
                ExecutionEvent::TargetProgress(terminal),
                &cancel,
                deadline,
            )
            .await
            {
                return Ok(outcome);
            }
        }

        if any_failed {
            Ok(ExecutionOutcome {
                success: false,
                exit_code: Some(1),
                cancelled: false,
                timed_out: false,
            })
        } else {
            Ok(ExecutionOutcome {
                success: true,
                exit_code: Some(0),
                cancelled: false,
                timed_out: false,
            })
        }
    }
}

async fn sleep_or_abort(
    dur: Duration,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Option<ExecutionOutcome> {
    if cancel.is_cancelled() {
        return Some(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: false,
        });
    }
    if Instant::now() >= deadline {
        return Some(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: true,
        });
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Some(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: false,
        }),
        _ = tokio::time::sleep_until(deadline) => Some(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: true,
        }),
        _ = tokio::time::sleep(dur) => None,
    }
}

async fn send_event_or_abort(
    event_tx: &mpsc::Sender<ExecutionEvent>,
    event: ExecutionEvent,
    cancel: &CancellationToken,
    deadline: Instant,
) -> Option<ExecutionOutcome> {
    if cancel.is_cancelled() {
        return Some(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: false,
        });
    }
    if Instant::now() >= deadline {
        return Some(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: true,
        });
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Some(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: false,
        }),
        _ = tokio::time::sleep_until(deadline) => Some(ExecutionOutcome {
            success: false,
            exit_code: None,
            cancelled: true,
            timed_out: true,
        }),
        res = event_tx.send(event) => {
            if res.is_err() {
                Some(ExecutionOutcome {
                    success: false,
                    exit_code: None,
                    cancelled: true,
                    timed_out: false,
                })
            } else {
                None
            }
        }
    }
}

fn split_target_label(target: &str) -> (String, String) {
    let stripped = target.trim_start_matches("//");
    if let Some((pkg, name)) = stripped.split_once(':') {
        let pkg_out = if pkg.is_empty() { "root" } else { pkg };
        let name_out = if name.is_empty() { "default" } else { name };
        (pkg_out.to_owned(), name_out.to_owned())
    } else {
        let pkg_out = if stripped.is_empty() {
            "root"
        } else {
            stripped
        };
        (pkg_out.to_owned(), "default".to_owned())
    }
}
