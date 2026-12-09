//! Cross-market policies through plan admission: strict causality, point-in-time
//! invariance of the causal digest and fail-closed admission.

use backcraft_contracts::policy::{
    BoolExpr, CompareOp, NumericExpr, PolicyDefinition, PolicyIndicator, PolicyIndicatorKind,
    PolicyProgram, PolicyTarget, RulesProgram,
};
use backcraft_contracts::policy::{PolicyRule, PolicySignalExpiry};
use backcraft_contracts::{
    AdmissionStatus, CandleInterval, CandleObservation, ContentHash, DatasetSnapshot,
    FrozenPolicyRevision, LabError, MarketId, ObservationId, ReasonCode, UtcTimestamp, Weight,
};
use backcraft_contracts::{AssetQuantity, PriceKrw, QuoteAmount};
use backcraft_engine::policy_engine::test_support::{revision_for, time};
use backcraft_engine::policy_engine::{PolicyEvaluator, PreparedBarCache};
use chrono::Duration;
use rust_decimal::Decimal;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "single deterministic cross-market backtest proves strict causality, PIT prefix invariance, fail-closed admission, and legacy checkpoint compatibility"
)]
fn cross_market_backtest_enforces_strict_causality_pit_invariance_and_fail_closed_admission()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_contracts::{
        BasisPoints, CausalExecutionPolicy, CollectRequest, CostPolicy, DatasetId, DatasetManifest,
        DatasetStatus, EvidenceUnavailablePolicy, ExecutionPolicy, ExperimentSpec,
        MarketDataOrigin, MarketRuleSnapshot, PitPolicy, PolicyId, PolicyOrigin, PolicyRevisionId,
        PolicyRevisionRef, ReportClock, RequestId, RuleProvenance, RuleSnapshotId, RunId,
        StrategyKind, TerminalPolicy, TickBand, UtcRange,
    };

    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let xrp = MarketId::parse_upbit("KRW-XRP")?;

    // Policy evaluated on KRW-XRP M15 referencing KRW-BTC H1 SMA(2).
    // Goes 100% long when KRW-BTC H1 SMA(2) > 150.0, else 0% cash.
    let program = RulesProgram {
        indicators: vec![
            PolicyIndicator {
                id: "xrp_close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: None,
                source_market: None,
            },
            PolicyIndicator {
                id: "btc_h1_sma2".into(),
                indicator: PolicyIndicatorKind::Sma { window: 2 },
                source_interval: Some(CandleInterval::H1),
                source_market: Some(btc.clone()),
            },
        ],
        states: Vec::new(),
        rules: vec![PolicyRule {
            id: "btc_regime_long".into(),
            condition: BoolExpr::Compare {
                comparison: CompareOp::Gt,
                left: NumericExpr::Indicator {
                    id: "btc_h1_sma2".into(),
                },
                right: NumericExpr::Constant { value: 150.0 },
            },
            target: PolicyTarget::Weight {
                value: NumericExpr::Constant { value: 1.0 },
            },
        }],
        fallback: PolicyTarget::Weight {
            value: NumericExpr::Constant { value: 0.0 },
        },
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    };
    let policy_def = PolicyDefinition {
        schema_version: backcraft_contracts::POLICY_SCHEMA_VERSION.into(),
        name: "xrp_with_btc_h1_filter".into(),
        description: "cross-market causal BTC H1 SMA(2) regime filter".into(),
        program: PolicyProgram::Rules { program },
    };
    let digest = ContentHash::of_value(&policy_def)?;
    let frozen = FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new("xrp-btc-filter")?,
            revision_id: PolicyRevisionId::new("xrp-btc-filter-rev1")?,
            definition_digest: digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition: policy_def,
    };

    // Fail-closed guard: feeding a KRW-XRP bar into KRW-BTC indicator must fail closed.
    let mut direct_eval =
        PolicyEvaluator::compile_frozen_revision(&frozen, xrp.clone(), CandleInterval::M15)?;
    let wrong_market_bar = make_cross_bar(
        &xrp,
        CandleInterval::H1,
        time("2025-01-01T00:00:00Z"),
        100,
        "wrong-xrp-h1",
    )?;
    assert!(matches!(
        direct_eval.observe_source("btc_h1_sma2", &wrong_market_bar),
        Err(LabError::DataGap(_))
    ));

    // Legacy checkpoint compatibility: IndicatorRuntime JSON without `source_market` deserializes cleanly.
    let same_market_rev = revision_for(
        RulesProgram {
            indicators: vec![PolicyIndicator {
                id: "close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: None,
                source_market: None,
            }],
            states: Vec::new(),
            rules: Vec::new(),
            fallback: PolicyTarget::Hold,
            signal_expiry: PolicySignalExpiry::EndOfRange,
            condition_roles: Vec::new(),
        },
        "legacy-checkpoint-compat",
    );
    let legacy_eval = PolicyEvaluator::compile_frozen_revision(
        &same_market_rev,
        xrp.clone(),
        CandleInterval::M15,
    )?;
    let legacy_json = serde_json::to_string(&legacy_eval)?;
    assert!(!legacy_json.contains("source_market"));
    let _restored: PolicyEvaluator = serde_json::from_str(&legacy_json)?;

    // Build evaluation range [02:00, 05:00) UTC (3 hours = 12 M15 bars).
    // Warmup needs 1 M15 bar before 02:00 ([01:45, 02:00)) and 2 BTC H1 bars before 02:00
    // ([00:00, 01:00) and [01:00, 02:00)).
    let eval_start = time("2025-01-01T02:00:00Z");
    let eval_end = time("2025-01-01T05:00:00Z");
    let eval_range = UtcRange::new(eval_start, eval_end)?;

    // XRP M15 bars from 01:00 to 06:00 (20 bars) at constant price 1_000 KRW.
    let xrp_start = time("2025-01-01T01:00:00Z");
    let xrp_obs: Vec<CandleObservation> = (0_i64..20)
        .map(|i| {
            let open = UtcTimestamp(xrp_start.0 + Duration::minutes(15 * i));
            make_cross_bar(&xrp, CandleInterval::M15, open, 1_000, &format!("xrp-{i}"))
        })
        .collect::<Result<Vec<_>, _>>()?;

    // BTC H1 bars:
    //   00:00..01:00 -> close 100
    //   01:00..02:00 -> close 100  => at 02:00..02:45 SMA(2) = 100 <= 150 (CASH)
    //   02:00..03:00 -> close 200  => at 03:00..03:45 SMA(2) = (100+200)/2 = 150 <= 150 (CASH)
    //   03:00..04:00 -> close 300  => at 04:00..04:45 SMA(2) = (200+300)/2 = 250 > 150 (LONG!)
    //   04:00..05:00 -> close 50   (closes at 05:00 == eval_end, after last_decision 04:45 -> MUST NOT leak!)
    //   05:00..06:00 -> close 9999 (future suffix -> MUST NOT leak!)
    let btc_start = time("2025-01-01T00:00:00Z");
    let btc_closes_base = [100_i64, 100, 200, 300, 50];
    let btc_obs_base: Vec<CandleObservation> = btc_closes_base
        .iter()
        .enumerate()
        .map(|(idx, close)| {
            let open =
                UtcTimestamp(btc_start.0 + Duration::hours(i64::try_from(idx).expect("idx")));
            make_cross_bar(
                &btc,
                CandleInterval::H1,
                open,
                *close,
                &format!("btc-{idx}"),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut btc_obs_with_future = btc_obs_base.clone();
    // Mutate the bar closing at eval_end (after last_decision 04:45) and append future suffix bars.
    btc_obs_with_future[4] = make_cross_bar(
        &btc,
        CandleInterval::H1,
        time("2025-01-01T04:00:00Z"),
        888_888,
        "btc-4-mutated",
    )?;
    btc_obs_with_future.push(make_cross_bar(
        &btc,
        CandleInterval::H1,
        time("2025-01-01T05:00:00Z"),
        9_999,
        "btc-future-5",
    )?);
    btc_obs_with_future.push(make_cross_bar(
        &btc,
        CandleInterval::H1,
        time("2025-01-01T06:00:00Z"),
        1,
        "btc-future-6",
    )?);

    let make_snapshot = |id: &str,
                         m: &MarketId,
                         interval: CandleInterval,
                         obs: Vec<CandleObservation>|
     -> Result<DatasetSnapshot, LabError> {
        let coverage = UtcRange::new(
            obs.first().expect("first").candle.open_time_utc,
            obs.last().expect("last").candle.close_time_utc,
        )?;
        Ok(DatasetSnapshot {
            manifest: DatasetManifest {
                schema_version: "1.0".into(),
                id: DatasetId::new(id)?,
                request: CollectRequest {
                    request_id: RequestId::new(format!("req-{id}"))?,
                    markets: vec![m.clone()],
                    range: coverage,
                    data_resolution: interval,
                    warmup_bars: 0,
                    completed_only: true,
                },
                coverage,
                status: DatasetStatus::Ready,
                row_count: u64::try_from(obs.len()).expect("len"),
                normalizer_version: "fixture-v1".into(),
                gap_policy: "FAIL_CLOSED".into(),
                semantic_digest: ContentHash::of_value(&obs)?,
                provenance_digest: ContentHash::of_bytes(id.as_bytes()),
                raw_objects: Vec::new(),
                quality_issues: Vec::new(),
                reuse: None,
                origin: MarketDataOrigin::SyntheticTestOnly,
            },
            observations: obs,
        })
    };

    let xrp_ds = make_snapshot("ds-xrp-m15", &xrp, CandleInterval::M15, xrp_obs)?;
    let btc_ds_base = make_snapshot("ds-btc-h1", &btc, CandleInterval::H1, btc_obs_base)?;
    let btc_ds_future = make_snapshot("ds-btc-h1", &btc, CandleInterval::H1, btc_obs_with_future)?;
    assert_ne!(
        btc_ds_base.manifest.semantic_digest, btc_ds_future.manifest.semantic_digest,
        "future suffix mutation must change dataset semantic_digest"
    );

    let make_spec = |dataset_ids: Vec<DatasetId>| -> Result<ExperimentSpec, LabError> {
        let zero = BasisPoints::new(Decimal::ZERO)?;
        Ok(ExperimentSpec {
            schema_version: "3.0".into(),
            dataset_ids,
            markets: vec![xrp.clone()],
            range: eval_range,
            strategies: Vec::new(),
            policy_selections: vec![frozen.reference.clone()],
            causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
            capital_mode: None,
            decision_interval: CandleInterval::M15,
            execution_resolution: CandleInterval::M15,
            latency_ms: 0,
            initial_cash: QuoteAmount::new(Decimal::from(100_000))?,
            costs: CostPolicy {
                buy_fee_bps: zero,
                sell_fee_bps: zero,
                maker_fee_bps: zero,
                half_spread_bps: zero,
                slippage_bps: zero,
                impact_bps: zero,
                assumption_label: "zero-cost cross-market fixture".into(),
                dynamic: None,
            },
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
            protection: None,
            market_rules: MarketRuleSnapshot {
                id: RuleSnapshotId::new("cross-market-rules")?,
                provenance: RuleProvenance::ExplicitScenario,
                valid_range: eval_range,
                observed_at: eval_start,
                source_refs: vec!["synthetic://cross-market".into()],
                assumption_label: "fixture".into(),
                min_notional: QuoteAmount::new(Decimal::ONE)?,
                quantity_step: AssetQuantity::new(Decimal::new(1, 4))?,
                ticks: vec![TickBand {
                    lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                    tick: PriceKrw::new(Decimal::ONE)?,
                }],
                fee_schedule: None,
                trading_state: None,
                maintenance_windows: Vec::new(),
            },
            market_rules_history: Vec::new(),
            terminal_policy: TerminalPolicy::LiquidateScenario,
            evidence_snapshot_id: None,
            pit_policy: PitPolicy::StrictPit,
            evidence_unavailable: EvidenceUnavailablePolicy::CashWithMatchedControl,
            report_clock: ReportClock {
                timezone: "UTC".into(),
                min_annualization_days: 1,
                risk_free_annual: 0.0,
            },
            seed: 7,
        })
    };

    // 1. Fail-closed admission when KRW-BTC dataset is missing from dataset_ids.
    let missing_spec = make_spec(vec![xrp_ds.manifest.id.clone()])?;
    let missing_plan = crate::planning::resolve_with_policies(
        &missing_spec,
        std::slice::from_ref(&xrp_ds),
        None,
        std::slice::from_ref(&frozen),
    )?;
    assert_eq!(missing_plan.admissions.len(), 1);
    assert_eq!(
        missing_plan.admissions[0].status,
        AdmissionStatus::BlockedData
    );
    assert!(
        missing_plan.admissions[0]
            .reasons
            .iter()
            .any(|reason| reason.contains("BLOCKED_DATA[") && reason.contains("market=KRW-BTC")),
        "expected explicit BLOCKED_DATA reason for KRW-BTC, got {:?}",
        missing_plan.admissions[0].reasons
    );

    // 2. Full causal backtest with both datasets -> strictly evaluates completed KRW-BTC H1 bars.
    let base_datasets = vec![xrp_ds.clone(), btc_ds_base];
    let base_spec = make_spec(
        base_datasets
            .iter()
            .map(|d| d.manifest.id.clone())
            .collect(),
    )?;
    let base_plan = crate::planning::resolve_with_policies(
        &base_spec,
        &base_datasets,
        None,
        std::slice::from_ref(&frozen),
    )?;
    assert_eq!(base_plan.admissions[0].status, AdmissionStatus::Eligible);
    let base_causal_digest =
        crate::research::causal_input_digest(&base_plan, &base_datasets, None)?;
    let base_cache = PreparedBarCache::prewarm_for_plan(&base_plan, &base_datasets, &|| false);
    let ledger = backcraft_engine::engine::run_model_with_cache(
        &base_plan,
        &base_datasets,
        None,
        &RunId::new("cross-market-base-run")?,
        &base_plan.admissions[0],
        0,
        &|| false,
        Some(&base_cache),
    )?;

    // Verify exact hand-computed causal BTC H1 SMA(2) at every XRP M15 decision time!
    let policy_signals: Vec<_> = ledger
        .signals
        .iter()
        .filter(|signal| !signal.reasons.contains(&ReasonCode::ArtificialTerminalExit))
        .collect();
    assert_eq!(policy_signals.len(), 12);
    for signal in &policy_signals {
        let btc_sma = signal
            .indicators
            .policy_values
            .iter()
            .find(|v| v.id == "btc_h1_sma2")
            .expect("btc_h1_sma2 indicator")
            .value;
        if signal.signal_time < time("2025-01-01T03:00:00Z") {
            assert!(
                (btc_sma - 100.0).abs() < 1e-9,
                "at {} expected BTC H1 SMA 100.0 (no lookahead into 02:00..03:00 bar), got {btc_sma}",
                signal.signal_time
            );
            assert_eq!(signal.raw_target_weight.get(), Decimal::ZERO);
        } else if signal.signal_time < time("2025-01-01T04:00:00Z") {
            assert!(
                (btc_sma - 150.0).abs() < 1e-9,
                "at {} expected BTC H1 SMA 150.0 (no lookahead into 03:00..04:00 bar), got {btc_sma}",
                signal.signal_time
            );
            assert_eq!(signal.raw_target_weight.get(), Decimal::ZERO);
        } else {
            assert!(
                (btc_sma - 250.0).abs() < 1e-9,
                "at {} expected BTC H1 SMA 250.0, got {btc_sma}",
                signal.signal_time
            );
            assert_eq!(signal.raw_target_weight.get(), Decimal::ONE);
        }
    }
    // Entry fill must occur only after the 04:00:00Z decision (first bar where BTC H1 SMA > 150).
    let buy_fills: Vec<_> = ledger
        .fills
        .iter()
        .filter(|fill| fill.side == backcraft_contracts::Side::Buy)
        .collect();
    assert_eq!(buy_fills.len(), 1);
    assert_eq!(
        buy_fills[0].context.accounting_event_time,
        time("2025-01-01T04:00:00Z")
    );

    // 3. PIT prefix invariance: adding future KRW-BTC H1 bars after eval_end produces
    // identical causal_input_digest, identical signals, and identical fills!
    let future_datasets = vec![xrp_ds, btc_ds_future];
    let future_spec = make_spec(
        future_datasets
            .iter()
            .map(|d| d.manifest.id.clone())
            .collect(),
    )?;
    let future_plan = crate::planning::resolve_with_policies(
        &future_spec,
        &future_datasets,
        None,
        std::slice::from_ref(&frozen),
    )?;
    let future_causal_digest =
        crate::research::causal_input_digest(&future_plan, &future_datasets, None)?;
    assert_eq!(
        base_causal_digest, future_causal_digest,
        "future KRW-BTC H1 suffix bars must not alter causal_input_digest"
    );
    let future_cache =
        PreparedBarCache::prewarm_for_plan(&future_plan, &future_datasets, &|| false);
    let future_ledger = backcraft_engine::engine::run_model_with_cache(
        &future_plan,
        &future_datasets,
        None,
        &RunId::new("cross-market-future-run")?,
        &future_plan.admissions[0],
        0,
        &|| false,
        Some(&future_cache),
    )?;
    assert_eq!(ledger.signals.len(), future_ledger.signals.len());
    for (left, right) in ledger.signals.iter().zip(&future_ledger.signals) {
        assert_eq!(left.signal_time, right.signal_time);
        assert_eq!(left.raw_target_weight, right.raw_target_weight);
        assert_eq!(
            left.indicators.policy_values,
            right.indicators.policy_values
        );
    }
    assert_eq!(ledger.fills.len(), future_ledger.fills.len());
    for (left, right) in ledger.fills.iter().zip(&future_ledger.fills) {
        assert_eq!(
            left.context.accounting_event_time,
            right.context.accounting_event_time
        );
        assert_eq!(left.side, right.side);
        assert_eq!(left.price, right.price);
        assert_eq!(left.qty, right.qty);
    }
    Ok(())
}

fn make_cross_bar(
    market: &MarketId,
    interval: CandleInterval,
    open: UtcTimestamp,
    close_price: i64,
    id: &str,
) -> Result<CandleObservation, LabError> {
    let close_time = UtcTimestamp(open.0 + interval.duration());
    let price = PriceKrw::new(Decimal::from(close_price))?;
    let candle = backcraft_contracts::CandleRecord {
        market: market.code(),
        interval,
        open_time_utc: open,
        close_time_utc: close_time,
        open: price,
        high: price,
        low: price,
        close: price,
        volume: AssetQuantity::new(Decimal::from(10_000))?,
        quote_turnover: QuoteAmount::new(Decimal::from(close_price * 10_000))?,
        completed: true,
    };
    let digest = backcraft_contracts::observation_digest(&candle)?;
    Ok(CandleObservation {
        id: ObservationId::new(id)?,
        candle,
        content_digest: digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    })
}
