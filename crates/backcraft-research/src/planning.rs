//! Typed dataset admission and frozen input planning; no strategy interpretation.

use backcraft_contracts::{
    AdmissionStatus, BacktestPreflightResponse, CandleInterval, ContentHash, DatasetId,
    DatasetSnapshot, EvidenceSnapshot, ExperimentSpec, FrozenPolicyRevision, LabError, LimitItem,
    LimitReport, MAX_DATASET_ROWS, MarketId, ModelAdmission, ModelId, PlanId, PolicyRevisionRef,
    ResolvedPlan, RuleProvenance, StrategyKind, StrategySpec, UtcTimestamp, Weight, active_limits,
    experiment_config_digest, model_event_count, request_size,
};
use backcraft_engine::evidence::EvidenceEvaluator;
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Serialize)]
struct InputProjection<'a> {
    config_digest: &'a ContentHash,
    dataset_digests: &'a [(DatasetId, ContentHash)],
    evidence_digest: &'a Option<ContentHash>,
}

/// Resolve exact frozen policy bodies and inputs without accessing mutable registry heads.
/// # Errors
/// Rejects altered definitions, missing selections, or invalid data closure.
pub fn resolve_with_policies(
    spec: &ExperimentSpec,
    datasets: &[DatasetSnapshot],
    evidence: Option<&EvidenceSnapshot>,
    policies: &[FrozenPolicyRevision],
) -> Result<ResolvedPlan, LabError> {
    validate_input_closure(spec, datasets, evidence)?;
    let config_digest = experiment_config_digest(spec, policies)?;
    let selections = planning_selections(spec, policies)?;
    let dataset_hashes = datasets
        .iter()
        .map(|d| (d.manifest.id.clone(), d.manifest.semantic_digest.clone()))
        .collect::<Vec<_>>();
    let evidence_digest = evidence.map(|e| e.digest.clone());
    let input_digest = ContentHash::of_value(&InputProjection {
        config_digest: &config_digest,
        dataset_digests: &dataset_hashes,
        evidence_digest: &evidence_digest,
    })?;
    let evaluator = EvidenceEvaluator::new(evidence, spec.pit_policy)?;
    let mut admissions = Vec::new();
    let mut estimated_events = 0_u64;
    let mut max_model_events = 0_u64;
    for market in &spec.markets {
        for selection in &selections {
            let model_id = match &selection.reference {
                Some(reference) => ModelId::from_seed(&serde_json::to_string(&(
                    market,
                    reference,
                    &config_digest,
                ))?),
                None => ModelId::from_seed(&serde_json::to_string(&(
                    market,
                    selection.legacy,
                    &config_digest,
                ))?),
            };
            let warmup = match selection.policy {
                Some(policy) => policy
                    .definition
                    .decision_warmup_bars_for_market(market, spec.decision_interval)?,
                None => selection.legacy_warmup,
            };
            let source_requirements = match selection.policy {
                Some(policy) => policy
                    .definition
                    .source_requirements_for_market(market, spec.decision_interval),
                None => Vec::new(),
            };
            let mut reasons = data_reasons(spec, warmup, market, datasets, &source_requirements)?;
            let evidence_strategy = selection.requires_evidence;
            let mut status = if reasons.is_empty() {
                AdmissionStatus::Eligible
            } else {
                AdmissionStatus::BlockedData
            };
            if status == AdmissionStatus::Eligible
                && evidence_strategy
                && !has_coverage(spec, market, &evaluator)?
            {
                status = AdmissionStatus::BlockedEvidence;
                reasons.push(
                    "no time-eligible STRATEGY_INPUT Evidence; performance remains null".into(),
                );
            }
            if status == AdmissionStatus::Eligible {
                let estimated = estimate_model_events(spec)?;
                max_model_events = max_model_events.max(estimated);
                estimated_events = estimated_events
                    .checked_add(estimated)
                    .ok_or_else(|| LabError::ResourceLimit("run event estimate overflow".into()))?;
            }
            admissions.push(ModelAdmission {
                model_id,
                market: market.clone(),
                strategy: selection.family,
                policy_ref: selection.reference.cloned(),
                status,
                reasons,
            });
        }
    }
    validate_run_budget(spec, admissions.len(), max_model_events, estimated_events)?;
    let warnings = base_plan_warnings(spec);
    Ok(ResolvedPlan {
        id: PlanId::from_seed(input_digest.as_str()),
        spec: spec.clone(),
        config_digest,
        input_digest,
        dataset_digests: dataset_hashes,
        evidence_digest,
        admissions,
        policy_revisions: policies.to_vec(),
        warnings,
        estimated_events,
    })
}

