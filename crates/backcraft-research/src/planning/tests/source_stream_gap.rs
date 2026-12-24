//! A recorded no-trade span inside a cross-interval indicator's source
//! window: the run feeds source bars without provider coverage, so the plan
//! must refuse it instead of admitting a run that then fails `DATA_GAP`.

use backcraft_contracts::policy::{
    BoolExpr, CompareOp, FrozenPolicyRevision, NumericExpr, PolicyDefinition, PolicyIndicator,
    PolicyIndicatorKind, PolicyOrigin, PolicyProgram, PolicyRevisionRef, PolicyRule,
    PolicySignalExpiry, PolicyTarget, RulesProgram,
};
use backcraft_contracts::{
    AdmissionStatus, AssetQuantity, CandleInterval, CandleObservation, CandleRecord,
    CausalExecutionPolicy, ContentHash, DatasetSnapshot, LabError, MarketId, PriceKrw, QuoteAmount,
    ResolvedPlan, RunId, StrategyKind, UtcRange, UtcTimestamp,
};
use backcraft_engine::engine::run_model;
use backcraft_engine::engine::test_support::{buy_and_hold_fixture, mtf_dataset, time};
use rust_decimal::Decimal;

/// `count` KRW-BTC bars of `interval` from 2025-01-01T00:00Z, without the
/// bars opening in `skip`.
fn bars(
    label: &str,
    interval: CandleInterval,
    count: i64,
    skip: Option<(UtcTimestamp, UtcTimestamp)>,
) -> Vec<CandleObservation> {
    let origin = time("2025-01-01T00:00:00Z");
    (0..count)
        .map(|index| {
            let open_time =
                UtcTimestamp(origin.0 + interval.duration() * i32::try_from(index).expect("index"));
            let close = Decimal::from(100 + index);
            CandleObservation {
                id: backcraft_contracts::ObservationId::from_seed(&format!("{label}-{index}")),
                candle: CandleRecord {
                    market: "KRW-BTC".into(),
                    interval,
                    open_time_utc: open_time,
                    close_time_utc: UtcTimestamp(open_time.0 + interval.duration()),
                    open: PriceKrw::new(close - Decimal::ONE).expect("open"),
                    high: PriceKrw::new(close + Decimal::ONE).expect("high"),
                    low: PriceKrw::new(close - Decimal::ONE).expect("low"),
                    close: PriceKrw::new(close).expect("close"),
                    volume: AssetQuantity::new(Decimal::from(10_000)).expect("volume"),
                    quote_turnover: QuoteAmount::new(close * Decimal::from(10_000))
                        .expect("turnover"),
                    completed: true,
                },
                content_digest: ContentHash::of_bytes(format!("{label}-{index}").as_bytes()),
                raw_object_ids: Vec::new(),
                constituent_ids: Vec::new(),
            }
        })
        .filter(|row| {
            skip.is_none_or(|(start, end)| {
                row.candle.open_time_utc < start || row.candle.open_time_utc >= end
            })
        })
        .collect()
}

/// A continuous hourly decision stream and an H4 source stream missing the
/// bars of `[start, end)`, which collection records as a no-trade span.
fn datasets(start: &str, end: &str) -> Vec<DatasetSnapshot> {
    let (start, end) = (time(start), time(end));
    let decision = mtf_dataset(
        "dataset-h1-source-gap",
        bars("source-gap-h1", CandleInterval::H1, 72, None),
    );
    let mut source = mtf_dataset(
        "dataset-h4-source-gap",
        bars("source-gap-h4", CandleInterval::H4, 18, Some((start, end))),
    );
    source.manifest.quality_issues = vec![backcraft_contracts::QualityIssue {
        kind: backcraft_contracts::QualityKind::ZeroVolume,
        severity: backcraft_contracts::QualitySeverity::Warning,
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        start,
        end,
        count: u64::try_from((end.0 - start.0).num_hours() / 4).expect("span count"),
        raw_object_ids: Vec::new(),
        detail: "Upbit omits no-trade intervals".into(),
    }];
    vec![decision, source]
}

