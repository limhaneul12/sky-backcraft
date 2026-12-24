use super::*;
use crate::policy_engine::test_support::{
    cash, constant, definition, long, market, revision_for, time,
};
use crate::policy_engine::tests::{
    canonical_observation, close_indicator, observation, verified_coverage,
};
use crate::policy_engine::{PolicyEvaluator, policy_source_provenance_digest};
use backcraft_contracts::policy::PolicySourceObservationRef;
use backcraft_contracts::policy::{
    BoolExpr, CompareOp, NumericExpr, PolicyConditionOutcome, PolicyConditionRole,
    PolicyConditionRoleDeclaration, PolicyIndicator, PolicyIndicatorKind, PolicyRule,
    PolicySignalExpiry, PolicyState,
};
use backcraft_contracts::{AssetQuantity, PriceKrw, QuoteAmount};
use chrono::{Duration, TimeZone, Utc};

#[test]
#[expect(
    clippy::float_cmp,
    reason = "exact integer state fixtures prove simultaneous update semantics"
)]
fn state_updates_read_one_prior_snapshot_and_commit_simultaneously() {
    let program = RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![
            PolicyState {
                id: "a".into(),
                scope: backcraft_contracts::PolicyStateScope::Global,
                initial: 1.0,
                next: NumericExpr::Add {
                    left: Box::new(NumericExpr::State { id: "b".into() }),
                    right: Box::new(constant(1.0)),
                },
            },
            PolicyState {
                id: "b".into(),
                scope: backcraft_contracts::PolicyStateScope::Global,
                initial: 2.0,
                next: NumericExpr::Add {
                    left: Box::new(NumericExpr::State { id: "a".into() }),
                    right: Box::new(constant(10.0)),
                },
            },
        ],
        rules: Vec::new(),
        fallback: PolicyTarget::Weight {
            value: NumericExpr::State { id: "a".into() },
        },
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let mut evaluator =
        RulesEvaluator::new(&definition(program), market(), CandleInterval::H1).expect("compile");
    let result = evaluator
        .observe(&observation(0, 100), cash())
        .expect("evaluate")
        .expect("ready");
    assert_eq!(result.target.get(), Decimal::ONE);
    assert_eq!(result.trace.state_before[0].value, 1.0);
    assert_eq!(result.trace.state_before[1].value, 2.0);
    assert_eq!(result.trace.state_after[0].value, 3.0);
    assert_eq!(result.trace.state_after[1].value, 11.0);
}

#[test]
fn cross_history_advances_behind_an_earlier_matching_rule() {
    let program = RulesProgram {
        indicators: vec![close_indicator()],
        states: Vec::new(),
        rules: vec![
            PolicyRule {
                id: "cash_first".into(),
                condition: BoolExpr::PositionIs {
                    state: PositionState::Cash,
                },
                target: PolicyTarget::Weight {
                    value: constant(0.0),
                },
            },
            PolicyRule {
                id: "cross".into(),
                condition: BoolExpr::CrossesBelow {
                    left: NumericExpr::Indicator { id: "close".into() },
                    right: constant(100.0),
                },
                target: PolicyTarget::Weight {
                    value: constant(1.0),
                },
            },
        ],
        fallback: PolicyTarget::Weight {
            value: constant(0.0),
        },
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let mut evaluator =
        RulesEvaluator::new(&definition(program), market(), CandleInterval::H1).expect("compile");
    assert!(
        evaluator
            .observe(&observation(0, 90), cash())
            .expect("first")
            .is_none()
    );
    let second = evaluator
        .observe(&observation(1, 110), cash())
        .expect("second")
        .expect("decision");
    assert_eq!(second.trace.matched_rule_id.as_deref(), Some("cash_first"));
    let skipped_cross = second
        .trace
        .condition_trace
        .as_ref()
        .expect("new rule condition trace")
        .iter()
        .find(|condition| condition.ast_path == "rule:cross:when")
        .expect("lower-priority cross condition");
    assert_eq!(
        skipped_cross.outcome,
        PolicyConditionOutcome::NotEvaluated(PolicyConditionReason::PriorRuleMatched)
    );
    assert_eq!(skipped_cross.engine_result, None);
    let third_bar = observation(2, 90);
    let result = evaluator
        .observe(&third_bar, long(third_bar.candle.open_time_utc))
        .expect("third")
        .expect("ready");
    assert_eq!(result.trace.matched_rule_id.as_deref(), Some("cross"));
    assert_eq!(result.target.get(), Decimal::ONE);
    let evaluated_cross = result
        .trace
        .condition_trace
        .as_ref()
        .expect("new rule condition trace")
        .iter()
        .find(|condition| condition.ast_path == "rule:cross:when")
        .expect("crossing predicate");
    assert_eq!(evaluated_cross.outcome, PolicyConditionOutcome::True);
    assert_eq!(evaluated_cross.engine_result, Some(true));
}

fn nested_trace_policy() -> (PolicyDefinition, String) {
    let rule_id = "gate";
    let root = format!("rule:{rule_id}:when");
    let policy = definition(RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![PolicyState {
            id: "memory".into(),
            scope: backcraft_contracts::PolicyStateScope::Global,
            initial: 0.25,
            next: NumericExpr::Add {
                left: Box::new(NumericExpr::State {
                    id: "memory".into(),
                }),
                right: Box::new(constant(0.25)),
            },
        }],
        rules: vec![PolicyRule {
            id: rule_id.into(),
            condition: BoolExpr::And {
                conditions: vec![
                    BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: constant(90.0),
                    },
                    BoolExpr::Or {
                        conditions: vec![
                            BoolExpr::Compare {
                                comparison: CompareOp::Lt,
                                left: NumericExpr::Indicator { id: "close".into() },
                                right: constant(90.0),
                            },
                            BoolExpr::Compare {
                                comparison: CompareOp::Gt,
                                left: NumericExpr::Indicator { id: "close".into() },
                                right: constant(95.0),
                            },
                            BoolExpr::CrossesAbove {
                                left: NumericExpr::Indicator { id: "close".into() },
                                right: constant(95.0),
                            },
                        ],
                    },
                    BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: constant(1_000.0),
                    },
                    BoolExpr::PositionIs {
                        state: PositionState::Long,
                    },
                ],
            },
            target: PolicyTarget::Weight {
                value: constant(1.0),
            },
        }],
        fallback: PolicyTarget::Weight {
            value: NumericExpr::State {
                id: "memory".into(),
            },
        },
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: vec![
            PolicyConditionRoleDeclaration {
                ast_path: format!("{root}:and:0"),
                role: PolicyConditionRole::Entry,
            },
            PolicyConditionRoleDeclaration {
                ast_path: format!("{root}:and:1"),
                role: PolicyConditionRole::Filter,
            },
            PolicyConditionRoleDeclaration {
                ast_path: format!("{root}:and:2"),
                role: PolicyConditionRole::Filter,
            },
            PolicyConditionRoleDeclaration {
                ast_path: format!("{root}:and:3"),
                role: PolicyConditionRole::Filter,
            },
        ],
    });
    (policy, root)
}

#[expect(
    clippy::float_cmp,
    reason = "binary-fraction state values lock the evaluator's exact warmup update order"
)]
#[test]
fn nested_condition_trace_preserves_short_circuit_roles_and_state_order() {
    let (policy, root) = nested_trace_policy();
    let mut evaluator =
        RulesEvaluator::new(&policy, market(), CandleInterval::H1).expect("valid role paths");
    assert!(
        evaluator
            .observe(&canonical_observation(0, 100), cash())
            .expect("first cross history bar")
            .is_none()
    );
    let result = evaluator
        .observe(&canonical_observation(1, 100), cash())
        .expect("decision")
        .expect("cross warmup completed");

    assert_eq!(result.trace.matched_rule_id, None);
    // The first cross-warmup bar advances state before decision emission.
    assert_eq!(result.target.get(), Decimal::new(5, 1));
    assert_eq!(result.trace.state_before[0].value, 0.5);
    assert_eq!(result.trace.state_after[0].value, 0.75);

    let conditions = result
        .trace
        .condition_trace
        .as_ref()
        .expect("condition trace");
    let find = |ast_path: &str| {
        conditions
            .iter()
            .find(|condition| condition.ast_path == ast_path)
            .unwrap_or_else(|| panic!("missing condition trace at {ast_path}"))
    };
    assert_eq!(find(&root).outcome, PolicyConditionOutcome::False);
    assert_eq!(find(&root).engine_result, Some(false));
    assert_eq!(
        find(&root).scope,
        PolicyConditionScope::RuleCondition {
            rule_id: "gate".into(),
        }
    );
    assert_eq!(
        find(&format!("{root}:and:0")).role,
        PolicyConditionRole::Entry
    );
    assert_eq!(
        find(&format!("{root}:and:0")).outcome,
        PolicyConditionOutcome::True
    );
    assert_eq!(
        find(&format!("{root}:and:1")).role,
        PolicyConditionRole::Filter
    );
    assert_eq!(
        find(&format!("{root}:and:1:or:0")).outcome,
        PolicyConditionOutcome::False
    );
    assert_eq!(
        find(&format!("{root}:and:1:or:1")).outcome,
        PolicyConditionOutcome::True
    );
    assert_eq!(
        find(&format!("{root}:and:1:or:2")).outcome,
        PolicyConditionOutcome::NotEvaluated(PolicyConditionReason::OrShortCircuit)
    );
    assert_eq!(find(&format!("{root}:and:1:or:2")).engine_result, None);
    assert_eq!(
        find(&format!("{root}:and:2")).outcome,
        PolicyConditionOutcome::False
    );
    assert_eq!(
        find(&format!("{root}:and:2")).role,
        PolicyConditionRole::Filter
    );
    assert_eq!(
        find(&format!("{root}:and:3")).role,
        PolicyConditionRole::Filter
    );
    assert_eq!(
        find(&format!("{root}:and:3")).outcome,
        PolicyConditionOutcome::NotEvaluated(PolicyConditionReason::AndShortCircuit)
    );

    let mut invalid_role = policy;
    let PolicyProgram::Rules { program } = &mut invalid_role.program;
    program
        .condition_roles
        .push(PolicyConditionRoleDeclaration {
            ast_path: "rule:missing:when".into(),
            role: PolicyConditionRole::Classification,
        });
    assert!(matches!(
        invalid_role.validate(),
        Err(LabError::InvalidConfig(_))
    ));
}

