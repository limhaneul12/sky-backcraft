//! Strategy evaluation, simulated execution and accounting, policy compilation
//! and evaluation, evidence and regime gates, data-quality classification,
//! scheduling, and the automation core (venue port, protection and order
//! validation).
//!
//! Everything here is pure computation over frozen inputs. Nothing persists,
//! and nothing reaches an exchange except through the `VenueAdapter` port that
//! callers implement.

pub mod automation;
pub mod engine;
pub mod evidence;
pub mod policy_compiler;
pub mod policy_engine;
pub mod quality;
pub mod regime;
pub mod scheduling;
pub mod strategy;
