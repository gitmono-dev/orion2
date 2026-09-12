//! Deterministic test harness and generators for PT-01.
//!
//! This crate does not implement domain schema, production adapters, or
//! real workers/VMs. Later cards add fake worker and fake VM modules here.

#![deny(unsafe_code)]

pub mod fake_worker;
pub mod harness;

pub use fake_worker::{FakeWorker, FakeWorkerEvent, VirtualClock};
pub use harness::{
    GeneratedContracts, Generator, InfraError, InfraSession, ScratchObject, Seed, seed_mix,
};
