//! Frozen-input research: plan resolution, research suites and their
//! counterfactuals, and portfolio simulation over the engine.
//!
//! Everything here is pure computation over frozen inputs. Loading inputs from
//! storage and persisting results belong to the runtime.

pub mod planning;
pub mod portfolio;
pub mod research;