fn evaluate_condition_trace(
    condition: &BoolExpr,
    crosses: &BTreeMap<String, CrossSample>,
) -> Result<(bool, Vec<backcraft_contracts::PolicyConditionTrace>), LabError> {
    let indicators = BTreeMap::<String, f64>::new();
    let state = BTreeMap::<String, f64>::new();
    let context = EvalContext {
        indicators: &indicators,
        state: &state,
        actual_state: PositionState::Cash,
        actual_qty: 0.0,
        actual_weight: 0.0,
        held_bars: 0.0,
        held_seconds: 0.0,
        entry_price: 0.0,
        unrealized_return_bps: 0.0,
        trailing_drawdown_bps: 0.0,
        bar_range_bps: 0.0,
        bar_body_bps: 0.0,
        close_location: 0.5,
        execution: Some(EvalExecutionValues::default()),
        accounting: Some(EvalAccountingValues::default()),
        utc_hour: 0.0,
        utc_minute: 0.0,
        crosses,
    };
    let mut collector = ConditionTraceCollector::new(
        PolicyConditionScope::RuleCondition {
            rule_id: "trace-test".into(),
        },
        &[],
    );
    let result = eval_bool(
        condition,
        &context,
        "rule:trace-test:when",
        Some(&mut collector),
    )?;
    Ok((result, collector.entries))
}

fn condition_trace_at<'a>(
    entries: &'a [backcraft_contracts::PolicyConditionTrace],
    path: &str,
) -> Result<&'a backcraft_contracts::PolicyConditionTrace, LabError> {
    entries
        .iter()
        .find(|entry| entry.ast_path == path)
        .ok_or_else(|| LabError::Internal(format!("condition trace missing at {path}")))
}

#[test]
fn condition_trace_captures_operands_unknown_crossing_and_legacy_roundtrip() -> Result<(), LabError>
{
    let root = "rule:trace-test:when";
    let condition = BoolExpr::And {
        conditions: vec![
            BoolExpr::Compare {
                comparison: CompareOp::Gt,
                left: NumericExpr::Constant { value: 100.0 },
                right: NumericExpr::Constant { value: 90.0 },
            },
            BoolExpr::CrossesAbove {
                left: NumericExpr::Constant { value: 100.0 },
                right: NumericExpr::Constant { value: 90.0 },
            },
            BoolExpr::Compare {
                comparison: CompareOp::Lt,
                left: NumericExpr::Constant { value: 1.0 },
                right: NumericExpr::Constant { value: 2.0 },
            },
        ],
    };
    let crosses = BTreeMap::from([(
        format!("{root}:and:1"),
        CrossSample {
            previous: None,
            current: (100.0, 90.0),
        },
    )]);
    let (engine_result, trace) = evaluate_condition_trace(&condition, &crosses)?;
    assert!(!engine_result);

    let comparison_path = format!("{root}:and:0");
    let comparison_json = serde_json::to_value(condition_trace_at(&trace, &comparison_path)?)?;
    assert_eq!(
        comparison_json.get("evidence"),
        Some(&serde_json::json!({
            "kind": "COMPARISON",
            "left": 100.0,
            "comparison": "GT",
            "right": 90.0
        }))
    );

    let crossing_path = format!("{root}:and:1");
    let crossing = condition_trace_at(&trace, &crossing_path)?;
    assert_eq!(
        crossing.outcome,
        PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable)
    );
    assert_eq!(crossing.engine_result, Some(false));
    let crossing_json = serde_json::to_value(crossing)?;
    assert_eq!(
        crossing_json.get("evidence"),
        Some(&serde_json::json!({
            "kind": "CROSSING",
            "previous": null,
            "current": {"left": 100.0, "right": 90.0}
        }))
    );

    let skipped_path = format!("{root}:and:2");
    let skipped = condition_trace_at(&trace, &skipped_path)?;
    assert_eq!(
        skipped.outcome,
        PolicyConditionOutcome::NotEvaluated(PolicyConditionReason::AndShortCircuit)
    );
    let mut legacy_json = serde_json::to_value(skipped)?;
    assert!(legacy_json.get("evidence").is_none());
    legacy_json
        .as_object_mut()
        .ok_or_else(|| LabError::Internal("trace must serialize as an object".into()))?
        .remove("evidence");
    let legacy: backcraft_contracts::PolicyConditionTrace =
        serde_json::from_value(legacy_json.clone())?;
    assert_eq!(serde_json::to_value(legacy)?, legacy_json);

    let position = BoolExpr::PositionIs {
        state: PositionState::Cash,
    };
    let (_, position_trace) = evaluate_condition_trace(&position, &BTreeMap::new())?;
    let position_json =
        serde_json::to_value(condition_trace_at(&position_trace, "rule:trace-test:when")?)?;
    assert_eq!(
        position_json.get("evidence"),
        Some(&serde_json::json!({
            "kind": "POSITION",
            "expected": "CASH",
            "actual": "CASH"
        }))
    );
    Ok(())
}

#[test]
fn nested_unknown_propagates_but_known_and_or_results_dominate() -> Result<(), LabError> {
    let crosses = |path: &str| {
        BTreeMap::from([(
            path.to_owned(),
            CrossSample {
                previous: None,
                current: (100.0, 90.0),
            },
        )])
    };
    let root = "rule:trace-test:when";

    let not = BoolExpr::Not {
        condition: Box::new(BoolExpr::CrossesAbove {
            left: NumericExpr::Constant { value: 100.0 },
            right: NumericExpr::Constant { value: 90.0 },
        }),
    };
    let (not_engine, not_trace) =
        evaluate_condition_trace(&not, &crosses("rule:trace-test:when:not"))?;
    assert!(not_engine);
    assert_eq!(
        condition_trace_at(&not_trace, root)?.outcome,
        PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable)
    );
    assert_eq!(
        condition_trace_at(&not_trace, root)?.engine_result,
        Some(true)
    );

    let and = BoolExpr::And {
        conditions: vec![
            not.clone(),
            BoolExpr::Compare {
                comparison: CompareOp::Gt,
                left: NumericExpr::Constant { value: 100.0 },
                right: NumericExpr::Constant { value: 1_000.0 },
            },
        ],
    };
    let (and_engine, and_trace) =
        evaluate_condition_trace(&and, &crosses("rule:trace-test:when:and:0:not"))?;
    assert!(!and_engine);
    assert_eq!(
        condition_trace_at(&and_trace, root)?.outcome,
        PolicyConditionOutcome::False
    );
    assert_eq!(
        condition_trace_at(&and_trace, root)?.engine_result,
        Some(false)
    );
    assert_eq!(
        condition_trace_at(&and_trace, "rule:trace-test:when:and:0")?.outcome,
        PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable)
    );

    let or = BoolExpr::Or {
        conditions: vec![
            BoolExpr::CrossesAbove {
                left: NumericExpr::Constant { value: 100.0 },
                right: NumericExpr::Constant { value: 90.0 },
            },
            BoolExpr::Compare {
                comparison: CompareOp::Gt,
                left: NumericExpr::Constant { value: 100.0 },
                right: NumericExpr::Constant { value: 90.0 },
            },
        ],
    };
    let (or_engine, or_trace) =
        evaluate_condition_trace(&or, &crosses("rule:trace-test:when:or:0"))?;
    assert!(or_engine);
    assert_eq!(
        condition_trace_at(&or_trace, root)?.outcome,
        PolicyConditionOutcome::True
    );
    assert_eq!(
        condition_trace_at(&or_trace, root)?.engine_result,
        Some(true)
    );

    let numeric_if = BoolExpr::Compare {
        comparison: CompareOp::Gt,
        left: NumericExpr::If {
            condition: Box::new(BoolExpr::CrossesAbove {
                left: NumericExpr::Constant { value: 100.0 },
                right: NumericExpr::Constant { value: 90.0 },
            }),
            then_value: Box::new(NumericExpr::Constant { value: 50.0 }),
            else_value: Box::new(NumericExpr::Constant { value: 120.0 }),
        },
        right: NumericExpr::Constant { value: 90.0 },
    };
    let (if_engine, if_trace) =
        evaluate_condition_trace(&numeric_if, &crosses("rule:trace-test:when:left:if"))?;
    assert!(if_engine);
    assert_eq!(
        condition_trace_at(&if_trace, root)?.outcome,
        PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable)
    );
    assert_eq!(
        condition_trace_at(&if_trace, root)?.engine_result,
        Some(true)
    );
    Ok(())
}

fn scoped_guard_policy() -> PolicyDefinition {
    let numeric_guard = |then_value, else_value| NumericExpr::If {
        condition: Box::new(BoolExpr::CrossesAbove {
            left: NumericExpr::Indicator { id: "close".into() },
            right: constant(90.0),
        }),
        then_value: Box::new(constant(then_value)),
        else_value: Box::new(constant(else_value)),
    };
    definition(RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![PolicyState {
            id: "memory".into(),
            scope: backcraft_contracts::PolicyStateScope::Global,
            initial: 0.0,
            next: numeric_guard(1.0, 0.25),
        }],
        rules: vec![PolicyRule {
            id: "entry".into(),
            condition: BoolExpr::PositionIs {
                state: PositionState::Cash,
            },
            target: PolicyTarget::Weight {
                value: numeric_guard(1.0, 0.5),
            },
        }],
        fallback: PolicyTarget::Weight {
            value: numeric_guard(1.0, 0.75),
        },
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    })
}

fn scoped_guard_crosses() -> BTreeMap<String, CrossSample> {
    [
        "state:memory:next:if",
        "rule:entry:target:if",
        "fallback:if",
    ]
    .into_iter()
    .map(|path| {
        (
            path.to_owned(),
            CrossSample {
                previous: None,
                current: (100.0, 90.0),
            },
        )
    })
    .collect()
}

