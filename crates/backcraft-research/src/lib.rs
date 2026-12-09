//! Frozen-input research: plan resolution, research suites and their
//! counterfactuals, and portfolio simulation over the engine.
//!
//! Everything here is pure computation over frozen inputs. Loading inputs from
//! storage and persisting results belong to the runtime.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

pub mod planning;
pub mod portfolio;
pub mod research;
