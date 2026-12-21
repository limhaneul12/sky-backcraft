//! Durable research suites reuse frozen plans and ordinary job attempts.

use super::{
    AssetQuantity, AttemptId, BasisPoints, ContentHash, CostPolicy, ExecutionPolicy,
    ExperimentSpec, FailureRecord, FrozenPolicyRevision, JobId, LabError, MAX_RUN_EVENTS, MarketId,
    MetricValue, ModelId, ModelStatus, PlanId, PolicyRevisionRef, QuoteAmount, RequestId,
    RuleProvenance, RuleSnapshotId, RunId, SignedAmount, SuiteCaseId, SuiteId, TickBand, UtcRange,
    UtcTimestamp, Weight,
};
use chrono::Duration;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const MAX_SUITE_RUNS: usize = 64;
pub const MAX_SUITE_CELLS: usize = 256;
pub const MAX_SUITE_FOLDS: usize = 12;
pub const MAX_SUITE_SCENARIOS: usize = 4;
pub const MAX_ACTIVE_SUITES: usize = 8;
pub const MAX_RESEARCH_PAGE: u32 = 100;

/// Validate the common bounded page contract at service and protocol boundaries.
/// # Errors
/// Rejects zero or oversized pages without accessing storage.
pub fn validate_research_page(limit: u32) -> Result<(), super::LabError> {
    super::validate_page_limit(limit, MAX_RESEARCH_PAGE)
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResearchDesign {
    Batch,
    WalkForward {
        selection_bars: u32,
        evaluation_bars: u32,
        step_bars: u32,
        embargo_bars: u32,
    },
}

/// Exact frozen parameter tuples cross with these fee/slippage axes.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CostSweep {
    pub fee_bps: Vec<BasisPoints>,
    pub slippage_bps: Vec<BasisPoints>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResearchSuiteRequest {
    pub request_id: RequestId,
    pub template: ExperimentSpec,
    pub design: ResearchDesign,
    pub cost_sweep: CostSweep,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SuitePhase {
    Batch,
    Selection,
    Evaluation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SuiteStatus {
    Running,
    Paused,
    Completed,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SuiteCaseStatus {
    Planned,
    Queued,
    Running,
    Completed,
    Blocked,
    Failed,
    Cancelled,
    Interrupted,
    RetryPending,
}

/// A predeclared candidate omitted from selection with its bounded explanation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnavailableCandidate {
    pub candidate: PolicyRevisionRef,
    pub reason: String,
}

/// Execution fill model recorded in frozen research provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResearchFillModel {
    NextBarOpen,
    PassiveBuy,
    PassiveLimit,
}

/// Cost model family recorded in frozen research provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResearchCostModelKind {
    FixedBps,
    DynamicProxy,
}

/// Frozen cost, execution, and market-rule assumptions and provenance preserved
/// with a research suite and its summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResearchAssumptionsProvenance {
    pub cost_assumption_label: String,
    pub cost_model_kind: ResearchCostModelKind,
    pub fee_bps_sweep: Vec<BasisPoints>,
    pub slippage_bps_sweep: Vec<BasisPoints>,
    pub half_spread_bps: BasisPoints,
    pub impact_bps: BasisPoints,
    pub fill_model: ResearchFillModel,
    pub participation_cap: Weight,
    pub latency_ms: u64,
    pub market_rule_snapshot_id: RuleSnapshotId,
    pub market_rule_provenance: RuleProvenance,
    pub market_rule_observed_at: UtcTimestamp,
    pub market_rule_source_refs: Vec<String>,
    pub market_rule_assumption_label: String,
    pub min_notional: QuoteAmount,
    pub quantity_step: AssetQuantity,
    pub tick_bands: Vec<TickBand>,
    pub historical_rule_segments: u32,
}