/// Bounded, deterministic plan warnings; the shared-capital note stays until a
/// native portfolio surface replaces the independent-account default.
fn base_plan_warnings(spec: &ExperimentSpec) -> Vec<String> {
    let mut warnings =
        vec!["HISTORICAL_REPLAY / BAR_CLOSE_ASSUMED; all fills are SIMULATED_ONLY".into()];
    if spec.capital_mode != Some(backcraft_contracts::CapitalMode::SharedPortfolio) {
        warnings.push(
            "independent cash account for each asset-strategy; not a shared-capital portfolio"
                .into(),
        );
    }
    if spec.market_rules_history.is_empty() {
        if spec.market_rules.provenance == RuleProvenance::ExplicitScenario {
            warnings.push(
                "UNVERIFIED_HISTORICAL_RULES: explicit rule scenario, not verified historical rules"
                    .into(),
            );
        }
    } else {
        let segments = spec.market_rules_history.len();
        let explicit = spec
            .market_rules_history
            .iter()
            .filter(|segment| segment.provenance == RuleProvenance::ExplicitScenario)
            .count();
        if explicit > 0 {
            warnings.push(format!(
                "UNVERIFIED_HISTORICAL_RULES: {explicit}/{segments} rule segments are explicit scenarios, not verified historical rules"
            ));
        }
    }
    warnings
}

/// Response-only warning for a latency that is not a whole number of
/// execution bars.
///
/// An order becomes eligible at the first execution open at or after
/// `decision + latency_ms` and never inside a bar, so such a latency is
/// rounded up to whole bars. The note is a lower bound that always holds; it
/// is derived from the spec when a plan is returned and is never stored, so
/// stored plan bytes and plan identity are unchanged.
#[must_use]
pub fn latency_rounding_warning(spec: &ExperimentSpec) -> Option<String> {
    let latency = spec.latency_ms;
    let bar_ms = u64::try_from(spec.execution_resolution.duration().num_milliseconds())
        .ok()
        .filter(|bar_ms| *bar_ms > 0)?;
    if latency.is_multiple_of(bar_ms) {
        return None;
    }
    let bars = latency.div_ceil(bar_ms);
    let delay_ms = bars.saturating_mul(bar_ms);
    Some(format!(
        "LATENCY_ROUNDED_UP: requested latency_ms {latency} is not a whole number of \
         execution bars ({bar_ms} ms each); strategy orders are delayed at least {delay_ms} ms: \
         no strategy order can fill before the execution bar that opens {bars} bar(s) after its \
         decision; protective exits fill at their trigger and are not delayed"
    ))
}

const MODEL_EVENT_REDUCTIONS: &[&str] = &[
    "shorten the evaluation range",
    "use coarser decision or execution intervals",
];
const RUN_EVENT_REDUCTIONS: &[&str] = &[
    "reduce markets or policy/strategy selections",
    "shorten the evaluation range",
    "use coarser decision or execution intervals",
];

fn validate_run_budget(
    spec: &ExperimentSpec,
    model_count: usize,
    max_model_events: u64,
    estimated_events: u64,
) -> Result<(), LabError> {
    let allowed = active_limits().run_events;
    if estimated_events <= allowed {
        return Ok(());
    }
    Err(LabError::RequestLimit(Box::new(LimitReport::exceeded(
        request_size(spec, model_count, max_model_events, Some(estimated_events))?,
        LimitItem::RunEvents,
        estimated_events,
        allowed,
        RUN_EVENT_REDUCTIONS,
    ))))
}

fn estimate_model_events(spec: &ExperimentSpec) -> Result<u64, LabError> {
    let estimated = model_event_count(spec)?;
    let allowed = active_limits().model_events;
    if estimated > allowed {
        return Err(LabError::RequestLimit(Box::new(LimitReport::exceeded(
            request_size(spec, model_count(spec)?, estimated, None)?,
            LimitItem::ModelEvents,
            estimated,
            allowed,
            MODEL_EVENT_REDUCTIONS,
        ))));
    }
    Ok(estimated)
}

