//! A recorded no-trade span inside the decision warm-up: the run's policy
//! evaluator needs contiguous decision bars, so the plan must refuse it
//! instead of admitting a run that then fails `DATA_GAP`.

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

/// Hourly KRW-BTC bars 2025-01-01T00:00Z..2025-01-04T00:00Z without the bars
/// opening in `[start, end)`, which collection records as a no-trade span.
fn h1_with_no_trade_span(start: &str, end: &str) -> DatasetSnapshot {
    let (start, end) = (time(start), time(end));
    let origin = time("2025-01-01T00:00:00Z");
    let rows = (0_i64..72)
        .map(|hour| {
            let open_time = UtcTimestamp(origin.0 + chrono::Duration::hours(hour));
            let close = Decimal::from(100 + hour);
            CandleObservation {
                id: backcraft_contracts::ObservationId::from_seed(&format!("warmup-gap-h1-{hour}")),
                candle: CandleRecord {
                    market: "KRW-BTC".into(),
                    interval: CandleInterval::H1,
                    open_time_utc: open_time,
                    close_time_utc: UtcTimestamp(open_time.0 + chrono::Duration::hours(1)),
                    open: PriceKrw::new(close - Decimal::ONE).expect("open"),
                    high: PriceKrw::new(close + Decimal::ONE).expect("high"),
                    low: PriceKrw::new(close - Decimal::ONE).expect("low"),
                    close: PriceKrw::new(close).expect("close"),
                    volume: AssetQuantity::new(Decimal::from(10_000)).expect("volume"),
                    quote_turnover: QuoteAmount::new(close * Decimal::from(10_000))
                        .expect("turnover"),
                    completed: true,
                },
                content_digest: ContentHash::of_bytes(format!("warmup-gap-h1-{hour}").as_bytes()),
                raw_object_ids: Vec::new(),
                constituent_ids: Vec::new(),
            }
        })
        .filter(|row| row.candle.open_time_utc < start || row.candle.open_time_utc >= end)
        .collect::<Vec<_>>();
    let mut dataset = mtf_dataset("dataset-h1-warmup-gap", rows);
    dataset.manifest.quality_issues = vec![backcraft_contracts::QualityIssue {
        kind: backcraft_contracts::QualityKind::ZeroVolume,
        severity: backcraft_contracts::QualitySeverity::Warning,
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        start,
        end,
        count: u64::try_from((end.0 - start.0).num_hours()).expect("span count"),
        raw_object_ids: Vec::new(),
        detail: "Upbit omits no-trade intervals".into(),
    }];
    dataset
}

/// `close > SMA(24)` on the hourly decision stream, over
/// 2025-01-03T00:00Z..2025-01-03T06:00Z with hourly execution.
fn sma_plan(datasets: &[DatasetSnapshot]) -> ResolvedPlan {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "h1_close_over_sma24".into(),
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
                        id: "sma24".into(),
                        indicator: PolicyIndicatorKind::Sma {
                            window: 24,
                            series: backcraft_contracts::PolicySeries::Close,
                        },
                        source_interval: None,
                        source_market: None,
                    },
                ],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "trend".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Indicator { id: "sma24".into() },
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
        policy_id: backcraft_contracts::PolicyId::new("policy-warmup-gap").expect("policy id"),
        revision_id: backcraft_contracts::PolicyRevisionId::new("policy-revision-warmup-gap")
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
        &RunId::from_seed("run-warmup-gap"),
        &plan.admissions[0],
        100,
        &|| false,
    )
    .map(drop)
}

#[test]
fn no_trade_span_in_the_decision_warmup_blocks_the_plan_with_its_span() {
    let datasets = vec![h1_with_no_trade_span(
        "2025-01-02T12:00:00Z",
        "2025-01-02T15:00:00Z",
    )];
    let plan = sma_plan(&datasets);
    let admission = &plan.admissions[0];
    let reason = admission.reasons.join("; ");
    assert_eq!(admission.status, AdmissionStatus::BlockedData, "{reason}");
    assert!(reason.contains("BLOCKED_DATA[DATA_GAP]"), "{reason}");
    assert!(reason.contains("decision stream"), "{reason}");
    assert!(reason.contains("dataset-h1-warmup-gap"), "{reason}");
    let span = format!(
        "[{}..{})",
        time("2025-01-02T12:00:00Z"),
        time("2025-01-02T15:00:00Z")
    );
    assert!(reason.contains(&span), "{reason}");

    // The run the plan used to admit fails closed on the same gap.
    let mut forced = plan.clone();
    forced.admissions[0].status = AdmissionStatus::Eligible;
    forced.admissions[0].reasons.clear();
    assert!(matches!(run(&forced, &datasets), Err(LabError::DataGap(_))));
}

#[test]
fn no_trade_span_before_the_decision_warmup_keeps_the_plan_runnable() {
    let datasets = vec![h1_with_no_trade_span(
        "2025-01-01T03:00:00Z",
        "2025-01-01T06:00:00Z",
    )];
    let plan = sma_plan(&datasets);
    assert_eq!(
        plan.admissions[0].status,
        AdmissionStatus::Eligible,
        "{:?}",
        plan.admissions[0].reasons
    );
    run(&plan, &datasets).expect("a gap before the warm-up does not stop the run");
}
