use super::validation::MAX_AST_DEPTH;
use super::*;
use crate::{LabError, PositionState};

fn constant(value: f64) -> NumericExpr {
    NumericExpr::Constant { value }
}

fn definition(program: RulesProgram) -> PolicyDefinition {
    PolicyDefinition {
        schema_version: POLICY_SCHEMA_VERSION.into(),
        name: "custom_policy".into(),
        description: String::new(),
        program: PolicyProgram::Rules { program },
    }
}

fn valid_program() -> RulesProgram {
    RulesProgram {
        indicators: vec![PolicyIndicator {
            id: "close".into(),
            indicator: PolicyIndicatorKind::Close,
            source_interval: None,
            source_market: None,
        }],
        states: vec![PolicyState {
            id: "memory".into(),
            initial: 0.0,
            scope: PolicyStateScope::Global,
            next: NumericExpr::State {
                id: "memory".into(),
            },
        }],
        rules: vec![PolicyRule {
            id: "enter".into(),
            condition: BoolExpr::Compare {
                comparison: CompareOp::Gt,
                left: NumericExpr::Indicator { id: "close".into() },
                right: constant(0.0),
            },
            target: PolicyTarget::Weight {
                value: constant(1.0),
            },
        }],
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
        condition_roles: Vec::new(),
    }
}

#[test]
fn quota_role_requires_an_integer_state_limit() {
    let mut program = valid_program();
    program
        .condition_roles
        .push(PolicyConditionRoleDeclaration {
            ast_path: "rule:enter:when".into(),
            role: PolicyConditionRole::EntryQuota,
        });
    assert!(definition(program.clone()).validate().is_err());
    program.rules[0].condition = BoolExpr::Compare {
        comparison: CompareOp::Lt,
        left: NumericExpr::State {
            id: "memory".into(),
        },
        right: constant(12.0),
    };
    assert!(definition(program).validate().is_ok());
}

#[test]
fn validator_enforces_limits_references_and_finite_values() {
    assert!(definition(valid_program()).validate().is_ok());

    let mut invalid_reference = valid_program();
    invalid_reference.rules[0].condition = BoolExpr::PositionIs {
        state: PositionState::Cash,
    };
    invalid_reference.states[0].next = NumericExpr::Indicator {
        id: "missing".into(),
    };
    assert!(definition(invalid_reference).validate().is_err());

    let mut invalid_window = valid_program();
    invalid_window.indicators[0].indicator = PolicyIndicatorKind::Sma {
        window: 5_001,
        series: PolicySeries::Close,
    };
    assert!(definition(invalid_window).validate().is_err());

    let mut nonfinite = valid_program();
    nonfinite.states[0].initial = f64::NAN;
    assert!(definition(nonfinite).validate().is_err());

    let mut oversized_ast = constant(0.0);
    for _ in 0..MAX_AST_DEPTH {
        oversized_ast = NumericExpr::Abs {
            value: Box::new(oversized_ast),
        };
    }
    let mut excessive_depth = valid_program();
    excessive_depth.rules[0].target = PolicyTarget::Weight {
        value: oversized_ast,
    };
    assert!(definition(excessive_depth).validate().is_err());
}

#[test]
fn source_market_none_preserves_legacy_json_and_definition_digest() -> Result<(), LabError> {
    let def = definition(valid_program());
    let serialized = serde_json::to_string(&def)?;
    assert!(
        !serialized.contains("source_market"),
        "None source_market must be omitted from canonical JSON: {serialized}"
    );
    let legacy_json = r#"{"schema_version":"1.0","name":"custom_policy","description":"","program":{"kind":"RULES","program":{"indicators":[{"id":"close","indicator":{"kind":"CLOSE"}}],"states":[{"id":"memory","initial":0.0,"next":{"op":"STATE","id":"memory"}}],"rules":[{"id":"enter","condition":{"op":"COMPARE","comparison":"GT","left":{"op":"INDICATOR","id":"close"},"right":{"op":"CONSTANT","value":0.0}},"target":{"kind":"WEIGHT","value":{"op":"CONSTANT","value":1.0}}}],"fallback":{"kind":"HOLD"},"signal_expiry":{"kind":"DECISION_BARS","bars":1}}}}"#;
    assert_eq!(serialized, legacy_json);
    let round_trip: PolicyDefinition = serde_json::from_str(legacy_json)?;
    assert_eq!(
        ContentHash::of_value(&def)?,
        ContentHash::of_value(&round_trip)?
    );
    Ok(())
}

