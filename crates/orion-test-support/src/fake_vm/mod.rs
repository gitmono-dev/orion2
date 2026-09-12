//! Deterministic fake VM lifecycle adapter.
//!
//! No QEMU, KVM, or host processes are started.

use std::collections::BTreeMap;

use crate::fake_worker::VirtualClock;

/// Fake VM identity derived from a generator seed and environment.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FakeVmId(pub String);

/// Lifecycle states visible to later scheduler tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeVmStatus {
    Running,
    Replacing,
    ShuttingDown,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    environment_id: String,
    name: String,
    status: FakeVmStatus,
    shutdown_deadline_ms: Option<u64>,
}

/// In-memory VM adapter with injectable replace/shutdown failures.
#[derive(Debug, Clone)]
pub struct FakeVmAdapter {
    seed: u64,
    next: u32,
    by_id: BTreeMap<FakeVmId, Record>,
    by_name: BTreeMap<(String, String), FakeVmId>,
    fail_next_replace: bool,
    fail_next_shutdown: bool,
    shutdown_timeout_ms: u64,
}

impl FakeVmAdapter {
    pub fn new(seed: u64) -> Self {
        Self {
            seed,
            next: 1,
            by_id: BTreeMap::new(),
            by_name: BTreeMap::new(),
            fail_next_replace: false,
            fail_next_shutdown: false,
            shutdown_timeout_ms: 1_000,
        }
    }

    pub fn outstanding(&self) -> usize {
        self.by_id.len()
    }

    pub fn inject_replace_failure(&mut self) {
        self.fail_next_replace = true;
    }

    pub fn inject_shutdown_failure(&mut self) {
        self.fail_next_shutdown = true;
    }

    pub fn create(&mut self, environment_id: &str, name: &str) -> FakeVmId {
        let key = (environment_id.to_owned(), name.to_owned());
        if let Some(existing) = self.by_name.get(&key) {
            return existing.clone();
        }
        let id = FakeVmId(format!("vm-{:08x}-{:04}", self.seed, self.next));
        self.next += 1;
        self.by_name.insert(key, id.clone());
        self.by_id.insert(
            id.clone(),
            Record {
                environment_id: environment_id.to_owned(),
                name: name.to_owned(),
                status: FakeVmStatus::Running,
                shutdown_deadline_ms: None,
            },
        );
        id
    }

    pub fn status(&self, id: &FakeVmId) -> Option<FakeVmStatus> {
        self.by_id.get(id).map(|record| record.status)
    }

    pub fn observe(&mut self, clock: VirtualClock) {
        for record in self.by_id.values_mut() {
            if record.status == FakeVmStatus::ShuttingDown
                && record
                    .shutdown_deadline_ms
                    .is_some_and(|deadline| clock.now() >= deadline)
            {
                record.status = FakeVmStatus::Failed;
            }
        }
    }

    pub fn replace(&mut self, id: &FakeVmId) -> Result<(), String> {
        let Some(record) = self.by_id.get_mut(id) else {
            return Err("unknown vm".to_owned());
        };
        if self.fail_next_replace {
            self.fail_next_replace = false;
            record.status = FakeVmStatus::Failed;
            return Err("replace failed".to_owned());
        }
        record.status = FakeVmStatus::Replacing;
        record.status = FakeVmStatus::Running;
        Ok(())
    }

    pub fn shutdown(&mut self, id: &FakeVmId, clock: VirtualClock) -> Result<(), String> {
        let Some(record) = self.by_id.get_mut(id) else {
            return Err("unknown vm".to_owned());
        };
        if self.fail_next_shutdown {
            self.fail_next_shutdown = false;
            record.status = FakeVmStatus::Failed;
            return Err("shutdown failed".to_owned());
        }
        record.status = FakeVmStatus::ShuttingDown;
        record.shutdown_deadline_ms = Some(clock.now().saturating_add(self.shutdown_timeout_ms));
        Ok(())
    }

    pub fn complete_shutdown(&mut self, id: &FakeVmId, clock: VirtualClock) -> Result<(), String> {
        self.observe(clock);
        let Some(record) = self.by_id.get_mut(id) else {
            return Err("unknown vm".to_owned());
        };
        if record.status == FakeVmStatus::Failed {
            return Err("shutdown timed out".to_owned());
        }
        if record.status != FakeVmStatus::ShuttingDown {
            return Err("shutdown is not in progress".to_owned());
        }
        record.status = FakeVmStatus::Stopped;
        record.shutdown_deadline_ms = None;
        Ok(())
    }

    pub fn cleanup(&mut self, id: &FakeVmId) -> Result<(), String> {
        let Some(record) = self.by_id.remove(id) else {
            return Err("unknown vm".to_owned());
        };
        self.by_name.remove(&(record.environment_id, record.name));
        Ok(())
    }
}
