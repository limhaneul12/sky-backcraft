use super::*;
use backcraft_contracts::PolicyStateScope;

fn sample_indicator(id: &str, expr: &str) -> CompactIndicatorSpec {
    CompactIndicatorSpec {
        id: id.into(),
        expr: expr.into(),
    }
}

#[test]
fn round_trip_compile_passes_definition_validate_and_flattens_boolean_chains()
-> Result<(), LabError> {
    let spec = CompactPolicySpec {
        name: "EMA-RSI Trend Pullback".into(),
        description: "Exit first, then enter with unary negative and builtin operands".into(),
        indicators: vec![
            sample_indicator("px", "close"),
            sample_indicator("ema_fast", "ema(close, 20)"),
            sample_indicator("ema_slow", "ema(60)"),
            sample_indicator("rsi14", "rsi(14)"),
            sample_indicator("bb_hi", "bollinger_upper(20, 2.0)"),
            sample_indicator("macd_h", "macd_histogram(12, 26, 9)"),
        ],
        states: vec![CompactStateSpec {
            id: "cooldown".into(),
            initial: 0.0,
            scope: PolicyStateScope::Episode,
            next: "if(in_position, cooldown + 1, 0)".into(),
        }],
        rules: vec![
            CompactRuleSpec {
                id: "exit_profit_or_stop".into(),
                role: Some(PolicyConditionRole::Exit),
                when: "position == LONG and (px >= bb_hi or unrealized_return_bps <= -150 or held_bars >= 24)"
                    .into(),
                target: "0.0".into(),
            },
            CompactRuleSpec {
                id: "enter_pullback".into(),
                role: Some(PolicyConditionRole::Entry),
                when: "position == CASH and ema_fast > ema_slow and rsi14 < 35 and macd_h > 0 and cooldown == 0"
                    .into(),
                target: "clamp(1.0 - abs(cost_trailing_drawdown_bps) / 10000, 0.25, 1.0)".into(),
            },
        ],
        fallback: "HOLD".into(),
        signal_expiry: Some(PolicySignalExpiry::DecisionBars { bars: 2 }),
    };

    let report = compile_compact_policy(&spec, Some(CandleInterval::H1))?;
    report.definition.validate()?;
    assert_eq!(
        report.definition_digest,
        ContentHash::of_value(&report.definition)?
    );
    assert_eq!(report.ast_metrics.indicator_count, 6);
    assert_eq!(report.ast_metrics.state_count, 1);
    assert_eq!(report.ast_metrics.rule_count, 2);
    assert!(
        report.static_warnings.is_empty(),
        "unexpected warnings: {:?}",
        report.static_warnings
    );

    let PolicyProgram::Rules { ref program } = report.definition.program;
    match &program.rules[1].condition {
        BoolExpr::And { conditions } => assert_eq!(conditions.len(), 5),
        other => {
            return Err(LabError::Internal(format!(
                "expected flattened And, got {other:?}"
            )));
        }
    }
    assert_eq!(program.condition_roles.len(), 2);
    assert_eq!(
        program.condition_roles[0].ast_path,
        "rule:exit_profit_or_stop:when"
    );
    assert_eq!(
        program.condition_roles[1].ast_path,
        "rule:enter_pullback:when"
    );
    Ok(())
}

#[test]
fn entry_quota_role_auto_binds_exact_and_clause_path_and_validates() -> Result<(), LabError> {
    let spec = CompactPolicySpec {
        name: "Quota Guarded Breakout".into(),
        description: "Tests auto-path binding for ENTRY_QUOTA".into(),
        indicators: vec![
            sample_indicator("px", "close"),
            sample_indicator("hi20", "prior_high(20)"),
        ],
        states: vec![CompactStateSpec {
            id: "entries_used".into(),
            initial: 0.0,
            scope: PolicyStateScope::Global,
            next: "if(crosses_above(px, hi20), entries_used + 1, entries_used)".into(),
        }],
        rules: vec![CompactRuleSpec {
            id: "enter_limited".into(),
            role: Some(PolicyConditionRole::EntryQuota),
            when: "is_cash && crosses_above(px, hi20) && entries_used < 5".into(),
            target: "1.0".into(),
        }],
        fallback: "hold".into(),
        signal_expiry: None,
    };

    let report = compile_compact_policy(&spec, Some(CandleInterval::H1))?;
    report.definition.validate()?;
    let PolicyProgram::Rules { ref program } = report.definition.program;
    assert_eq!(
        program.condition_roles,
        vec![PolicyConditionRoleDeclaration {
            ast_path: "rule:enter_limited:when:and:2".into(),
            role: PolicyConditionRole::EntryQuota,
        }]
    );
    // prior_high(20) warmup = 21, plus +1 for crosses_above = 22.
    assert_eq!(report.required_warmup.len(), 1);
    assert_eq!(report.required_warmup[0].warmup_bars, 22);
    Ok(())
}

