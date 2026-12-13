//! Pure deterministic research-suite geometry and selection decisions.

pub mod counterfactual;

use backcraft_contracts::{
    CandidateEliminationReason, ContentHash, CostPolicy, DatasetSnapshot, EligibleEvidence,
    EliminatedCandidate, EvidenceSnapshot, ExperimentSpec, FrozenPolicyRevision,
    FrozenResearchSuite, LabError, MAX_RUN_EVENTS, MAX_SUITE_CELLS, MAX_SUITE_FOLDS,
    MAX_SUITE_RUNS, MAX_SUITE_SCENARIOS, ModelStatus, ObservationId, PolicyRevisionRef,
    ResearchAssumptionsProvenance, ResearchDesign, ResearchSuiteRequest, ResolvedPlan, RunId,
    RunModelComparison, SuiteCase, SuiteCaseId, SuiteCaseStatus, SuiteId, SuitePhase, SuiteRecord,
    SuiteSummary, UtcRange, Weight, add_bars, plan_suite_shape, strategy_binding,
    validate_frozen_policy,
};
use backcraft_engine::evidence::EvidenceEvaluator;
use rust_decimal::Decimal;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

pub use backcraft_contracts::{
    CandidateEliminationReason as ResearchEliminationReason,
    EliminatedCandidate as FoldElimination, PLANNED_BYTES_PER_EVENT,
    ResearchAssumptionsProvenance as SuiteAssumptionsProvenance, UnavailableCandidate,
};

#[cfg(test)]
mod cross_market_tests;
#[cfg(test)]
mod mtf_admission_tests;
#[cfg(test)]
mod tests;

/// Fully expanded, effect-free suite geometry used during preflight.
#[derive(Debug, Clone, Serialize)]
pub struct ResearchGeometry {
    pub scenarios: Vec<CostPolicy>,
    pub folds: Vec<backcraft_contracts::WalkForwardFold>,
    pub planned_runs: u32,
    pub planned_comparison_cells: u32,
    pub estimated_events: u64,
    pub unused_tail: Option<UtcRange>,
}

/// Read-only resource plan for one suite request. Shared formulas with
/// [`expand_geometry`] keep planner/create estimate drift minimal.
///
/// # Errors
/// Returns the create-time validation error for structurally invalid requests.
pub fn plan_suite(
    request: &ResearchSuiteRequest,
) -> Result<backcraft_contracts::SuitePlanReport, LabError> {
    let candidates = u64::try_from(request.template.policy_selections.len())
        .map_err(|_| LabError::ResourceLimit("candidate count exceeds u64".into()))?;
    let shape = plan_suite_shape(request, candidates)?;
    Ok(backcraft_contracts::SuitePlanReport {
        candidates: u32::try_from(shape.candidates)
            .map_err(|_| LabError::ResourceLimit("candidate count exceeds u32".into()))?,
        markets: u32::try_from(shape.markets)
            .map_err(|_| LabError::ResourceLimit("market count exceeds u32".into()))?,
        folds: u32::try_from(shape.folds)
            .map_err(|_| LabError::ResourceLimit("fold count exceeds u32".into()))?,
        cost_scenarios: u32::try_from(shape.cost_scenarios)
            .map_err(|_| LabError::ResourceLimit("scenario count exceeds u32".into()))?,
        planned_runs: shape.planned_runs,
        comparison_cells: shape.comparison_cells,
        estimated_model_events: shape.estimated_model_events,
        estimated_run_events: shape.estimated_run_events,
        estimated_storage_bytes: shape.estimated_storage_bytes,
        admission: shape.admission,
        suggestions: shape.suggestions,
        notes: shape.notes,
    })
}

/// Deterministic fold-selection decision committed before evaluation admission.
#[derive(Debug, Clone, Serialize)]
pub struct SelectionOutcome {
    pub winner: Option<PolicyRevisionRef>,
    pub selection_digest: ContentHash,
    pub unavailable: Vec<UnavailableCandidate>,
    pub total_candidates: u32,
    pub eligible_candidates: u32,
    pub eliminated: Vec<EliminatedCandidate>,
}

/// Apply a deterministic [`SelectionOutcome`] onto its uncommitted fold.
pub fn apply_selection_outcome(
    fold: &mut backcraft_contracts::WalkForwardFold,
    outcome: &SelectionOutcome,
) {
    fold.winner.clone_from(&outcome.winner);
    fold.selection_digest = Some(outcome.selection_digest.clone());
    fold.unavailable_candidates.clone_from(&outcome.unavailable);
    fold.total_candidates = Some(outcome.total_candidates);
    fold.eligible_candidates = Some(outcome.eligible_candidates);
    fold.eliminated_candidates.clone_from(&outcome.eliminated);
}

#[derive(Serialize)]
struct FrozenFoldDigestView<'a> {
    index: u32,
    selection_range: UtcRange,
    evaluation_range: UtcRange,
    winner: &'a Option<PolicyRevisionRef>,
    selection_digest: &'a Option<ContentHash>,
    unavailable_candidates: &'a [UnavailableCandidate],
}

#[derive(Serialize)]
struct FrozenGeometryDigestView<'a> {
    scenarios: &'a [CostPolicy],
    folds: Vec<FrozenFoldDigestView<'a>>,
    planned_runs: u32,
    planned_comparison_cells: u32,
    estimated_events: u64,
    unused_tail: Option<UtcRange>,
}

#[derive(Serialize)]
struct FrozenProjection<'a> {
    version: &'static str,
    request: &'a ResearchSuiteRequest,
    policy_revisions: &'a [FrozenPolicyRevision],
    geometry: FrozenGeometryDigestView<'a>,
}

#[derive(Serialize)]
struct SelectionProjection<'a> {
    version: &'static str,
    suite_id: &'a SuiteId,
    fold_index: u32,
    selection_cases: Vec<(&'a SuiteCaseId, &'a RunId, u32)>,
    winner: &'a Option<PolicyRevisionRef>,
    unavailable: &'a [UnavailableCandidate],
}

#[derive(Serialize)]
struct CausalInputProjection<'a> {
    version: &'static str,
    config: CausalConfigProjection<'a>,
    observations: Vec<CausalObservation<'a>>,
    evidence: Vec<CausalEvidence>,
}

#[derive(Serialize)]
struct CausalConfigProjection<'a> {
    spec_without_input_ids: ExperimentSpec,
    policy_revisions: &'a [FrozenPolicyRevision],
    admissions: &'a [backcraft_contracts::ModelAdmission],
}

