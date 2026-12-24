//! Typed research contracts for identities, data, experiments, ledgers and jobs.
//!
//! The single source of contract truth is these Rust types plus explicit
//! validating constructors. Ledger numbers are exact decimals serialized as
//! decimal strings; indicator parameters and statistical values use finite floats.

// A normal dependency the library does not use fails the build; test-only
// crates belong in [dev-dependencies]. Test targets are exempt because they
// also link every dev-dependency.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]

pub mod identity;
pub use identity::*;
pub mod dataset;
pub use dataset::*;
mod dataset_identity;
pub use dataset_identity::*;
pub mod policy;
pub use policy::*;
pub mod policy_api;
pub use policy_api::*;
pub mod policy_binding;
pub use policy_binding::*;
pub mod delete;
pub use delete::*;
pub mod policy_delete;
pub use policy_delete::*;
pub mod experiment;
pub use experiment::*;
pub mod ledger;
pub use ledger::*;
pub mod jobs;
pub use jobs::*;
mod artifact_api;
pub use artifact_api::*;
mod presentation;
pub use presentation::*;
mod metrics;
pub use metrics::*;
pub mod schedule;
pub use schedule::*;
pub mod sweep;
pub use sweep::*;
pub mod portfolio;
pub use portfolio::*;
pub mod portfolio_query;
pub use portfolio_query::*;
pub mod paper;
pub use paper::*;
pub mod automation;
pub use automation::*;
pub mod adoption_approval;
pub use adoption_approval::*;
pub mod capital_allocation;
pub use capital_allocation::*;
pub mod automation_review;
pub use automation_review::*;
pub mod live_status;
pub use live_status::*;
pub mod portfolio_overview;
pub use portfolio_overview::*;
pub mod session_chart;
pub use session_chart::*;
pub mod pnl_waveform;
pub use pnl_waveform::*;
pub mod regime;
pub use regime::*;
pub mod maintenance;
pub use maintenance::*;
pub mod research;
pub use research::*;
pub mod realtime;
pub use realtime::*;
pub mod debrief;
pub use debrief::*;
pub mod shadow;
pub use shadow::*;
pub mod market_recovery;
pub use market_recovery::*;
pub mod review;
pub use review::*;
pub mod decision;
pub use decision::*;
pub mod decision_analysis;
pub use decision_analysis::*;
pub mod decision_preparation;
pub use decision_preparation::*;
pub mod review_audit;
pub use review_audit::*;
pub mod counterfactual;
pub use counterfactual::*;
pub mod venue;
pub use venue::*;
pub mod microstructure;
pub use microstructure::*;
pub mod market_catalog;
pub use market_catalog::*;
mod limits;
pub use limits::*;
pub mod error_hint;
pub use error_hint::*;
pub mod envelope;
pub use envelope::*;
mod error;
pub use error::LabError;
mod primitives;
pub use primitives::{Asset, CandleInterval, MarketId, QuoteCurrency, UtcTimestamp, Venue};
mod decimal;
pub use decimal::{
    AssetQuantity, BasisPoints, PriceKrw, QuoteAmount, SignedAmount, Weight,
    decimal_from_json_number,
};
mod probe;
pub use probe::{CandleRecord, MarketDataOrigin, ProbeCount, ProbeReport};