#[test]
fn cross_market_and_mtf_warmup_extraction_separates_streams_deterministically()
-> Result<(), LabError> {
    let spec = CompactPolicySpec {
        name: "Cross-Market MTF Regime".into(),
        description: "M15 altcoin conditioned on H4 self trend and H1 KRW-BTC regime".into(),
        indicators: vec![
            sample_indicator("px", "close"),
            sample_indicator("rsi_m15", "rsi(14)"),
            sample_indicator("ema_h4", "ema(close, 60, interval=h4)"),
            sample_indicator("btc_sma_h1", "sma(200, interval=h1, market=KRW-BTC)"),
            sample_indicator("btc_roc_h1", "roc(12, market=KRW-BTC, interval=h1)"),
        ],
        states: Vec::new(),
        rules: vec![CompactRuleSpec {
            id: "enter".into(),
            role: Some(PolicyConditionRole::Entry),
            when: "position == CASH and px > ema_h4 and rsi_m15 < 35 and btc_sma_h1 > 0 and btc_roc_h1 > 0".into(),
            target: "0.8".into(),
        }],
        fallback: "HOLD".into(),
        signal_expiry: None,
    };

    let report = compile_compact_policy(&spec, Some(CandleInterval::M15))?;
    report.definition.validate()?;
    let PolicyProgram::Rules { ref program } = report.definition.program;
    let btc_ind = program
        .indicators
        .iter()
        .find(|ind| ind.id == "btc_sma_h1")
        .ok_or_else(|| LabError::Internal("missing btc_sma_h1".into()))?;
    assert_eq!(
        btc_ind.source_market,
        Some(MarketId::parse_upbit("KRW-BTC")?)
    );
    assert_eq!(
        report.required_warmup,
        vec![
            CompiledSourceWarmup {
                source_market: None,
                source_interval: Some(CandleInterval::M15),
                warmup_bars: 15, // rsi(14) -> 15
            },
            CompiledSourceWarmup {
                source_market: None,
                source_interval: Some(CandleInterval::H4),
                warmup_bars: 60, // ema(60) -> 60
            },
            CompiledSourceWarmup {
                source_market: Some(MarketId::parse_upbit("KRW-BTC")?),
                source_interval: Some(CandleInterval::H1),
                warmup_bars: 200, // max(sma(200)=200, roc(12)=13)
            },
        ]
    );
    Ok(())
}

#[test]
fn static_linter_flags_unused_indicator_unused_state_shadowed_exit_and_tautology()
-> Result<(), LabError> {
    let spec = CompactPolicySpec {
        name: "Linted Policy".into(),
        description: String::new(),
        indicators: vec![
            sample_indicator("px", "close"),
            sample_indicator("unused_atr", "atr(14)"),
        ],
        states: vec![CompactStateSpec {
            id: "dead_counter".into(),
            initial: 0.0,
            scope: PolicyStateScope::Global,
            next: "dead_counter + 1".into(),
        }],
        rules: vec![
            CompactRuleSpec {
                id: "unguarded_entry".into(),
                role: None,
                when: "px > 100".into(),
                target: "1.0".into(),
            },
            CompactRuleSpec {
                id: "always_true".into(),
                role: None,
                when: "1 + 1 == 2".into(),
                target: "HOLD".into(),
            },
            CompactRuleSpec {
                id: "late_exit".into(),
                role: Some(PolicyConditionRole::Exit),
                when: "in_position and px < 90".into(),
                target: "0.0".into(),
            },
        ],
        fallback: "HOLD".into(),
        signal_expiry: None,
    };

    let report = compile_compact_policy(&spec, None)?;
    let codes = report
        .static_warnings
        .iter()
        .map(|warning| warning.code.as_str())
        .collect::<Vec<_>>();
    assert!(codes.contains(&"UNUSED_INDICATOR"), "codes: {codes:?}");
    assert!(codes.contains(&"UNUSED_STATE"), "codes: {codes:?}");
    assert!(
        codes.contains(&"EXIT_SHADOWED_BY_EARLIER_RULE"),
        "codes: {codes:?}"
    );
    assert!(
        codes.contains(&"TAUTOLOGICAL_RULE_SHADOWS_LATER_RULES"),
        "codes: {codes:?}"
    );
    Ok(())
}