#[derive(Serialize)]
struct CausalObservation<'a> {
    id: &'a ObservationId,
    content_digest: &'a ContentHash,
}

#[derive(Serialize)]
struct CausalEvidence {
    market: String,
    decision_time: backcraft_contracts::UtcTimestamp,
    eligible: Vec<CausalEligibleEvidence>,
}

#[derive(Serialize)]
struct CausalEligibleEvidence {
    effect: EligibleEvidence,
    version_digest: ContentHash,
}

#[derive(Debug)]
struct CandidateScore {
    reference: PolicyRevisionRef,
    exact_pnl_sum: Decimal,
    drawdown_sum: f64,
}

type ComparisonIndex<'a> = BTreeMap<(RunId, PolicyRevisionRef, String), &'a RunModelComparison>;

/// Validate and expand all cost scenarios, folds and joint resource bounds.
///
/// # Errors
/// Rejects non-v3/non-PIT templates, duplicate axes, invalid windows, overflow and joint limits.
pub fn expand_geometry(request: &ResearchSuiteRequest) -> Result<ResearchGeometry, LabError> {
    request.template.validate()?;
    if request.template.schema_version != "3.0"
        || request.template.causal_execution
            != Some(backcraft_contracts::CausalExecutionPolicy::DeclaredPolicyWarmup)
        || request.template.pit_policy != backcraft_contracts::PitPolicy::StrictPit
    {
        return Err(LabError::InvalidConfig(
            "research suites require v3 declared-policy warmup and STRICT_PIT".into(),
        ));
    }
    let scenarios = scenarios(request)?;
    let candidate_count = request.template.policy_selections.len();
    let market_count = request.template.markets.len();
    let scenario_count = scenarios.len();

    let (folds, runs, cells, unused_tail) = match request.design {
        ResearchDesign::Batch => (
            Vec::new(),
            scenario_count,
            checked_product(
                &[scenario_count, candidate_count, market_count],
                "suite cells",
            )?,
            None,
        ),
        ResearchDesign::WalkForward {
            selection_bars,
            evaluation_bars,
            step_bars,
            embargo_bars,
        } => {
            let (folds, unused_tail) = walk_forward_folds(
                &request.template,
                selection_bars,
                evaluation_bars,
                step_bars,
                embargo_bars,
            )?;
            let fold_count = folds.len();
            let runs = checked_product(&[2, fold_count, scenario_count], "suite runs")?;
            let candidate_and_winner = candidate_count.checked_add(1).ok_or_else(|| {
                LabError::ResourceLimit("suite comparison cell count overflow".into())
            })?;
            let cells = checked_product(
                &[
                    fold_count,
                    scenario_count,
                    market_count,
                    candidate_and_winner,
                ],
                "suite cells",
            )?;
            (folds, runs, cells, unused_tail)
        }
    };
    if runs > MAX_SUITE_RUNS {
        return Err(LabError::ResourceLimit(format!(
            "suite run count {runs} exceeds {MAX_SUITE_RUNS}"
        )));
    }
    if cells > MAX_SUITE_CELLS {
        return Err(LabError::ResourceLimit(format!(
            "suite comparison cell count {cells} exceeds {MAX_SUITE_CELLS}"
        )));
    }
    let estimated_events = estimate_suite_events(request, &folds, scenario_count)?;
    let event_limit = u64::try_from(MAX_RUN_EVENTS)
        .map_err(|_| LabError::ResourceLimit("run event limit is not representable".into()))?;
    if estimated_events > event_limit {
        return Err(LabError::ResourceLimit(format!(
            "aggregate suite event estimate {estimated_events} exceeds {event_limit}"
        )));
    }
    Ok(ResearchGeometry {
        scenarios,
        folds,
        planned_runs: u32_count(runs, "suite runs")?,
        planned_comparison_cells: u32_count(cells, "suite cells")?,
        estimated_events,
        unused_tail,
    })
}

/// Freeze request, exact policy bodies and expanded geometry under one stable identity.
///
/// # Errors
/// Rejects missing/reordered/altered policy bodies and any geometry preflight failure.
pub fn freeze(
    request: ResearchSuiteRequest,
    policy_revisions: Vec<FrozenPolicyRevision>,
) -> Result<FrozenResearchSuite, LabError> {
    let geometry = expand_geometry(&request)?;
    if policy_revisions.len() != request.template.policy_selections.len() {
        return Err(LabError::InputHashMismatch(
            "suite policy body count differs from candidate count".into(),
        ));
    }
    for (reference, policy) in request
        .template
        .policy_selections
        .iter()
        .zip(&policy_revisions)
    {
        validate_frozen_policy(policy)?;
        if reference != &policy.reference {
            return Err(LabError::InputHashMismatch(
                "suite policy bodies must match candidate order exactly".into(),
            ));
        }
    }
    let assumptions_provenance = ResearchAssumptionsProvenance::from_request(&request);
    let geometry_digest_view = FrozenGeometryDigestView {
        scenarios: &geometry.scenarios,
        folds: geometry
            .folds
            .iter()
            .map(|fold| FrozenFoldDigestView {
                index: fold.index,
                selection_range: fold.selection_range,
                evaluation_range: fold.evaluation_range,
                winner: &fold.winner,
                selection_digest: &fold.selection_digest,
                unavailable_candidates: &fold.unavailable_candidates,
            })
            .collect(),
        planned_runs: geometry.planned_runs,
        planned_comparison_cells: geometry.planned_comparison_cells,
        estimated_events: geometry.estimated_events,
        unused_tail: geometry.unused_tail,
    };
    let input_digest = ContentHash::of_value(&FrozenProjection {
        version: "research-suite-v1",
        request: &request,
        policy_revisions: &policy_revisions,
        geometry: geometry_digest_view,
    })?;
    Ok(FrozenResearchSuite {
        id: SuiteId::from_seed(input_digest.as_str()),
        request,
        input_digest,
        policy_revisions,
        scenarios: geometry.scenarios,
        folds: geometry.folds,
        planned_runs: geometry.planned_runs,
        planned_comparison_cells: geometry.planned_comparison_cells,
        estimated_events: geometry.estimated_events,
        unused_tail: geometry.unused_tail,
        assumptions_provenance: Some(assumptions_provenance),
    })
}

