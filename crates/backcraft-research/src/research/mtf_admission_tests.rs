//! Multi-timeframe plans admitted by the planner and run through the engine:
//! admission of recorded no-trade spans and missing decision bars, and causal
//! digests across derived and native layouts.

use backcraft_contracts::policy::{
    BoolExpr, CompareOp, FrozenPolicyRevision, NumericExpr, PolicyDefinition, PolicyIndicator,
    PolicyIndicatorKind, PolicyOrigin, PolicyProgram, PolicyRevisionRef, PolicyRule,
    PolicySignalExpiry, PolicyTarget, RulesProgram,
};
use backcraft_contracts::{
    AdmissionStatus, AssetQuantity, CandleInterval, CandleObservation, CandleRecord,
    CausalExecutionPolicy, ContentHash, DatasetSnapshot, LabError, MarketId, ModelStatus, PriceKrw,
    QuoteAmount, ResolvedPlan, RunId, Side, StrategyKind, UtcRange, UtcTimestamp,
};
use backcraft_engine::engine::run_model;
use backcraft_engine::engine::test_support::{buy_and_hold_fixture, mtf_dataset, time};
use rust_decimal::Decimal;

fn mtf_m1_observations() -> Vec<CandleObservation> {
    let origin = time("2025-01-01T00:00:00Z");
    (0_i64..(51 * 60))
        .map(|minute| {
            let open_time = UtcTimestamp(origin.0 + chrono::Duration::minutes(minute));
            let close = Decimal::from(100 + minute);
            CandleObservation {
                id: backcraft_contracts::ObservationId::from_seed(&format!("mtf-m1-{minute}")),
                candle: CandleRecord {
                    market: "KRW-BTC".into(),
                    interval: CandleInterval::M1,
                    open_time_utc: open_time,
                    close_time_utc: UtcTimestamp(open_time.0 + chrono::Duration::minutes(1)),
                    open: PriceKrw::new(close - Decimal::ONE).expect("open"),
                    high: PriceKrw::new(close + Decimal::ONE).expect("high"),
                    low: PriceKrw::new(close - Decimal::ONE).expect("low"),
                    close: PriceKrw::new(close).expect("close"),
                    volume: AssetQuantity::new(Decimal::from(10_000)).expect("volume"),
                    quote_turnover: QuoteAmount::new(close * Decimal::from(10_000))
                        .expect("turnover"),
                    completed: true,
                },
                content_digest: ContentHash::of_bytes(format!("mtf-m1-{minute}").as_bytes()),
                raw_object_ids: Vec::new(),
                constituent_ids: Vec::new(),
            }
        })
        .collect()
}

fn mtf_definition(reverse_declarations: bool) -> PolicyDefinition {
    let mut indicators = vec![
        PolicyIndicator {
            id: "h1_ema20".into(),
            indicator: PolicyIndicatorKind::Ema {
                window: 20,
                series: backcraft_contracts::PolicySeries::Close,
            },
            source_interval: Some(CandleInterval::H1),
            source_market: None,
        },
        PolicyIndicator {
            id: "h1_ema50".into(),
            indicator: PolicyIndicatorKind::Ema {
                window: 50,
                series: backcraft_contracts::PolicySeries::Close,
            },
            source_interval: Some(CandleInterval::H1),
            source_market: None,
        },
        PolicyIndicator {
            id: "m15_rsi14".into(),
            indicator: PolicyIndicatorKind::Rsi {
                window: 14,
                series: backcraft_contracts::PolicySeries::Close,
            },
            source_interval: Some(CandleInterval::M15),
            source_market: None,
        },
        PolicyIndicator {
            id: "m5_close".into(),
            indicator: PolicyIndicatorKind::Close,
            source_interval: Some(CandleInterval::M5),
            source_market: None,
        },
        PolicyIndicator {
            id: "m5_ema20".into(),
            indicator: PolicyIndicatorKind::Ema {
                window: 20,
                series: backcraft_contracts::PolicySeries::Close,
            },
            source_interval: Some(CandleInterval::M5),
            source_market: None,
        },
    ];
    if reverse_declarations {
        indicators.reverse();
    }
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: "h1_m15_m5_m1".into(),
        description: "SYNTHETIC_TEST_ONLY".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators,
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "mtf_long".into(),
                    condition: BoolExpr::And {
                        conditions: vec![
                            BoolExpr::Compare {
                                comparison: CompareOp::Gt,
                                left: NumericExpr::Indicator {
                                    id: "h1_ema20".into(),
                                },
                                right: NumericExpr::Indicator {
                                    id: "h1_ema50".into(),
                                },
                            },
                            BoolExpr::Compare {
                                comparison: CompareOp::Gt,
                                left: NumericExpr::Indicator {
                                    id: "m15_rsi14".into(),
                                },
                                right: NumericExpr::Constant { value: 50.0 },
                            },
                            BoolExpr::Compare {
                                comparison: CompareOp::Gt,
                                left: NumericExpr::Indicator {
                                    id: "m5_close".into(),
                                },
                                right: NumericExpr::Indicator {
                                    id: "m5_ema20".into(),
                                },
                            },
                        ],
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 1.0 },
                    },
                }],
                fallback: PolicyTarget::Weight {
                    value: NumericExpr::Constant { value: 0.0 },
                },
                signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
            },
        },
    }
}