#[test]
fn fails_closed_on_unknown_identifier_excessive_depth_and_malformed_syntax() {
    let unknown_spec = CompactPolicySpec {
        name: "Unknown Ident".into(),
        description: String::new(),
        indicators: vec![sample_indicator("px", "close")],
        states: Vec::new(),
        rules: vec![CompactRuleSpec {
            id: "r1".into(),
            role: None,
            when: "px > nonexistent_signal".into(),
            target: "1.0".into(),
        }],
        fallback: "HOLD".into(),
        signal_expiry: None,
    };
    assert!(matches!(
        compile_compact_policy(&unknown_spec, None),
        Err(LabError::InvalidConfig(_))
    ));

    let deep_target = format!("{}px{}", "abs(".repeat(21), ")".repeat(21));
    let deep_spec = CompactPolicySpec {
        name: "Too Deep".into(),
        description: String::new(),
        indicators: vec![sample_indicator("px", "close")],
        states: Vec::new(),
        rules: vec![CompactRuleSpec {
            id: "r1".into(),
            role: None,
            when: "px > 0".into(),
            target: deep_target,
        }],
        fallback: "HOLD".into(),
        signal_expiry: None,
    };
    assert!(matches!(
        compile_compact_policy(&deep_spec, None),
        Err(LabError::ResourceLimit(_))
    ));

    let malformed_spec = CompactPolicySpec {
        name: "Malformed".into(),
        description: String::new(),
        indicators: vec![sample_indicator("px", "close")],
        states: Vec::new(),
        rules: vec![CompactRuleSpec {
            id: "r1".into(),
            role: None,
            when: "px = 100".into(),
            target: "1.0".into(),
        }],
        fallback: "HOLD".into(),
        signal_expiry: None,
    };
    assert!(matches!(
        compile_compact_policy(&malformed_spec, None),
        Err(LabError::InvalidConfig(_))
    ));
}

#[test]
fn supports_all_24_indicator_variants_and_parenthesized_numeric_comparisons() -> Result<(), LabError>
{
    let indicators = [
        ("o", "open"),
        ("h", "high"),
        ("l", "low"),
        ("c", "close"),
        ("v", "volume"),
        ("qt", "quote_turnover"),
        ("s", "sma(10)"),
        ("e", "ema(10)"),
        ("r", "rsi(14)"),
        ("sv", "sample_vol(20)"),
        ("av", "annual_vol(20)"),
        ("ph", "prior_high(20)"),
        ("pl", "prior_low(20)"),
        ("a", "atr(14)"),
        ("bu", "bollinger_upper(20, 2.0)"),
        ("bl", "bollinger_lower(20, 2.0)"),
        ("bbw", "bollinger_bandwidth(20, 2.0)"),
        ("bpb", "bollinger_percent_b(20, 2.0)"),
        ("ml", "macd_line(12, 26)"),
        ("ms", "macd_signal(12, 26, 9)"),
        ("mh", "macd_histogram(12, 26, 9)"),
        ("z", "z_score(20)"),
        ("rc", "roc(12)"),
        ("dd", "drawdown_from_high(20)"),
    ];
    for (id, expr) in indicators {
        let parsed = parse_indicator_expr(id, expr)?;
        assert_eq!(parsed.id, id);
    }

    // Verify `(a + b) > c` and `(if(a > b, 1, 2) + 3) > 4` parse cleanly.
    let ind_set = BTreeSet::from(["a".to_owned(), "b".to_owned(), "c".to_owned()]);
    let state_set = BTreeSet::new();
    let cmp = parse_bool_expression("(a + b) * 2 > c", &ind_set, &state_set, "test")?;
    assert!(matches!(
        cmp,
        BoolExpr::Compare {
            comparison: CompareOp::Gt,
            ..
        }
    ));

    let nested_if = parse_bool_expression(
        "(if(a > b, 1, 2) + 3) >= c and (not is_long)",
        &ind_set,
        &state_set,
        "test",
    )?;
    assert!(matches!(nested_if, BoolExpr::And { .. }));
    Ok(())
}

