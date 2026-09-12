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
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Lease {
    task_id: String,
    attempt_id: String,
}

/// In-memory worker that consumes frozen WS/JWT types.
#[derive(Debug, Clone)]
pub struct FakeWorker {
    worker_id: String,
    environment_id: String,
    connected: bool,
    registered: bool,
    last_heartbeat_ms: u64,
    heartbeat_timeout_ms: u64,
    assignment: Option<Lease>,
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
            registered: false,
            last_heartbeat_ms: clock.now(),
            heartbeat_timeout_ms: 1_000,
            assignment: None,
            events: Vec::new(),
        }
    }

    pub fn events(&self) -> &[FakeWorkerEvent] {
        &self.events
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn observe(&mut self, clock: VirtualClock) {
        if self.connected
            && clock.now().saturating_sub(self.last_heartbeat_ms) >= self.heartbeat_timeout_ms
        {
            self.connected = false;
            self.registered = false;
            self.assignment = None;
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
                self.registered = true;
                self.connected = true;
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
        self.connected = false;
        self.registered = false;
        self.assignment = None;
        self.events.push(FakeWorkerEvent::Disconnected);
    }

    pub fn reconnect(&mut self, clock: VirtualClock) {
        self.connected = true;
        self.last_heartbeat_ms = clock.now();
        self.events.push(FakeWorkerEvent::Reconnected);
    }

    pub fn heartbeat(&mut self, clock: VirtualClock, message: &WsMessage) -> Result<()> {
        self.observe(clock);
        if !self.connected || !self.registered {
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "worker is not registered",
            ));
        }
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
        if !self.connected || !self.registered {
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "worker is not registered",
            ));
        }
        message.validate()?;
        match message {
            WsMessage::Task {
                worker_id,
                environment_id,
                task_id,
                attempt_id,
                ..
            } if worker_id == &self.worker_id && environment_id == &self.environment_id => {
                self.assignment = Some(Lease {
                    task_id: task_id.clone(),
                    attempt_id: attempt_id.clone(),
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

    pub fn complete(&mut self, message: &WsMessage) -> Result<()> {
        if !self.connected || !self.registered {
            self.events.push(FakeWorkerEvent::StaleCompletionRejected);
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                "completion is stale",
            ));
        }
        message.validate()?;
        match message {
            WsMessage::Complete {
                worker_id,
                task_id,
                attempt_id,
                ..
            } => {
                let Some(lease) = &self.assignment else {
                    self.events.push(FakeWorkerEvent::StaleCompletionRejected);
                    return Err(orion_contracts::ErrorEnvelope::new(
                        orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                        "completion is stale",
                    ));
                };
                if worker_id != &self.worker_id
                    || task_id != &lease.task_id
                    || attempt_id != &lease.attempt_id
                {
                    self.events.push(FakeWorkerEvent::StaleCompletionRejected);
                    return Err(orion_contracts::ErrorEnvelope::new(
                        orion_contracts::ErrorEnvelope::INVALID_REQUEST,
                        "completion is stale",
                    ));
                }
                self.assignment = None;
                Ok(())
            }
            _ => Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::UNKNOWN_TYPE,
                "expected complete",
            )),
        }
    }
}
