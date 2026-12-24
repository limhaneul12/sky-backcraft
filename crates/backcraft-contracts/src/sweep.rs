//! Deterministic parameter-sweep expansion into exact immutable policies.
//!
//! Every expanded candidate becomes a normalized parameter map with a stable
//! digest and a full [`PolicyDefinition`]; no anonymous parameter tuple ever
//! reaches execution. Expansion is pure: identical requests expand to
//! byte-identical candidates regardless of tuple order.

use super::{
    CompactIndicatorSpec, CompactPolicySpec, CompactRuleSpec, CompactStateSpec, ContentHash,
    CostSweep, ExperimentSpec, LabError, PolicyDefinition, PolicyId, PolicyRevisionId,
    PolicyRevisionRef, ResearchDesign, ResearchSuiteRequest, StrategyKind, SuitePlanAdmission,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Bounded candidate count; larger studies split into multiple sweep requests
/// and cross-check the resource planner before admission.
pub const MAX_SWEEP_CANDIDATES: usize = 32;

/// One parameter value in a sweep axis. Lookback-style parameters take
/// integers, statistical thresholds take finite floats; decimal weights are
/// not sweepable in this first version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SweepValue {
    Integer(u32),
    Float(#[serde(deserialize_with = "super::finite_statistic")] f64),
}

impl SweepValue {
    fn normalized(&self) -> String {
        match self {
            Self::Integer(value) => value.to_string(),
            Self::Float(value) => serde_json::to_string(value).unwrap_or_default(),
        }
    }
}

/// Explicit tuple or cartesian grid sweep mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ParameterSweepMode {
    Tuples {
        tuples: Vec<BTreeMap<String, SweepValue>>,
    },
    Grid {
        axes: BTreeMap<String, Vec<SweepValue>>,
    },
}

/// Optional suite geometry evaluated together with a policy sweep. The
/// experiment must be structurally valid; its policy selections are replaced
/// by one deterministic nonpersisted placeholder while the shared planner uses
/// the separately supplied candidate count.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SweepResearchContext {
    pub experiment: ExperimentSpec,
    pub design: ResearchDesign,
    pub cost_sweep: CostSweep,
}

/// Read-only sweep admission result. Counts are calculated before any policy
/// revision is materialized in SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SweepPreflightReport {
    /// Distinct fully-applied policy bodies after semantic deduplication, or a
    /// declared upper bound when `candidate_count_exact` is false.
    pub candidate_count: u64,
    /// False only when an oversized grid was bounded from its unique axes
    /// without constructing the full semantic Cartesian product.
    pub candidate_count_exact: bool,
    /// Raw tuple count, or the exact Cartesian size before deduplication.
    pub exact_tuple_count: u64,
    pub market_count: u64,
    pub fold_count: u64,
    pub cost_scenario_count: u64,
    pub estimated_model_count: u64,
    pub estimated_event_count: u64,
    pub estimates_saturated: bool,
    pub resource_admissible: bool,
    pub reject_reason: Option<String>,
    pub notes: Vec<String>,
}

/// One expanded, immutable candidate with its normalized identity.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SweepCandidate {
    pub index: u32,
    /// Normalized parameter map; keys sort, values render canonically.
    pub parameters: BTreeMap<String, String>,
    /// Digest of the exact immutable policy body; semantically identical
    /// candidates share it even when their partial assignments differ.
    pub definition_digest: ContentHash,
    /// Exact immutable policy body the candidate freezes into.
    pub definition: PolicyDefinition,
}

/// Result of a pure sweep expansion before any persistence.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SweepPlan {
    pub family: StrategyKind,
    pub mode: ParameterSweepMode,
    pub candidates: Vec<SweepCandidate>,
    pub duplicates_suppressed: usize,
}

pub struct PreparedSweep {
    pub report: SweepPreflightReport,
    pub plan: Option<SweepPlan>,
}

