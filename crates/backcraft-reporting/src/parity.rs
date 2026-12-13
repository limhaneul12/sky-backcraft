//! Pure, deterministic three-lane parity harness comparing Historical Backtest,
//! Paper Execution, and Live Automation Replay step-by-step in causal order.
//!
//! All three lanes evaluate the same frozen [`FrozenPolicyRevision`] and
//! [`CandleObservation`] stream across the six comparison axes required by
//! `DEVELOPMENT_PLAN.md` §3 `09`:
//! 1. `signal` (`BUY` / `SELL` / `HOLD`),
//! 2. `target_weight`,
//! 3. `order_admissible` (+ gate/rejection reason),
//! 4. `execution_price`,
//! 5. `fee_and_cost`,
//! 6. `executed_quantity`.
//!
//! Intentional conservative safety differences (such as Live's finalized-bar
//! stop-loss liquidation shifting `reentry_cooldown_bars` by 1 bar relative to
//! Backtest's intrabar stop-loss, `OUTSIDE_ACTIVE_WINDOW` suppression, or
//! delayed fill-receipt fencing) are classified explicitly as
//! [`ParityDifferenceKind::IntentionalConservative`] with verifiable
//! preconditions; every other mismatch is flagged as
//! [`ParityDifferenceKind::UnexplainedBug`].

mod compare;
mod lanes;
#[cfg(test)]
mod tests;

use crate::reporting::BuildIdentity;
use backcraft_contracts::{
    AssetQuantity, CandleInterval, CandleObservation, ContentHash, CostPolicy, ENGINE_VERSION,
    FrozenPolicyRevision, LabError, MarketId, MarketRuleSnapshot, PositionProtectionPolicy,
    PriceKrw, QuoteAmount, SignedAmount, UtcTimestamp, Weight, validate_frozen_policy,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Schema version committed into every [`ParityReport`] digest.
pub const PARITY_REPORT_SCHEMA_VERSION: &str = "parity-report-v1";

/// Execution lane evaluated by the three-lane parity harness.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParityLane {
    Backtest,
    Paper,
    LiveReplay,
}

/// Canonical directional signal axis (`Buy` / `Sell` / `Hold`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParitySignal {
    Buy,
    Sell,
    Hold,
}

/// One of the six required comparison axes.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParityAxis {
    Signal,
    TargetWeight,
    OrderAdmissible,
    ExecutionPrice,
    FeeAndCost,
    ExecutedQuantity,
}

/// Classification of a detected cross-lane difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParityDifferenceKind {
    /// Documented, verifiable conservative safety or execution-boundary difference.
    IntentionalConservative,
    /// Unexplained mismatch that indicates a real implementation or parity defect.
    UnexplainedBug,
}

/// Closed machine-readable cause code attached to every [`ParityDifference`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParityDifferenceCode {
    /// Live stop-loss triggers on finalized bar close and fills asynchronously,
    /// so `reentry_cooldown_bars` delays Live re-entry by 1 bar compared to
    /// Backtest's intrabar stop-loss exit.
    LiveStopLossCooldownOneBarOffset,
    /// Live stop-loss triggers on finalized bar close and executes at next-bar
    /// market open rather than Backtest's intrabar stop trigger price.
    LiveFinalizedBarStopLossFill,
    /// Live enforces `[active_from, active_until)` operational windows and
    /// blocks decisions outside the window with `OUTSIDE_ACTIVE_WINDOW`.
    LiveOutsideActiveWindow,
    /// Live refuses to submit a new order while a prior order's fill receipt
    /// remains unresolved across a bar boundary.
    LiveDelayedFillReceiptFence,
    /// Live market-buy budgets floor to whole KRW (`ord_type=price`), yielding
    /// a conservatively equal-or-smaller filled quantity than base-step sizing.
    LiveQuoteBudgetWholeKrwFloor,
    /// Offline Backtest fails closed on the whole range when a mid-session gap
    /// exists, whereas causal online Paper/Live evaluate pre-gap bars and fail
    /// closed at the gap bar itself.
    BacktestOfflineRangeGapAdmission,
    /// Paper awaits the next execution candle before evaluating `bar_{gap-1}`,
    /// so a gap at `gap` halts Paper on `bar_{gap-1}` while Live evaluates
    /// `bar_{gap-1}` at its own finalized close and halts at `gap`.
    PaperAwaitingExecutionBarGapFence,
    /// Paper sessions currently run with `protection: None` while Backtest and
    /// Live conservatively enforce configured `PositionProtectionPolicy`.
    PaperProtectionNotConfigurable,
    /// Difference did not satisfy any verified conservative safety precondition.
    UnexplainedDivergence,
}