fn model_count(spec: &ExperimentSpec) -> Result<usize, LabError> {
    let selections = spec.strategies.len() + spec.policy_selections.len();
    spec.markets
        .len()
        .checked_mul(selections)
        .ok_or_else(|| LabError::ResourceLimit("model count overflow".into()))
}

/// Estimate the backtest event budget assuming every candidate model is eligible.
/// # Errors
/// Returns an error for an invalid specification or unrepresentable event count.
pub fn preflight_experiment_spec(
    spec: &ExperimentSpec,
) -> Result<BacktestPreflightResponse, LabError> {
    spec.validate_admission()?;
    let per_model = model_event_count(spec)?;
    let model_count = model_count(spec)?;
    let run_events = per_model
        .checked_mul(
            u64::try_from(model_count)
                .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?,
        )
        .ok_or_else(|| LabError::ResourceLimit("run event estimate overflow".into()))?;
    let request_size = request_size(spec, model_count, per_model, Some(run_events))?;
    let limits = active_limits();
    let exceeded_limits: Vec<_> = [
        (
            LimitItem::ModelEvents,
            per_model,
            limits.model_events,
            MODEL_EVENT_REDUCTIONS,
        ),
        (
            LimitItem::RunEvents,
            run_events,
            limits.run_events,
            RUN_EVENT_REDUCTIONS,
        ),
    ]
    .into_iter()
    .filter(|&(_, requested, allowed, _)| requested > allowed)
    .map(|(item, requested, allowed, reductions)| {
        LimitReport::exceeded(request_size, item, requested, allowed, reductions).exceeded
    })
    .collect();
    Ok(BacktestPreflightResponse {
        request_size,
        active_limits: limits,
        within_limits: exceeded_limits.is_empty(),
        exceeded_limits,
        segment_mode_guidance: "Independent windows reset capital and policy state. Continuous segments carry both across boundaries. Internal segmentation does not raise the limits of a single run.".to_owned(),
    })
}

struct PlanningSelection<'a> {
    family: StrategyKind,
    reference: Option<&'a PolicyRevisionRef>,
    policy: Option<&'a FrozenPolicyRevision>,
    legacy: Option<&'a StrategySpec>,
    legacy_warmup: usize,
    requires_evidence: bool,
}

fn planning_selections<'a>(
    spec: &'a ExperimentSpec,
    policies: &'a [FrozenPolicyRevision],
) -> Result<Vec<PlanningSelection<'a>>, LabError> {
    if spec.schema_version == "1.0" {
        spec.strategies
            .iter()
            .map(|strategy| {
                Ok(PlanningSelection {
                    family: strategy.kind(),
                    reference: None,
                    policy: None,
                    legacy: Some(strategy),
                    legacy_warmup: strategy.warmup_bars()?,
                    requires_evidence: matches!(
                        strategy,
                        StrategySpec::S5 { .. } | StrategySpec::S1CoverageControl { .. }
                    ),
                })
            })
            .collect()
    } else {
        policies
            .iter()
            .map(|policy| {
                policy.definition.validate()?;
                Ok(PlanningSelection {
                    family: policy.family,
                    reference: Some(&policy.reference),
                    policy: Some(policy),
                    legacy: None,
                    legacy_warmup: 0,
                    requires_evidence: policy.definition.requires_evidence(),
                })
            })
            .collect()
    }
}

