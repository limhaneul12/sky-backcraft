//! Public-data research with immutable inputs and simulated execution.

pub mod cli_endpoint;
pub mod control_services;
pub use backcraft_contracts as contracts;
pub mod identity;
pub mod ingest;
pub mod jobs;
pub mod mcp;
pub mod oauth;
pub mod observability;
pub mod paper;
pub mod plan_preparation;
pub mod planning;
pub mod portfolio;
pub mod realtime;
pub mod realtime_events;
pub mod replay;
pub mod reporting;
pub mod research;
pub mod storage;
pub mod transport;
pub mod upbit;
mod verification;
