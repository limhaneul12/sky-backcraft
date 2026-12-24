//! Typed request-size ceilings and actionable limit rejection details.

use super::{
    ExperimentSpec, HARD_MAX_MODEL_EVENTS, HARD_MAX_RUN_EVENTS, LabError, MAX_DATASET_ROWS,
    MAX_MODEL_EVENTS, MAX_RUN_EVENTS, ResolvedPlan,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::OnceLock;

pub const MAX_COLLECTION_EVALUATION_DAYS: u64 = 366;
const SECONDS_PER_DAY: u64 = 86_400;
pub const MAX_COLLECTION_EVALUATION_SECONDS: u64 = MAX_COLLECTION_EVALUATION_DAYS * SECONDS_PER_DAY;
pub const MIN_CONFIGURED_MODEL_EVENTS: u64 = MAX_MODEL_EVENTS as u64;
pub const MAX_CONFIGURED_MODEL_EVENTS: u64 = HARD_MAX_MODEL_EVENTS as u64;
pub const MIN_CONFIGURED_RUN_EVENTS: u64 = MAX_RUN_EVENTS as u64;
pub const MAX_CONFIGURED_RUN_EVENTS: u64 = HARD_MAX_RUN_EVENTS as u64;

static CONFIGURED_LIMITS: OnceLock<ActiveLimits> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LimitItem {
    CollectionEvaluationSeconds,
    CollectionRows,
    ModelEvents,
    RunEvents,
}

impl LimitItem {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CollectionEvaluationSeconds => "COLLECTION_EVALUATION_SECONDS",
            Self::CollectionRows => "COLLECTION_ROWS",
            Self::ModelEvents => "MODEL_EVENTS",
            Self::RunEvents => "RUN_EVENTS",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActiveLimits {
    pub collection_evaluation_days: u64,
    pub collection_evaluation_seconds: u64,
    pub collection_rows: u64,
    pub model_events: u64,
    pub run_events: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestSize {
    pub evaluation_days: Option<u64>,
    pub evaluation_seconds: Option<u64>,
    pub collection_rows: Option<u64>,
    pub model_count: Option<u64>,
    pub max_model_events: Option<u64>,
    pub run_events: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExceededLimit {
    pub item: LimitItem,
    pub requested: u64,
    pub allowed: u64,
    pub excess: u64,
    pub reduction_conditions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LimitReport {
    pub request_size: RequestSize,
    pub active_limits: ActiveLimits,
    pub exceeded: ExceededLimit,
}

impl LimitReport {
    #[must_use]
    pub fn exceeded(
        request_size: RequestSize,
        item: LimitItem,
        requested: u64,
        allowed: u64,
        reduction_conditions: &[&str],
    ) -> Self {
        Self {
            request_size,
            active_limits: active_limits(),
            exceeded: ExceededLimit {
                item,
                requested,
                allowed,
                excess: requested.saturating_sub(allowed),
                reduction_conditions: reduction_conditions
                    .iter()
                    .map(|condition| (*condition).to_owned())
                    .collect(),
            },
        }
    }
}

impl fmt::Display for LimitReport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} requested {}, allowed {}, excess {}; reduce by {}",
            self.exceeded.item.as_str(),
            self.exceeded.requested,
            self.exceeded.allowed,
            self.exceeded.excess,
            self.exceeded.reduction_conditions.join("; ")
        )
    }
}

#[must_use]
pub fn default_active_limits() -> ActiveLimits {
    ActiveLimits {
        collection_evaluation_days: MAX_COLLECTION_EVALUATION_DAYS,
        collection_evaluation_seconds: MAX_COLLECTION_EVALUATION_SECONDS,
        collection_rows: usize_limit(MAX_DATASET_ROWS),
        model_events: usize_limit(MAX_MODEL_EVENTS),
        run_events: usize_limit(MAX_RUN_EVENTS),
    }
}

/// Validate process-configured backtest event admission ceilings.
///
/// # Errors
/// Rejects values outside `[100_000, 1_000_000]` for `model_events`,
/// `[400_000, 1_000_000]` for `run_events`, or `run_events < model_events`.
pub fn validate_configured_event_limits(
    model_events: u64,
    run_events: u64,
) -> Result<(), LabError> {
    if !(MIN_CONFIGURED_MODEL_EVENTS..=MAX_CONFIGURED_MODEL_EVENTS).contains(&model_events) {
        return Err(LabError::InvalidConfig(format!(
            "max_model_events must be in {MIN_CONFIGURED_MODEL_EVENTS}..={MAX_CONFIGURED_MODEL_EVENTS}, got {model_events}"
        )));
    }
    if !(MIN_CONFIGURED_RUN_EVENTS..=MAX_CONFIGURED_RUN_EVENTS).contains(&run_events) {
        return Err(LabError::InvalidConfig(format!(
            "max_run_events must be in {MIN_CONFIGURED_RUN_EVENTS}..={MAX_CONFIGURED_RUN_EVENTS}, got {run_events}"
        )));
    }
    if run_events < model_events {
        return Err(LabError::InvalidConfig(format!(
            "max_run_events ({run_events}) must be >= max_model_events ({model_events})"
        )));
    }
    Ok(())
}

/// Install process-wide admission event limits once at server startup.
///
/// # Errors
/// Rejects out-of-range limits or conflicting re-installation with different values.
pub fn install_configured_event_limits(
    model_events: u64,
    run_events: u64,
) -> Result<ActiveLimits, LabError> {
    validate_configured_event_limits(model_events, run_events)?;
    let mut configured = default_active_limits();
    configured.model_events = model_events;
    configured.run_events = run_events;
    if CONFIGURED_LIMITS.set(configured).is_ok() {
        Ok(configured)
    } else {
        let existing = active_limits();
        if existing == configured {
            Ok(existing)
        } else {
            Err(LabError::Conflict(
                "configured event limits were already installed with different values".into(),
            ))
        }
    }
}

#[must_use]
pub fn active_limits() -> ActiveLimits {
    CONFIGURED_LIMITS
        .get()
        .copied()
        .unwrap_or_else(default_active_limits)
}

/// Convert a positive request duration to whole billed/request-size days.
/// Any fractional day counts as one additional requested day.
#[must_use]
pub fn evaluation_days_ceil(seconds: u64) -> u64 {
    seconds.div_ceil(SECONDS_PER_DAY)
}

fn usize_limit(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

/// Upper-bound event count for one model: twelve per decision bar plus every
/// execution bar of the specification's range.
/// # Errors
/// Rejects ranges whose bar counts or event estimate are unrepresentable.
pub fn model_event_count(spec: &ExperimentSpec) -> Result<u64, LabError> {
    let decision_bars = u64::try_from(spec.range.bars(spec.decision_interval)?)
        .map_err(|_| LabError::ResourceLimit("decision count overflow".into()))?;
    let execution_bars = u64::try_from(spec.range.bars(spec.execution_resolution)?)
        .map_err(|_| LabError::ResourceLimit("execution count overflow".into()))?;
    let estimated = decision_bars
        .checked_mul(12)
        .and_then(|n| n.checked_add(execution_bars))
        .ok_or_else(|| LabError::ResourceLimit("event estimate overflow".into()))?;
    Ok(estimated)
}

/// Calculate bounded presentation metadata without changing the immutable plan.
/// # Errors
/// Rejects unrepresentable counts in corrupt or unsupported plan values.
pub fn plan_size(plan: &ResolvedPlan) -> Result<RequestSize, LabError> {
    request_size(
        &plan.spec,
        plan.admissions.len(),
        model_event_count(&plan.spec)?,
        Some(plan.estimated_events),
    )
}

/// Request-size presentation of a specification for the given model geometry.
/// # Errors
/// Rejects an invalid range duration or an unrepresentable model count.
pub fn request_size(
    spec: &ExperimentSpec,
    model_count: usize,
    max_model_events: u64,
    run_events: Option<u64>,
) -> Result<RequestSize, LabError> {
    let evaluation_seconds =
        u64::try_from((spec.range.end().0 - spec.range.start().0).num_seconds())
            .map_err(|_| LabError::InvalidConfig("plan range duration is invalid".into()))?;
    Ok(RequestSize {
        evaluation_days: Some(evaluation_days_ceil(evaluation_seconds)),
        evaluation_seconds: Some(evaluation_seconds),
        collection_rows: None,
        model_count: Some(
            u64::try_from(model_count)
                .map_err(|_| LabError::ResourceLimit("model count exceeds u64".into()))?,
        ),
        max_model_events: Some(max_model_events),
        run_events,
    })
}

/// Geometry-only upper bound, assuming every candidate model is eligible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BacktestPreflightResponse {
    pub request_size: RequestSize,
    pub active_limits: ActiveLimits,
    pub within_limits: bool,
    pub exceeded_limits: Vec<ExceededLimit>,
    pub segment_mode_guidance: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_event_limit_bounds_are_enforced() {
        assert!(validate_configured_event_limits(100_000, 400_000).is_ok());
        assert!(validate_configured_event_limits(1_000_000, 1_000_000).is_ok());
        assert!(validate_configured_event_limits(99_999, 400_000).is_err());
        assert!(validate_configured_event_limits(1_000_001, 1_000_000).is_err());
        assert!(validate_configured_event_limits(100_000, 399_999).is_err());
        assert!(validate_configured_event_limits(100_000, 1_000_001).is_err());
        assert!(validate_configured_event_limits(500_000, 400_000).is_err());
    }
}