/// Step-level operational status of one lane on one decision bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParityLaneStepStatus {
    Evaluated,
    BlockedGap,
    DeferredUnresolvedOrder,
}

/// Owned, serializable build provenance bound into [`ParityReport::parity_report_digest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParityBuildIdentity {
    pub git_revision: String,
    pub source_sha256: String,
    pub lockfile_sha256: String,
    pub toolchain: String,
}

impl From<BuildIdentity> for ParityBuildIdentity {
    fn from(value: BuildIdentity) -> Self {
        Self {
            git_revision: value.git_revision.to_owned(),
            source_sha256: value.source_sha256.to_owned(),
            lockfile_sha256: value.lockfile_sha256.to_owned(),
            toolchain: value.toolchain.to_owned(),
        }
    }
}

/// Exact causal snapshot of all six parity axes for one lane on one bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParityStepSnapshot {
    pub bar_index: usize,
    pub decision_time: UtcTimestamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_time: Option<UtcTimestamp>,
    pub status: ParityLaneStepStatus,
    pub signal: ParitySignal,
    pub target_weight: Weight,
    pub order_admissible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_price: Option<PriceKrw>,
    pub fee: QuoteAmount,
    /// Embedded price/slippage cost in KRW (diagnostic already reflected in price).
    pub embedded_cost: SignedAmount,
    /// Combined fee plus non-negative embedded price cost in KRW.
    pub fee_and_cost: QuoteAmount,
    pub executed_quantity: AssetQuantity,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    pub protection_triggered: bool,
}

/// Side-by-side snapshots of all three lanes on one decision bar.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParityStepComparison {
    pub bar_index: usize,
    pub decision_time: UtcTimestamp,
    pub backtest: ParityStepSnapshot,
    pub paper: ParityStepSnapshot,
    pub live_replay: ParityStepSnapshot,
}

/// One classified axis difference between two lanes on a single causal step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParityDifference {
    pub bar_index: usize,
    pub decision_time: UtcTimestamp,
    pub left_lane: ParityLane,
    pub right_lane: ParityLane,
    pub axis: ParityAxis,
    pub kind: ParityDifferenceKind,
    pub code: ParityDifferenceCode,
    pub left_value: String,
    pub right_value: String,
    pub explanation: String,
}

/// Pure deterministic input to [`evaluate_three_lane_parity`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParityScenario {
    pub market: MarketId,
    pub decision_interval: CandleInterval,
    pub policy: FrozenPolicyRevision,
    /// Completed candles strictly before `evaluation_bars[0]` supplying policy warmup.
    pub warmup_bars: Vec<CandleObservation>,
    /// Ordered completed candles for evaluation. The final candle acts as the
    /// execution bar for the penultimate decision candle, so at least 2 bars
    /// are required.
    pub evaluation_bars: Vec<CandleObservation>,
    pub initial_cash: QuoteAmount,
    pub costs: CostPolicy,
    pub market_rules: MarketRuleSnapshot,
    pub participation_cap: Weight,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protection: Option<PositionProtectionPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_from: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_until: Option<UtcTimestamp>,
    /// Optional per-decision-bar delayed fill receipt count (in bars) injected
    /// on the Live Replay lane to verify unresolved-order fencing.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub live_fill_delay_bars: BTreeMap<usize, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_identity: Option<ParityBuildIdentity>,
}