#[test]
fn cross_market_source_requirements_and_warmup_depend_on_evaluated_market() -> Result<(), LabError>
{
    let btc = super::super::MarketId::parse_upbit("KRW-BTC")?;
    let eth = super::super::MarketId::parse_upbit("KRW-ETH")?;
    let xrp = super::super::MarketId::parse_upbit("KRW-XRP")?;
    let program = RulesProgram {
        indicators: vec![
            PolicyIndicator {
                id: "local_sma".into(),
                indicator: PolicyIndicatorKind::Sma {
                    window: 3,
                    series: PolicySeries::Close,
                },
                source_interval: None,
                source_market: None,
            },
            PolicyIndicator {
                id: "btc_m15_sma".into(),
                indicator: PolicyIndicatorKind::Sma {
                    window: 12,
                    series: PolicySeries::Close,
                },
                source_interval: None,
                source_market: Some(btc.clone()),
            },
            PolicyIndicator {
                id: "btc_h1_ema_fast".into(),
                indicator: PolicyIndicatorKind::Ema {
                    window: 5,
                    series: PolicySeries::Close,
                },
                source_interval: Some(super::super::CandleInterval::H1),
                source_market: Some(btc.clone()),
            },
            PolicyIndicator {
                id: "btc_h1_ema_slow".into(),
                indicator: PolicyIndicatorKind::Ema {
                    window: 20,
                    series: PolicySeries::Close,
                },
                source_interval: Some(super::super::CandleInterval::H1),
                source_market: Some(btc.clone()),
            },
            PolicyIndicator {
                id: "eth_h4_close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: Some(super::super::CandleInterval::H4),
                source_market: Some(eth.clone()),
            },
        ],
        states: Vec::new(),
        rules: Vec::new(),
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let def = definition(program);
    def.validate()?;

    // Unknown market: only source_market.is_none() indicators warm the decision stream.
    assert_eq!(
        def.decision_warmup_bars(super::super::CandleInterval::M15)?,
        3
    );
    // Evaluated on KRW-XRP: btc_m15_sma is external, so decision warmup stays 3.
    assert_eq!(
        def.decision_warmup_bars_for_market(&xrp, super::super::CandleInterval::M15)?,
        3
    );
    assert!(def.has_external_market_sources(&xrp));
    assert_eq!(
        def.source_requirements_for_market(&xrp, super::super::CandleInterval::M15),
        vec![
            (btc.clone(), super::super::CandleInterval::M15, 12),
            (btc.clone(), super::super::CandleInterval::H1, 20),
            (eth.clone(), super::super::CandleInterval::H4, 1),
        ]
    );

    // Evaluated on KRW-BTC: btc_m15_sma sits on the decision stream (warmup 12),
    // while BTC H1 and ETH H4 remain external.
    assert_eq!(
        def.decision_warmup_bars_for_market(&btc, super::super::CandleInterval::M15)?,
        12
    );
    assert!(def.has_external_market_sources(&btc));
    assert_eq!(
        def.source_requirements_for_market(&btc, super::super::CandleInterval::M15),
        vec![
            (btc.clone(), super::super::CandleInterval::H1, 20),
            (eth.clone(), super::super::CandleInterval::H4, 1),
        ]
    );

    assert_eq!(
        def.declared_source_feeds(&xrp),
        vec![
            (btc, super::super::CandleInterval::H1),
            (eth, super::super::CandleInterval::H4),
        ]
    );
    Ok(())
}