#[test]
fn state_and_selected_target_guards_keep_scope_and_unknown_result() -> Result<(), LabError> {
    let policy = scoped_guard_policy();
    let crosses = scoped_guard_crosses();
    let indicators = BTreeMap::from([("close".to_owned(), 100.0)]);
    let state = BTreeMap::from([("memory".to_owned(), 0.0)]);
    let context = EvalContext {
        indicators: &indicators,
        state: &state,
        actual_state: PositionState::Cash,
        actual_qty: 0.0,
        actual_weight: 0.0,
        held_bars: 0.0,
        held_seconds: 0.0,
        entry_price: 0.0,
        unrealized_return_bps: 0.0,
        trailing_drawdown_bps: 0.0,
        bar_range_bps: 0.0,
        bar_body_bps: 0.0,
        close_location: 0.5,
        execution: Some(EvalExecutionValues::default()),
        accounting: Some(EvalAccountingValues::default()),
        utc_hour: 0.0,
        utc_minute: 0.0,
        crosses: &crosses,
    };
    let evaluator = RulesEvaluator::new(&policy, market(), CandleInterval::H1)?;
    let (_, _, state_trace) = evaluator.evaluate_next_state(&context)?;
    assert_eq!(state_trace.len(), 1);
    assert_eq!(
        state_trace[0].scope,
        PolicyConditionScope::StateTransition {
            state_id: "memory".into(),
        }
    );
    assert_eq!(state_trace[0].role, PolicyConditionRole::Unspecified);
    assert_eq!(
        state_trace[0].outcome,
        PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable)
    );
    assert_eq!(state_trace[0].engine_result, Some(false));

    let (matched, target, target_trace) = evaluator.evaluate_rules_with_trace(&context)?;
    assert_eq!(matched.as_deref(), Some("entry"));
    assert_eq!(target.to_bits(), 0.5_f64.to_bits());
    let target_guard = condition_trace_at(&target_trace, "rule:entry:target:if")?;
    assert_eq!(
        target_guard.scope,
        PolicyConditionScope::RuleTarget {
            rule_id: "entry".into(),
        }
    );
    assert_eq!(target_guard.role, PolicyConditionRole::Unspecified);
    assert_eq!(
        target_guard.outcome,
        PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable,)
    );
    assert_eq!(target_guard.engine_result, Some(false));
    Ok(())
}

#[test]
fn skipped_target_and_fallback_guards_are_not_evaluated() -> Result<(), LabError> {
    let policy = scoped_guard_policy();
    let crosses = scoped_guard_crosses();
    let indicators = BTreeMap::from([("close".to_owned(), 100.0)]);
    let state = BTreeMap::from([("memory".to_owned(), 0.0)]);
    let context = EvalContext {
        indicators: &indicators,
        state: &state,
        actual_state: PositionState::Cash,
        actual_qty: 0.0,
        actual_weight: 0.0,
        held_bars: 0.0,
        held_seconds: 0.0,
        entry_price: 0.0,
        unrealized_return_bps: 0.0,
        trailing_drawdown_bps: 0.0,
        bar_range_bps: 0.0,
        bar_body_bps: 0.0,
        close_location: 0.5,
        execution: Some(EvalExecutionValues::default()),
        accounting: Some(EvalAccountingValues::default()),
        utc_hour: 0.0,
        utc_minute: 0.0,
        crosses: &crosses,
    };

    let selected_evaluator = RulesEvaluator::new(&policy, market(), CandleInterval::H1)?;
    let (_, _, selected_trace) = selected_evaluator.evaluate_rules_with_trace(&context)?;
    let skipped_fallback = condition_trace_at(&selected_trace, "fallback:if")?;
    assert_eq!(skipped_fallback.scope, PolicyConditionScope::FallbackTarget);
    assert_eq!(
        skipped_fallback.outcome,
        PolicyConditionOutcome::NotEvaluated(PolicyConditionReason::PriorRuleMatched)
    );
    assert_eq!(skipped_fallback.engine_result, None);

    let mut nonmatching_policy = policy.clone();
    let PolicyProgram::Rules { program } = &mut nonmatching_policy.program;
    program.rules[0].condition = BoolExpr::PositionIs {
        state: PositionState::Long,
    };
    let nonmatching_evaluator =
        RulesEvaluator::new(&nonmatching_policy, market(), CandleInterval::H1)?;
    let (_, _, nonmatching_trace) = nonmatching_evaluator.evaluate_rules_with_trace(&context)?;
    let skipped_target = condition_trace_at(&nonmatching_trace, "rule:entry:target:if")?;
    assert_eq!(
        skipped_target.scope,
        PolicyConditionScope::RuleTarget {
            rule_id: "entry".into(),
        }
    );
    assert_eq!(
        skipped_target.outcome,
        PolicyConditionOutcome::NotEvaluated(PolicyConditionReason::RuleNotMatched)
    );
    assert_eq!(skipped_target.engine_result, None);

    let mut fallback_policy = policy;
    let PolicyProgram::Rules { program } = &mut fallback_policy.program;
    program.rules.clear();
    let fallback_evaluator = RulesEvaluator::new(&fallback_policy, market(), CandleInterval::H1)?;
    let (matched, target, fallback_trace) =
        fallback_evaluator.evaluate_rules_with_trace(&context)?;
    assert_eq!(matched, None);
    assert_eq!(target.to_bits(), 0.75_f64.to_bits());
    let fallback_guard = condition_trace_at(&fallback_trace, "fallback:if")?;
    assert_eq!(fallback_guard.scope, PolicyConditionScope::FallbackTarget);
    assert_eq!(fallback_guard.role, PolicyConditionRole::Unspecified);
    assert_eq!(
        fallback_guard.outcome,
        PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable,)
    );
    assert_eq!(fallback_guard.engine_result, Some(false));
    Ok(())
}

