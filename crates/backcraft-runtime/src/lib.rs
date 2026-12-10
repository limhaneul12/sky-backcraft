//! The runtime: the job runner and its coordinator, automation sessions, the
//! exchange control services, the public realtime feed, plan preparation and
//! collection.
//!
//! It owns no SQLite connection: every durable read and write goes through the
//! storage owner's handle. The binary composes it with its transports.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

use backcraft_contracts as contracts;

pub mod control_services;
pub mod ingest;
pub mod jobs;
mod log_target;
pub mod plan_preparation;
pub mod realtime;

/// User agent of the Upbit public clients the runtime's tests build.
#[cfg(test)]
const TEST_UPBIT_USER_AGENT: &str = "spot-lab/0.1.0";