fn run_mtf_layout(
    native_sources: bool,
    reverse_declarations: bool,
) -> Result<
    (
        ResolvedPlan,
        Vec<DatasetSnapshot>,
        backcraft_contracts::ModelLedger,
    ),
    Box<dyn std::error::Error>,
> {
    let m1 = mtf_m1_observations();
    let mut datasets = vec![mtf_dataset("dataset-mtf-m1", m1.clone())];
    if native_sources {
        for (interval, id) in [
            (CandleInterval::M5, "dataset-mtf-m5"),
            (CandleInterval::M15, "dataset-mtf-m15"),
            (CandleInterval::H1, "dataset-mtf-h1"),
        ] {
            let mut native = backcraft_contracts::resample(&m1, interval)?;
            for (index, observation) in native.iter_mut().enumerate() {
                observation.id = backcraft_contracts::ObservationId::from_seed(&format!(
                    "native-{interval:?}-{index}"
                ));
                observation.content_digest = ContentHash::of_value(&observation.candle)?;
                observation.constituent_ids.clear();
            }
            datasets.push(mtf_dataset(id, native));
        }
    }

    let plan = mtf_plan(&datasets, reverse_declarations, CandleInterval::M1)?;
    assert_eq!(plan.admissions.len(), 1);
    assert_eq!(plan.admissions[0].status, AdmissionStatus::Eligible);
    let run_id = RunId::from_seed(if native_sources {
        "run-mtf-native"
    } else {
        "run-mtf-derived"
    });
    let ledger = run_model(&plan, &datasets, &run_id, &plan.admissions[0], 100, &|| {
        false
    })?;
    Ok((plan, datasets, ledger))
}

/// Resolve the multi-timeframe fixture policy over `datasets` for the
/// 2025-01-03 02:00-03:00 window with M1 execution.
fn mtf_plan(
    datasets: &[DatasetSnapshot],
    reverse_declarations: bool,
    decision_interval: CandleInterval,
) -> Result<ResolvedPlan, Box<dyn std::error::Error>> {
    let definition = mtf_definition(reverse_declarations);
    let reference = PolicyRevisionRef {
        policy_id: backcraft_contracts::PolicyId::new("policy-mtf-closure")?,
        revision_id: backcraft_contracts::PolicyRevisionId::new(if reverse_declarations {
            "policy-revision-mtf-reversed"
        } else {
            "policy-revision-mtf"
        })?,
        definition_digest: ContentHash::of_value(&definition)?,
    };
    let frozen = FrozenPolicyRevision {
        reference: reference.clone(),
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    };
    let (base, _, _, _, _) = buy_and_hold_fixture();
    let mut spec = base.spec;
    spec.schema_version = "3.0".into();
    spec.dataset_ids = datasets
        .iter()
        .map(|dataset| dataset.manifest.id.clone())
        .collect();
    spec.range = UtcRange::new(time("2025-01-03T02:00:00Z"), time("2025-01-03T03:00:00Z"))?;
    spec.market_rules.valid_range = spec.range;
    spec.policy_selections = vec![reference];
    spec.causal_execution = Some(CausalExecutionPolicy::DeclaredPolicyWarmup);
    spec.capital_mode = Some(backcraft_contracts::CapitalMode::IndependentModels);
    spec.decision_interval = decision_interval;
    spec.execution_resolution = CandleInterval::M1;
    Ok(crate::planning::resolve_with_policies(
        &spec,
        datasets,
        &[frozen],
    )?)
}