impl ResearchAssumptionsProvenance {
    /// Extract explicit cost, execution, and market-rule provenance from a
    /// frozen suite request.
    #[must_use]
    pub fn from_request(request: &ResearchSuiteRequest) -> Self {
        let (fill_model, participation_cap) = match request.template.execution {
            ExecutionPolicy::NextBarOpen { participation_cap } => {
                (ResearchFillModel::NextBarOpen, participation_cap)
            }
            ExecutionPolicy::PassiveBuy {
                participation_cap, ..
            } => (ResearchFillModel::PassiveBuy, participation_cap),
            ExecutionPolicy::PassiveLimit {
                participation_cap, ..
            } => (ResearchFillModel::PassiveLimit, participation_cap),
        };
        let cost_model_kind = if request.template.costs.dynamic.is_some() {
            ResearchCostModelKind::DynamicProxy
        } else {
            ResearchCostModelKind::FixedBps
        };
        let rules = &request.template.market_rules;
        Self {
            cost_assumption_label: request.template.costs.assumption_label.clone(),
            cost_model_kind,
            fee_bps_sweep: request.cost_sweep.fee_bps.clone(),
            slippage_bps_sweep: request.cost_sweep.slippage_bps.clone(),
            half_spread_bps: request.template.costs.half_spread_bps,
            impact_bps: request.template.costs.impact_bps,
            fill_model,
            participation_cap,
            latency_ms: request.template.latency_ms,
            market_rule_snapshot_id: rules.id.clone(),
            market_rule_provenance: rules.provenance,
            market_rule_observed_at: rules.observed_at,
            market_rule_source_refs: rules.source_refs.clone(),
            market_rule_assumption_label: rules.assumption_label.clone(),
            min_notional: rules.min_notional,
            quantity_step: rules.quantity_step,
            tick_bands: rules.ticks.clone(),
            historical_rule_segments: u32::try_from(request.template.market_rules_history.len())
                .unwrap_or(u32::MAX),
        }
    }
}

/// Deterministic reason code explaining why a frozen candidate did not win a
/// walk-forward selection fold.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CandidateEliminationReason {
    RankedBelowWinner,
    BlockedStatus,
    IncompleteStatus,
    MissingCell,
    MissingRun,
    MetricUnavailable,
    AccountingInvalid,
    OtherUnavailable,
}

/// Explicit elimination record for one non-selected candidate in a fold.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EliminatedCandidate {
    pub candidate: PolicyRevisionRef,
    pub reason_code: CandidateEliminationReason,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_rank: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WalkForwardFold {
    pub index: u32,
    pub selection_range: UtcRange,
    pub evaluation_range: UtcRange,
    pub winner: Option<PolicyRevisionRef>,
    pub selection_digest: Option<ContentHash>,
    pub unavailable_candidates: Vec<UnavailableCandidate>,
    /// Total frozen candidates considered for this fold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_candidates: Option<u32>,
    /// Number of candidates that produced complete, valid selection scores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eligible_candidates: Option<u32>,
    /// Deterministic elimination records for every non-winning candidate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub eliminated_candidates: Vec<EliminatedCandidate>,
}

/// Immutable request, policy bodies and scenario geometry; never a worker owner.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrozenResearchSuite {
    pub id: SuiteId,
    pub request: ResearchSuiteRequest,
    pub input_digest: ContentHash,
    pub policy_revisions: Vec<FrozenPolicyRevision>,
    pub scenarios: Vec<CostPolicy>,
    pub folds: Vec<WalkForwardFold>,
    pub planned_runs: u32,
    pub planned_comparison_cells: u32,
    pub estimated_events: u64,
    pub unused_tail: Option<UtcRange>,
    /// Frozen cost, execution, and market-rule assumptions and provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumptions_provenance: Option<ResearchAssumptionsProvenance>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuiteCase {
    pub id: SuiteCaseId,
    pub suite_id: SuiteId,
    pub index: u32,
    pub fold_index: Option<u32>,
    pub phase: SuitePhase,
    pub scenario_index: u32,
    pub range: UtcRange,
    pub status: SuiteCaseStatus,
    pub plan_id: Option<PlanId>,
    pub job_id: Option<JobId>,
    pub attempt_id: Option<AttemptId>,
    pub run_id: Option<RunId>,
    pub causal_input_digest: Option<ContentHash>,
    pub failure: Option<FailureRecord>,
}

