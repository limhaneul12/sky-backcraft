//! Public-data research with immutable inputs and simulated execution.

pub mod cli_endpoint;
pub mod control_services;
pub use backcraft_contracts as contracts;
pub mod identity;
pub mod ingest;
pub mod jobs;
mod log_target;
pub mod mcp;
pub mod oauth;
pub mod observability;
pub mod plan_preparation;
pub mod realtime;
pub mod realtime_events;
pub mod transport;
mod verification;