fn validate_input_closure(
    spec: &ExperimentSpec,
    datasets: &[DatasetSnapshot],
    evidence: Option<&EvidenceSnapshot>,
) -> Result<(), LabError> {
    spec.validate()?;
    let requested_ids: BTreeSet<_> = spec.dataset_ids.iter().collect();
    let actual_ids: BTreeSet<_> = datasets.iter().map(|d| &d.manifest.id).collect();
    if requested_ids != actual_ids || datasets.len() != spec.dataset_ids.len() {
        return Err(LabError::InputHashMismatch(
            "resolved dataset identities differ from request".into(),
        ));
    }
    if spec.evidence_snapshot_id.as_ref() != evidence.map(|e| &e.id) {
        return Err(LabError::InputHashMismatch(
            "resolved Evidence identity differs from request".into(),
        ));
    }
    let origin = datasets
        .first()
        .ok_or_else(|| LabError::InvalidConfig("no datasets".into()))?
        .manifest
        .origin;
    if datasets.iter().any(|d| d.manifest.origin != origin) {
        return Err(LabError::InvalidConfig(
            "cannot mix synthetic and observed inputs".into(),
        ));
    }
    let mut frozen_rows = BTreeSet::new();
    let mut observation_ids = BTreeSet::new();
    let mut input_rows = 0usize;
    for dataset in datasets {
        input_rows = input_rows
            .checked_add(dataset.observations.len())
            .ok_or_else(|| LabError::ResourceLimit("frozen input count overflow".into()))?;
        if input_rows > MAX_DATASET_ROWS {
            return Err(LabError::ResourceLimit(
                "combined frozen input closure exceeds 30000 rows".into(),
            ));
        }
        for row in &dataset.observations {
            if !frozen_rows.insert((
                &row.candle.market,
                row.candle.interval.duration().num_seconds(),
                row.candle.open_time_utc,
            )) || !observation_ids.insert(&row.id)
            {
                return Err(LabError::Conflict(
                    "frozen datasets overlap; select one snapshot for each market/resolution/time"
                        .into(),
                ));
            }
        }
    }
    if datasets
        .iter()
        .flat_map(|dataset| &dataset.observations)
        .flat_map(|row| &row.constituent_ids)
        .any(|id| !observation_ids.contains(id))
    {
        return Err(LabError::InvalidConfig(
            "derived dataset requires its complete source dataset closure in dataset_ids".into(),
        ));
    }
    Ok(())
}

fn data_reasons(
    spec: &ExperimentSpec,
    warmup: usize,
    market: &MarketId,
    datasets: &[DatasetSnapshot],
    source_requirements: &[(MarketId, CandleInterval, usize)],
) -> Result<Vec<String>, LabError> {
    let mut reasons = Vec::new();
    let warmup = u32::try_from(warmup)
        .map_err(|_| LabError::InvalidConfig("warmup count overflow".into()))?;
    let needed = spec.range.with_warmup(warmup, spec.decision_interval)?;
    let execution_needed = spec.range.with_warmup(1, spec.execution_resolution)?;

    // Check decision interval bars
    let decision_rows = check_prepared_stream(
        datasets,
        market,
        spec.decision_interval,
        backcraft_engine::policy_engine::SourceWindow::declared_warmup(needed, spec.range.start()),
        &mut reasons,
    );
    // Stream preparation accepts a hole that a recorded no-trade span covers,
    // but the policy evaluator observes decision bars without provider
    // coverage and refuses any hole, warm-up included. Report it now, not
    // as a DATA_GAP after compute.
    if let Some((close, open)) = decision_rows
        .as_deref()
        .and_then(backcraft_engine::policy_engine::first_stream_gap)
    {
        push_reason(
            &mut reasons,
            format!(
                "BLOCKED_DATA[DATA_GAP]: market={market} interval={:?} window=[{}..{}) - decision stream is not continuous: {}; the policy needs contiguous decision bars through its {warmup}-bar warm-up, so choose a range whose decision window (range plus warm-up) excludes this span",
                spec.decision_interval,
                needed.start(),
                needed.end(),
                backcraft_engine::policy_engine::describe_missing_bars(
                    datasets,
                    &market.code(),
                    spec.decision_interval,
                    close,
                    open,
                ),
            ),
        );
    }

    // Check execution resolution bars
    let execution_rows = check_prepared_stream(
        datasets,
        market,
        spec.execution_resolution,
        execution_needed,
        &mut reasons,
    );

    if spec.capital_mode != Some(backcraft_contracts::CapitalMode::SharedPortfolio) {
        // Per-model ledgers persist decision and execution bars by stored
        // observation id; a bar resampled at run time has no stored row.
        for (role, interval) in [
            ("decision", spec.decision_interval),
            ("execution", spec.execution_resolution),
        ] {
            if !has_stored_stream(datasets, market, interval) {
                push_reason(
                    &mut reasons,
                    format!(
                        "BLOCKED_DATA[INTERVAL_NOT_STORED]: market={market} interval={interval:?} - no dataset in dataset_ids stores {interval:?} bars for {market}, and {role} bars must be stored observations; collect {interval:?} data (or derive a stored {interval:?} dataset) and add it to dataset_ids. Indicator sources (interval=...) may still be resampled"
                    ),
                );
            }
        }
        // The engine never fills or decides across a missing execution bar
        // (and never fabricates one), so a hole inside the execution window
        // makes the window unrunnable. Report it now, not after compute.
        if let Some((close, open)) = execution_rows
            .as_deref()
            .and_then(backcraft_engine::policy_engine::first_stream_gap)
        {
            push_reason(
                &mut reasons,
                format!(
                    "BLOCKED_DATA[DATA_GAP]: market={market} interval={:?} window=[{}..{}) - execution stream is not continuous: {}; the backtest neither decides nor fills across a missing execution bar, so choose a range whose execution window (range plus one prior execution bar) excludes this span",
                    spec.execution_resolution,
                    execution_needed.start(),
                    execution_needed.end(),
                    backcraft_engine::policy_engine::describe_missing_bars(
                        datasets,
                        &market.code(),
                        spec.execution_resolution,
                        close,
                        open,
                    ),
                ),
            );
        }
    }

    // Check cross-interval and cross-market indicator sources
    source_stream_reasons(spec, datasets, source_requirements, &mut reasons)?;

    Ok(reasons)
}