/// Computed by the existing execution worker and atomically published with its run.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunModelComparison {
    pub run_id: RunId,
    pub model_id: ModelId,
    pub market: MarketId,
    pub policy_ref: Option<PolicyRevisionRef>,
    pub status: ModelStatus,
    pub initial_equity: Option<QuoteAmount>,
    pub final_equity: Option<QuoteAmount>,
    pub net_pnl: Option<SignedAmount>,
    pub net_return: MetricValue,
    pub max_drawdown: MetricValue,
    pub turnover: MetricValue,
    pub cumulative_fees: Option<QuoteAmount>,
    pub closed_episodes: Option<u64>,
    pub semantic_digest: ContentHash,
    pub causal_input_digest: ContentHash,
}

/// One combined comparison row carries the scenario/fold alongside its metrics.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuiteComparisonRow {
    pub case_id: SuiteCaseId,
    pub fold_index: Option<u32>,
    pub phase: SuitePhase,
    pub scenario_index: u32,
    pub range: UtcRange,
    pub costs: CostPolicy,
    pub comparison: RunModelComparison,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuiteRecord {
    pub frozen: FrozenResearchSuite,
    pub status: SuiteStatus,
    pub created_at: UtcTimestamp,
    pub next_action_at: UtcTimestamp,
    pub failure: Option<FailureRecord>,
    pub folds: Vec<WalkForwardFold>,
    pub cases: Vec<SuiteCase>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuiteSummary {
    pub id: SuiteId,
    pub request_id: RequestId,
    pub input_digest: ContentHash,
    pub design: ResearchDesign,
    pub candidate_refs: Vec<PolicyRevisionRef>,
    pub cost_scenarios: Vec<CostPolicy>,
    pub status: SuiteStatus,
    pub failure: Option<FailureRecord>,
    pub created_at: UtcTimestamp,
    pub planned_runs: u32,
    pub completed_runs: u32,
    pub blocked_or_failed_runs: u32,
    pub selected_folds: Vec<WalkForwardFold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner_consistency_ratio: Option<f64>,
    pub unused_tail: Option<UtcRange>,
    /// Total candidate policies declared in the frozen suite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_candidates: Option<u32>,
    /// Frozen cost, execution, and market-rule assumptions and provenance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assumptions_provenance: Option<ResearchAssumptionsProvenance>,
}

/// Overfitting-defense and cross-scenario stability metrics computed from
/// completed suite comparison rows.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuiteStabilityMetrics {
    pub winner_consistency_ratio: MetricValue,
    pub oos_retention_ratio: MetricValue,
    pub oos_return_std_dev: MetricValue,
    pub cost_drag_per_bps: MetricValue,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResearchPage<T> {
    #[serde(alias = "records")]
    pub items: Vec<T>,
    pub returned_count: u64,
    pub total_count: u64,
    /// Send back unchanged as `cursor` for the next page; null at the last page.
    pub next_cursor: Option<u64>,
    /// Deprecated: the same value as `next_cursor`.
    pub next_offset: Option<u64>,
}

impl<T> ResearchPage<T> {
    /// The page of `items` read at `offset` out of `total_count` matching records.
    #[must_use]
    pub fn at_offset(items: Vec<T>, offset: u64, total_count: u64) -> Self {
        let returned_count = u64::try_from(items.len()).unwrap_or(u64::MAX);
        let next = offset.saturating_add(returned_count);
        let next_offset = (next < total_count).then_some(next);
        Self {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResearchSuiteAction {
    /// Read-only admission preview; never creates state.
    Plan {
        request: Box<ResearchSuiteRequest>,
    },
    Create {
        request: Box<ResearchSuiteRequest>,
    },
    Get {
        suite_id: SuiteId,
    },
    List {
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
        /// Deprecated name of `cursor`; send one of them, not both.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    Cases {
        suite_id: SuiteId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
        /// Deprecated name of `cursor`; send one of them, not both.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    Comparisons {
        suite_id: SuiteId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u64>,
        /// Deprecated name of `cursor`; send one of them, not both.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    Pause {
        suite_id: SuiteId,
    },
    Resume {
        suite_id: SuiteId,
    },
}

/// Bounded suite resource axis the planner reports against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SuitePlanLimitKind {
    SuiteRuns,
    SuiteCells,
    SuiteFolds,
    SuiteScenarios,
    RunEvents,
}

/// One numeric admission violation with the requested and allowed magnitude.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuitePlanViolation {
    pub item: SuitePlanLimitKind,
    pub requested: u64,
    pub allowed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub enum SuitePlanAdmission {
    Admitted,
    Rejected {
        violations: Vec<SuitePlanViolation>,
    },
    /// The template/design itself is invalid; `create` would fail the same way.
    Invalid {
        message: String,
    },
}

/// Read-only resource estimate for one research suite request. The planner
/// shares the create-time formulas, so an `Admitted` plan only fails create
/// on mutable state such as unknown policy revisions or duplicate suites.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SuitePlanReport {
    pub candidates: u32,
    pub markets: u32,
    pub folds: u32,
    pub cost_scenarios: u32,
    pub planned_runs: u64,
    pub comparison_cells: u64,
    /// Estimated events of the largest single run (selection case).
    pub estimated_model_events: u64,
    /// Estimated aggregate events across all planned runs.
    pub estimated_run_events: u64,
    /// Conservative byte estimate; ledger facts compress below this.
    pub estimated_storage_bytes: u64,
    pub admission: SuitePlanAdmission,
    pub suggestions: Vec<String>,
    pub notes: Vec<String>,
}

/// Conservative uncompressed byte estimate per planned ledger fact; sealed
/// chunks compress well below it. Storage stays an estimate, never a cap.
pub const PLANNED_BYTES_PER_EVENT: u64 = 400;

/// Constant-size resource geometry for a hypothetical candidate count. The
/// caller supplies a structurally valid suite template; no policy references
/// are allocated for the override count.
pub struct SuitePlanShape {
    pub candidates: u64,
    pub markets: u64,
    pub folds: u64,
    pub cost_scenarios: u64,
    pub planned_runs: u64,
    pub comparison_cells: u64,
    pub estimated_model_events: u64,
    pub estimated_run_events: u64,
    pub estimated_storage_bytes: u64,
    pub admission: crate::SuitePlanAdmission,
    pub suggestions: Vec<String>,
    pub notes: Vec<String>,
    pub estimates_saturated: bool,
}

/// Reuse the suite planner formulas with a candidate cardinality override.
///
/// # Errors
/// Returns validation or checked range arithmetic failures. Multiplicative
/// cardinality overflow is represented by saturated estimates and rejection.
#[expect(
    clippy::too_many_lines,
    reason = "one read-only admission pass mirrors every create-time limit formula"
)]
pub fn plan_suite_shape(
    request: &ResearchSuiteRequest,
    candidates: u64,
) -> Result<SuitePlanShape, LabError> {
    use crate::{SuitePlanAdmission, SuitePlanLimitKind, SuitePlanViolation};
    let invalid = |message: String| {
        Ok(SuitePlanShape {
            candidates: 0,
            markets: 0,
            folds: 0,
            cost_scenarios: 0,
            planned_runs: 0,
            comparison_cells: 0,
            estimated_model_events: 0,
            estimated_run_events: 0,
            estimated_storage_bytes: 0,
            admission: SuitePlanAdmission::Invalid { message },
            suggestions: Vec::new(),
            notes: Vec::new(),
            estimates_saturated: false,
        })
    };
    if let Err(error) = request.template.validate_admission() {
        return invalid(failure_message(&error));
    }
    if request.template.costs.dynamic.is_some() {
        return invalid(
            "cost sweep is not supported with a dynamic cost model; sweep the fixed model or omit the sweep"
                .into(),
        );
    }
    if request.template.schema_version != "3.0"
        || request.template.causal_execution
            != Some(crate::CausalExecutionPolicy::DeclaredPolicyWarmup)
        || request.template.pit_policy != crate::PitPolicy::StrictPit
    {
        return invalid("research suites require v3 declared-policy warmup and STRICT_PIT".into());
    }
    let fees = &request.cost_sweep.fee_bps;
    let slippages = &request.cost_sweep.slippage_bps;
    if fees.is_empty() || slippages.is_empty() {
        return invalid("cost sweep axes must both be nonempty".into());
    }
    if fees
        .iter()
        .map(|value| value.get())
        .collect::<BTreeSet<_>>()
        .len()
        != fees.len()
        || slippages
            .iter()
            .map(|value| value.get())
            .collect::<BTreeSet<_>>()
            .len()
            != slippages.len()
    {
        return invalid("cost sweep axes must not contain duplicates".into());
    }
    let scenario_count = checked_u64_product(&[
        u64::try_from(fees.len())
            .map_err(|_| LabError::ResourceLimit("fee scenario count exceeds u64".into()))?,
        u64::try_from(slippages.len())
            .map_err(|_| LabError::ResourceLimit("slippage scenario count exceeds u64".into()))?,
    ]);
    let markets = u64::try_from(request.template.markets.len())
        .map_err(|_| LabError::ResourceLimit("market count exceeds u64".into()))?;
    let mut violations = Vec::new();
    if scenario_count.value > u64::try_from(MAX_SUITE_SCENARIOS).unwrap_or(u64::MAX) {
        violations.push(SuitePlanViolation {
            item: SuitePlanLimitKind::SuiteScenarios,
            requested: scenario_count.value,
            allowed: u64::try_from(MAX_SUITE_SCENARIOS).unwrap_or(u64::MAX),
        });
    }
    let folds = match request.design {
        crate::ResearchDesign::Batch => 0_u64,
        crate::ResearchDesign::WalkForward {
            selection_bars,
            evaluation_bars,
            step_bars,
            embargo_bars,
        } => {
            if selection_bars == 0 || evaluation_bars == 0 || step_bars < evaluation_bars {
                return invalid(
                    "walk-forward requires positive selection/evaluation and step >= evaluation bars"
                        .into(),
                );
            }
            let bars = u64::try_from(
                request
                    .template
                    .range
                    .bars(request.template.decision_interval)
                    .map_err(|error| {
                        LabError::InvalidConfig(format!("decision bar count: {error}"))
                    })?,
            )
            .map_err(|_| LabError::ResourceLimit("decision bar count overflow".into()))?;
            let span =
                u64::from(selection_bars) + u64::from(embargo_bars) + u64::from(evaluation_bars);
            if bars < span {
                return invalid("walk-forward range yields no complete fold".into());
            }
            let step = u64::from(step_bars);
            let count = (bars - span) / step + 1;
            if count > u64::try_from(MAX_SUITE_FOLDS).unwrap_or(u64::MAX) {
                violations.push(SuitePlanViolation {
                    item: SuitePlanLimitKind::SuiteFolds,
                    requested: count,
                    allowed: u64::try_from(MAX_SUITE_FOLDS).unwrap_or(u64::MAX),
                });
            }
            count
        }
    };
    let (runs, cells) = match request.design {
        crate::ResearchDesign::Batch => (
            CheckedEstimate::exact(scenario_count.value),
            checked_u64_product(&[scenario_count.value, candidates, markets]),
        ),
        crate::ResearchDesign::WalkForward { .. } => {
            let candidate_and_winner = candidates.checked_add(1);
            (
                checked_u64_product(&[folds, scenario_count.value, 2]),
                candidate_and_winner.map_or(CheckedEstimate::saturated(), |count| {
                    checked_u64_product(&[folds, scenario_count.value, markets, count])
                }),
            )
        }
    };
    let runs_limit = u64::try_from(MAX_SUITE_RUNS).unwrap_or(u64::MAX);
    let cells_limit = u64::try_from(MAX_SUITE_CELLS).unwrap_or(u64::MAX);
    if runs.value > runs_limit {
        violations.push(SuitePlanViolation {
            item: SuitePlanLimitKind::SuiteRuns,
            requested: runs.value,
            allowed: runs_limit,
        });
    }
    if cells.value > cells_limit {
        violations.push(SuitePlanViolation {
            item: SuitePlanLimitKind::SuiteCells,
            requested: cells.value,
            allowed: cells_limit,
        });
    }
    // Event estimate mirrors estimate_suite_events without failing on excess.
    let per_model_events = |range: UtcRange| -> Result<u64, LabError> {
        let decision_bars = u64::try_from(
            range
                .bars(request.template.decision_interval)
                .map_err(|error| LabError::InvalidConfig(format!("decision bar count: {error}")))?,
        )
        .map_err(|_| LabError::ResourceLimit("decision bar count overflow".into()))?;
        let execution_bars = u64::try_from(
            range
                .bars(request.template.execution_resolution)
                .map_err(|error| {
                    LabError::InvalidConfig(format!("execution bar count: {error}"))
                })?,
        )
        .map_err(|_| LabError::ResourceLimit("execution bar count overflow".into()))?;
        decision_bars
            .checked_mul(12)
            .and_then(|value| value.checked_add(execution_bars))
            .ok_or_else(|| LabError::ResourceLimit("model event estimate overflow".into()))
    };
    let event_limit = u64::try_from(MAX_RUN_EVENTS).unwrap_or(u64::MAX);
    let event_result = match request.design {
        crate::ResearchDesign::Batch => {
            let models = checked_u64_product(&[candidates, markets, scenario_count.value]);
            checked_u64_product(&[per_model_events(request.template.range)?, models.value])
                .with_saturation(models.saturated)
        }
        crate::ResearchDesign::WalkForward {
            selection_bars,
            evaluation_bars,
            ..
        } => {
            // Every fold repeats the same selection/evaluation shape.
            let start = request.template.range.start();
            let interval = request.template.decision_interval.duration();
            let selection_models =
                checked_u64_product(&[candidates, markets, scenario_count.value]);
            let evaluation_models = checked_u64_product(&[markets, scenario_count.value]);
            let selection_events = checked_u64_product(&[
                per_model_events(sub_range(start, selection_bars, interval)?)?,
                selection_models.value,
            ])
            .with_saturation(selection_models.saturated);
            let evaluation_events = checked_u64_product(&[
                per_model_events(sub_range(start, evaluation_bars, interval)?)?,
                evaluation_models.value,
            ])
            .with_saturation(evaluation_models.saturated);
            checked_u64_sum(selection_events, evaluation_events).and_then_product(folds)
        }
    };
    if event_result.value > event_limit {
        violations.push(SuitePlanViolation {
            item: SuitePlanLimitKind::RunEvents,
            requested: event_result.value,
            allowed: event_limit,
        });
    }
    let admission = if violations.is_empty() {
        SuitePlanAdmission::Admitted
    } else {
        SuitePlanAdmission::Rejected {
            violations: violations.clone(),
        }
    };
    let suggestions = reduction_suggestions(request, candidates, &violations);
    let mut notes = vec![
        "planner is read-only; create additionally checks policy revisions exist and stay unchanged"
            .to_string(),
    ];
    let storage_estimate = checked_u64_product(&[event_result.value, PLANNED_BYTES_PER_EVENT])
        .with_saturation(event_result.saturated);
    let estimates_saturated = scenario_count.saturated
        || runs.saturated
        || cells.saturated
        || event_result.saturated
        || storage_estimate.saturated;
    if estimates_saturated {
        notes.push(
            "checked resource arithmetic overflowed; saturated estimates are u64::MAX".into(),
        );
    } else if event_result.value >= event_limit {
        notes.push("event estimate saturates the aggregate bound; treat the number as an order of magnitude".into());
    }
    Ok(SuitePlanShape {
        candidates,
        markets,
        folds,
        cost_scenarios: scenario_count.value,
        planned_runs: runs.value,
        comparison_cells: cells.value,
        estimated_model_events: per_model_events(request.template.range)?,
        estimated_run_events: event_result.value,
        estimated_storage_bytes: storage_estimate.value,
        admission,
        suggestions,
        notes,
        estimates_saturated,
    })
}