/// Hash only the v3 causal observation windows and PIT-eligible evidence inputs.
///
/// Appending or changing observations/evidence outside those windows cannot alter this digest.
/// Legacy v1/v2 plans retain their existing full-plan input digest unchanged.
/// # Errors
/// Rejects non-v3 plans, missing frozen policies, corrupt evidence or conflicting observations.
pub fn causal_input_digest(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    evidence: Option<&EvidenceSnapshot>,
) -> Result<ContentHash, LabError> {
    let cache = backcraft_engine::policy_engine::PreparedBarCache::prewarm_for_plan(
        plan,
        datasets,
        &|| false,
    );
    causal_input_digest_with_cache(plan, datasets, evidence, Some(&cache))
}

/// Hash only the v3 causal observation windows and PIT-eligible evidence inputs,
/// reusing an optional pre-warmed [`backcraft_engine::policy_engine::PreparedBarCache`].
///
/// # Errors
/// Has the same failure contract as [`causal_input_digest`].
#[expect(
    clippy::too_many_lines,
    reason = "one audit path binds declared windows and PIT evidence into a single causal identity"
)]
pub fn causal_input_digest_with_cache(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    evidence: Option<&EvidenceSnapshot>,
    bar_cache: Option<&backcraft_engine::policy_engine::PreparedBarCache>,
) -> Result<ContentHash, LabError> {
    if plan.spec.schema_version != "3.0" && plan.spec.causal_execution.is_none() {
        return Ok(plan.input_digest.clone());
    }
    if plan.spec.schema_version != "3.0"
        || plan.spec.causal_execution
            != Some(backcraft_contracts::CausalExecutionPolicy::DeclaredPolicyWarmup)
        || plan.spec.pit_policy != backcraft_contracts::PitPolicy::StrictPit
    {
        return Err(LabError::InvalidConfig(
            "causal input digest requires a v3 STRICT_PIT plan".into(),
        ));
    }
    let mut causal_spec = plan.spec.clone();
    causal_spec.dataset_ids.clear();
    causal_spec.evidence_snapshot_id = None;
    let evaluator = EvidenceEvaluator::new(evidence, plan.spec.pit_policy)?;
    let zero_weight = Weight::new(Decimal::ZERO)?;
    let mut observations = BTreeMap::<ObservationId, ContentHash>::new();
    let mut evidence_points = BTreeMap::new();
    for admission in &plan.admissions {
        if admission.status != backcraft_contracts::AdmissionStatus::Eligible {
            continue;
        }
        let market_code = admission.market.code();
        let binding = strategy_binding(plan, admission)?;
        let compiled = backcraft_engine::policy_engine::PolicyEvaluator::compile(
            binding.clone(),
            plan,
            admission.market.clone(),
            plan.spec.decision_interval,
        )?;
        let warmup = u32::try_from(compiled.decision_warmup_bars())
            .map_err(|_| LabError::ResourceLimit("policy warmup exceeds u32".into()))?;
        let decision_range = plan
            .spec
            .range
            .with_warmup(warmup, plan.spec.decision_interval)?;
        let execution_range = plan
            .spec
            .range
            .with_warmup(1, plan.spec.execution_resolution)?;
        let requires_evidence = binding
            .policy_ref()
            .and_then(|reference| {
                plan.policy_revisions
                    .iter()
                    .find(|policy| policy.reference == *reference)
            })
            .is_some_and(|policy| policy.definition.requires_evidence());
        let decision_bars = backcraft_engine::policy_engine::prepare_interval_bars_cached(
            datasets,
            &admission.market,
            plan.spec.decision_interval,
            backcraft_engine::policy_engine::SourceWindow::declared_warmup(
                decision_range,
                plan.spec.range.start(),
            ),
            bar_cache,
        )?;
        let execution_bars = backcraft_engine::policy_engine::prepare_interval_bars_cached(
            datasets,
            &admission.market,
            plan.spec.execution_resolution,
            execution_range,
            bar_cache,
        )?;
        insert_causal_observations(&mut observations, &decision_bars, |observation| {
            observation.candle.close_time_utc < plan.spec.range.end()
        })?;
        insert_causal_observations(&mut observations, &execution_bars, |_| true)?;
        for (source_market, source_interval, source_warmup) in compiled.cross_source_requirements()
        {
            let source_range = backcraft_engine::policy_engine::source_causal_range(
                plan.spec.range,
                plan.spec.decision_interval,
                source_interval,
                source_warmup,
            )?;
            let source_bars = backcraft_engine::policy_engine::prepare_interval_bars_cached(
                datasets,
                &source_market,
                source_interval,
                backcraft_engine::policy_engine::SourceWindow::declared_warmup(
                    source_range,
                    plan.spec.range.start(),
                ),
                bar_cache,
            )?;
            insert_causal_observations(&mut observations, &source_bars, |_| true)?;
        }
        if requires_evidence {
            for observation in decision_bars.iter() {
                if observation.candle.close_time_utc < plan.spec.range.end() {
                    evidence_points.insert(
                        (market_code.clone(), observation.candle.close_time_utc),
                        admission.market.clone(),
                    );
                }
            }
        }
    }
    let observations = observations
        .iter()
        .map(|(id, content_digest)| CausalObservation { id, content_digest })
        .collect();
    let version_digests = evidence
        .map(|snapshot| {
            snapshot
                .versions
                .iter()
                .map(|version| Ok((&version.revision_id, ContentHash::of_value(version)?)))
                .collect::<Result<BTreeMap<_, _>, LabError>>()
        })
        .transpose()?
        .unwrap_or_default();
    let mut causal_evidence = Vec::with_capacity(evidence_points.len());
    for ((market_code, decision_time), market) in evidence_points {
        let effect = evaluator.effect(&market, decision_time, zero_weight, false)?;
        let eligible = effect
            .eligible
            .into_iter()
            .map(|eligible| {
                let version_digest = version_digests
                    .get(&eligible.revision_id)
                    .cloned()
                    .ok_or_else(|| {
                        LabError::InputHashMismatch(
                            "eligible evidence revision is absent from frozen snapshot".into(),
                        )
                    })?;
                Ok(CausalEligibleEvidence {
                    version_digest,
                    effect: eligible,
                })
            })
            .collect::<Result<Vec<_>, LabError>>()?;
        causal_evidence.push(CausalEvidence {
            market: market_code,
            decision_time,
            eligible,
        });
    }
    ContentHash::of_value(&CausalInputProjection {
        version: "causal-input-v2-mtf-admission",
        config: CausalConfigProjection {
            spec_without_input_ids: causal_spec,
            policy_revisions: &plan.policy_revisions,
            admissions: &plan.admissions,
        },
        observations,
        evidence: causal_evidence,
    })
}