/// The M1 fixture dataset without the bars opening in `[start, end)`, which
/// collection records as one interior Upbit no-trade span.
fn mtf_m1_with_no_trade_span(start: &str, end: &str) -> DatasetSnapshot {
    let (start, end) = (time(start), time(end));
    let rows: Vec<_> = mtf_m1_observations()
        .into_iter()
        .filter(|row| row.candle.open_time_utc < start || row.candle.open_time_utc >= end)
        .collect();
    let missing = (end.0 - start.0).num_minutes();
    let mut dataset = mtf_dataset("dataset-mtf-m1-quiet", rows);
    dataset.manifest.quality_issues = vec![backcraft_contracts::QualityIssue {
        kind: backcraft_contracts::QualityKind::ZeroVolume,
        severity: backcraft_contracts::QualitySeverity::Warning,
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        start,
        end,
        count: u64::try_from(missing).expect("span count"),
        raw_object_ids: Vec::new(),
        detail: "Upbit omits no-trade intervals".into(),
    }];
    dataset
}

#[test]
fn recorded_no_trade_minute_inside_the_window_blocks_admission_with_its_span() {
    let datasets = vec![mtf_m1_with_no_trade_span(
        "2025-01-03T02:30:00Z",
        "2025-01-03T02:31:00Z",
    )];
    let plan = mtf_plan(&datasets, false, CandleInterval::M1).expect("plan resolves");
    let admission = &plan.admissions[0];
    assert_eq!(admission.status, AdmissionStatus::BlockedData);
    let reason = admission.reasons.join("; ");
    assert!(reason.contains("BLOCKED_DATA[DATA_GAP]"), "{reason}");
    assert!(reason.contains("dataset-mtf-m1-quiet"), "{reason}");
    assert!(reason.contains("ZERO_VOLUME"), "{reason}");
    let span = format!(
        "[{}..{})",
        time("2025-01-03T02:30:00Z"),
        time("2025-01-03T02:31:00Z")
    );
    assert!(reason.contains(&span), "{reason}");

    // The engine names the same dataset and span if it is ever reached.
    let mut forced = plan.clone();
    forced.admissions[0].status = AdmissionStatus::Eligible;
    forced.admissions[0].reasons.clear();
    let error = run_model(
        &forced,
        &datasets,
        &RunId::from_seed("run-mtf-quiet"),
        &forced.admissions[0],
        100,
        &|| false,
    )
    .expect_err("a missing execution bar fails closed");
    let LabError::DataGap(detail) = error else {
        panic!("expected DATA_GAP, got {error:?}");
    };
    assert!(detail.contains("dataset-mtf-m1-quiet"), "{detail}");
    assert!(detail.contains(&span), "{detail}");
}

#[test]
fn recorded_no_trade_minute_in_warmup_only_keeps_the_window_runnable() {
    let datasets = vec![mtf_m1_with_no_trade_span(
        "2025-01-02T12:00:00Z",
        "2025-01-02T12:05:00Z",
    )];
    let plan = mtf_plan(&datasets, false, CandleInterval::M1).expect("plan resolves");
    assert_eq!(
        plan.admissions[0].status,
        AdmissionStatus::Eligible,
        "{:?}",
        plan.admissions[0].reasons
    );
    run_model(
        &plan,
        &datasets,
        &RunId::from_seed("run-mtf-quiet-warmup"),
        &plan.admissions[0],
        100,
        &|| false,
    )
    .expect("a gap outside the execution window does not stop the run");
}