#[derive(Debug, Clone, Copy)]
struct CheckedEstimate {
    value: u64,
    saturated: bool,
}

impl CheckedEstimate {
    const fn exact(value: u64) -> Self {
        Self {
            value,
            saturated: false,
        }
    }

    const fn saturated() -> Self {
        Self {
            value: u64::MAX,
            saturated: true,
        }
    }

    const fn with_saturation(mut self, saturated: bool) -> Self {
        self.saturated |= saturated;
        self
    }

    fn and_then_product(self, factor: u64) -> Self {
        checked_u64_product(&[self.value, factor]).with_saturation(self.saturated)
    }
}

fn checked_u64_product(values: &[u64]) -> CheckedEstimate {
    values
        .iter()
        .try_fold(1_u64, |product, value| product.checked_mul(*value))
        .map_or_else(CheckedEstimate::saturated, CheckedEstimate::exact)
}

fn checked_u64_sum(left: CheckedEstimate, right: CheckedEstimate) -> CheckedEstimate {
    left.value
        .checked_add(right.value)
        .map_or_else(CheckedEstimate::saturated, CheckedEstimate::exact)
        .with_saturation(left.saturated || right.saturated)
}

/// Range covering `bars` decision bars from `start`.
/// # Errors
/// Rejects range construction failures.
fn sub_range(
    start: crate::UtcTimestamp,
    bars: u32,
    interval: chrono::Duration,
) -> Result<UtcRange, LabError> {
    let end = add_bars(start, bars, interval)?;
    UtcRange::new(start, end)
}