#[test]
fn source_provenance_is_bounded_and_legacy_checkpoint_origin_stays_unknown() -> Result<(), LabError>
{
    let policy = definition(RulesProgram {
        indicators: vec![close_indicator()],
        states: Vec::new(),
        rules: Vec::new(),
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    });
    let mut evaluator = RulesEvaluator::new(&policy, market(), CandleInterval::H1)?;
    let first = canonical_observation(0, 100);
    let mut latest = evaluator
        .observe(&first, cash())?
        .expect("close source is warm on its first bar");
    for index in 1..12_i64 {
        let bar = canonical_observation(index, 100 + index);
        latest = evaluator
            .observe(&bar, cash())?
            .expect("close source remains ready");
    }

    let source = &latest
        .trace
        .source_provenance
        .as_ref()
        .expect("source trace")[0];
    assert_eq!(
        source.capture_origin,
        PolicySourceCaptureOrigin::CapturedFromEvaluatorStart
    );
    assert_eq!(source.required_warmup_bars, 1);
    assert_eq!(source.captured_count, 12);
    assert_eq!(
        source
            .capture_anchor
            .as_ref()
            .expect("capture anchor")
            .observation_id,
        first.id
    );
    assert_eq!(source.recent_refs.len(), 8);
    assert_eq!(
        source.recent_refs[0].observation_id,
        canonical_observation(4, 104).id
    );
    let expected_refs = (0..12_i64)
        .map(|index| {
            let observation = canonical_observation(index, 100 + index);
            PolicySourceObservationRef {
                observation_id: observation.id.clone(),
                content_digest: observation.content_digest.clone(),
                open_time: observation.candle.open_time_utc,
                close_time: observation.candle.close_time_utc,
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(
        source.rolling_digest.as_ref(),
        policy_source_provenance_digest(&expected_refs)?.as_ref()
    );

    let checkpoint = serde_json::to_value(&evaluator)?;
    assert_eq!(
        checkpoint["source_provenance"]["close"]["recent_refs"]
            .as_array()
            .expect("bounded checkpoint refs")
            .len(),
        8
    );

    let mut legacy_checkpoint = checkpoint;
    let legacy_fields = legacy_checkpoint
        .as_object_mut()
        .expect("serialized evaluator object");
    assert!(legacy_fields.remove("source_provenance").is_some());
    let mut resumed: RulesEvaluator = serde_json::from_value(legacy_checkpoint)?;
    let resumed_observation = canonical_observation(12, 112);
    let resumed_result = resumed
        .observe(&resumed_observation, cash())?
        .expect("resumed close source is ready");
    let resumed_source = &resumed_result
        .trace
        .source_provenance
        .as_ref()
        .expect("source trace")[0];
    assert_eq!(
        resumed_source.capture_origin,
        PolicySourceCaptureOrigin::NotCaptured
    );
    assert_eq!(resumed_source.captured_count, 1);
    assert_eq!(
        resumed_source
            .capture_anchor
            .as_ref()
            .expect("captured suffix anchor")
            .observation_id,
        resumed_observation.id
    );
    Ok(())
}

#[test]
fn numeric_if_guards_division_and_target_bounds_fail_closed() {
    let guarded = NumericExpr::If {
        condition: Box::new(BoolExpr::Compare {
            comparison: CompareOp::Eq,
            left: constant(0.0),
            right: constant(0.0),
        }),
        then_value: Box::new(constant(0.0)),
        else_value: Box::new(NumericExpr::Div {
            left: Box::new(constant(1.0)),
            right: Box::new(constant(0.0)),
        }),
    };
    let make = |target| RulesProgram {
        indicators: vec![close_indicator()],
        states: Vec::new(),
        rules: Vec::new(),
        fallback: PolicyTarget::Weight { value: target },
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let mut safe = RulesEvaluator::new(&definition(make(guarded)), market(), CandleInterval::H1)
        .expect("compile");
    assert_eq!(
        safe.observe(&observation(0, 100), cash())
            .expect("guarded")
            .expect("ready")
            .target
            .get(),
        Decimal::ZERO
    );
    let mut unsafe_div = RulesEvaluator::new(
        &definition(make(NumericExpr::Div {
            left: Box::new(constant(1.0)),
            right: Box::new(constant(0.0)),
        })),
        market(),
        CandleInterval::H1,
    )
    .expect("compile");
    assert!(unsafe_div.observe(&observation(0, 100), cash()).is_err());
    let mut out_of_range = RulesEvaluator::new(
        &definition(make(constant(1.1))),
        market(),
        CandleInterval::H1,
    )
    .expect("compile");
    assert!(out_of_range.observe(&observation(0, 100), cash()).is_err());
}

#[test]
fn zero_volume_and_cash_are_valid_but_unanchored_bars_are_rejected() {
    let policy = definition(RulesProgram {
        indicators: vec![
            PolicyIndicator {
                id: "volume".into(),
                indicator: PolicyIndicatorKind::Volume,
                source_interval: None,
                source_market: None,
            },
            PolicyIndicator {
                id: "turnover".into(),
                indicator: PolicyIndicatorKind::QuoteTurnover,
                source_interval: None,
                source_market: None,
            },
        ],
        states: vec![],
        rules: vec![],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    });
    let mut evaluator = RulesEvaluator::new(&policy, market(), CandleInterval::H1).expect("policy");
    let mut bar = observation(0, 100);
    bar.candle.volume = AssetQuantity::new(Decimal::ZERO).expect("zero volume");
    bar.candle.quote_turnover = QuoteAmount::new(Decimal::ZERO).expect("zero turnover");
    let result = evaluator
        .observe(&bar, cash())
        .expect("zero values accepted")
        .expect("ready");
    assert_eq!(result.target.get(), Decimal::ZERO);
    assert!(
        result
            .indicator_values
            .iter()
            .all(|value| value.value == 0.0)
    );
    for shift in [Duration::milliseconds(1), Duration::seconds(1)] {
        let mut evaluator =
            RulesEvaluator::new(&policy, market(), CandleInterval::H1).expect("policy");
        let mut shifted = bar.clone();
        shifted.candle.open_time_utc.0 += shift;
        shifted.candle.close_time_utc.0 += shift;
        assert!(matches!(
            evaluator.observe(&shifted, cash()),
            Err(LabError::DataGap(_))
        ));
    }
}

#[test]
fn cross_interval_sources_leave_the_decision_stream_and_reject_unknown_feed_ids() {
    let policy = definition(RulesProgram {
        indicators: vec![PolicyIndicator {
            id: "regime_ema".into(),
            indicator: PolicyIndicatorKind::Ema {
                window: 20,
                series: backcraft_contracts::PolicySeries::Close,
            },
            source_interval: Some(CandleInterval::H4),
            source_market: None,
        }],
        states: vec![],
        rules: vec![],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    });
    // The evaluator accepts cross-interval declarations and runs them from a
    // separate causal source stream (fed via observe_source).
    let mut evaluator =
        RulesEvaluator::new(&policy, market(), CandleInterval::H1).expect("policy compiles");
    assert_eq!(evaluator.source_indicators().len(), 1);
    assert_eq!(evaluator.warmup_bars, 1);
    assert_eq!(
        policy.source_requirements(CandleInterval::H1),
        vec![(CandleInterval::H4, 20)]
    );
    // Same-interval declaration is an explicit decision-stream indicator.
    let same = definition(RulesProgram {
        indicators: vec![PolicyIndicator {
            id: "ema".into(),
            indicator: PolicyIndicatorKind::Ema {
                window: 20,
                series: backcraft_contracts::PolicySeries::Close,
            },
            source_interval: Some(CandleInterval::H1),
            source_market: None,
        }],
        states: vec![],
        rules: vec![],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    });
    let same_evaluator = RulesEvaluator::new(&same, market(), CandleInterval::H1)
        .expect("same-interval source is the decision stream");
    assert!(same_evaluator.source_indicators().is_empty());

    // Unknown ids and decision-stream ids are rejected on the source feed.
    let bar = observation(0, 80);
    assert!(matches!(
        evaluator.observe_source("missing", &bar),
        Err(LabError::InvalidConfig(_))
    ));
    assert!(matches!(
        same_evaluator.clone().observe_source("ema", &bar),
        Err(LabError::InvalidConfig(_))
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one hand-computed multi-timeframe journey proves causal feed, values and gating"
)]
fn cross_interval_source_feed_is_causal_deterministic_and_leak_free()
-> Result<(), Box<dyn std::error::Error>> {
    // Multi-timeframe policy: an M1 decision stream gates on H1 EMAs fed
    // from a separate causal source stream.
    let policy = definition(RulesProgram {
        indicators: vec![
            PolicyIndicator {
                id: "h1_ema_fast".into(),
                indicator: PolicyIndicatorKind::Ema {
                    window: 2,
                    series: backcraft_contracts::PolicySeries::Close,
                },
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            },
            PolicyIndicator {
                id: "h1_ema_slow".into(),
                indicator: PolicyIndicatorKind::Ema {
                    window: 4,
                    series: backcraft_contracts::PolicySeries::Close,
                },
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            },
        ],
        states: vec![],
        rules: vec![PolicyRule {
            id: "regime_long".into(),
            condition: BoolExpr::Compare {
                comparison: CompareOp::Gt,
                left: NumericExpr::Indicator {
                    id: "h1_ema_fast".into(),
                },
                right: NumericExpr::Indicator {
                    id: "h1_ema_slow".into(),
                },
            },
            target: PolicyTarget::Weight {
                value: NumericExpr::Constant { value: 1.0 },
            },
        }],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    });
    let mut evaluator =
        RulesEvaluator::new(&policy, market(), CandleInterval::M1).expect("policy compiles");
    assert_eq!(evaluator.source_indicators().len(), 2);

    // H1 source bars: a ramp then a drop. The decision stream is contiguous
    // M1 bars; decision k closes at minute k+1, so the H1 bar covering hour h
    // closes exactly at decision k = 60*(h+1)-1.
    let path = [80_i64, 82, 84, 86, 88, 90, 70, 66];
    let h1_bars: Vec<CandleObservation> = path
        .iter()
        .enumerate()
        .map(|(index, close)| {
            let mut bar = observation(index.try_into().expect("index"), *close);
            bar.candle.interval = CandleInterval::H1;
            bar
        })
        .collect();
    let decision_count = path.len() * 60;
    let decisions: Vec<CandleObservation> = (0..decision_count)
        .map(|minute| {
            let mut bar = observation(
                i64::try_from(minute).expect("minute"),
                i64::try_from(100 + minute % 7).expect("close"),
            );
            bar.candle.interval = CandleInterval::M1;
            bar.candle.open_time_utc = UtcTimestamp(
                Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0)
                    .single()
                    .expect("time")
                    + Duration::minutes(i64::try_from(minute).expect("minute")),
            );
            bar.candle.close_time_utc =
                UtcTimestamp(bar.candle.open_time_utc.0 + Duration::minutes(1));
            bar
        })
        .collect();

    let mut source_index = 0_usize;
    let mut targets: Vec<Option<Decimal>> = Vec::new();
    let mut fast_values: Vec<f64> = Vec::new();
    for bar in &decisions {
        while source_index < h1_bars.len()
            && h1_bars[source_index].candle.close_time_utc <= bar.candle.close_time_utc
        {
            evaluator.observe_source("h1_ema_fast", &h1_bars[source_index])?;
            evaluator.observe_source("h1_ema_slow", &h1_bars[source_index])?;
            source_index += 1;
        }
        if let Some(evaluation) = evaluator.observe(bar, cash())? {
            targets.push(Some(evaluation.target.get()));
            fast_values.push(
                evaluation
                    .indicator_values
                    .iter()
                    .find(|value| value.id == "h1_ema_fast")
                    .expect("fast value present")
                    .value,
            );
        } else {
            targets.push(None);
            fast_values.push(f64::NAN);
        }
    }
    // Hand-computed boundaries: EMA2 over the H1 closes seeds at bar 1
    // (values 81, 83, 85, 87, 89, 76.33, 69.44); EMA4 seeds at bar 3 (83,
    // 85, 87, 80.2, 74.52). The H1 bar for hour h is fed at decision
    // k = 60*(h+1)-1, so decisions before k=239 are unready.
    for (k, target) in targets.iter().enumerate().take(239) {
        assert_eq!(*target, None, "decision {k} awaits source warmup");
    }
    // Fast 85 > slow 83 at the first warm decision.
    assert_eq!(targets[239], Some(Decimal::ONE));
    assert!((fast_values[239] - 85.0).abs() < 1e-9);
    for target in targets.iter().take(419).skip(240) {
        assert_eq!(*target, Some(Decimal::ONE), "ramp keeps the gate on");
    }
    // The drop bar (70) feeds at k=419: fast 76.33 < slow 80.2 -> fallback 0.
    assert_eq!(targets[419], Some(Decimal::ZERO));
    assert!((fast_values[419] - 76.333_333_333).abs() < 1e-6);
    for target in targets.iter().skip(420) {
        assert_eq!(*target, Some(Decimal::ZERO));
    }
    // Strict causal feed: all eight H1 bars were consumed by the last minute.
    assert_eq!(source_index, h1_bars.len());
    // After the final drop bar (66): fast 69.44 < slow 74.52.
    assert!((fast_values[479] - 69.444_444_444).abs() < 1e-6);

    // Misfed bars fail closed: regressions, foreign intervals, incomplete bars.
    assert!(matches!(
        evaluator.observe_source("h1_ema_fast", &h1_bars[3]),
        Err(LabError::DataGap(_))
    ));
    let mut foreign = h1_bars[3].clone();
    foreign.candle.interval = CandleInterval::M5;
    assert!(matches!(
        evaluator.observe_source("h1_ema_fast", &foreign),
        Err(LabError::DataGap(_))
    ));
    let mut incomplete = h1_bars[3].clone();
    incomplete.candle.completed = false;
    assert!(matches!(
        evaluator.observe_source("h1_ema_fast", &incomplete),
        Err(LabError::DataGap(_))
    ));
    Ok(())
}

#[test]
fn verified_source_gap_keeps_the_actual_source_cursor_and_indicator_history() -> Result<(), LabError>
{
    let revision = revision_for(
        RulesProgram {
            indicators: vec![PolicyIndicator {
                id: "h1_sma".into(),
                indicator: PolicyIndicatorKind::Sma {
                    window: 2,
                    series: backcraft_contracts::PolicySeries::Close,
                },
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            }],
            states: Vec::new(),
            rules: Vec::new(),
            fallback: PolicyTarget::Hold,
            signal_expiry: PolicySignalExpiry::EndOfRange,
            condition_roles: Vec::new(),
        },
        "verified-source-gap",
    );
    let mut evaluator =
        PolicyEvaluator::compile_frozen_revision(&revision, market(), CandleInterval::M1)?;
    let previous = canonical_observation(17, 100);
    let next = canonical_observation(22, 110);
    evaluator.observe_source("h1_sma", &previous)?;
    let before_gap = serde_json::to_value(&evaluator)?;

    assert!(matches!(
        evaluator.observe_source("h1_sma", &next),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(serde_json::to_value(&evaluator)?, before_gap);

    let wrong_scope = verified_coverage(
        market(),
        CandleInterval::M5,
        time("2024-01-01T18:00:00Z"),
        time("2024-01-01T22:00:00Z"),
        "wrong-source-interval",
    );
    assert!(matches!(
        evaluator.observe_source_with_provider_coverage("h1_sma", &next, &wrong_scope),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(serde_json::to_value(&evaluator)?, before_gap);

    let coverage = verified_coverage(
        market(),
        CandleInterval::H1,
        time("2024-01-01T18:00:00Z"),
        time("2024-01-01T22:00:00Z"),
        "verified-source-gap",
    );
    evaluator.observe_source_with_provider_coverage("h1_sma", &next, &coverage)?;
    assert_eq!(
        evaluator.cross_last_close()["h1_sma"],
        next.candle.close_time_utc
    );
    assert_eq!(evaluator.completed_bars_seen(), 0);
    assert_eq!(evaluator.inner.cross_latest.get("h1_sma"), Some(&105.0));
    Ok(())
}

fn position_aware_test_program() -> RulesProgram {
    RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![
            PolicyState {
                id: "seen_return_bps".into(),
                scope: backcraft_contracts::PolicyStateScope::Global,
                initial: 0.0,
                next: NumericExpr::UnrealizedReturnBps,
            },
            PolicyState {
                id: "seen_drawdown_bps".into(),
                scope: backcraft_contracts::PolicyStateScope::Global,
                initial: 0.0,
                next: NumericExpr::TrailingDrawdownBps,
            },
        ],
        rules: vec![
            PolicyRule {
                id: "trailing_stop_exit".into(),
                condition: BoolExpr::And {
                    conditions: vec![
                        BoolExpr::PositionIs {
                            state: PositionState::Long,
                        },
                        BoolExpr::Compare {
                            comparison: CompareOp::Gte,
                            left: NumericExpr::TrailingDrawdownBps,
                            right: constant(400.0),
                        },
                    ],
                },
                target: PolicyTarget::Weight {
                    value: constant(0.0),
                },
            },
            PolicyRule {
                id: "enter_long".into(),
                condition: BoolExpr::PositionIs {
                    state: PositionState::Cash,
                },
                target: PolicyTarget::Weight {
                    value: constant(1.0),
                },
            },
        ],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    }
}

fn state_value(eval: &RuleEvaluation, id: &str) -> f64 {
    eval.trace
        .state_after
        .iter()
        .find(|v| v.id == id)
        .expect(id)
        .value
}

#[test]
fn position_aware_unrealized_return_and_trailing_drawdown_operands_evaluate_deterministically() {
    let mut evaluator = RulesEvaluator::new(
        &definition(position_aware_test_program()),
        market(),
        CandleInterval::H1,
    )
    .expect("compile");

    let bar0 = observation(0, 100);
    let eval0 = evaluator
        .observe(&bar0, cash())
        .expect("bar0")
        .expect("ready");
    assert_eq!(eval0.trace.matched_rule_id.as_deref(), Some("enter_long"));
    assert_eq!(eval0.target.get(), Decimal::ONE);

    let bar1 = observation(1, 110);
    let episode_open = bar1.candle.open_time_utc;
    let eval1 = evaluator
        .observe(&bar1, long(episode_open))
        .expect("bar1")
        .expect("ready");
    assert_eq!(eval1.trace.matched_rule_id, None);
    assert_eq!(eval1.target.get(), Decimal::ONE);
    let ret1 = state_value(&eval1, "seen_return_bps");
    let dd1 = state_value(&eval1, "seen_drawdown_bps");
    assert!(
        (ret1 - 1_000.0).abs() < 1e-9,
        "expected +1000 bps, got {ret1}"
    );
    assert!(
        dd1.abs() < 1e-9,
        "expected 0 bps drawdown at peak, got {dd1}"
    );

    let bar2 = observation(2, 104);
    let eval2 = evaluator
        .observe(&bar2, long(episode_open))
        .expect("bar2")
        .expect("ready");
    assert_eq!(
        eval2.trace.matched_rule_id.as_deref(),
        Some("trailing_stop_exit")
    );
    assert_eq!(eval2.target.get(), Decimal::ZERO);
    let ret2 = state_value(&eval2, "seen_return_bps");
    let dd2 = state_value(&eval2, "seen_drawdown_bps");
    assert!((ret2 - 400.0).abs() < 1e-9, "expected +400 bps, got {ret2}");
    assert!(
        (dd2 - (6.0 / 110.0) * 10_000.0).abs() < 1e-9,
        "expected ~545.45 bps trailing drawdown, got {dd2}"
    );
}

fn entry_price_and_utc_clock_test_program() -> RulesProgram {
    RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![
            PolicyState {
                id: "seen_entry_price".into(),
                scope: backcraft_contracts::PolicyStateScope::Global,
                initial: 0.0,
                next: NumericExpr::EntryPrice,
            },
            PolicyState {
                id: "seen_utc_hour".into(),
                scope: backcraft_contracts::PolicyStateScope::Global,
                initial: 0.0,
                next: NumericExpr::UtcHour,
            },
            PolicyState {
                id: "seen_utc_minute".into(),
                scope: backcraft_contracts::PolicyStateScope::Global,
                initial: 0.0,
                next: NumericExpr::UtcMinute,
            },
        ],
        rules: vec![
            PolicyRule {
                id: "atr_or_price_stop_exit".into(),
                condition: BoolExpr::And {
                    conditions: vec![
                        BoolExpr::PositionIs {
                            state: PositionState::Long,
                        },
                        BoolExpr::Compare {
                            comparison: CompareOp::Lte,
                            left: NumericExpr::Indicator { id: "close".into() },
                            right: NumericExpr::Sub {
                                left: Box::new(NumericExpr::EntryPrice),
                                right: Box::new(constant(5.0)),
                            },
                        },
                    ],
                },
                target: PolicyTarget::Weight {
                    value: constant(0.0),
                },
            },
            PolicyRule {
                id: "enter_long_at_01_utc".into(),
                condition: BoolExpr::And {
                    conditions: vec![
                        BoolExpr::PositionIs {
                            state: PositionState::Cash,
                        },
                        BoolExpr::Compare {
                            comparison: CompareOp::Eq,
                            left: NumericExpr::UtcHour,
                            right: constant(1.0),
                        },
                        BoolExpr::Compare {
                            comparison: CompareOp::Eq,
                            left: NumericExpr::UtcMinute,
                            right: constant(0.0),
                        },
                    ],
                },
                target: PolicyTarget::Weight {
                    value: constant(1.0),
                },
            },
        ],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    }
}

#[test]
fn entry_price_and_utc_clock_operands_evaluate_deterministically() {
    let program = entry_price_and_utc_clock_test_program();

    let mut evaluator =
        RulesEvaluator::new(&definition(program), market(), CandleInterval::H1).expect("compile");

    // bar0 closes at 01:00 UTC -> enter_long_at_01_utc matches while in cash (entry_price = 0.0)
    let bar0 = observation(0, 100);
    let eval0 = evaluator
        .observe(&bar0, cash())
        .expect("bar0")
        .expect("ready");
    assert_eq!(
        eval0.trace.matched_rule_id.as_deref(),
        Some("enter_long_at_01_utc")
    );
    assert!((state_value(&eval0, "seen_entry_price") - 0.0).abs() < 1e-9);
    assert!((state_value(&eval0, "seen_utc_hour") - 1.0).abs() < 1e-9);
    assert!((state_value(&eval0, "seen_utc_minute") - 0.0).abs() < 1e-9);

    // bar1 opens the long episode (entry_price = 100.0 from bar0's cash decision close);
    // close at 105 (above 100 - 5 = 95) -> holds
    let bar1 = observation(1, 105);
    let episode_open = bar1.candle.open_time_utc;
    let eval1 = evaluator
        .observe(&bar1, long(episode_open))
        .expect("bar1")
        .expect("ready");
    assert_eq!(eval1.trace.matched_rule_id, None);
    assert!((state_value(&eval1, "seen_entry_price") - 100.0).abs() < 1e-9);
    assert!((state_value(&eval1, "seen_utc_hour") - 2.0).abs() < 1e-9);

    // bar2 closes at 95 (<= 100 - 5 = 95) -> atr_or_price_stop_exit triggers
    let bar2 = observation(2, 95);
    let eval2 = evaluator
        .observe(&bar2, long(episode_open))
        .expect("bar2")
        .expect("ready");
    assert_eq!(
        eval2.trace.matched_rule_id.as_deref(),
        Some("atr_or_price_stop_exit")
    );
    assert_eq!(eval2.target.get(), Decimal::ZERO);
    assert!((state_value(&eval2, "seen_entry_price") - 100.0).abs() < 1e-9);
}

#[expect(
    clippy::too_many_arguments,
    reason = "test fixture constructs a complete reconciled PositionView from exact fill/mark numbers"
)]
fn long_with_accounting(
    opened_at: UtcTimestamp,
    held_bars: u64,
    qty_dec: Decimal,
    entry_price_dec: Decimal,
    entry_fee_dec: Decimal,
    entry_embedded_dec: Decimal,
    close_price_dec: Decimal,
    exit_price_dec: Decimal,
    exit_fee_dec: Decimal,
    cash_free_dec: Decimal,
) -> PositionView {
    let price_basis = qty_dec * entry_price_dec;
    let total_cost_basis = price_basis + entry_fee_dec;
    let avg_entry = PriceKrw::new(price_basis / qty_dec).expect("avg_entry");
    let avg_cost = PriceKrw::new(total_cost_basis / qty_dec).expect("avg_cost");
    let position_value = qty_dec * close_price_dec;
    let gross_unrealized = position_value - price_basis;
    let net_unrealized = position_value - total_cost_basis;
    let exit_notional = qty_dec * exit_price_dec;
    let exit_embedded = qty_dec * (close_price_dec - exit_price_dec).max(Decimal::ZERO);
    let liq_net_pnl = (exit_notional - exit_fee_dec) - total_cost_basis;
    let equity = cash_free_dec + position_value;
    let weight = Weight::new(position_value / equity).expect("weight");
    PositionView {
        actual_qty: AssetQuantity::new(qty_dec).expect("qty"),
        actual_weight: weight,
        episode_opened_at: Some(opened_at),
        held_decision_bars: Some(held_bars),
        execution: Some(crate::strategy::ExecutionContextSnapshot {
            episode_fill_count: 1,
            episode_buy_fill_count: 1,
            episode_sell_fill_count: 0,
            last_fill_price: Some(avg_entry),
            last_fill_qty: Some(AssetQuantity::new(qty_dec).expect("qty")),
            last_fill_at: Some(opened_at),
            last_fill_side: Some(backcraft_contracts::Side::Buy),
            has_pending_order: false,
            pending_remaining_notional_krw: backcraft_contracts::QuoteAmount::new(Decimal::ZERO)
                .expect("zero"),
            pending_partially_filled: false,
        }),
        accounting: Some(crate::strategy::PositionAccountingSnapshot {
            avg_entry_price_krw: avg_entry,
            avg_cost_price_krw: avg_cost,
            price_basis_krw: backcraft_contracts::QuoteAmount::new(price_basis).expect("basis"),
            allocated_entry_fee_krw: backcraft_contracts::QuoteAmount::new(entry_fee_dec)
                .expect("entry fee"),
            allocated_entry_embedded_cost_krw: backcraft_contracts::QuoteAmount::new(
                entry_embedded_dec,
            )
            .expect("entry embedded"),
            total_cost_basis_krw: backcraft_contracts::QuoteAmount::new(total_cost_basis)
                .expect("total basis"),
            position_value_krw: backcraft_contracts::QuoteAmount::new(position_value)
                .expect("pos value"),
            gross_unrealized_pnl_krw: backcraft_contracts::SignedAmount::new(gross_unrealized)
                .expect("gross pnl"),
            net_unrealized_pnl_krw: backcraft_contracts::SignedAmount::new(net_unrealized)
                .expect("net pnl"),
            estimated_exit_price_krw: PriceKrw::new(exit_price_dec).expect("exit price"),
            estimated_exit_notional_krw: backcraft_contracts::QuoteAmount::new(exit_notional)
                .expect("exit notional"),
            estimated_exit_fee_krw: backcraft_contracts::QuoteAmount::new(exit_fee_dec)
                .expect("exit fee"),
            estimated_exit_embedded_cost_krw: backcraft_contracts::QuoteAmount::new(exit_embedded)
                .expect("exit embedded"),
            estimated_liquidation_net_pnl_krw: backcraft_contracts::SignedAmount::new(liq_net_pnl)
                .expect("liq net pnl"),
            cash_total_krw: backcraft_contracts::QuoteAmount::new(cash_free_dec)
                .expect("cash total"),
            cash_free_krw: backcraft_contracts::QuoteAmount::new(cash_free_dec).expect("cash free"),
            cash_locked_krw: backcraft_contracts::QuoteAmount::new(Decimal::ZERO)
                .expect("cash locked"),
            equity_krw: backcraft_contracts::QuoteAmount::new(equity).expect("equity"),
            cumulative_realized_pnl_krw: backcraft_contracts::SignedAmount::new(Decimal::ZERO)
                .expect("realized"),
            cumulative_fees_krw: backcraft_contracts::QuoteAmount::new(entry_fee_dec)
                .expect("cum fees"),
        }),
        market: None,
    }
}

#[test]
fn diagnostic_xrp_fill_price_1785_vs_1787_separates_cost_return_from_legacy_close_return() {
    let program = RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![
            PolicyState {
                id: "legacy_unrealized_bps".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::UnrealizedReturnBps,
            },
            PolicyState {
                id: "cost_return_bps".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::CostReturnBps,
            },
            PolicyState {
                id: "avg_entry_price".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::AvgEntryPrice,
            },
            PolicyState {
                id: "liq_net_pnl".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::LiquidationNetPnlKrw,
            },
        ],
        rules: vec![PolicyRule {
            id: "enter".into(),
            condition: BoolExpr::PositionIs {
                state: PositionState::Cash,
            },
            target: PolicyTarget::Weight {
                value: constant(0.4),
            },
        }],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let def = definition(program);
    let mut eval_1785 = RulesEvaluator::new(&def, market(), CandleInterval::H1).expect("compile");
    let mut eval_1787 = RulesEvaluator::new(&def, market(), CandleInterval::H1).expect("compile");

    // Cash decision bar closes at 1,785 KRW in both runs
    let bar0 = observation(0, 1_785);
    eval_1785.observe(&bar0, cash()).expect("bar0 1785");
    eval_1787.observe(&bar0, cash()).expect("bar0 1787");

    // Next bar closes at 1,783 KRW; run A filled at 1,785 KRW, run B filled at 1,787 KRW
    let bar1 = observation(1, 1_783);
    let opened = bar1.candle.open_time_utc;
    let qty_dec = Decimal::from(1_000);
    let pos_1785 = long_with_accounting(
        opened,
        1,
        qty_dec,
        Decimal::from(1_785),
        Decimal::from(892),
        Decimal::ZERO,
        Decimal::from(1_783),
        Decimal::from(1_783),
        Decimal::from(891),
        Decimal::from(2_500_000),
    );
    let pos_1787 = long_with_accounting(
        opened,
        1,
        qty_dec,
        Decimal::from(1_787),
        Decimal::from(893),
        Decimal::from(2_000),
        Decimal::from(1_783),
        Decimal::from(1_783),
        Decimal::from(891),
        Decimal::from(2_500_000),
    );

    let out_1785 = eval_1785
        .observe(&bar1, pos_1785)
        .expect("eval 1785")
        .expect("ready");
    let out_1787 = eval_1787
        .observe(&bar1, pos_1787)
        .expect("eval 1787")
        .expect("ready");

    // 1. Legacy UNREALIZED_RETURN_BPS is identical (-11.204481792717086 bps) because both entered from 1,785 cash close
    let legacy_1785 = state_value(&out_1785, "legacy_unrealized_bps");
    let legacy_1787 = state_value(&out_1787, "legacy_unrealized_bps");
    let expected_legacy = ((1_783.0 - 1_785.0) / 1_785.0) * 10_000.0;
    assert!((legacy_1785 - expected_legacy).abs() < 1e-9);
    assert!((legacy_1787 - expected_legacy).abs() < 1e-9);

    // 2. Cost-basis COST_RETURN_BPS reflects actual fill price (1,785 vs 1,787)
    let cost_1785 = state_value(&out_1785, "cost_return_bps");
    let cost_1787 = state_value(&out_1787, "cost_return_bps");
    let expected_cost_1787 = ((1_783.0 - 1_787.0) / 1_787.0) * 10_000.0;
    assert!((cost_1785 - expected_legacy).abs() < 1e-9);
    assert!((cost_1787 - expected_cost_1787).abs() < 1e-9);
    assert!((state_value(&out_1785, "avg_entry_price") - 1_785.0).abs() < 1e-9);
    assert!((state_value(&out_1787, "avg_entry_price") - 1_787.0).abs() < 1e-9);
    assert!(state_value(&out_1787, "liq_net_pnl") < state_value(&out_1785, "liq_net_pnl"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single multi-bar progression verifies initial entry, scale-in, partial sell, exit, and episode state reset"
)]
fn scale_in_partial_sell_and_episode_reset_maintain_exact_accounting_and_watermarks() {
    let program = RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![
            PolicyState {
                id: "global_counter".into(),
                scope: backcraft_contracts::PolicyStateScope::Global,
                initial: 0.0,
                next: NumericExpr::Add {
                    left: Box::new(NumericExpr::State {
                        id: "global_counter".into(),
                    }),
                    right: Box::new(constant(1.0)),
                },
            },
            PolicyState {
                id: "arm_50".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::If {
                    condition: Box::new(BoolExpr::And {
                        conditions: vec![
                            BoolExpr::PositionIs {
                                state: PositionState::Long,
                            },
                            BoolExpr::Compare {
                                comparison: CompareOp::Gte,
                                left: NumericExpr::LiquidationNetPnlKrw,
                                right: NumericExpr::RoundTripCostKrw,
                            },
                        ],
                    }),
                    then_value: Box::new(constant(1.0)),
                    else_value: Box::new(NumericExpr::State {
                        id: "arm_50".into(),
                    }),
                },
            },
            PolicyState {
                id: "floor_pnl".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::If {
                    condition: Box::new(BoolExpr::Compare {
                        comparison: CompareOp::Gte,
                        left: NumericExpr::State {
                            id: "arm_50".into(),
                        },
                        right: constant(0.5),
                    }),
                    then_value: Box::new(NumericExpr::Max {
                        left: Box::new(NumericExpr::State {
                            id: "floor_pnl".into(),
                        }),
                        right: Box::new(NumericExpr::Mul {
                            left: Box::new(NumericExpr::PeakLiquidationNetPnlKrw),
                            right: Box::new(constant(0.5)),
                        }),
                    }),
                    else_value: Box::new(constant(0.0)),
                },
            },
            PolicyState {
                id: "seen_peak_liq_pnl".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::PeakLiquidationNetPnlKrw,
            },
            PolicyState {
                id: "seen_peak_cost_bps".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::PeakCostReturnBps,
            },
            PolicyState {
                id: "seen_cost_dd_bps".into(),
                scope: backcraft_contracts::PolicyStateScope::Episode,
                initial: 0.0,
                next: NumericExpr::CostTrailingDrawdownBps,
            },
        ],
        rules: vec![
            PolicyRule {
                id: "profit_protect_exit".into(),
                condition: BoolExpr::And {
                    conditions: vec![
                        BoolExpr::PositionIs {
                            state: PositionState::Long,
                        },
                        BoolExpr::Compare {
                            comparison: CompareOp::Gte,
                            left: NumericExpr::State {
                                id: "arm_50".into(),
                            },
                            right: constant(0.5),
                        },
                        BoolExpr::Compare {
                            comparison: CompareOp::Lte,
                            left: NumericExpr::LiquidationNetPnlKrw,
                            right: NumericExpr::State {
                                id: "floor_pnl".into(),
                            },
                        },
                    ],
                },
                target: PolicyTarget::Weight {
                    value: constant(0.0),
                },
            },
            PolicyRule {
                id: "enter_long".into(),
                condition: BoolExpr::PositionIs {
                    state: PositionState::Cash,
                },
                target: PolicyTarget::Weight {
                    value: constant(0.5),
                },
            },
        ],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let mut evaluator =
        RulesEvaluator::new(&definition(program), market(), CandleInterval::H1).expect("compile");

    // Bar 0: Cash
    let bar0 = observation(0, 1_000);
    let eval0 = evaluator
        .observe(&bar0, cash())
        .expect("bar0")
        .expect("ready");
    assert!((state_value(&eval0, "global_counter") - 1.0).abs() < 1e-9);
    assert!((state_value(&eval0, "arm_50") - 0.0).abs() < 1e-9);

    // Bar 1: Initial buy of 10 units @ 1,000 KRW (fee 5 KRW). Close = 1,020 KRW, exit = 1,020 KRW (exit fee 5.1 KRW).
    // Round-trip cost = 10.1 KRW. Liquidation net PnL = 10,200 - 5.1 - 10,005 = +189.9 KRW >= 10.1 KRW -> arms!
    let bar1 = observation(1, 1_020);
    let ep1 = bar1.candle.open_time_utc;
    let pos1 = long_with_accounting(
        ep1,
        1,
        Decimal::from(10),
        Decimal::from(1_000),
        Decimal::from(5),
        Decimal::ZERO,
        Decimal::from(1_020),
        Decimal::from(1_020),
        Decimal::new(51, 1),
        Decimal::from(10_000),
    );
    let eval1 = evaluator
        .observe(&bar1, pos1)
        .expect("bar1")
        .expect("ready");
    // Sequential Episode state update: arm_50 becomes 1.0 AND floor_pnl immediately sees arm_50 == 1.0 on the same bar!
    assert!((state_value(&eval1, "arm_50") - 1.0).abs() < 1e-9);
    assert!((state_value(&eval1, "seen_peak_liq_pnl") - 189.9).abs() < 1e-9);
    assert!((state_value(&eval1, "floor_pnl") - 94.95).abs() < 1e-9);

    // Bar 2: Scale-in! Bought 10 more units @ 1,200 KRW (fee 6 KRW) -> 20 units @ avg_entry 1,100 KRW (entry fee 11 KRW).
    // Close = 1,150 KRW. Peak close is now 1,150 KRW -> peak_cost_return_bps recomputed against avg_entry 1,100 = (50 / 1100)*10000 = 454.5454... bps!
    let bar2 = observation(2, 1_150);
    let pos2 = long_with_accounting(
        ep1,
        2,
        Decimal::from(20),
        Decimal::from(1_100),
        Decimal::from(11),
        Decimal::ZERO,
        Decimal::from(1_150),
        Decimal::from(1_150),
        Decimal::new(115, 1),
        Decimal::from(0),
    );
    let eval2 = evaluator
        .observe(&bar2, pos2)
        .expect("bar2")
        .expect("ready");
    let expected_peak_bps = ((1_150.0 - 1_100.0) / 1_100.0) * 10_000.0;
    assert!((state_value(&eval2, "seen_peak_cost_bps") - expected_peak_bps).abs() < 1e-6);
    assert!(state_value(&eval2, "seen_cost_dd_bps").abs() < 1e-9);
    // Liquidation net PnL at bar 2 = 23,000 - 11.5 - 22,011 = +977.5 KRW -> floor_pnl = 488.75 KRW
    assert!((state_value(&eval2, "seen_peak_liq_pnl") - 977.5).abs() < 1e-9);
    assert!((state_value(&eval2, "floor_pnl") - 488.75).abs() < 1e-9);

    // Bar 3: Partial sell! Sold 5 units (25% of position), remaining = 15 units @ avg_entry 1,100 KRW (allocated entry fee = 8.25 KRW).
    // Close = 1,140 KRW. Peak liquidation net PnL scales proportionally by 15/20 = 0.75: 977.5 * 0.75 = 733.125 KRW!
    let bar3 = observation(3, 1_140);
    let pos3 = long_with_accounting(
        ep1,
        3,
        Decimal::from(15),
        Decimal::from(1_100),
        Decimal::new(825, 2),
        Decimal::ZERO,
        Decimal::from(1_140),
        Decimal::from(1_140),
        Decimal::new(855, 2),
        Decimal::from(5_700),
    );
    let eval3 = evaluator
        .observe(&bar3, pos3)
        .expect("bar3")
        .expect("ready");
    assert!((state_value(&eval3, "seen_peak_liq_pnl") - 733.125).abs() < 1e-6);

    // Bar 4: Price drops to 1,115 KRW -> liquidation net PnL on 15 units = 16,725 - 8.36 - 16,508.25 = +208.39 KRW <= floor_pnl (488.75) -> profit_protect_exit triggers!
    let bar4 = observation(4, 1_115);
    let pos4 = long_with_accounting(
        ep1,
        4,
        Decimal::from(15),
        Decimal::from(1_100),
        Decimal::new(825, 2),
        Decimal::ZERO,
        Decimal::from(1_115),
        Decimal::from(1_115),
        Decimal::new(836, 2),
        Decimal::from(5_700),
    );
    let eval4 = evaluator
        .observe(&bar4, pos4)
        .expect("bar4")
        .expect("ready");
    assert_eq!(
        eval4.trace.matched_rule_id.as_deref(),
        Some("profit_protect_exit")
    );
    assert_eq!(eval4.target.get(), Decimal::ZERO);

    // Bar 5: Back in Cash -> Episode states (arm_50, floor_pnl, seen_peak_liq_pnl) reset to 0.0, while Global state (global_counter) advances to 6.0!
    let bar5 = observation(5, 1_110);
    let eval5 = evaluator
        .observe(&bar5, cash())
        .expect("bar5")
        .expect("ready");
    assert!((state_value(&eval5, "global_counter") - 6.0).abs() < 1e-9);
    assert!((state_value(&eval5, "arm_50") - 0.0).abs() < 1e-9);
    assert!((state_value(&eval5, "floor_pnl") - 0.0).abs() < 1e-9);
    assert!((state_value(&eval5, "seen_peak_liq_pnl") - 0.0).abs() < 1e-9);
    assert!(
        eval5
            .trace
            .state_before
            .iter()
            .find(|v| v.id == "arm_50")
            .expect("arm_50")
            .value
            .abs()
            < 1e-9
    );
    assert!(
        eval5
            .trace
            .state_before
            .iter()
            .find(|v| v.id == "floor_pnl")
            .expect("floor_pnl")
            .value
            .abs()
            < 1e-9
    );
    assert!(
        (eval5
            .trace
            .state_before
            .iter()
            .find(|v| v.id == "global_counter")
            .expect("global_counter")
            .value
            - 5.0)
            .abs()
            < 1e-9
    );
}

#[test]
fn missing_accounting_snapshot_fails_closed_when_policy_uses_accounting_operands() {
    let program = RulesProgram {
        indicators: vec![close_indicator()],
        states: Vec::new(),
        rules: vec![PolicyRule {
            id: "cost_stop".into(),
            condition: BoolExpr::And {
                conditions: vec![
                    BoolExpr::PositionIs {
                        state: PositionState::Long,
                    },
                    BoolExpr::Compare {
                        comparison: CompareOp::Lte,
                        left: NumericExpr::CostReturnBps,
                        right: constant(-100.0),
                    },
                ],
            },
            target: PolicyTarget::Weight {
                value: constant(0.0),
            },
        }],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let mut evaluator =
        RulesEvaluator::new(&definition(program), market(), CandleInterval::H1).expect("compile");
    let bar0 = observation(0, 100);
    evaluator.observe(&bar0, cash()).expect("bar0");

    // Passing `long(...)` without `accounting` must fail closed with InvalidConfig
    let bar1 = observation(1, 98);
    let err = evaluator
        .observe(&bar1, long(bar1.candle.open_time_utc))
        .expect_err("missing accounting must fail closed");
    assert!(matches!(err, LabError::InvalidConfig(_)));
}

#[test]
fn episode_fill_event_operands_read_zero_while_flat_even_after_a_fill() {
    // Documented contract: the four episode fill-event operands describe the
    // open episode only. While flat they read 0, not "time since the last
    // exit", so a cash-state cooldown needs an explicit GLOBAL state counter.
    let program = RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![PolicyState {
            id: "secs".into(),
            initial: -1.0,
            scope: PolicyStateScope::Global,
            next: NumericExpr::SecondsSinceLastFill,
        }],
        rules: Vec::new(),
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let mut evaluator =
        RulesEvaluator::new(&definition(program), market(), CandleInterval::H1).expect("compile");
    let bar = observation(3, 1_000);
    let mut flat_after_exit = cash();
    flat_after_exit.execution = Some(crate::strategy::ExecutionContextSnapshot {
        episode_fill_count: 1,
        episode_buy_fill_count: 0,
        episode_sell_fill_count: 1,
        last_fill_price: Some(PriceKrw::new(Decimal::from(1_000)).expect("px")),
        last_fill_qty: Some(AssetQuantity::new(Decimal::ONE).expect("qty")),
        last_fill_at: Some(observation(1, 1_000).candle.open_time_utc),
        last_fill_side: Some(backcraft_contracts::Side::Sell),
        has_pending_order: false,
        pending_remaining_notional_krw: QuoteAmount::new(Decimal::ZERO).expect("zero"),
        pending_partially_filled: false,
    });
    let evaluation = evaluator
        .observe(&bar, flat_after_exit)
        .expect("flat bar")
        .expect("ready");
    assert!(state_value(&evaluation, "secs").abs() < 1e-9);
}

#[test]
fn completed_bar_microstructure_and_execution_context_operands_evaluate_accurately() {
    let program = RulesProgram {
        indicators: vec![close_indicator()],
        states: vec![
            PolicyState {
                id: "seen_range_bps".into(),
                initial: 0.0,
                scope: PolicyStateScope::Global,
                next: NumericExpr::BarRangeBps,
            },
            PolicyState {
                id: "seen_body_bps".into(),
                initial: 0.0,
                scope: PolicyStateScope::Global,
                next: NumericExpr::BarBodyBps,
            },
            PolicyState {
                id: "seen_clv".into(),
                initial: 0.0,
                scope: PolicyStateScope::Global,
                next: NumericExpr::CloseLocation,
            },
            PolicyState {
                id: "seen_fills".into(),
                initial: 0.0,
                scope: PolicyStateScope::Episode,
                next: NumericExpr::EpisodeFillCount,
            },
            PolicyState {
                id: "seen_last_px".into(),
                initial: 0.0,
                scope: PolicyStateScope::Episode,
                next: NumericExpr::LastFillPrice,
            },
            PolicyState {
                id: "seen_secs_since_fill".into(),
                initial: 0.0,
                scope: PolicyStateScope::Episode,
                next: NumericExpr::SecondsSinceLastFill,
            },
            PolicyState {
                id: "seen_move_bps".into(),
                initial: 0.0,
                scope: PolicyStateScope::Episode,
                next: NumericExpr::MoveSinceLastFillBps,
            },
        ],
        rules: Vec::new(),
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let mut evaluator =
        RulesEvaluator::new(&definition(program), market(), CandleInterval::H1).expect("compile");

    // Bar 0 in Cash: open=1000, high=1025, low=975, close=1000 -> range_bps = 50/1000*10000 = 500, body_bps = 0, clv = (1000-975)/50 = 0.5
    let mut bar0 = observation(0, 1_000);
    bar0.candle.open = PriceKrw::new(Decimal::from(1_000)).expect("open");
    bar0.candle.high = PriceKrw::new(Decimal::from(1_025)).expect("high");
    bar0.candle.low = PriceKrw::new(Decimal::from(975)).expect("low");
    let eval0 = evaluator
        .observe(&bar0, cash())
        .expect("bar0")
        .expect("ready");
    assert!((state_value(&eval0, "seen_range_bps") - 500.0).abs() < 1e-9);
    assert!((state_value(&eval0, "seen_body_bps") - 0.0).abs() < 1e-9);
    assert!((state_value(&eval0, "seen_clv") - 0.5).abs() < 1e-9);
    assert!((state_value(&eval0, "seen_fills") - 0.0).abs() < 1e-9);

    // Bar 1 in Long: open=1000, high=1060, low=1000, close=1050; fill happened at bar1.open_time_utc @ 1000 KRW
    let mut bar1 = observation(1, 1_050);
    bar1.candle.open = PriceKrw::new(Decimal::from(1_000)).expect("open");
    bar1.candle.high = PriceKrw::new(Decimal::from(1_060)).expect("high");
    bar1.candle.low = PriceKrw::new(Decimal::from(1_000)).expect("low");
    let mut pos1 = long(bar1.candle.open_time_utc);
    pos1.execution = Some(crate::strategy::ExecutionContextSnapshot {
        episode_fill_count: 2,
        episode_buy_fill_count: 2,
        episode_sell_fill_count: 0,
        last_fill_price: Some(PriceKrw::new(Decimal::from(1_000)).expect("px")),
        last_fill_qty: Some(AssetQuantity::new(Decimal::ONE).expect("qty")),
        last_fill_at: Some(bar1.candle.open_time_utc),
        last_fill_side: Some(backcraft_contracts::Side::Buy),
        has_pending_order: false,
        pending_remaining_notional_krw: QuoteAmount::new(Decimal::ZERO).expect("zero"),
        pending_partially_filled: false,
    });
    let eval1 = evaluator
        .observe(&bar1, pos1)
        .expect("bar1")
        .expect("ready");
    // range_bps = (1060 - 1000) / 1050 * 10000 = 571.428571...
    assert!((state_value(&eval1, "seen_range_bps") - (60.0 / 1_050.0 * 10_000.0)).abs() < 1e-6);
    // body_bps = (1050 - 1000) / 1000 * 10000 = 500.0
    assert!((state_value(&eval1, "seen_body_bps") - 500.0).abs() < 1e-9);
    // clv = (1050 - 1000) / (1060 - 1000) = 50 / 60 = 0.833333...
    assert!((state_value(&eval1, "seen_clv") - (50.0 / 60.0)).abs() < 1e-6);
    assert!((state_value(&eval1, "seen_fills") - 2.0).abs() < 1e-9);
    assert!((state_value(&eval1, "seen_last_px") - 1_000.0).abs() < 1e-9);
    assert!((state_value(&eval1, "seen_secs_since_fill") - 3_600.0).abs() < 1e-9);
    assert!((state_value(&eval1, "seen_move_bps") - 500.0).abs() < 1e-9);
}

fn general_series_test_program() -> RulesProgram {
    use backcraft_contracts::PolicySeries;
    let ind = |id: &str, indicator: PolicyIndicatorKind| PolicyIndicator {
        id: id.into(),
        indicator,
        source_interval: None,
        source_market: None,
    };
    let capture = |id: &str, indicator_id: &str| PolicyState {
        id: id.into(),
        initial: 0.0,
        scope: PolicyStateScope::Global,
        next: NumericExpr::Indicator {
            id: indicator_id.into(),
        },
    };
    RulesProgram {
        indicators: vec![
            ind(
                "qt_sma3",
                PolicyIndicatorKind::Sma {
                    window: 3,
                    series: PolicySeries::QuoteTurnover,
                },
            ),
            ind(
                "qt_z3",
                PolicyIndicatorKind::ZScore {
                    window: 3,
                    series: PolicySeries::QuoteTurnover,
                },
            ),
            ind(
                "qt_prior_hi2",
                PolicyIndicatorKind::PriorHigh {
                    window: 2,
                    series: PolicySeries::QuoteTurnover,
                },
            ),
            ind("vwap3", PolicyIndicatorKind::Vwap { window: 3 }),
        ],
        states: vec![
            capture("s_qt_sma3", "qt_sma3"),
            capture("s_qt_z3", "qt_z3"),
            capture("s_qt_hi2", "qt_prior_hi2"),
            capture("s_vwap3", "vwap3"),
        ],
        rules: vec![PolicyRule {
            id: "enter_above_vwap".into(),
            condition: BoolExpr::Compare {
                comparison: CompareOp::Gt,
                left: NumericExpr::Indicator { id: "vwap3".into() },
                right: constant(0.0),
            },
            target: PolicyTarget::Weight {
                value: constant(1.0),
            },
        }],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    }
}

#[test]
fn general_series_and_vwap_match_hand_computed_values_and_zero_volume_fails_closed() {
    let mut evaluator = RulesEvaluator::new(
        &definition(general_series_test_program()),
        market(),
        CandleInterval::H1,
    )
    .expect("compile");

    let make_bar = |idx: i64, close: i64, vol: i64, turnover: i64| {
        let mut bar = observation(idx, close);
        bar.candle.volume = AssetQuantity::new(Decimal::from(vol)).expect("vol");
        bar.candle.quote_turnover = QuoteAmount::new(Decimal::from(turnover)).expect("qt");
        bar
    };
    // Bars 0, 1, 2: turnover = 100, 200, 300; vol = 1, 2, 3
    // On bar 2 (3rd bar):
    // - qt_sma3 = (100 + 200 + 300) / 3 = 200.0
    // - sample std of [100, 200, 300] = sqrt(((100^2 + 0 + 100^2) / 2)) = 100.0 -> z = (300 - 200) / 100 = 1.0
    // - qt_prior_hi2 = max(100, 200) = 200.0 (prior 2 bars excluding current bar 2)
    // - vwap3 = (100 + 200 + 300) / (1 + 2 + 3) = 600 / 6 = 100.0
    assert!(
        evaluator
            .observe(&make_bar(0, 100, 1, 100), cash())
            .expect("b0")
            .is_none()
    );
    assert!(
        evaluator
            .observe(&make_bar(1, 100, 2, 200), cash())
            .expect("b1")
            .is_none()
    );
    let eval2 = evaluator
        .observe(&make_bar(2, 100, 3, 300), cash())
        .expect("b2")
        .expect("ready at bar 2");
    assert_eq!(
        eval2.trace.matched_rule_id.as_deref(),
        Some("enter_above_vwap")
    );
    assert!((state_value(&eval2, "s_qt_sma3") - 200.0).abs() < 1e-9);
    assert!((state_value(&eval2, "s_qt_z3") - 1.0).abs() < 1e-9);
    assert!((state_value(&eval2, "s_qt_hi2") - 200.0).abs() < 1e-9);
    assert!((state_value(&eval2, "s_vwap3") - 100.0).abs() < 1e-9);

    // Three consecutive zero-volume bars must make vwap3 return None (fail-closed -> evaluator returns None / no entry).
    let _ = evaluator
        .observe(&make_bar(3, 100, 0, 0), cash())
        .expect("b3");
    let _ = evaluator
        .observe(&make_bar(4, 100, 0, 0), cash())
        .expect("b4");
    let eval5 = evaluator
        .observe(&make_bar(5, 100, 0, 0), cash())
        .expect("b5");
    assert!(
        eval5.is_none(),
        "zero-volume VWAP window must fail closed without emitting a decision"
    );
}
