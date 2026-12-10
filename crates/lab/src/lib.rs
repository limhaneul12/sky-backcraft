//! Public-data research with immutable inputs and simulated execution.

pub mod cli_endpoint;
pub use backcraft_contracts as contracts;
pub mod identity;
pub mod mcp;
pub mod oauth;
pub mod observability;
pub mod realtime_events;
pub mod transport;
mod verification;