#[test]
fn compiles_general_series_indicators_vwap_and_preserves_legacy_default_series_digest()
-> Result<(), LabError> {
    let spec = CompactPolicySpec {
        name: "Volume Turnover VWAP Breakout".into(),
        description: "Exercises general series selectors and rolling VWAP".into(),
        indicators: vec![
            sample_indicator("qt_sma3", "sma(quote_turnover, 3)"),
            sample_indicator("vol_ema5", "ema(volume, 5)"),
            sample_indicator("qt_z4", "z_score(quote_turnover, 4)"),
            sample_indicator("qt_hi3", "prior_high(quote_turnover, 3)"),
            sample_indicator("vwap3", "vwap(3)"),
            sample_indicator("h1_qt_sma2", "sma(quote_turnover, 2, interval=h1)"),
            sample_indicator("px", "close"),
        ],
        states: Vec::new(),
        rules: vec![CompactRuleSpec {
            id: "enter_volume_surge".into(),
            role: Some(PolicyConditionRole::Entry),
            when: "px > vwap3 and qt_z4 > 1.5 and qt_sma3 > 0 and vol_ema5 > 0 and qt_hi3 > 0 and h1_qt_sma2 > 0".into(),
            target: "1.0".into(),
        }],
        fallback: "HOLD".into(),
        signal_expiry: None,
    };
    let report = compile_compact_policy(&spec, Some(CandleInterval::M15))?;
    report.definition.validate()?;
    let PolicyProgram::Rules { ref program } = report.definition.program;
    assert!(matches!(
        program.indicators[0].indicator,
        PolicyIndicatorKind::Sma {
            window: 3,
            series: backcraft_contracts::PolicySeries::QuoteTurnover,
        }
    ));
    assert!(matches!(
        program.indicators[1].indicator,
        PolicyIndicatorKind::Ema {
            window: 5,
            series: backcraft_contracts::PolicySeries::Volume,
        }
    ));
    assert!(matches!(
        program.indicators[2].indicator,
        PolicyIndicatorKind::ZScore {
            window: 4,
            series: backcraft_contracts::PolicySeries::QuoteTurnover,
        }
    ));
    assert!(matches!(
        program.indicators[3].indicator,
        PolicyIndicatorKind::PriorHigh {
            window: 3,
            series: backcraft_contracts::PolicySeries::QuoteTurnover,
        }
    ));
    assert!(matches!(
        program.indicators[4].indicator,
        PolicyIndicatorKind::Vwap { window: 3 }
    ));
    assert_eq!(
        program.indicators[5].source_interval,
        Some(CandleInterval::H1)
    );
    assert!(matches!(
        program.indicators[5].indicator,
        PolicyIndicatorKind::Sma {
            window: 2,
            series: backcraft_contracts::PolicySeries::QuoteTurnover,
        }
    ));
    Ok(())
}

#[test]
fn legacy_default_series_omission_preserves_canonical_digest() -> Result<(), LabError> {
    // Default series omission preserves byte-identical JSON and ContentHash.
    let implicit = CompactPolicySpec {
        name: "Digest Invariance".into(),
        description: String::new(),
        indicators: vec![
            sample_indicator("ema20", "ema(20)"),
            sample_indicator("hi10", "prior_high(10)"),
            sample_indicator("lo10", "prior_low(10)"),
        ],
        states: Vec::new(),
        rules: vec![CompactRuleSpec {
            id: "r1".into(),
            role: None,
            when: "ema20 > lo10 and hi10 > lo10".into(),
            target: "1.0".into(),
        }],
        fallback: "HOLD".into(),
        signal_expiry: None,
    };
    let explicit = CompactPolicySpec {
        indicators: vec![
            sample_indicator("ema20", "ema(close, 20)"),
            sample_indicator("hi10", "prior_high(high, 10)"),
            sample_indicator("lo10", "prior_low(low, 10)"),
        ],
        ..implicit.clone()
    };
    let r_implicit = compile_compact_policy(&implicit, None)?;
    let r_explicit = compile_compact_policy(&explicit, None)?;
    let j_implicit = serde_json::to_string(&r_implicit.definition)?;
    let j_explicit = serde_json::to_string(&r_explicit.definition)?;
    assert_eq!(j_implicit, j_explicit);
    assert!(
        !j_implicit.contains("\"series\""),
        "default series must be omitted from canonical JSON: {j_implicit}"
    );
    assert_eq!(r_implicit.definition_digest, r_explicit.definition_digest);
    Ok(())
}
