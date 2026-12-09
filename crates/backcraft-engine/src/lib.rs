//! Strategy evaluation, simulated execution and accounting, policy compilation
//! and evaluation, evidence and regime gates, data-quality classification,
//! scheduling, and the automation core (venue port, protection and order
//! validation).
//!
//! Everything here is pure computation over frozen inputs. Nothing persists,
//! and nothing reaches an exchange except through the `VenueAdapter` port that
//! callers implement.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

pub mod automation;
pub mod engine;
pub mod evidence;
pub mod policy_compiler;
pub mod policy_engine;
pub mod quality;
pub mod regime;
pub mod scheduling;
pub mod strategy;
