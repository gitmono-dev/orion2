//! Deterministic test harness, fake worker, and fake VM adapter for PT-01.
//!
//! This crate does not implement domain schema or production adapters.

#![deny(unsafe_code)]

pub mod fake_vm;
pub mod fake_worker;
pub mod harness;

pub use fake_vm::{FakeVmAdapter, FakeVmId, FakeVmStatus};
pub use fake_worker::{FakeWorker, FakeWorkerEvent, VirtualClock};
pub use harness::{
    GeneratedContracts, Generator, InfraError, InfraSession, PostgresConnectUrl, S3Connect,
    ScratchObject, Seed, postgres_connect_url, s3_connect, seed_mix,
};