/// `close > SMA(6)` of the H4 source on the hourly decision stream, over
/// 2025-01-03T00:00Z..2025-01-03T06:00Z.
fn source_sma_plan(datasets: &[DatasetSnapshot]) -> ResolvedPlan {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "h1_close_over_h4_sma6".into(),
        description: "SYNTHETIC_TEST_ONLY".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![
                    PolicyIndicator {
                        id: "close".into(),
                        indicator: PolicyIndicatorKind::Close,
                        source_interval: None,
                        source_market: None,
                    },
                    PolicyIndicator {
                        id: "sma6_h4".into(),
                        indicator: PolicyIndicatorKind::Sma {
                            window: 6,
                            series: backcraft_contracts::PolicySeries::Close,
                        },
                        source_interval: Some(CandleInterval::H4),
                        source_market: None,
                    },
                ],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "trend".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Indicator {
                            id: "sma6_h4".into(),
                        },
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
    };
    let reference = PolicyRevisionRef {
        policy_id: backcraft_contracts::PolicyId::new("policy-source-gap").expect("policy id"),
        revision_id: backcraft_contracts::PolicyRevisionId::new("policy-revision-source-gap")
            .expect("revision id"),
        definition_digest: ContentHash::of_value(&definition).expect("definition digest"),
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
    spec.range =
        UtcRange::new(time("2025-01-03T00:00:00Z"), time("2025-01-03T06:00:00Z")).expect("range");
    spec.market_rules.valid_range = spec.range;
    spec.policy_selections = vec![reference];
    spec.causal_execution = Some(CausalExecutionPolicy::DeclaredPolicyWarmup);
    spec.capital_mode = Some(backcraft_contracts::CapitalMode::IndependentModels);
    spec.decision_interval = CandleInterval::H1;
    spec.execution_resolution = CandleInterval::H1;
    crate::planning::resolve_with_policies(&spec, datasets, &[frozen]).expect("plan")
}

fn run(plan: &ResolvedPlan, datasets: &[DatasetSnapshot]) -> Result<(), LabError> {
    run_model(
        plan,
        datasets,
        &RunId::from_seed("run-source-gap"),
        &plan.admissions[0],
        100,
        &|| false,
    )
    .map(drop)
}

#[test]
fn no_trade_span_in_the_source_window_blocks_the_plan_with_its_span() {
    let datasets = datasets("2025-01-02T08:00:00Z", "2025-01-02T12:00:00Z");
    let plan = source_sma_plan(&datasets);
    let admission = &plan.admissions[0];
    let reason = admission.reasons.join("; ");
    assert_eq!(admission.status, AdmissionStatus::BlockedData, "{reason}");
    assert!(reason.contains("BLOCKED_DATA[DATA_GAP]"), "{reason}");
    assert!(reason.contains("indicator source stream"), "{reason}");
    assert!(reason.contains("interval=H4"), "{reason}");
    let span = format!(
        "[{}..{})",
        time("2025-01-02T08:00:00Z"),
        time("2025-01-02T12:00:00Z")
    );
    assert!(reason.contains(&span), "{reason}");

    // The run the plan used to admit fails closed on the same gap.
    let mut forced = plan.clone();
    forced.admissions[0].status = AdmissionStatus::Eligible;
    forced.admissions[0].reasons.clear();
    assert!(matches!(run(&forced, &datasets), Err(LabError::DataGap(_))));
}

#[test]
fn no_trade_span_before_the_source_window_keeps_the_plan_runnable() {
    let datasets = datasets("2025-01-01T04:00:00Z", "2025-01-01T08:00:00Z");
    let plan = source_sma_plan(&datasets);
    assert_eq!(
        plan.admissions[0].status,
        AdmissionStatus::Eligible,
        "{:?}",
        plan.admissions[0].reasons
    );
    run(&plan, &datasets).expect("a gap before the source window does not stop the run");
}
