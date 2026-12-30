use orion_contracts::{
    LogObjectKey, ORION_V1_NAMESPACE, ORION_V1_SCHEMA_VERSION, TaskCreateRequest, WsMessage,
};

/// Stable mix used instead of `DefaultHasher`, which is not rustc-stable.
pub fn seed_mix(seed: u64, label: &str) -> u64 {
    let mut hash = seed ^ 0x9E37_79B9_7F4A_7C15;
    for byte in label.as_bytes() {
        hash = hash.wrapping_mul(0x0100_0000_01B3) ^ u64::from(*byte);
    }
    hash
}

/// Generator seed. The same value always yields the same IDs and payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seed(pub u64);

impl Seed {
    pub fn mix(self, label: &str) -> u64 {
        seed_mix(self.0, label)
    }
}

/// Deterministic contract and scratch-object generator.
#[derive(Debug, Clone, Copy)]
pub struct Generator {
    seed: Seed,
}

/// Payloads that must pass `orion-contracts` validators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedContracts {
    pub run_id: String,
    pub correlation_id: String,
    pub task_request: TaskCreateRequest,
    pub ws_register: WsMessage,
    pub log_key: LogObjectKey,
}

impl Generator {
    pub fn new(seed: u64) -> Self {
        Self { seed: Seed(seed) }
    }

    pub fn seed(self) -> Seed {
        self.seed
    }

    /// Compose- and S3-safe RUN_ID derived from the seed and a caller label.
    pub fn run_id(self, label: &str) -> String {
        format!("s{:016x}", self.seed.mix(label))
    }

    pub fn correlation_id(self, run_id: &str) -> String {
        format!("c{:016x}", self.seed.mix(run_id))
    }

    /// Object key under the RUN_ID prefix: `run/<run_id>/harness/<name>`.
    pub fn scratch_object_key(self, run_id: &str, name: &str) -> String {
        format!("run/{run_id}/harness/{name}")
    }

    fn token(self, run_id: &str, kind: &str) -> String {
        format!("{kind}{:08x}", self.seed.mix(run_id) as u32)
    }

    pub fn contracts(self, run_id: &str) -> GeneratedContracts {
        let correlation_id = self.correlation_id(run_id);
        let environment_id = self.token(run_id, "env");
        let task_request = TaskCreateRequest {
            operation: Default::default(),
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            environment_id: environment_id.clone(),
            targets: vec![format!("//app:{}", self.token(run_id, "tgt"))],
            source: None,
        };
        let ws_register = WsMessage::Register {
            namespace: ORION_V1_NAMESPACE.to_owned(),
            version: ORION_V1_SCHEMA_VERSION,
            worker_id: self.token(run_id, "wrk"),
            hostname: self.token(run_id, "host"),
            environment_id: environment_id.clone(),
        };
        let log_key = LogObjectKey {
            environment_id,
            attempt_id: self.token(run_id, "att"),
            sequence: 1,
        };
        GeneratedContracts {
            run_id: run_id.to_owned(),
            correlation_id,
            task_request,
            ws_register,
            log_key,
        }
    }
}

impl GeneratedContracts {
    pub fn validate(&self) -> orion_contracts::Result<()> {
        self.task_request.validate()?;
        self.ws_register.validate()?;
        let parsed = LogObjectKey::parse(&self.log_key.to_key())?;
        if parsed != self.log_key {
            return Err(orion_contracts::ErrorEnvelope::new(
                orion_contracts::ErrorEnvelope::ILLEGAL_OBJECT_KEY,
                "generated log object key did not roundtrip",
            ));
        }
        Ok(())
    }
}