#[test]
fn decision_interval_without_stored_bars_is_blocked_at_admission() {
    // Decision and execution bars are persisted by observation id, so a
    // runtime-resampled M5 decision bar cannot be stored (job-c127ffab failed
    // with a FOREIGN KEY error on signal_source_bars).
    let datasets = vec![mtf_dataset("dataset-mtf-m1", mtf_m1_observations())];
    let plan = mtf_plan(&datasets, false, CandleInterval::M5).expect("plan resolves");
    let admission = &plan.admissions[0];
    assert_eq!(admission.status, AdmissionStatus::BlockedData);
    let reason = admission.reasons.join("; ");
    assert!(
        reason.contains("BLOCKED_DATA[INTERVAL_NOT_STORED]"),
        "{reason}"
    );
    assert!(reason.contains("decision"), "{reason}");
    let ledger = run_model(
        &plan,
        &datasets,
        &RunId::from_seed("run-mtf-m5-on-m1"),
        admission,
        100,
        &|| false,
    )
    .expect("a blocked admission yields a blocked ledger");
    assert_eq!(ledger.status, ModelStatus::BlockedData);
    assert!(ledger.signals.is_empty() && ledger.fills.is_empty());

    // Stored M5 bars next to the M1 execution data keep the same policy eligible.
    let m1 = mtf_m1_observations();
    let mut native = backcraft_contracts::resample(&m1, CandleInterval::M5).expect("resample");
    for (index, observation) in native.iter_mut().enumerate() {
        observation.id =
            backcraft_contracts::ObservationId::from_seed(&format!("native-m5-{index}"));
        observation.content_digest = ContentHash::of_value(&observation.candle).expect("digest");
        observation.constituent_ids.clear();
    }
    let datasets = vec![
        mtf_dataset("dataset-mtf-m1", m1),
        mtf_dataset("dataset-mtf-m5", native),
    ];
    let plan = mtf_plan(&datasets, false, CandleInterval::M5).expect("plan resolves");
    assert_eq!(
        plan.admissions[0].status,
        AdmissionStatus::Eligible,
        "{:?}",
        plan.admissions[0].reasons
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one planner/runner fixture compares native and derived causal feeds, declaration ordering and rejected constituents"
)]
fn h1_m15_m5_policy_runs_on_m1_for_derived_and_native_layouts() {
    let (derived_plan, derived_datasets, derived) =
        run_mtf_layout(false, false).expect("derived M1 layout runs");
    let (_, split) = backcraft_engine::engine::run_model_split_with_cache(
        &derived_plan,
        &derived_datasets,
        &RunId::from_seed("run-mtf-derived"),
        &derived_plan.admissions[0],
        100,
        time("2025-01-03T02:30:00Z"),
        &|| false,
        None,
    )
    .expect("checkpoint preserves multi-timeframe policy state");
    assert_eq!(
        serde_json::to_vec(&split).expect("split ledger serializes"),
        serde_json::to_vec(&derived).expect("continuous ledger serializes"),
    );
    let (native_plan, native_datasets, native) =
        run_mtf_layout(true, false).expect("native interval layout runs");
    let (_, _, reordered) =
        run_mtf_layout(false, true).expect("declaration order does not change output");
    for ledger in [&derived, &native, &reordered] {
        assert!(ledger.fills.iter().any(|fill| fill.side == Side::Buy));
    }
    for candidate in [&native, &reordered] {
        assert_eq!(derived.fills.len(), candidate.fills.len());
        for (expected, actual) in derived.fills.iter().zip(&candidate.fills) {
            assert_eq!(expected.side, actual.side);
            assert_eq!(expected.price, actual.price);
            assert_eq!(expected.qty, actual.qty);
        }
    }

    let h1_range = backcraft_engine::policy_engine::source_causal_range(
        derived_plan.spec.range,
        CandleInterval::M1,
        CandleInterval::H1,
        50,
    )
    .expect("H1 causal range");
    let market = &derived_plan.admissions[0].market;
    let complete_h1 = backcraft_engine::policy_engine::prepare_interval_bars(
        &derived_datasets,
        market,
        CandleInterval::H1,
        h1_range,
    )
    .expect("complete M1 constituents derive H1");
    let mut gapped = derived_datasets.clone();
    gapped[0].observations.remove(60);
    assert!(matches!(
        backcraft_engine::policy_engine::prepare_interval_bars(
            &gapped,
            market,
            CandleInterval::H1,
            h1_range,
        ),
        Err(LabError::DataGap(_))
    ));
    let mut incomplete = derived_datasets.clone();
    incomplete[0].observations[60].candle.completed = false;
    assert!(
        backcraft_engine::policy_engine::prepare_interval_bars(
            &incomplete,
            market,
            CandleInterval::H1,
            h1_range,
        )
        .is_err()
    );
    let execution_range = derived_plan
        .spec
        .range
        .with_warmup(1, CandleInterval::M1)
        .expect("execution prefix range");
    let mut missing_execution_prefix = derived_datasets.clone();
    missing_execution_prefix[0]
        .observations
        .retain(|bar| bar.candle.open_time_utc != execution_range.start());
    assert!(matches!(
        backcraft_engine::policy_engine::prepare_interval_bars(
            &missing_execution_prefix,
            market,
            CandleInterval::M1,
            execution_range,
        ),
        Err(LabError::DataGap(_))
    ));
    let mut with_future = derived_datasets.clone();
    let mut future = with_future[0]
        .observations
        .last()
        .expect("last M1 bar")
        .clone();
    future.candle.open_time_utc = derived_plan.spec.range.end();
    future.candle.close_time_utc =
        UtcTimestamp(derived_plan.spec.range.end().0 + chrono::Duration::minutes(1));
    future.id = backcraft_contracts::ObservationId::from_seed("future-m1");
    future.content_digest = ContentHash::of_bytes(b"future-m1");
    with_future[0].observations.push(future);
    assert_eq!(
        complete_h1
            .iter()
            .map(|bar| &bar.content_digest)
            .collect::<Vec<_>>(),
        backcraft_engine::policy_engine::prepare_interval_bars(
            &with_future,
            market,
            CandleInterval::H1,
            h1_range,
        )
        .expect("future rows stay outside the causal source range")
        .iter()
        .map(|bar| &bar.content_digest)
        .collect::<Vec<_>>()
    );

    let baseline = crate::research::causal_input_digest(&native_plan, &native_datasets)
        .expect("native source witness");
    let mut changed_used = native_datasets.clone();
    let used_h1 = changed_used
        .iter_mut()
        .find(|dataset| dataset.manifest.request.data_resolution == CandleInterval::H1)
        .and_then(|dataset| {
            dataset
                .observations
                .iter_mut()
                .find(|bar| bar.candle.close_time_utc == native_plan.spec.range.start())
        })
        .expect("used H1 source bar");
    used_h1.content_digest = ContentHash::of_bytes(b"changed-used-native-h1");
    assert_ne!(
        baseline,
        crate::research::causal_input_digest(&native_plan, &changed_used)
            .expect("changed source witness")
    );

    let mut changed_future = native_datasets;
    let future_h1 = changed_future
        .iter_mut()
        .find(|dataset| dataset.manifest.request.data_resolution == CandleInterval::H1)
        .and_then(|dataset| {
            dataset
                .observations
                .iter_mut()
                .find(|bar| bar.candle.open_time_utc >= native_plan.spec.range.start())
        })
        .expect("future H1 source bar");
    future_h1.content_digest = ContentHash::of_bytes(b"changed-future-native-h1");
    assert_eq!(
        baseline,
        crate::research::causal_input_digest(&native_plan, &changed_future)
            .expect("future source stays outside witness")
    );
}
