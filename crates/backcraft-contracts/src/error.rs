//! Domain error taxonomy shared by every contract.

use crate::{LimitReport, Refusal};
use thiserror::Error;

/// Domain error taxonomy per F02. Transport failures stay distinct from
/// economic outcomes; unknown values must surface as errors, never as zero.
#[derive(Debug, Error)]
pub enum LabError {
    #[error("INVALID_CONFIG: {0}")]
    InvalidConfig(String),
    #[error("INSUFFICIENT_WARMUP: {0}")]
    InsufficientWarmup(String),
    #[error("DATA_GAP: {0}")]
    DataGap(String),
    #[error("INPUT_HASH_MISMATCH: {0}")]
    InputHashMismatch(String),
    #[error("BLOCKED_EVIDENCE: {0}")]
    BlockedEvidence(String),
    #[error("NETWORK_UNAVAILABLE: {0}")]
    NetworkUnavailable(String),
    #[error("RATE_LIMITED: {0}")]
    RateLimited(String),
    #[error("TEMPORARILY_BLOCKED: {0}")]
    TemporarilyBlocked(String),
    #[error("CAPACITY_EXCEEDED: {0}")]
    CapacityExceeded(String),
    #[error("CONFLICT: {0}")]
    Conflict(String),
    #[error("DATA_CORRUPT: {0}")]
    DataCorrupt(String),
    #[error("RESOURCE_LIMIT: {0}")]
    ResourceLimit(String),
    /// Persistent-storage pressure with a stable sub-reason in the payload
    /// (`DB_STORAGE_PRESSURE` / `WAL_STORAGE_PRESSURE`); remediable only by
    /// explicit maintenance, never by automatic destructive cleanup.
    #[error("STORAGE_PRESSURE: {0}")]
    StoragePressure(String),
    #[error("RESOURCE_LIMIT: {0}")]
    RequestLimit(Box<LimitReport>),
    #[error("CANCELLED: {0}")]
    Cancelled(String),
    #[error("UNVERIFIED_MARKET_RULES: {0}")]
    UnverifiedMarketRules(String),
    #[error("ACCOUNTING_INVARIANT_FAILURE: {0}")]
    AccountingInvariant(String),
    #[error("OUTCOME_UNKNOWN: {0}")]
    OutcomeUnknown(String),
    #[error("CONTRACT_PARSE: {0}")]
    ContractParse(String),
    /// Runtime/plumbing failure that is not one of the F02 domain errors.
    #[error("INTERNAL: {0}")]
    Internal(String),
    /// A refused command with a classified cause. It displays and is handled
    /// as the plain variant of its category; the cause is a field.
    #[error("{0}")]
    Refused(Box<Refusal>),
}

impl From<serde_json::Error> for LabError {
    fn from(error: serde_json::Error) -> Self {
        Self::ContractParse(error.to_string())
    }
}

impl From<rust_decimal::Error> for LabError {
    fn from(error: rust_decimal::Error) -> Self {
        Self::ContractParse(error.to_string())
    }
}
