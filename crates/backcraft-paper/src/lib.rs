//! Paper trading: per-market sessions that drive the engine over confirmed
//! public candles, their continuation checkpoints, shadow comparison and
//! session verification.
//!
//! Everything here is computation over observations the caller supplies.
//! Feeds, persistence and scheduling belong to the runtime and storage.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

pub mod paper;