fn failure_message(error: &LabError) -> String {
    error.to_string().chars().take(300).collect()
}

/// Deterministic reduction proposals for a rejected plan; every suggestion
/// states whether it changes the research meaning.
#[must_use]
fn reduction_suggestions(
    request: &ResearchSuiteRequest,
    candidate_count: u64,
    violations: &[crate::SuitePlanViolation],
) -> Vec<String> {
    use crate::SuitePlanLimitKind;
    let mut suggestions = Vec::new();
    let markets = request.template.markets.len().max(1);
    let candidates = candidate_count.max(1);
    for violation in violations {
        match violation.item {
            SuitePlanLimitKind::SuiteScenarios => {
                suggestions.push(format!(
                    "reduce the cost sweep to fee_bps x slippage_bps <= {MAX_SUITE_SCENARIOS} scenarios"
                ));
                suggestions.push(
                    "warning: splitting cost scenarios changes per-candidate selection aggregates"
                        .to_string(),
                );
            }
            SuitePlanLimitKind::SuiteFolds => {
                suggestions
                    .push("increase step_bars so fewer folds cover the evaluation range".into());
                suggestions.push(
                    "warning: changing folds changes the out-of-sample partition; keep fold windows fixed once selected"
                        .to_string(),
                );
            }
            SuitePlanLimitKind::SuiteRuns => {
                suggestions.push(
                    "reduce cost scenarios or increase step_bars; runs = folds x scenarios x 2"
                        .to_string(),
                );
            }
            SuitePlanLimitKind::SuiteCells => {
                let per_market = violation
                    .requested
                    .checked_div(u64::try_from(markets).unwrap_or(u64::MAX))
                    .unwrap_or(u64::MAX);
                let max_markets = violation
                    .allowed
                    .checked_div(per_market.max(1))
                    .unwrap_or(1);
                if max_markets >= 1
                    && markets > 1
                    && max_markets < u64::try_from(markets).unwrap_or(u64::MAX)
                {
                    suggestions.push(format!(
                        "split markets into separate suites (at most {max_markets} market(s) per suite); per-market selection semantics are preserved"
                    ));
                }
                let per_candidate = violation
                    .requested
                    .checked_div(candidates)
                    .unwrap_or(u64::MAX);
                let max_candidates = violation
                    .allowed
                    .checked_div(per_candidate.max(1))
                    .unwrap_or(1);
                if max_candidates < candidates && max_candidates >= 1 {
                    suggestions.push(format!(
                        "split candidates into batches of at most {max_candidates}; compare batches only on identical evaluation windows"
                    ));
                    if matches!(request.design, crate::ResearchDesign::WalkForward { .. }) {
                        suggestions.push(
                            "warning: candidate batches select winners independently; cross-batch ranking changes the research meaning"
                                .to_string(),
                        );
                    }
                }
                suggestions.push(
                    "reduce cost scenarios; warning: scenario splits change selection aggregates"
                        .to_string(),
                );
            }
            SuitePlanLimitKind::RunEvents => {
                suggestions.push(format!(
                    "shorten the evaluation range or coarsen decision/execution intervals; allowed aggregate events = {MAX_RUN_EVENTS}"
                ));
                suggestions.push("reduce markets, candidates or cost scenarios".into());
            }
        }
    }
    suggestions
}

/// # Errors
/// Rejects duration or timestamp overflow.
pub fn add_bars(
    start: crate::UtcTimestamp,
    bars: u32,
    duration: Duration,
) -> Result<crate::UtcTimestamp, LabError> {
    let seconds = duration
        .num_seconds()
        .checked_mul(i64::from(bars))
        .ok_or_else(|| LabError::ResourceLimit("walk-forward duration overflow".into()))?;
    start
        .0
        .checked_add_signed(Duration::seconds(seconds))
        .map(crate::UtcTimestamp)
        .ok_or_else(|| LabError::ResourceLimit("walk-forward timestamp overflow".into()))
}
