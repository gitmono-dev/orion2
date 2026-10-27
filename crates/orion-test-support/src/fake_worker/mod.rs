//! Deterministic fake worker for `orion.v1` WebSocket contract semantics.
//!
//! This is not a production authorization or lease implementation.

use orion_contracts::{JwtClaims, JwtPolicy, Result, WsMessage};

/// Millisecond virtual clock. Tests advance it explicitly; there is no wall clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtualClock {
    now_ms: u64,
}

impl VirtualClock {
    pub const fn new(now_ms: u64) -> Self {
        Self { now_ms }
    }

    pub fn now(self) -> u64 {
        self.now_ms
    }

    pub fn advance(&mut self, ms: u64) {
        self.now_ms = self.now_ms.saturating_add(ms);
    }
}

/// Observable fake-worker outcomes. Production servers must not treat these as evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeWorkerEvent {
    Registered,
    AuthRejected { reason: String },
    Disconnected,
    Reconnected,
    TimedOut,
    ForeignAssignmentRejected,
    StaleCompletionRejected,
    OrderRejected { expected: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Lease {
    task_id: String,
    attempt_id: String,
    lease_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    NeedRegister,
    Idle,
    AwaitingAck(Lease),
    InProgress {
        lease: Lease,
        last_output: Option<u64>,
    },
}

/// In-memory worker that consumes frozen WS/JWT types.
#[derive(Debug, Clone)]
pub struct FakeWorker {
    worker_id: String,
    environment_id: String,
    connected: bool,
    last_heartbeat_ms: u64,
    heartbeat_timeout_ms: u64,
    phase: Phase,
    events: Vec<FakeWorkerEvent>,
}

impl FakeWorker {
    pub fn new(
        worker_id: impl Into<String>,
        environment_id: impl Into<String>,
        clock: VirtualClock,
    ) -> Self {
        Self {
            worker_id: worker_id.into(),
            environment_id: environment_id.into(),
            connected: true,
            last_heartbeat_ms: clock.now(),
            heartbeat_timeout_ms: 1_000,
            phase: Phase::NeedRegister,
            events: Vec::new(),
        }
    }

    pub fn events(&self) -> &[FakeWorkerEvent] {
        &self.events
    }

    pub fn is_registered(&self) -> bool {
        !matches!(self.phase, Phase::NeedRegister) && self.connected
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    fn reset_session(&mut self) {
        self.connected = false;
        self.phase = Phase::NeedRegister;
    }

    pub fn observe(&mut self, clock: VirtualClock) {
        if self.connected
            && clock.now().saturating_sub(self.last_heartbeat_ms) >= self.heartbeat_timeout_ms
        {
            self.reset_session();
            self.events.push(FakeWorkerEvent::TimedOut);
        }
    }

    pub fn register(
        &mut self,
        message: &WsMessage,
        claims: &JwtClaims,
        now: i64,
        policy: &JwtPolicy,
    ) -> Result<()> {
        if let Err(err) = claims.validate(now, policy) {
            self.events.push(FakeWorkerEvent::AuthRejected {
                reason: err.to_string(),
            });
            return Err(err);
        }
        message.validate()?;
        match message {
            WsMessage::Register {
                worker_id,
                environment_id,
                ..
            } if worker_id == &self.worker_id && environment_id == &self.environment_id => {
                if claims.environment_id != self.environment_id {
                    self.events.push(FakeWorkerEvent::AuthRejected {
                        reason: "jwt environment_id does not match worker".to_owned(),
                    });
                    return Err(orion_contracts::ErrorEnvelope::new(
                        orion_contracts::ErrorEnvelope::INVALID_JWT,
                        "jwt environment_id does not match worker",
                    ));
                }
                self.connected = true;
                self.phase = Phase::Idle;
                self.events.push(FakeWorkerEvent::Registered);
                Ok(())
            }
            WsMessage::Register { .. } => {
                self.events.push(FakeWorkerEvent::AuthRejected {
                    reason: "register worker_id or environment_id mismatch".to_owned(),
                });
                Err(orion_contracts::ErrorEnvelope::new(
                    orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                    "register worker_id or environment_id mismatch",
                ))
            }
            _ => Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::UNKNOWN_TYPE,
                "expected register",
            )),
        }
    }

    pub fn disconnect(&mut self) {
        self.reset_session();
        self.events.push(FakeWorkerEvent::Disconnected);
    }

    pub fn reconnect(&mut self, clock: VirtualClock) {
        self.connected = true;
        self.last_heartbeat_ms = clock.now();
        self.phase = Phase::NeedRegister;
        self.events.push(FakeWorkerEvent::Reconnected);
    }

    pub fn heartbeat(&mut self, clock: VirtualClock, message: &WsMessage) -> Result<()> {
        self.observe(clock);
        self.require_registered()?;
        message.validate()?;
        match message {
            WsMessage::Heartbeat { worker_id, .. } if worker_id == &self.worker_id => {
                self.last_heartbeat_ms = clock.now();
                Ok(())
            }
            _ => Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "heartbeat worker_id mismatch",
            )),
        }
    }

    pub fn assign(&mut self, message: &WsMessage) -> Result<()> {
        self.require_registered()?;
        if !matches!(self.phase, Phase::Idle) {
            self.events.push(FakeWorkerEvent::OrderRejected {
                expected: "register then idle before task",
            });
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "task is out of order",
            ));
        }
        message.validate()?;
        match message {
            WsMessage::Task {
                worker_id,
                environment_id,
                task_id,
                attempt_id,
                lease_id,
                ..
            } if worker_id == &self.worker_id && environment_id == &self.environment_id => {
                self.phase = Phase::AwaitingAck(Lease {
                    task_id: task_id.clone(),
                    attempt_id: attempt_id.clone(),
                    lease_id: lease_id.clone(),
                });
                Ok(())
            }
            WsMessage::Task { .. } => {
                self.events.push(FakeWorkerEvent::ForeignAssignmentRejected);
                Err(orion_contracts::ErrorEnvelope::new(
                    orion_contracts::ErrorEnvelope::ENVIRONMENT_BOUNDARY,
                    "task is not assigned to this worker",
                ))
            }
            _ => Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::UNKNOWN_TYPE,
                "expected task",
            )),
        }
    }

    pub fn ack(&mut self, message: &WsMessage) -> Result<()> {
        self.require_registered()?;
        let Phase::AwaitingAck(lease) = &self.phase else {
            self.events.push(FakeWorkerEvent::OrderRejected {
                expected: "task before ack",
            });
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "ack is out of order",
            ));
        };
        message.validate()?;
        match message {
            WsMessage::Ack {
                worker_id,
                task_id,
                attempt_id,
                accepted: true,
                ..
            } if worker_id == &self.worker_id
                && task_id == &lease.task_id
                && attempt_id == &lease.attempt_id =>
            {
                self.phase = Phase::InProgress {
                    lease: lease.clone(),
                    last_output: None,
                };
                Ok(())
            }
            _ => Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "ack does not match the offered task",
            )),
        }
    }

    pub fn output(&mut self, message: &WsMessage) -> Result<()> {
        self.require_registered()?;
        let Phase::InProgress { lease, last_output } = &self.phase else {
            self.events.push(FakeWorkerEvent::OrderRejected {
                expected: "ack before output",
            });
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "output is out of order",
            ));
        };
        message.validate()?;
        match message {
            WsMessage::Output {
                worker_id,
                task_id,
                attempt_id,
                sequence,
                ..
            } if worker_id == &self.worker_id
                && task_id == &lease.task_id
                && attempt_id == &lease.attempt_id =>
            {
                let expected = last_output.map_or(1, |seq| seq + 1);
                if *sequence != expected {
                    self.events.push(FakeWorkerEvent::OrderRejected {
                        expected: "monotonic output sequence",
                    });
                    return Err(orion_contracts::ErrorEnvelope::new(
                        orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                        "output sequence is out of order",
                    ));
                }
                self.phase = Phase::InProgress {
                    lease: lease.clone(),
                    last_output: Some(*sequence),
                };
                Ok(())
            }
            _ => Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "output does not match the in-progress task",
            )),
        }
    }

    pub fn complete(&mut self, message: &WsMessage) -> Result<()> {
        if !self.connected || matches!(self.phase, Phase::NeedRegister) {
            self.events.push(FakeWorkerEvent::StaleCompletionRejected);
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "completion is stale",
            ));
        }
        let Phase::InProgress { lease, last_output } = &self.phase else {
            self.events.push(FakeWorkerEvent::OrderRejected {
                expected: "ack then output before complete",
            });
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "complete is out of order",
            ));
        };
        if last_output.is_none() {
            self.events.push(FakeWorkerEvent::OrderRejected {
                expected: "output before complete",
            });
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "complete is out of order",
            ));
        }
        message.validate()?;
        match message {
            WsMessage::Complete {
                worker_id,
                task_id,
                attempt_id,
                lease_id,
                ..
            } => {
                if worker_id != &self.worker_id
                    || task_id != &lease.task_id
                    || attempt_id != &lease.attempt_id
                    || lease_id != &lease.lease_id
                {
                    self.events.push(FakeWorkerEvent::StaleCompletionRejected);
                    return Err(orion_contracts::ErrorEnvelope::new(
                        orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                        "completion is stale",
                    ));
                }
                self.phase = Phase::Idle;
                Ok(())
            }
            _ => Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::UNKNOWN_TYPE,
                "expected complete",
            )),
        }
    }

    fn require_registered(&self) -> Result<()> {
        if !self.connected || matches!(self.phase, Phase::NeedRegister) {
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "worker is not registered",
            ));
        }
        Ok(())
    }
}