#[derive(Debug, Clone, Copy)]
struct SweepShape {
    exact_tuple_count: u64,
    candidate_count: u64,
    candidate_count_exact: bool,
}

/// Calculate exact sweep and optional research-suite resource counts for a
/// custom `RULES` template without writing policy rows.
///
/// # Errors
/// Rejects invalid placeholder syntax, unbound placeholders, unused sweep axes,
/// compilation errors, or count overflow. Resource excess is returned as a
/// non-admissible report rather than an error.
pub fn preflight_rules_parameter_sweep<F>(
    template: &CompactPolicySpec,
    mode: &ParameterSweepMode,
    research: Option<&SweepResearchContext>,
    compile: F,
) -> Result<SweepPreflightReport, LabError>
where
    F: Fn(&CompactPolicySpec) -> Result<PolicyDefinition, LabError>,
{
    Ok(prepare_rules_parameter_sweep(template, mode, research, compile)?.report)
}

/// Validate, preflight, and materialize a bounded custom `RULES` parameter
/// sweep using `${param_name}` placeholder substitution across a
/// [`CompactPolicySpec`].
///
/// # Errors
/// Rejects malformed or unbound placeholders, unused sweep axes, compilation
/// failures, or count overflow.
pub fn prepare_rules_parameter_sweep<F>(
    template: &CompactPolicySpec,
    mode: &ParameterSweepMode,
    research: Option<&SweepResearchContext>,
    compile: F,
) -> Result<PreparedSweep, LabError>
where
    F: Fn(&CompactPolicySpec) -> Result<PolicyDefinition, LabError>,
{
    let placeholders = collect_rules_placeholders(template)?;
    let mut shape = analyze_rules_shape(template, mode, &placeholders, &compile)?;
    let sweep_limit = u64::try_from(MAX_SWEEP_CANDIDATES).unwrap_or(u64::MAX);
    let placeholder_digest = ContentHash::of_value(&("policy-rules-sweep-preflight-v1", template))?;
    let mut report = research_report_for_digest(placeholder_digest.clone(), shape, research)?;
    if shape.candidate_count > sweep_limit {
        report.resource_admissible = false;
        let sweep_reason = format!(
            "sweep would produce {} distinct-candidate upper bound; limit is {MAX_SWEEP_CANDIDATES}",
            shape.candidate_count
        );
        report.reject_reason = Some(match report.reject_reason.take() {
            Some(reason) => format!("{sweep_reason}; {reason}"),
            None => sweep_reason,
        });
        if !shape.candidate_count_exact {
            report.notes.push(
                "candidate_count is an upper bound from unique grid axes; the oversized semantic Cartesian product was not materialized"
                    .into(),
            );
        }
        return Ok(PreparedSweep { report, plan: None });
    }
    let plan = materialize_rules_plan(template, mode, shape, &placeholders, &compile)?;
    shape.candidate_count = u64_count(plan.candidates.len(), "candidate count")?;
    shape.candidate_count_exact = true;
    let report = research_report_for_digest(placeholder_digest, shape, research)?;
    Ok(PreparedSweep {
        report,
        plan: Some(plan),
    })
}

struct RulesPlaceholders {
    executable: BTreeSet<String>,
    name_has_placeholder: bool,
}

