//! 1-call diagnostic digest and Bailey-López de Prado PSR/DSR overfitting guard.
//!
//! Purely derived from immutable `backcraft_contracts::*` ledger facts and exact decimal
//! arithmetic. Never imports `engine`, `strategy`, or `policy_engine`.

mod findings;
mod math;
mod metrics;
mod overfit;
#[cfg(test)]
mod tests;

pub use math::{normal_cdf, normal_inv_cdf};

use backcraft_contracts::{
    AccountMark, AdmissionStatus, ContentHash, LabError, MarketId, MetricValue, ModelId,
    ModelLedger, ModelStatus, PolicyRevisionRef, QuoteAmount, RunBundle, RunId, SignedAmount,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Schema identifier for [`RunDiagnosticDigest`].
pub const DIAGNOSTIC_DIGEST_SCHEMA_VERSION: &str = "spot-lab-diagnostic-digest-v1";

/// Top-level 1-call diagnostic digest for a completed or partial run bundle.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunDiagnosticDigest {
    pub schema_version: String,
    pub run_id: RunId,
    pub input_digest: ContentHash,
    pub effective_trial_count: u32,
    pub models: Vec<ModelDiagnosticDigest>,
}

/// Complete diagnostic digest for one model ledger.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ModelDiagnosticDigest {
    pub model_id: ModelId,
    pub market: MarketId,
    pub policy_ref: Option<PolicyRevisionRef>,
    pub status: ModelStatus,
    pub cost_leakage: CostLeakageSummary,
    pub execution_funnel: ExecutionFunnelSummary,
    pub exit_efficiency: ExitEfficiencySummary,
    pub overfitting_guard: OverfittingGuardSummary,
    pub findings: Vec<DiagnosticFinding>,
}

/// Exact-decimal cost leakage and shadow return breakdown.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CostLeakageSummary {
    pub gross_price_pnl: SignedAmount,
    pub explicit_fees: QuoteAmount,
    pub embedded_price_cost_krw: SignedAmount,
    pub net_pnl: SignedAmount,
    pub total_cost_drag_krw: SignedAmount,
    pub cost_to_positive_gross_ratio: MetricValue,
    pub zero_cost_shadow_return: MetricValue,
}

/// Signal-to-fill execution funnel counts and conversion ratio.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecutionFunnelSummary {
    pub total_signals: u64,
    pub actionable_signals: u64,
    pub filled_orders: u64,
    pub volume_capped_orders: u64,
    pub passive_unpenetrated_orders: u64,
    pub passive_would_take_orders: u64,
    pub blocked_orders: u64,
    pub cancelled_or_expired_orders: u64,
    pub fill_conversion_ratio: MetricValue,
}

/// Exit capture and adverse excursion efficiency over non-artificial closed episodes.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExitEfficiencySummary {
    pub closed_strategy_episodes: u64,
    pub artificial_terminal_exits: u64,
    pub median_mfe_capture_ratio: MetricValue,
    pub profit_giveback_episodes: u64,
    pub profit_giveback_ratio: MetricValue,
    pub median_mae_to_initial_equity_bps: MetricValue,
}

/// Risk tier derived from the Deflated Sharpe Ratio (DSR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OverfitRiskLevel {
    InsufficientSample,
    Low,
    Moderate,
    High,
}

/// Bailey & López de Prado (2014) PSR/DSR overfitting guard statistics.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OverfittingGuardSummary {
    pub return_sample_count: u64,
    pub effective_trial_count: u32,
    pub step_sharpe: MetricValue,
    pub return_skewness: MetricValue,
    pub return_kurtosis: MetricValue,
    pub expected_max_null_sharpe: MetricValue,
    pub psr: MetricValue,
    pub dsr: MetricValue,
    pub overfit_risk: OverfitRiskLevel,
}

/// Severity level for deterministic diagnostic findings.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiagnosticSeverity {
    Info,
    Warning,
    Critical,
}

/// Closed vocabulary of deterministic rule-based diagnostic finding codes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiagnosticFindingCode {
    CostDominatesGrossEdge,
    HighPassiveMissRate,
    HighProfitGiveback,
    HighOverfitDeflation,
    NoActionableSignals,
    HighVolumeCapRate,
    HighBlockedOrderRate,
    InsufficientOverfitSample,
}

/// Deterministic rule-based diagnostic finding for a model ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiagnosticFinding {
    pub code: DiagnosticFindingCode,
    pub severity: DiagnosticSeverity,
    pub summary: String,
}

/// Build a 1-call diagnostic digest and PSR/DSR overfitting guard from an immutable [`RunBundle`].
///
/// # Errors
/// Returns [`LabError::InvalidConfig`] if `model_filter` names a model absent from `bundle.models`,
/// or an accounting/resource error if exact decimal aggregation overflows.
pub fn build_run_diagnostic_digest(
    bundle: &RunBundle,
    model_filter: Option<&ModelId>,
    trial_count: Option<u32>,
) -> Result<RunDiagnosticDigest, LabError> {
    let eligible_models_in_plan = u32::try_from(
        bundle
            .plan
            .admissions
            .iter()
            .filter(|admission| admission.status == AdmissionStatus::Eligible)
            .count(),
    )
    .unwrap_or(u32::MAX);
    let effective_trial_count = trial_count.unwrap_or(eligible_models_in_plan).max(1);

    let selected_models: Vec<&ModelLedger> = match model_filter {
        Some(id) => {
            let found = bundle
                .models
                .iter()
                .find(|model| &model.model_id == id)
                .ok_or_else(|| {
                    LabError::InvalidConfig(format!("model_filter '{id}' not found in run bundle"))
                })?;
            vec![found]
        }
        None => bundle.models.iter().collect(),
    };

    let models = selected_models
        .into_iter()
        .map(|model| build_model_digest(model, effective_trial_count))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(RunDiagnosticDigest {
        schema_version: DIAGNOSTIC_DIGEST_SCHEMA_VERSION.into(),
        run_id: bundle.manifest.run_id.clone(),
        input_digest: bundle.plan.input_digest.clone(),
        effective_trial_count,
        models,
    })
}

fn build_model_digest(
    model: &ModelLedger,
    effective_trial_count: u32,
) -> Result<ModelDiagnosticDigest, LabError> {
    let ordered_marks = chronological_marks(model);
    let initial_equity = ordered_marks.first().map(|mark| mark.equity.get());
    let cost_leakage = metrics::compute_cost_leakage(model, initial_equity)?;
    let execution_funnel = metrics::compute_execution_funnel(model);
    let exit_efficiency = metrics::compute_exit_efficiency(model);
    let overfitting_guard =
        overfit::compute_overfitting_guard(&ordered_marks, effective_trial_count);
    let findings = findings::derive_findings(
        model.orders.len(),
        &cost_leakage,
        &execution_funnel,
        &exit_efficiency,
        &overfitting_guard,
    );

    Ok(ModelDiagnosticDigest {
        model_id: model.model_id.clone(),
        market: model.market.clone(),
        policy_ref: model.strategy.policy_ref().cloned(),
        status: model.status,
        cost_leakage,
        execution_funnel,
        exit_efficiency,
        overfitting_guard,
        findings,
    })
}

fn chronological_marks(model: &ModelLedger) -> Vec<&AccountMark> {
    let mut marks: Vec<&AccountMark> = model.account_marks.iter().collect();
    marks.sort_by_key(|mark| (mark.context.accounting_event_time, mark.context.event_seq));
    marks
}