fn insert_causal_observations(
    output: &mut BTreeMap<ObservationId, ContentHash>,
    observations: &[backcraft_contracts::CandleObservation],
    include: impl Fn(&backcraft_contracts::CandleObservation) -> bool,
) -> Result<(), LabError> {
    for observation in observations
        .iter()
        .filter(|observation| include(observation))
    {
        match output.insert(observation.id.clone(), observation.content_digest.clone()) {
            Some(existing) if existing != observation.content_digest => {
                return Err(LabError::InputHashMismatch(
                    "causal observation ID has conflicting content".into(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Materialize every planned run with stable IDs; evaluation cases remain gated by a winner.
///
/// # Errors
/// Rejects corrupt frozen counts or unrepresentable indexes.
pub fn initial_cases(frozen: &FrozenResearchSuite) -> Result<Vec<SuiteCase>, LabError> {
    let mut cases =
        Vec::with_capacity(usize::try_from(frozen.planned_runs).map_err(|_| {
            LabError::ResourceLimit("planned run count is not representable".into())
        })?);
    match frozen.request.design {
        ResearchDesign::Batch => {
            for scenario_index in 0..frozen.scenarios.len() {
                push_case(
                    &mut cases,
                    frozen,
                    None,
                    SuitePhase::Batch,
                    scenario_index,
                    frozen.request.template.range,
                )?;
            }
        }
        ResearchDesign::WalkForward { .. } => {
            for fold in &frozen.folds {
                for scenario_index in 0..frozen.scenarios.len() {
                    push_case(
                        &mut cases,
                        frozen,
                        Some(fold.index),
                        SuitePhase::Selection,
                        scenario_index,
                        fold.selection_range,
                    )?;
                }
                for scenario_index in 0..frozen.scenarios.len() {
                    push_case(
                        &mut cases,
                        frozen,
                        Some(fold.index),
                        SuitePhase::Evaluation,
                        scenario_index,
                        fold.evaluation_range,
                    )?;
                }
            }
        }
    }
    if cases.len()
        != usize::try_from(frozen.planned_runs)
            .map_err(|_| LabError::ResourceLimit("planned run count is not representable".into()))?
    {
        return Err(LabError::InputHashMismatch(
            "frozen suite run count disagrees with case geometry".into(),
        ));
    }
    Ok(cases)
}

/// Derive an ordinary experiment spec for a planned case.
///
/// Selection cases retain every frozen candidate; evaluation cases use only the committed winner.
/// # Errors
/// Rejects foreign/corrupt cases, absent winners and invalid derived specs.
pub fn case_spec(record: &SuiteRecord, case: &SuiteCase) -> Result<ExperimentSpec, LabError> {
    if case.suite_id != record.frozen.id {
        return Err(LabError::Conflict(
            "suite case belongs to another suite".into(),
        ));
    }
    let scenario =
        record
            .frozen
            .scenarios
            .get(usize::try_from(case.scenario_index).map_err(|_| {
                LabError::ResourceLimit("scenario index is not representable".into())
            })?)
            .ok_or_else(|| LabError::InputHashMismatch("suite case scenario is missing".into()))?;
    validate_case_geometry(record, case)?;
    let mut spec = record.frozen.request.template.clone();
    spec.range = case.range;
    spec.costs = scenario.clone();
    match case.phase {
        SuitePhase::Batch | SuitePhase::Selection => {}
        SuitePhase::Evaluation => {
            let fold = fold(record, case.fold_index)?;
            let winner = fold.winner.clone().ok_or_else(|| {
                LabError::Conflict("evaluation cannot be admitted before winner commit".into())
            })?;
            if fold.selection_digest.is_none() {
                return Err(LabError::Conflict(
                    "evaluation cannot be admitted before selection digest commit".into(),
                ));
            }
            spec.policy_selections = vec![winner];
        }
    }
    spec.validate()?;
    Ok(spec)
}

/// Rank one fold from its completed training comparisons.
///
/// # Errors
/// Rejects incomplete/foreign/duplicate cells and exact financial inconsistencies.
pub fn select_winner(
    record: &SuiteRecord,
    fold_index: u32,
    rows: &[RunModelComparison],
) -> Result<SelectionOutcome, LabError> {
    let fold = record
        .folds
        .iter()
        .find(|fold| fold.index == fold_index)
        .ok_or_else(|| LabError::InvalidConfig("unknown walk-forward fold".into()))?;
    if fold.winner.is_some() || fold.selection_digest.is_some() {
        return Err(LabError::Conflict(
            "walk-forward fold selection is already committed".into(),
        ));
    }
    let selection_cases = selection_cases(record, fold_index)?;
    let indexed = index_training_rows(record, &selection_cases, rows)?;

    let mut scores = Vec::new();
    let mut unavailable = Vec::new();
    for candidate in &record.frozen.request.template.policy_selections {
        match candidate_score(record, candidate, &selection_cases, &indexed) {
            Ok(score) => scores.push(score),
            Err(reason) => unavailable.push(UnavailableCandidate {
                candidate: candidate.clone(),
                reason,
            }),
        }
    }
    scores.sort_by(|left, right| {
        right
            .exact_pnl_sum
            .cmp(&left.exact_pnl_sum)
            .then_with(|| left.drawdown_sum.total_cmp(&right.drawdown_sum))
            .then_with(|| left.reference.policy_id.cmp(&right.reference.policy_id))
            .then_with(|| left.reference.revision_id.cmp(&right.reference.revision_id))
    });
    let total_candidates = u32_count(
        record.frozen.request.template.policy_selections.len(),
        "selection candidate count",
    )?;
    let eligible_candidates = u32_count(scores.len(), "eligible candidate count")?;
    let winner = scores.first().map(|score| score.reference.clone());
    let mut eliminated = Vec::with_capacity(
        scores
            .len()
            .saturating_sub(1)
            .saturating_add(unavailable.len()),
    );
    if let Some(winner_score) = scores.first() {
        for (offset, runner_up) in scores.iter().skip(1).enumerate() {
            let rank = u32_count(offset + 2, "selection rank")?;
            eliminated.push(EliminatedCandidate {
                candidate: runner_up.reference.clone(),
                reason_code: CandidateEliminationReason::RankedBelowWinner,
                detail: format!(
                    "ranked #{rank} below winner {}@{} (exact_pnl_sum={} vs {}, drawdown_sum={:.6} vs {:.6})",
                    winner_score.reference.policy_id,
                    winner_score.reference.revision_id,
                    runner_up.exact_pnl_sum,
                    winner_score.exact_pnl_sum,
                    runner_up.drawdown_sum,
                    winner_score.drawdown_sum,
                ),
                selection_rank: Some(rank),
            });
        }
    }
    for item in &unavailable {
        eliminated.push(EliminatedCandidate {
            candidate: item.candidate.clone(),
            reason_code: classify_unavailable_reason(&item.reason),
            detail: item.reason.clone(),
            selection_rank: None,
        });
    }
    let selection_cases = selection_cases
        .iter()
        .map(|case| {
            Ok((
                &case.id,
                case.run_id.as_ref().ok_or_else(|| {
                    LabError::Conflict("completed selection case lacks run".into())
                })?,
                case.scenario_index,
            ))
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    let selection_digest = ContentHash::of_value(&SelectionProjection {
        version: "research-selection-v1",
        suite_id: &record.frozen.id,
        fold_index,
        selection_cases,
        winner: &winner,
        unavailable: &unavailable,
    })?;
    Ok(SelectionOutcome {
        winner,
        selection_digest,
        unavailable,
        total_candidates,
        eligible_candidates,
        eliminated,
    })
}

/// Present bounded suite progress without changing durable state.
#[must_use]
pub fn summarize(record: &SuiteRecord) -> SuiteSummary {
    let completed_runs = record
        .cases
        .iter()
        .filter(|case| case.status == SuiteCaseStatus::Completed)
        .count();
    let blocked_or_failed_runs = record
        .cases
        .iter()
        .filter(|case| {
            matches!(
                case.status,
                SuiteCaseStatus::Blocked
                    | SuiteCaseStatus::Failed
                    | SuiteCaseStatus::Cancelled
                    | SuiteCaseStatus::Interrupted
            )
        })
        .count();
    let candidates = &record.frozen.request.template.policy_selections;
    let total_candidates = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
    let selected_folds = record
        .folds
        .iter()
        .filter(|fold| fold.selection_digest.is_some())
        .cloned()
        .map(|mut fold| {
            enrich_selected_fold_provenance(&mut fold, candidates);
            fold
        })
        .collect();
    let assumptions_provenance = record
        .frozen
        .assumptions_provenance
        .clone()
        .unwrap_or_else(|| ResearchAssumptionsProvenance::from_request(&record.frozen.request));
    SuiteSummary {
        id: record.frozen.id.clone(),
        request_id: record.frozen.request.request_id.clone(),
        input_digest: record.frozen.input_digest.clone(),
        design: record.frozen.request.design.clone(),
        status: record.status,
        failure: record.failure.clone(),
        created_at: record.created_at,
        planned_runs: record.frozen.planned_runs,
        candidate_refs: candidates.clone(),
        cost_scenarios: record.frozen.scenarios.clone(),
        completed_runs: u32::try_from(completed_runs).unwrap_or(u32::MAX),
        blocked_or_failed_runs: u32::try_from(blocked_or_failed_runs).unwrap_or(u32::MAX),
        selected_folds,
        winner_consistency_ratio: fold_winner_consistency(&record.folds),
        unused_tail: record.frozen.unused_tail,
        total_candidates: Some(total_candidates),
        assumptions_provenance: Some(assumptions_provenance),
    }
}

/// Classify a deterministic candidate-unavailable detail string into a closed
/// elimination reason code.
#[must_use]
pub fn classify_unavailable_reason(reason: &str) -> CandidateEliminationReason {
    if reason.contains("Blocked") {
        CandidateEliminationReason::BlockedStatus
    } else if reason.starts_with("cell status is ") {
        CandidateEliminationReason::IncompleteStatus
    } else if reason.starts_with("missing completed cell") {
        CandidateEliminationReason::MissingCell
    } else if reason.contains("selection case has no run") {
        CandidateEliminationReason::MissingRun
    } else if reason.contains("is unavailable") || reason.contains("non-finite") {
        CandidateEliminationReason::MetricUnavailable
    } else if reason.contains("initial equity")
        || reason.contains("final equity")
        || reason.contains("overflow")
    {
        CandidateEliminationReason::AccountingInvalid
    } else {
        CandidateEliminationReason::OtherUnavailable
    }
}

fn enrich_selected_fold_provenance(
    fold: &mut backcraft_contracts::WalkForwardFold,
    candidates: &[PolicyRevisionRef],
) {
    let total = u32::try_from(candidates.len()).unwrap_or(u32::MAX);
    if fold.total_candidates.is_none() {
        fold.total_candidates = Some(total);
    }
    let unavailable_count = u32::try_from(fold.unavailable_candidates.len()).unwrap_or(u32::MAX);
    if fold.eligible_candidates.is_none() {
        fold.eligible_candidates = Some(total.saturating_sub(unavailable_count));
    }
    let expected_eliminated = candidates
        .len()
        .saturating_sub(usize::from(fold.winner.is_some()));
    if fold.eliminated_candidates.len() == expected_eliminated {
        return;
    }
    let unavailable_map: BTreeMap<&PolicyRevisionRef, &str> = fold
        .unavailable_candidates
        .iter()
        .map(|item| (&item.candidate, item.reason.as_str()))
        .collect();
    let mut derived = Vec::with_capacity(expected_eliminated);
    for candidate in candidates {
        if fold.winner.as_ref() == Some(candidate) {
            continue;
        }
        if let Some(reason) = unavailable_map.get(candidate) {
            derived.push(EliminatedCandidate {
                candidate: candidate.clone(),
                reason_code: classify_unavailable_reason(reason),
                detail: (*reason).to_owned(),
                selection_rank: None,
            });
        } else {
            derived.push(EliminatedCandidate {
                candidate: candidate.clone(),
                reason_code: CandidateEliminationReason::RankedBelowWinner,
                detail: "eligible candidate ranked below committed fold winner".to_owned(),
                selection_rank: None,
            });
        }
    }
    fold.eliminated_candidates = derived;
}

fn fold_winner_consistency(folds: &[backcraft_contracts::WalkForwardFold]) -> Option<f64> {
    let mut counts = BTreeMap::<&PolicyRevisionRef, usize>::new();
    let mut decided = 0_usize;
    for winner in folds.iter().filter_map(|fold| fold.winner.as_ref()) {
        *counts.entry(winner).or_insert(0) += 1;
        decided += 1;
    }
    let max_count = counts.into_values().max()?;
    let ratio = f64::from(u32::try_from(max_count).ok()?) / f64::from(u32::try_from(decided).ok()?);
    ratio.is_finite().then_some(ratio)
}

/// Compute overfitting-defense and cross-scenario stability metrics from a
/// suite record and its published comparison rows.
#[must_use]
pub fn evaluate_suite_stability(
    record: &SuiteRecord,
    comparisons: &[backcraft_contracts::SuiteComparisonRow],
) -> backcraft_contracts::SuiteStabilityMetrics {
    use backcraft_contracts::{MetricValue, NullReason, SuiteStabilityMetrics};
    use rust_decimal::prelude::ToPrimitive;

    let winner_consistency_ratio = fold_winner_consistency(&record.folds).map_or_else(
        || MetricValue::null(NullReason::InsufficientSamples),
        MetricValue::value,
    );

    let mut is_returns = Vec::<f64>::new();
    let mut oos_returns = Vec::<f64>::new();
    for fold in &record.folds {
        let Some(winner) = fold.winner.as_ref() else {
            continue;
        };
        for row in comparisons {
            if row.fold_index != Some(fold.index)
                || row.comparison.status != ModelStatus::Completed
                || row.comparison.policy_ref.as_ref() != Some(winner)
            {
                continue;
            }
            let Some(ret) = row.comparison.net_return.value.filter(|v| v.is_finite()) else {
                continue;
            };
            match row.phase {
                SuitePhase::Selection => is_returns.push(ret),
                SuitePhase::Evaluation => oos_returns.push(ret),
                SuitePhase::Batch => {}
            }
        }
    }

    let count_f64 = |len: usize| f64::from(u32::try_from(len).unwrap_or(1));
    let oos_retention_ratio = if is_returns.is_empty() || oos_returns.is_empty() {
        MetricValue::null(NullReason::InsufficientSamples)
    } else {
        let is_mean = is_returns.iter().sum::<f64>() / count_f64(is_returns.len());
        let oos_mean = oos_returns.iter().sum::<f64>() / count_f64(oos_returns.len());
        if is_mean.abs() <= f64::EPSILON {
            MetricValue::null(NullReason::ZeroDenominator)
        } else {
            MetricValue::value(oos_mean / is_mean)
        }
    };

    let oos_return_std_dev = if oos_returns.len() < 2 {
        MetricValue::null(NullReason::InsufficientSamples)
    } else {
        let mean = oos_returns.iter().sum::<f64>() / count_f64(oos_returns.len());
        let variance = oos_returns
            .iter()
            .map(|value| (value - mean) * (value - mean))
            .sum::<f64>()
            / count_f64(oos_returns.len() - 1);
        MetricValue::value(variance.max(0.0).sqrt())
    };

    let mut cost_buckets = BTreeMap::<u32, (f64, Vec<f64>)>::new();
    for row in comparisons {
        if row.comparison.status != ModelStatus::Completed {
            continue;
        }
        let Some(ret) = row.comparison.net_return.value.filter(|v| v.is_finite()) else {
            continue;
        };
        let total_bps = (row.costs.buy_fee_bps.get()
            + row.costs.sell_fee_bps.get()
            + Decimal::from(2_u32) * row.costs.slippage_bps.get())
        .to_f64()
        .unwrap_or(0.0);
        let entry = cost_buckets
            .entry(row.scenario_index)
            .or_insert_with(|| (total_bps, Vec::new()));
        entry.1.push(ret);
    }
    let mut scenario_means: Vec<(f64, f64)> = cost_buckets
        .into_values()
        .filter(|(_, vals)| !vals.is_empty())
        .map(|(bps, vals)| (bps, vals.iter().sum::<f64>() / count_f64(vals.len())))
        .collect();
    scenario_means.sort_by(|left, right| left.0.total_cmp(&right.0));
    let cost_drag_per_bps = match (scenario_means.first(), scenario_means.last()) {
        (Some((low_bps, low_ret)), Some((high_bps, high_ret)))
            if (high_bps - low_bps) > f64::EPSILON =>
        {
            MetricValue::value((low_ret - high_ret) / (high_bps - low_bps))
        }
        _ => MetricValue::null(NullReason::InsufficientSamples),
    };

    SuiteStabilityMetrics {
        winner_consistency_ratio,
        oos_retention_ratio,
        oos_return_std_dev,
        cost_drag_per_bps,
    }
}

fn scenarios(request: &ResearchSuiteRequest) -> Result<Vec<CostPolicy>, LabError> {
    if request.template.costs.dynamic.is_some() {
        // The engine derives slippage from the dynamic model, so swept
        // slippage_bps values would produce identical scenarios that only
        // differ in their label — a sweep must not pretend to vary cost.
        return Err(LabError::InvalidConfig(
            "cost sweep is not supported with a dynamic cost model; sweep the fixed model or omit the sweep"
                .into(),
        ));
    }
    let fees = &request.cost_sweep.fee_bps;
    let slippages = &request.cost_sweep.slippage_bps;
    if fees.is_empty() || slippages.is_empty() {
        return Err(LabError::InvalidConfig(
            "cost sweep axes must both be nonempty".into(),
        ));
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
        return Err(LabError::InvalidConfig(
            "cost sweep axes must not contain duplicates".into(),
        ));
    }
    let count = checked_product(&[fees.len(), slippages.len()], "suite scenarios")?;
    if count > MAX_SUITE_SCENARIOS {
        return Err(LabError::ResourceLimit(format!(
            "suite scenario count {count} exceeds {MAX_SUITE_SCENARIOS}"
        )));
    }
    let mut scenarios = Vec::with_capacity(count);
    for fee in fees {
        for slippage in slippages {
            let mut costs = request.template.costs.clone();
            costs.buy_fee_bps = *fee;
            costs.sell_fee_bps = *fee;
            costs.maker_fee_bps = *fee;
            costs.slippage_bps = *slippage;
            costs.assumption_label = format!(
                "research_suite fee_bps={} slippage_bps={}; {}",
                fee.get(),
                slippage.get(),
                request.template.costs.assumption_label
            );
            let mut spec = request.template.clone();
            spec.costs = costs.clone();
            spec.validate()?;
            scenarios.push(costs);
        }
    }
    Ok(scenarios)
}

fn walk_forward_folds(
    template: &ExperimentSpec,
    selection_bars: u32,
    evaluation_bars: u32,
    step_bars: u32,
    embargo_bars: u32,
) -> Result<(Vec<backcraft_contracts::WalkForwardFold>, Option<UtcRange>), LabError> {
    if selection_bars == 0 || evaluation_bars == 0 || step_bars < evaluation_bars {
        return Err(LabError::InvalidConfig(
            "walk-forward requires positive selection/evaluation and step >= evaluation bars"
                .into(),
        ));
    }
    let interval = template.decision_interval;
    let duration = interval.duration();
    let mut folds = Vec::new();
    let mut selection_start = template.range.start();
    loop {
        let selection_end = add_bars(selection_start, selection_bars, duration)?;
        let evaluation_start = add_bars(selection_end, embargo_bars, duration)?;
        let evaluation_end = add_bars(evaluation_start, evaluation_bars, duration)?;
        if evaluation_end > template.range.end() {
            break;
        }
        let index = u32_count(folds.len(), "walk-forward folds")?;
        let total_candidates = u32_count(
            template.policy_selections.len(),
            "walk-forward candidate count",
        )?;
        folds.push(backcraft_contracts::WalkForwardFold {
            index,
            selection_range: UtcRange::new(selection_start, selection_end)?,
            evaluation_range: UtcRange::new(evaluation_start, evaluation_end)?,
            winner: None,
            selection_digest: None,
            unavailable_candidates: Vec::new(),
            total_candidates: Some(total_candidates),
            eligible_candidates: None,
            eliminated_candidates: Vec::new(),
        });
        if folds.len() > MAX_SUITE_FOLDS {
            return Err(LabError::ResourceLimit(format!(
                "walk-forward fold count exceeds {MAX_SUITE_FOLDS}"
            )));
        }
        selection_start = add_bars(selection_start, step_bars, duration)?;
    }
    let last_end = folds
        .last()
        .map(|fold| fold.evaluation_range.end())
        .ok_or_else(|| {
            LabError::InvalidConfig("walk-forward range yields no complete fold".into())
        })?;
    let unused_tail = (last_end < template.range.end())
        .then(|| UtcRange::new(last_end, template.range.end()))
        .transpose()?;
    Ok((folds, unused_tail))
}

fn estimate_suite_events(
    request: &ResearchSuiteRequest,
    folds: &[backcraft_contracts::WalkForwardFold],
    scenario_count: usize,
) -> Result<u64, LabError> {
    let candidates = request.template.policy_selections.len();
    let markets = request.template.markets.len();
    match request.design {
        ResearchDesign::Batch => run_events(
            request.template.range,
            &request.template,
            checked_product(&[candidates, markets, scenario_count], "batch models")?,
        ),
        ResearchDesign::WalkForward { .. } => folds.iter().try_fold(0_u64, |total, fold| {
            let selection_models =
                checked_product(&[candidates, markets, scenario_count], "selection models")?;
            let evaluation_models =
                checked_product(&[markets, scenario_count], "evaluation models")?;
            let selection_events =
                run_events(fold.selection_range, &request.template, selection_models)?;
            let evaluation_events =
                run_events(fold.evaluation_range, &request.template, evaluation_models)?;
            total
                .checked_add(selection_events)
                .and_then(|value| value.checked_add(evaluation_events))
                .ok_or_else(|| LabError::ResourceLimit("suite event estimate overflow".into()))
        }),
    }
}

fn run_events(
    range: UtcRange,
    template: &ExperimentSpec,
    model_runs: usize,
) -> Result<u64, LabError> {
    let decision_bars = u64::try_from(range.bars(template.decision_interval)?)
        .map_err(|_| LabError::ResourceLimit("decision bar count overflow".into()))?;
    let execution_bars = u64::try_from(range.bars(template.execution_resolution)?)
        .map_err(|_| LabError::ResourceLimit("execution bar count overflow".into()))?;
    let per_model = decision_bars
        .checked_mul(12)
        .and_then(|value| value.checked_add(execution_bars))
        .ok_or_else(|| LabError::ResourceLimit("model event estimate overflow".into()))?;
    per_model
        .checked_mul(
            u64::try_from(model_runs)
                .map_err(|_| LabError::ResourceLimit("model count overflow".into()))?,
        )
        .ok_or_else(|| LabError::ResourceLimit("suite event estimate overflow".into()))
}

fn push_case(
    cases: &mut Vec<SuiteCase>,
    frozen: &FrozenResearchSuite,
    fold_index: Option<u32>,
    phase: SuitePhase,
    scenario_index: usize,
    range: UtcRange,
) -> Result<(), LabError> {
    let index = u32_count(cases.len(), "suite case index")?;
    let scenario_index = u32_count(scenario_index, "scenario index")?;
    let phase_name = match phase {
        SuitePhase::Batch => "batch",
        SuitePhase::Selection => "selection",
        SuitePhase::Evaluation => "evaluation",
    };
    let id = SuiteCaseId::from_seed(&format!(
        "{}:{index}:{fold_index:?}:{phase_name}:{scenario_index}:{}:{}",
        frozen.id,
        range.start(),
        range.end()
    ));
    cases.push(SuiteCase {
        id,
        suite_id: frozen.id.clone(),
        index,
        fold_index,
        phase,
        scenario_index,
        range,
        status: SuiteCaseStatus::Planned,
        plan_id: None,
        job_id: None,
        attempt_id: None,
        run_id: None,
        causal_input_digest: None,
        failure: None,
    });
    Ok(())
}

fn validate_case_geometry(record: &SuiteRecord, case: &SuiteCase) -> Result<(), LabError> {
    let expected = match case.phase {
        SuitePhase::Batch => {
            if case.fold_index.is_some() {
                return Err(LabError::InputHashMismatch(
                    "batch suite case must not reference a fold".into(),
                ));
            }
            record.frozen.request.template.range
        }
        SuitePhase::Selection => fold(record, case.fold_index)?.selection_range,
        SuitePhase::Evaluation => fold(record, case.fold_index)?.evaluation_range,
    };
    if case.range != expected {
        return Err(LabError::InputHashMismatch(
            "suite case range differs from frozen geometry".into(),
        ));
    }
    Ok(())
}

fn fold(
    record: &SuiteRecord,
    fold_index: Option<u32>,
) -> Result<&backcraft_contracts::WalkForwardFold, LabError> {
    let index = fold_index
        .ok_or_else(|| LabError::InputHashMismatch("walk-forward case lacks fold index".into()))?;
    record
        .folds
        .iter()
        .find(|fold| fold.index == index)
        .ok_or_else(|| {
            LabError::InputHashMismatch("walk-forward case references unknown fold".into())
        })
}

fn candidate_score(
    record: &SuiteRecord,
    candidate: &PolicyRevisionRef,
    cases: &[&SuiteCase],
    rows: &ComparisonIndex<'_>,
) -> Result<CandidateScore, String> {
    let mut exact_pnl_sum = Decimal::ZERO;
    let mut drawdown_sum = 0.0_f64;
    for case in cases {
        let run_id = case
            .run_id
            .as_ref()
            .ok_or_else(|| "selection case has no run".to_owned())?;
        for market in &record.frozen.request.template.markets {
            let row = rows
                .get(&(run_id.clone(), candidate.clone(), market.code()))
                .ok_or_else(|| format!("missing completed cell for {market}"))?;
            if row.status != ModelStatus::Completed {
                return Err(format!("cell status is {:?}", row.status));
            }
            let _reported_return = row
                .net_return
                .value
                .filter(|value| value.is_finite())
                .ok_or_else(|| "net return is unavailable".to_owned())?;
            let drawdown = row
                .max_drawdown
                .value
                .filter(|value| value.is_finite())
                .ok_or_else(|| "drawdown is unavailable".to_owned())?;
            let initial = row
                .initial_equity
                .ok_or_else(|| "initial equity is unavailable".to_owned())?;
            let final_equity = row
                .final_equity
                .ok_or_else(|| "final equity is unavailable".to_owned())?;
            let net_pnl = row
                .net_pnl
                .ok_or_else(|| "net PnL is unavailable".to_owned())?;
            if initial != record.frozen.request.template.initial_cash
                || initial.get() <= Decimal::ZERO
            {
                return Err("cell initial equity differs from frozen initial cash".into());
            }
            let expected_final = initial
                .get()
                .checked_add(net_pnl.get())
                .ok_or_else(|| "final equity arithmetic overflow".to_owned())?;
            if expected_final != final_equity.get() {
                return Err("exact final equity does not equal initial equity plus net PnL".into());
            }
            exact_pnl_sum = exact_pnl_sum
                .checked_add(net_pnl.get())
                .ok_or_else(|| "exact PnL sum overflow".to_owned())?;
            drawdown_sum += drawdown;
            if !drawdown_sum.is_finite() {
                return Err("drawdown sum is non-finite".into());
            }
        }
    }
    Ok(CandidateScore {
        reference: candidate.clone(),
        exact_pnl_sum,
        drawdown_sum,
    })
}

fn selection_cases(record: &SuiteRecord, fold_index: u32) -> Result<Vec<&SuiteCase>, LabError> {
    let mut cases = record
        .cases
        .iter()
        .filter(|case| case.fold_index == Some(fold_index) && case.phase == SuitePhase::Selection)
        .collect::<Vec<_>>();
    cases.sort_by_key(|case| (case.scenario_index, case.index));
    if cases.len() != record.frozen.scenarios.len()
        || cases.iter().any(|case| {
            !matches!(
                case.status,
                SuiteCaseStatus::Completed | SuiteCaseStatus::Blocked
            ) || case.run_id.is_none()
        })
    {
        return Err(LabError::Conflict(
            "all fold selection cases must have a terminal published run before ranking".into(),
        ));
    }
    let scenario_indexes = cases
        .iter()
        .map(|case| case.scenario_index)
        .collect::<BTreeSet<_>>();
    if scenario_indexes.len() != record.frozen.scenarios.len()
        || scenario_indexes
            .iter()
            .copied()
            .enumerate()
            .any(|(expected, actual)| u32::try_from(expected).ok() != Some(actual))
    {
        return Err(LabError::InputHashMismatch(
            "fold selection cases do not cover each frozen scenario exactly once".into(),
        ));
    }
    let run_ids = cases
        .iter()
        .filter_map(|case| case.run_id.as_ref())
        .collect::<BTreeSet<_>>();
    if run_ids.len() != cases.len() {
        return Err(LabError::InputHashMismatch(
            "fold selection cases must reference distinct runs".into(),
        ));
    }
    Ok(cases)
}

fn index_training_rows<'a>(
    record: &SuiteRecord,
    cases: &[&SuiteCase],
    rows: &'a [RunModelComparison],
) -> Result<ComparisonIndex<'a>, LabError> {
    let expected_runs = cases
        .iter()
        .filter_map(|case| case.run_id.as_ref())
        .collect::<BTreeSet<_>>();
    let candidate_set = record
        .frozen
        .request
        .template
        .policy_selections
        .iter()
        .collect::<BTreeSet<_>>();
    let market_set = record
        .frozen
        .request
        .template
        .markets
        .iter()
        .map(backcraft_contracts::MarketId::code)
        .collect::<BTreeSet<_>>();
    let mut indexed = BTreeMap::new();
    for row in rows {
        let Some(reference) = row.policy_ref.as_ref() else {
            return Err(LabError::InputHashMismatch(
                "training comparison lacks exact policy reference".into(),
            ));
        };
        if !expected_runs.contains(&row.run_id)
            || !candidate_set.contains(reference)
            || !market_set.contains(&row.market.code())
        {
            return Err(LabError::InputHashMismatch(
                "training comparison lies outside the frozen fold geometry".into(),
            ));
        }
        let key = (row.run_id.clone(), reference.clone(), row.market.code());
        if indexed.insert(key, row).is_some() {
            return Err(LabError::InputHashMismatch(
                "duplicate training comparison cell".into(),
            ));
        }
    }
    Ok(indexed)
}

fn checked_product(values: &[usize], label: &str) -> Result<usize, LabError> {
    values.iter().try_fold(1_usize, |product, value| {
        product
            .checked_mul(*value)
            .ok_or_else(|| LabError::ResourceLimit(format!("{label} overflow")))
    })
}

fn u32_count(value: usize, label: &str) -> Result<u32, LabError> {
    u32::try_from(value).map_err(|_| LabError::ResourceLimit(format!("{label} exceeds u32")))
}