fn collect_rules_placeholders(template: &CompactPolicySpec) -> Result<RulesPlaceholders, LabError> {
    let mut executable = BTreeSet::new();
    for indicator in &template.indicators {
        scan_placeholders(
            &indicator.expr,
            &format!("indicators[{}].expr", indicator.id),
            &mut executable,
        )?;
    }
    for state in &template.states {
        scan_placeholders(
            &state.next,
            &format!("states[{}].next", state.id),
            &mut executable,
        )?;
    }
    for rule in &template.rules {
        scan_placeholders(
            &rule.when,
            &format!("rules[{}].when", rule.id),
            &mut executable,
        )?;
        scan_placeholders(
            &rule.target,
            &format!("rules[{}].target", rule.id),
            &mut executable,
        )?;
    }
    scan_placeholders(&template.fallback, "fallback", &mut executable)?;
    if executable.is_empty() {
        return Err(LabError::InvalidConfig(
            "rules_template must contain at least one `${param}` placeholder in an executable expression"
                .into(),
        ));
    }
    let mut name_placeholders = BTreeSet::new();
    scan_placeholders(&template.name, "name", &mut name_placeholders)?;
    let mut description_placeholders = BTreeSet::new();
    scan_placeholders(
        &template.description,
        "description",
        &mut description_placeholders,
    )?;
    for meta_name in name_placeholders
        .iter()
        .chain(description_placeholders.iter())
    {
        if !executable.contains(meta_name) {
            return Err(LabError::InvalidConfig(format!(
                "placeholder `${{{meta_name}}}` appears only in name/description and not in any executable rule or indicator expression"
            )));
        }
    }
    Ok(RulesPlaceholders {
        executable,
        name_has_placeholder: !name_placeholders.is_empty(),
    })
}

fn scan_placeholders(text: &str, path: &str, out: &mut BTreeSet<String>) -> Result<(), LabError> {
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'$' && index + 1 < bytes.len() && bytes[index + 1] == b'{' {
            let start = index + 2;
            let Some(rel_end) = text[start..].find('}') else {
                return Err(LabError::InvalidConfig(format!(
                    "unclosed `${{` placeholder in {path}"
                )));
            };
            let name = &text[start..start + rel_end];
            if !is_valid_placeholder_ident(name) {
                return Err(LabError::InvalidConfig(format!(
                    "invalid placeholder `${{{name}}}` in {path}; expected ASCII identifier"
                )));
            }
            out.insert(name.to_owned());
            index = start + rel_end + 1;
        } else {
            index += 1;
        }
    }
    Ok(())
}

fn is_valid_placeholder_ident(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if name.len() > 64 || !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
}

fn substitute_placeholders(
    text: &str,
    assignment: &BTreeMap<String, SweepValue>,
    path: &str,
) -> Result<String, LabError> {
    let bytes = text.as_bytes();
    let mut result = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'$' && index + 1 < bytes.len() && bytes[index + 1] == b'{' {
            let start = index + 2;
            let Some(rel_end) = text[start..].find('}') else {
                return Err(LabError::InvalidConfig(format!(
                    "unclosed `${{` placeholder in {path}"
                )));
            };
            let name = &text[start..start + rel_end];
            let value = assignment.get(name).ok_or_else(|| {
                LabError::InvalidConfig(format!(
                    "unbound sweep placeholder `${{{name}}}` in {path}"
                ))
            })?;
            result.push_str(&value.normalized());
            index = start + rel_end + 1;
        } else {
            let ch = text[index..].chars().next().ok_or_else(|| {
                LabError::Internal("UTF-8 boundary error while substituting placeholder".into())
            })?;
            result.push(ch);
            index += ch.len_utf8();
        }
    }
    Ok(result)
}

fn validate_rules_assignment_keys(
    keys: impl IntoIterator<Item = String>,
    required: &BTreeSet<String>,
) -> Result<(), LabError> {
    let provided: BTreeSet<String> = keys.into_iter().collect();
    if let Some(extra) = provided.difference(required).next() {
        return Err(LabError::InvalidConfig(format!(
            "sweep parameter `{extra}` is not referenced by any executable `${{{extra}}}` placeholder in rules_template"
        )));
    }
    if let Some(missing) = required.difference(&provided).next() {
        return Err(LabError::InvalidConfig(format!(
            "rules_template placeholder `${{{missing}}}` is missing from the sweep axes/tuple"
        )));
    }
    Ok(())
}