/// Complete deterministic report produced by [`evaluate_three_lane_parity`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ParityReport {
    pub schema_version: String,
    pub engine_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_identity: Option<ParityBuildIdentity>,
    pub input_digest: ContentHash,
    pub steps: Vec<ParityStepComparison>,
    pub differences: Vec<ParityDifference>,
    pub intentional_conservative_count: usize,
    pub unexplained_difference_count: usize,
    pub parity_report_digest: ContentHash,
}

#[derive(Serialize)]
struct ParityReportDigestView<'a> {
    schema_version: &'a str,
    engine_version: &'a str,
    build_identity: &'a Option<ParityBuildIdentity>,
    input_digest: &'a ContentHash,
    steps: &'a [ParityStepComparison],
    differences: &'a [ParityDifference],
    intentional_conservative_count: usize,
    unexplained_difference_count: usize,
}

/// Run the frozen scenario causally through Backtest, Paper, and Live Replay,
/// compare every step across all six axes, and return a content-addressed report.
///
/// # Errors
/// Rejects malformed policy revisions, invalid active windows, insufficient
/// warmup/evaluation bars, or checked arithmetic/contract failures.
pub fn evaluate_three_lane_parity(scenario: &ParityScenario) -> Result<ParityReport, LabError> {
    validate_scenario(scenario)?;
    let input_digest = ContentHash::of_value(scenario)?;
    let first_gap_index = first_evaluation_gap_index(scenario)?;

    let backtest_steps = lanes::run_backtest_lane(scenario, first_gap_index)?;
    let paper_steps = lanes::run_paper_lane(scenario)?;
    let live_steps = lanes::run_live_replay_lane(scenario)?;

    let decision_count = scenario.evaluation_bars.len() - 1;
    if backtest_steps.len() != decision_count
        || paper_steps.len() != decision_count
        || live_steps.len() != decision_count
    {
        return Err(LabError::Internal(
            "parity lanes produced mismatched decision step counts".into(),
        ));
    }

    let steps: Vec<ParityStepComparison> = backtest_steps
        .into_iter()
        .zip(paper_steps)
        .zip(live_steps)
        .map(|((backtest, paper), live_replay)| ParityStepComparison {
            bar_index: backtest.bar_index,
            decision_time: backtest.decision_time,
            backtest,
            paper,
            live_replay,
        })
        .collect();

    let differences = compare::compare_steps(scenario, &steps, first_gap_index);
    build_report(scenario, input_digest, steps, differences)
}

/// Compare already-recorded three-lane step snapshots using the canonical
/// classifier and produce a content-addressed [`ParityReport`].
///
/// Useful for auditing stored replays and for fail-closed classifier tests.
///
/// # Errors
/// Propagates validation and digest-serialization failures.
pub fn compare_recorded_steps(
    scenario: &ParityScenario,
    steps: Vec<ParityStepComparison>,
) -> Result<ParityReport, LabError> {
    validate_scenario(scenario)?;
    let input_digest = ContentHash::of_value(scenario)?;
    let first_gap_index = first_evaluation_gap_index(scenario)?;
    let differences = compare::compare_steps(scenario, &steps, first_gap_index);
    build_report(scenario, input_digest, steps, differences)
}