/// Blocked reasons for the cross-interval and cross-market indicator
/// source streams over their causal windows.
fn source_stream_reasons(
    spec: &ExperimentSpec,
    datasets: &[DatasetSnapshot],
    source_requirements: &[(MarketId, CandleInterval, usize)],
    reasons: &mut Vec<String>,
) -> Result<(), LabError> {
    for (source_market, source_interval, source_warmup) in source_requirements {
        let source_needed = backcraft_engine::policy_engine::source_causal_range(
            spec.range,
            spec.decision_interval,
            *source_interval,
            *source_warmup,
        )?;
        let source_rows = check_prepared_stream(
            datasets,
            source_market,
            *source_interval,
            backcraft_engine::policy_engine::SourceWindow::declared_warmup(
                source_needed,
                spec.range.start(),
            ),
            reasons,
        );
        // Like decision bars, source bars are fed to their indicator without
        // provider coverage, so a hole a no-trade span covers still stops the
        // run. Every prepared source bar closes by the last decision and is fed.
        if let Some((close, open)) = source_rows
            .as_deref()
            .and_then(backcraft_engine::policy_engine::first_stream_gap)
        {
            push_reason(
                reasons,
                format!(
                    "BLOCKED_DATA[DATA_GAP]: market={source_market} interval={source_interval:?} window=[{}..{}) - indicator source stream is not continuous: {}; an indicator reading this source needs contiguous source bars through its {source_warmup}-bar warm-up, so choose a range whose source window excludes this span",
                    source_needed.start(),
                    source_needed.end(),
                    backcraft_engine::policy_engine::describe_missing_bars(
                        datasets,
                        &source_market.code(),
                        *source_interval,
                        close,
                        open,
                    ),
                ),
            );
        }
    }

    Ok(())
}

/// Prepare one stream as the engine will, recording a blocked reason on
/// failure. Returns the prepared rows when the stream is usable.
fn check_prepared_stream(
    datasets: &[DatasetSnapshot],
    market: &MarketId,
    interval: CandleInterval,
    window: impl Into<backcraft_engine::policy_engine::SourceWindow>,
    reasons: &mut Vec<String>,
) -> Option<Vec<backcraft_contracts::CandleObservation>> {
    let window = window.into();
    let range = window.range();
    match backcraft_engine::policy_engine::prepare_interval_bars(datasets, market, interval, window)
    {
        Ok(rows) => Some(rows),
        Err(error) => {
            let (category, detail) = match error {
                LabError::InsufficientWarmup(detail) => ("INSUFFICIENT_WARMUP", detail),
                LabError::DataGap(detail) => ("DATA_GAP", detail),
                other => ("ERROR", other.to_string()),
            };
            push_reason(
                reasons,
                format!(
                    "BLOCKED_DATA[{category}]: market={market} interval={interval:?} window=[{}..{}) - {detail}",
                    range.start(),
                    range.end(),
                ),
            );
            None
        }
    }
}

fn push_reason(reasons: &mut Vec<String>, reason: String) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}

/// Whether a frozen dataset stores native `interval` bars for `market`,
/// using the same selection rule as [`backcraft_engine::policy_engine::prepare_interval_bars`].
fn has_stored_stream(
    datasets: &[DatasetSnapshot],
    market: &MarketId,
    interval: CandleInterval,
) -> bool {
    datasets.iter().any(|dataset| {
        dataset.manifest.request.data_resolution == interval
            && dataset.manifest.request.markets.contains(market)
    })
}

