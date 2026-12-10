//! Hermetic tests at the backcraft crate and CLI boundaries.

#[path = "e2e/harness.rs"]
mod harness;

#[path = "e2e/tier1_features.rs"]
mod tier1_features;

#[path = "e2e/tier2_boundaries.rs"]
mod tier2_boundaries;

#[path = "e2e/tier3_combinations.rs"]
mod tier3_combinations;

#[path = "e2e/tier4_scenarios.rs"]
mod tier4_scenarios;
