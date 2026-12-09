//! The SQLite owner, the schema migrations and every store: runs, datasets,
//! plans, jobs, policies, research, paper sessions, automation sessions,
//! trading and live-order control state, maintenance and hard delete.
//!
//! `storage::owner::DatabaseOwner` is the only runtime writer: it owns the one
//! connection on its own thread and serializes every command through it.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

pub mod storage;