fn apply_rules_assignment(
    template: &CompactPolicySpec,
    assignment: &BTreeMap<String, SweepValue>,
    required: &BTreeSet<String>,
) -> Result<CompactPolicySpec, LabError> {
    validate_rules_assignment_keys(assignment.keys().cloned(), required)?;
    let indicators = template
        .indicators
        .iter()
        .map(|indicator| {
            Ok(CompactIndicatorSpec {
                id: indicator.id.clone(),
                expr: substitute_placeholders(
                    &indicator.expr,
                    assignment,
                    &format!("indicators[{}].expr", indicator.id),
                )?,
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    let states = template
        .states
        .iter()
        .map(|state| {
            Ok(CompactStateSpec {
                id: state.id.clone(),
                initial: state.initial,
                scope: state.scope,
                next: substitute_placeholders(
                    &state.next,
                    assignment,
                    &format!("states[{}].next", state.id),
                )?,
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    let rules = template
        .rules
        .iter()
        .map(|rule| {
            Ok(CompactRuleSpec {
                id: rule.id.clone(),
                role: rule.role,
                when: substitute_placeholders(
                    &rule.when,
                    assignment,
                    &format!("rules[{}].when", rule.id),
                )?,
                target: substitute_placeholders(
                    &rule.target,
                    assignment,
                    &format!("rules[{}].target", rule.id),
                )?,
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    Ok(CompactPolicySpec {
        name: substitute_placeholders(&template.name, assignment, "name")?,
        description: substitute_placeholders(&template.description, assignment, "description")?,
        indicators,
        states,
        rules,
        fallback: substitute_placeholders(&template.fallback, assignment, "fallback")?,
        signal_expiry: template.signal_expiry,
    })
}

fn compile_rules_candidate<F>(
    template: &CompactPolicySpec,
    assignment: &BTreeMap<String, SweepValue>,
    placeholders: &RulesPlaceholders,
    compile: &F,
) -> Result<(ContentHash, PolicyDefinition), LabError>
where
    F: Fn(&CompactPolicySpec) -> Result<PolicyDefinition, LabError>,
{
    let substituted = apply_rules_assignment(template, assignment, &placeholders.executable)?;
    let mut definition = compile(&substituted)?;
    let semantic_digest =
        ContentHash::of_value(&("policy-rules-sweep-candidate-v1", &definition.program))?;
    if !placeholders.name_has_placeholder {
        let suffix = &semantic_digest.as_str()[..12];
        let base: String = definition.name.chars().take(51).collect();
        let trimmed = base.trim_end();
        definition.name = if trimmed.is_empty() {
            format!("sweep-rules-{suffix}")
        } else {
            format!("{trimmed}-{suffix}")
        };
    }
    definition.validate()?;
    Ok((semantic_digest, definition))
}

fn analyze_rules_shape<F>(
    template: &CompactPolicySpec,
    mode: &ParameterSweepMode,
    placeholders: &RulesPlaceholders,
    compile: &F,
) -> Result<SweepShape, LabError>
where
    F: Fn(&CompactPolicySpec) -> Result<PolicyDefinition, LabError>,
{
    match mode {
        ParameterSweepMode::Tuples { tuples } => {
            if tuples.is_empty() {
                return Err(LabError::InvalidConfig(
                    "parameter sweep requires at least one tuple".into(),
                ));
            }
            let mut semantic_candidates = BTreeSet::new();
            for tuple in tuples {
                let (semantic_digest, _) =
                    compile_rules_candidate(template, tuple, placeholders, compile)?;
                semantic_candidates.insert(semantic_digest);
            }
            Ok(SweepShape {
                exact_tuple_count: u64_count(tuples.len(), "tuple count")?,
                candidate_count: u64_count(semantic_candidates.len(), "candidate count")?,
                candidate_count_exact: true,
            })
        }
        ParameterSweepMode::Grid { axes } => {
            validate_rules_assignment_keys(axes.keys().cloned(), &placeholders.executable)?;
            let mut baseline = BTreeMap::new();
            for (name, values) in axes {
                let Some(first) = values.first() else {
                    return Err(LabError::InvalidConfig(format!(
                        "sweep axis {name} must have at least one value"
                    )));
                };
                baseline.insert(name.clone(), first.clone());
            }
            let mut exact_tuple_count = 1_u64;
            let mut candidate_count = 1_u64;
            for (name, values) in axes {
                let mut unique = BTreeSet::new();
                for value in values {
                    let mut probe = baseline.clone();
                    probe.insert(name.clone(), value.clone());
                    let _ = compile_rules_candidate(template, &probe, placeholders, compile)?;
                    unique.insert(value.normalized());
                }
                exact_tuple_count = checked_count_product(
                    exact_tuple_count,
                    u64_count(values.len(), "axis value count")?,
                )?;
                candidate_count = checked_count_product(
                    candidate_count,
                    u64_count(unique.len(), "unique axis value count")?,
                )?;
            }
            Ok(SweepShape {
                exact_tuple_count,
                candidate_count,
                candidate_count_exact: false,
            })
        }
    }
}

fn materialize_rules_plan<F>(
    template: &CompactPolicySpec,
    mode: &ParameterSweepMode,
    shape: SweepShape,
    placeholders: &RulesPlaceholders,
    compile: &F,
) -> Result<SweepPlan, LabError>
where
    F: Fn(&CompactPolicySpec) -> Result<PolicyDefinition, LabError>,
{
    let mut candidates = Vec::new();
    let mut seen = BTreeSet::new();
    let mut push = |assignment: &BTreeMap<String, SweepValue>| -> Result<(), LabError> {
        let (semantic_digest, definition) =
            compile_rules_candidate(template, assignment, placeholders, compile)?;
        if !seen.insert(semantic_digest) {
            return Ok(());
        }
        let definition_digest = ContentHash::of_value(&definition)?;
        let index = u32::try_from(candidates.len())
            .map_err(|_| LabError::ResourceLimit("candidate index overflow".into()))?;
        let parameters = assignment
            .iter()
            .map(|(k, v)| (k.clone(), v.normalized()))
            .collect();
        candidates.push(SweepCandidate {
            index,
            parameters,
            definition_digest,
            definition,
        });
        Ok(())
    };
    match mode {
        ParameterSweepMode::Tuples { tuples } => {
            for assignment in tuples {
                push(assignment)?;
            }
        }
        ParameterSweepMode::Grid { axes } => {
            let unique_axes = unique_grid_axes(axes);
            for assignment in cartesian(&unique_axes) {
                push(&assignment)?;
            }
        }
    }
    if candidates.is_empty() {
        return Err(LabError::InvalidConfig(
            "parameter sweep requires at least one candidate".into(),
        ));
    }
    let duplicates_suppressed = shape
        .exact_tuple_count
        .checked_sub(u64_count(candidates.len(), "materialized candidate count")?)
        .and_then(|count| usize::try_from(count).ok())
        .ok_or_else(|| LabError::ResourceLimit("duplicate count overflow".into()))?;
    Ok(SweepPlan {
        family: StrategyKind::Other,
        mode: mode.clone(),
        candidates,
        duplicates_suppressed,
    })
}

/// Cartesian product over sorted axes; deterministic by construction.
fn cartesian(axes: &[(String, Vec<SweepValue>)]) -> Vec<BTreeMap<String, SweepValue>> {
    let mut products = vec![BTreeMap::new()];
    for (name, values) in axes {
        let mut next = Vec::new();
        for product in &products {
            for value in values {
                let mut candidate = product.clone();
                candidate.insert(name.clone(), value.clone());
                next.push(candidate);
            }
        }
        products = next;
    }
    products
}

fn unique_grid_axes(axes: &BTreeMap<String, Vec<SweepValue>>) -> Vec<(String, Vec<SweepValue>)> {
    axes.iter()
        .map(|(name, values)| {
            let mut unique = BTreeMap::new();
            for value in values {
                unique
                    .entry(value.normalized())
                    .or_insert_with(|| value.clone());
            }
            (name.clone(), unique.into_values().collect())
        })
        .collect()
}

fn research_report_for_digest(
    placeholder_digest: ContentHash,
    shape: SweepShape,
    research: Option<&SweepResearchContext>,
) -> Result<SweepPreflightReport, LabError> {
    let Some(research) = research else {
        return Ok(SweepPreflightReport {
            candidate_count: shape.candidate_count,
            candidate_count_exact: shape.candidate_count_exact,
            exact_tuple_count: shape.exact_tuple_count,
            market_count: 0,
            fold_count: 0,
            cost_scenario_count: 0,
            estimated_model_count: 0,
            estimated_event_count: 0,
            estimates_saturated: false,
            resource_admissible: true,
            reject_reason: None,
            notes: Vec::new(),
        });
    };
    let mut experiment = research.experiment.clone();
    experiment.policy_selections = vec![PolicyRevisionRef {
        policy_id: PolicyId::from_seed(&format!("sweep-preflight:{placeholder_digest}")),
        revision_id: PolicyRevisionId::from_seed(&format!("sweep-preflight:{placeholder_digest}")),
        definition_digest: placeholder_digest,
    }];
    let suite = super::plan_suite_shape(
        &ResearchSuiteRequest {
            request_id: super::RequestId::from_seed("sweep-preflight"),
            template: experiment,
            design: research.design.clone(),
            cost_sweep: research.cost_sweep.clone(),
        },
        shape.candidate_count,
    )?;
    let (resource_admissible, reject_reason) = match &suite.admission {
        SuitePlanAdmission::Admitted => (true, None),
        SuitePlanAdmission::Invalid { message } => (false, Some(message.clone())),
        SuitePlanAdmission::Rejected { violations } => (
            false,
            Some(
                violations
                    .iter()
                    .map(|violation| {
                        format!(
                            "{:?} requested {} exceeds {}",
                            violation.item, violation.requested, violation.allowed
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
        ),
    };
    Ok(SweepPreflightReport {
        candidate_count: shape.candidate_count,
        candidate_count_exact: shape.candidate_count_exact,
        exact_tuple_count: shape.exact_tuple_count,
        market_count: suite.markets,
        fold_count: suite.folds,
        cost_scenario_count: suite.cost_scenarios,
        estimated_model_count: suite.comparison_cells,
        estimated_event_count: suite.estimated_run_events,
        estimates_saturated: suite.estimates_saturated,
        resource_admissible,
        reject_reason,
        notes: suite.notes,
    })
}

fn checked_count_product(left: u64, right: u64) -> Result<u64, LabError> {
    left.checked_mul(right)
        .ok_or_else(|| LabError::ResourceLimit("sweep tuple count exceeds u64".into()))
}

fn u64_count(count: usize, label: &str) -> Result<u64, LabError> {
    u64::try_from(count).map_err(|_| LabError::ResourceLimit(format!("{label} exceeds u64")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AssetQuantity, BasisPoints, CandleInterval, CausalExecutionPolicy, CostPolicy, DatasetId,
        ExecutionPolicy, MarketId, MarketRuleSnapshot, PolicyProgram, PriceKrw, QuoteAmount,
        ReportClock, RuleProvenance, RuleSnapshotId, TerminalPolicy, TickBand, UtcRange,
        UtcTimestamp, Weight,
    };
    use rust_decimal::Decimal;

    fn int(value: u32) -> SweepValue {
        SweepValue::Integer(value)
    }

    fn research_context() -> SweepResearchContext {
        let start = UtcTimestamp::parse_rfc3339("2024-01-01T00:00:00Z").expect("start");
        let end = UtcTimestamp::parse_rfc3339("2024-01-01T06:00:00Z").expect("end");
        let range = UtcRange::new(start, end).expect("range");
        let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps");
        let placeholder_digest = ContentHash::of_bytes(b"sweep-test-placeholder");
        SweepResearchContext {
            experiment: ExperimentSpec {
                schema_version: "3.0".into(),
                dataset_ids: vec![DatasetId::new("sweep-preflight-dataset").expect("dataset")],
                markets: ["KRW-BTC", "KRW-ETH", "KRW-XRP"]
                    .into_iter()
                    .map(|market| MarketId::parse_upbit(market).expect("market"))
                    .collect(),
                range,
                policy_selections: vec![PolicyRevisionRef {
                    policy_id: PolicyId::from_seed("sweep-test-placeholder"),
                    revision_id: PolicyRevisionId::from_seed("sweep-test-placeholder"),
                    definition_digest: placeholder_digest,
                }],
                causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
                capital_mode: None,
                decision_interval: CandleInterval::H1,
                execution_resolution: CandleInterval::H1,
                latency_ms: 0,
                initial_cash: QuoteAmount::new(Decimal::from(1_000_000)).expect("cash"),
                costs: CostPolicy {
                    buy_fee_bps: zero,
                    sell_fee_bps: zero,
                    maker_fee_bps: zero,
                    half_spread_bps: zero,
                    slippage_bps: zero,
                    impact_bps: zero,
                    assumption_label: "sweep preflight fixture".into(),
                    dynamic: None,
                },
                execution: ExecutionPolicy::NextBarOpen {
                    participation_cap: Weight::new(Decimal::ONE).expect("weight"),
                },
                protection: None,
                market_rules: MarketRuleSnapshot {
                    id: RuleSnapshotId::new("sweep-preflight-rules").expect("rules"),
                    provenance: RuleProvenance::ExplicitScenario,
                    valid_range: range,
                    observed_at: start,
                    source_refs: vec!["synthetic-sweep-preflight".into()],
                    assumption_label: "sweep preflight fixture".into(),
                    min_notional: QuoteAmount::new(Decimal::ONE).expect("notional"),
                    quantity_step: AssetQuantity::new(Decimal::new(1, 4)).expect("step"),
                    ticks: vec![TickBand {
                        lower_bound: QuoteAmount::new(Decimal::ZERO).expect("lower"),
                        tick: PriceKrw::new(Decimal::ONE).expect("tick"),
                    }],
                    fee_schedule: None,
                    trading_state: None,
                    maintenance_windows: Vec::new(),
                },
                market_rules_history: Vec::new(),
                terminal_policy: TerminalPolicy::MarkToMarket,
                report_clock: ReportClock {
                    timezone: "UTC".into(),
                    min_annualization_days: 1,
                    risk_free_annual: 0.0,
                },
                seed: 17,
            },
            design: ResearchDesign::WalkForward {
                selection_bars: 2,
                evaluation_bars: 2,
                step_bars: 2,
                embargo_bars: 0,
            },
            cost_sweep: CostSweep {
                fee_bps: vec![
                    BasisPoints::new(Decimal::ONE).expect("fee one"),
                    BasisPoints::new(Decimal::from(2)).expect("fee two"),
                ],
                slippage_bps: vec![BasisPoints::new(Decimal::ONE).expect("slippage")],
            },
        }
    }

    fn stub_rules_compile(spec: &CompactPolicySpec) -> Result<PolicyDefinition, LabError> {
        let def = PolicyDefinition {
            schema_version: crate::POLICY_SCHEMA_VERSION.into(),
            name: spec.name.clone(),
            description: spec.description.clone(),
            program: PolicyProgram::Rules {
                program: crate::RulesProgram {
                    indicators: vec![crate::PolicyIndicator {
                        id: "close".into(),
                        indicator: crate::PolicyIndicatorKind::Close,
                        source_interval: None,
                        source_market: None,
                    }],
                    states: Vec::new(),
                    rules: vec![crate::PolicyRule {
                        id: format!(
                            "r_{}",
                            ContentHash::of_value(&(&spec.indicators, &spec.rules))?.as_str()[..8]
                                .to_owned()
                        ),
                        condition: crate::BoolExpr::Compare {
                            comparison: crate::CompareOp::Gt,
                            left: crate::NumericExpr::Indicator { id: "close".into() },
                            right: crate::NumericExpr::Constant { value: 0.0 },
                        },
                        target: crate::PolicyTarget::Weight {
                            value: crate::NumericExpr::Constant { value: 1.0 },
                        },
                    }],
                    fallback: crate::PolicyTarget::Hold,
                    signal_expiry: crate::PolicySignalExpiry::EndOfRange,
                    condition_roles: Vec::new(),
                },
            },
        };
        def.validate()?;
        Ok(def)
    }

    #[test]
    fn rules_sweep_validates_placeholders_rejects_unused_axes_and_bounds_oversized_grids() {
        let valid_template = CompactPolicySpec {
            name: "Turnover Breakout".into(),
            description: "Sweepable rules template".into(),
            indicators: vec![
                CompactIndicatorSpec {
                    id: "qt_sma".into(),
                    expr: "sma(quote_turnover, ${lookback})".into(),
                },
                CompactIndicatorSpec {
                    id: "px".into(),
                    expr: "close".into(),
                },
            ],
            states: Vec::new(),
            rules: vec![CompactRuleSpec {
                id: "enter".into(),
                role: None,
                when: "px > ${min_px} and qt_sma > 0".into(),
                target: "1.0".into(),
            }],
            fallback: "HOLD".into(),
            signal_expiry: None,
        };

        // Unused sweep axis fails closed.
        let unused_axis = ParameterSweepMode::Grid {
            axes: BTreeMap::from([
                ("lookback".into(), vec![int(5), int(10)]),
                ("min_px".into(), vec![SweepValue::Float(100.0)]),
                ("dead_axis".into(), vec![int(1), int(2)]),
            ]),
        };
        assert!(matches!(
            prepare_rules_parameter_sweep(&valid_template, &unused_axis, None, stub_rules_compile),
            Err(LabError::InvalidConfig(_))
        ));

        // Unbound placeholder fails closed.
        let unbound = ParameterSweepMode::Grid {
            axes: BTreeMap::from([("lookback".into(), vec![int(5), int(10)])]),
        };
        assert!(matches!(
            prepare_rules_parameter_sweep(&valid_template, &unbound, None, stub_rules_compile),
            Err(LabError::InvalidConfig(_))
        ));

        // Placeholder appearing only in metadata (name/description) fails closed.
        let mut meta_only = valid_template.clone();
        meta_only.name = "Strategy ${ghost}".into();
        assert!(matches!(
            prepare_rules_parameter_sweep(&meta_only, &unbound, None, stub_rules_compile),
            Err(LabError::InvalidConfig(_))
        ));

        // Malformed placeholder fails closed.
        let mut malformed = valid_template.clone();
        malformed.rules[0].when = "px > ${min_px".into();
        assert!(matches!(
            prepare_rules_parameter_sweep(&malformed, &unbound, None, stub_rules_compile),
            Err(LabError::InvalidConfig(_))
        ));

        // Oversized grid (>32) keeps joint research counts without materializing.
        let oversized = ParameterSweepMode::Grid {
            axes: BTreeMap::from([
                ("lookback".into(), (2..=11).map(int).collect()),
                (
                    "min_px".into(),
                    (1..=10).map(|v| SweepValue::Float(f64::from(v))).collect(),
                ),
            ]),
        };
        let context = research_context();
        let prepared = prepare_rules_parameter_sweep(
            &valid_template,
            &oversized,
            Some(&context),
            stub_rules_compile,
        )
        .expect("oversized rules sweep returns report");
        assert!(!prepared.report.resource_admissible);
        assert!(prepared.plan.is_none());
        assert_eq!(prepared.report.exact_tuple_count, 100);
        assert_eq!(prepared.report.candidate_count, 100);
        assert_eq!(prepared.report.market_count, 3);
        assert_eq!(prepared.report.fold_count, 2);
        assert_eq!(prepared.report.cost_scenario_count, 2);
    }
}