fn build_report(
    scenario: &ParityScenario,
    input_digest: ContentHash,
    steps: Vec<ParityStepComparison>,
    differences: Vec<ParityDifference>,
) -> Result<ParityReport, LabError> {
    let intentional_conservative_count = differences
        .iter()
        .filter(|diff| diff.kind == ParityDifferenceKind::IntentionalConservative)
        .count();
    let unexplained_difference_count = differences
        .iter()
        .filter(|diff| diff.kind == ParityDifferenceKind::UnexplainedBug)
        .count();
    let schema_version = PARITY_REPORT_SCHEMA_VERSION.to_owned();
    let engine_version = ENGINE_VERSION.to_owned();
    let parity_report_digest = ContentHash::of_value(&ParityReportDigestView {
        schema_version: &schema_version,
        engine_version: &engine_version,
        build_identity: &scenario.build_identity,
        input_digest: &input_digest,
        steps: &steps,
        differences: &differences,
        intentional_conservative_count,
        unexplained_difference_count,
    })?;
    Ok(ParityReport {
        schema_version,
        engine_version,
        build_identity: scenario.build_identity.clone(),
        input_digest,
        steps,
        differences,
        intentional_conservative_count,
        unexplained_difference_count,
        parity_report_digest,
    })
}

fn validate_scenario(scenario: &ParityScenario) -> Result<(), LabError> {
    validate_frozen_policy(&scenario.policy)?;
    if scenario.evaluation_bars.len() < 2 {
        return Err(LabError::InvalidConfig(
            "parity scenario requires at least 2 evaluation bars (1 decision bar + 1 execution bar)"
                .into(),
        ));
    }
    if let (Some(from), Some(until)) = (scenario.active_from, scenario.active_until)
        && from >= until
    {
        return Err(LabError::InvalidConfig(
            "parity active_from must precede active_until".into(),
        ));
    }
    if let Some(protection) = &scenario.protection {
        protection.validate()?;
    }
    for bar in scenario
        .warmup_bars
        .iter()
        .chain(scenario.evaluation_bars.iter())
    {
        if !bar.candle.completed {
            return Err(LabError::InvalidConfig(
                "parity scenario only admits completed candles".into(),
            ));
        }
        if bar.candle.market != scenario.market.code()
            || bar.candle.interval != scenario.decision_interval
        {
            return Err(LabError::InvalidConfig(
                "parity candle market or interval differs from scenario".into(),
            ));
        }
    }
    for pair in scenario.warmup_bars.windows(2) {
        if pair[0].candle.close_time_utc != pair[1].candle.open_time_utc {
            return Err(LabError::DataGap(
                "parity warmup bars must be contiguous before evaluation".into(),
            ));
        }
    }
    if let Some(last_warmup) = scenario.warmup_bars.last()
        && scenario.evaluation_bars[0].candle.open_time_utc < last_warmup.candle.close_time_utc
    {
        return Err(LabError::InvalidConfig(
            "evaluation bars must not overlap warmup bars".into(),
        ));
    }
    for pair in scenario.evaluation_bars.windows(2) {
        if pair[1].candle.open_time_utc < pair[0].candle.close_time_utc {
            return Err(LabError::InvalidConfig(
                "evaluation bars must be strictly non-overlapping in causal order".into(),
            ));
        }
    }
    Ok(())
}

/// First index in `scenario.evaluation_bars` where a missing candle precedes
/// the bar (`open_time_utc > prior.close_time_utc`) within the policy's causal
/// warmup + evaluation window.
pub(crate) fn first_evaluation_gap_index(
    scenario: &ParityScenario,
) -> Result<Option<usize>, LabError> {
    let checkpoint = backcraft_engine::automation::AutomationCheckpoint::compile(
        &scenario.policy,
        scenario.market.clone(),
        scenario.decision_interval,
    )?;
    let required_pre_eval = checkpoint
        .evaluator
        .decision_warmup_bars()
        .saturating_sub(1);
    if required_pre_eval > 0
        && let Some(last_warmup) = scenario.warmup_bars.last()
        && scenario.evaluation_bars[0].candle.open_time_utc > last_warmup.candle.close_time_utc
    {
        return Ok(Some(0));
    }
    for index in 1..scenario.evaluation_bars.len() {
        if scenario.evaluation_bars[index].candle.open_time_utc
            > scenario.evaluation_bars[index - 1].candle.close_time_utc
        {
            return Ok(Some(index));
        }
    }
    Ok(None)
}