fn has_coverage(
    spec: &ExperimentSpec,
    market: &MarketId,
    evaluator: &EvidenceEvaluator,
) -> Result<bool, LabError> {
    let mut time = spec.range.start();
    let base = Weight::new(rust_decimal::Decimal::ONE)?;
    while time < spec.range.end() {
        if evaluator
            .effect(market, time, base, false)?
            .coverage_available
        {
            return Ok(true);
        }
        time = UtcTimestamp(
            time.0
                .checked_add_signed(spec.decision_interval.duration())
                .ok_or_else(|| LabError::InvalidConfig("decision timestamp overflow".into()))?,
        );
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        AssetQuantity, BasisPoints, CandleInterval, CapitalMode, CostPolicy, DatasetId,
        EvidenceUnavailablePolicy, ExecutionPolicy, MarketId, MarketRuleSnapshot, PriceKrw,
        QuoteAmount, ReportClock, RuleProvenance, RuleSnapshotId, SCHEMA_VERSION, StrategySpec,
        TerminalPolicy, TickBand, UtcRange, Weight,
    };
    use rust_decimal::Decimal;

    mod decision_warmup_gap;
    mod latency_warning;
    mod source_stream_gap;

    fn sample_spec(capital_mode: Option<CapitalMode>) -> ExperimentSpec {
        let now = UtcTimestamp::now();
        let range =
            UtcRange::new(now, UtcTimestamp(now.0 + chrono::Duration::hours(4))).expect("range");
        let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps");
        let market_rules = MarketRuleSnapshot {
            id: RuleSnapshotId::new("rule-snap").expect("id"),
            provenance: RuleProvenance::ExplicitScenario,
            valid_range: range,
            observed_at: now,
            source_refs: vec!["synthetic://test".into()],
            assumption_label: "test rules".into(),
            min_notional: QuoteAmount::new(Decimal::ONE).expect("min"),
            quantity_step: AssetQuantity::new(Decimal::new(1, 4)).expect("step"),
            ticks: vec![TickBand {
                lower_bound: QuoteAmount::new(Decimal::ZERO).expect("zero"),
                tick: PriceKrw::new(Decimal::ONE).expect("one"),
            }],
            fee_schedule: None,
            trading_state: None,
            maintenance_windows: Vec::new(),
        };
        ExperimentSpec {
            schema_version: SCHEMA_VERSION.into(),
            dataset_ids: vec![DatasetId::new("dataset-KRW-BTC").expect("dataset")],
            markets: vec![MarketId::parse_upbit("KRW-BTC").expect("market")],
            range,
            strategies: vec![StrategySpec::BuyAndHold],
            policy_selections: Vec::new(),
            causal_execution: None,
            capital_mode,
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            initial_cash: QuoteAmount::new(Decimal::from(300_000)).expect("cash"),
            costs: CostPolicy {
                buy_fee_bps: zero,
                sell_fee_bps: zero,
                maker_fee_bps: zero,
                half_spread_bps: zero,
                slippage_bps: zero,
                impact_bps: zero,
                assumption_label: "test costs".into(),
                dynamic: None,
            },
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE).expect("weight"),
            },
            protection: None,
            market_rules,
            market_rules_history: Vec::new(),
            terminal_policy: TerminalPolicy::LiquidateScenario,
            evidence_snapshot_id: None,
            pit_policy: backcraft_contracts::PitPolicy::StrictPit,
            evidence_unavailable: EvidenceUnavailablePolicy::CashWithMatchedControl,
            report_clock: ReportClock {
                timezone: "UTC".into(),
                min_annualization_days: 1,
                risk_free_annual: 0.0,
            },
            seed: 42,
        }
    }

    #[test]
    fn base_plan_warnings_omits_independent_account_warning_for_shared_portfolio() {
        let spec = sample_spec(Some(CapitalMode::SharedPortfolio));
        let warnings = base_plan_warnings(&spec);
        assert!(
            !warnings
                .iter()
                .any(|w| w.contains("independent cash account")),
            "shared portfolio should not contain independent cash account warning: {warnings:?}"
        );
    }

    #[test]
    fn base_plan_warnings_includes_independent_account_warning_for_independent_models() {
        let spec = sample_spec(Some(CapitalMode::IndependentModels));
        let warnings = base_plan_warnings(&spec);
        assert!(
            warnings
                .iter()
                .any(|w| w.contains("independent cash account")),
            "independent models should contain independent cash account warning: {warnings:?}"
        );
    }
}
