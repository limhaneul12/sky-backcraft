//! Re-planning inputs whose stored plan an earlier planner admitted, when the
//! current planner blocks them: the plan id is unchanged, the stored row is
//! untouched, and the conflict names the current verdict and what to do.

use super::*;
use crate::contracts::policy::{
    BoolExpr, CompareOp, FrozenPolicyRevision, NumericExpr, PolicyDefinition, PolicyIndicator,
    PolicyIndicatorKind, PolicyOrigin, PolicyProgram, PolicyRevisionRef, PolicyRule,
    PolicySignalExpiry, PolicyTarget, RulesProgram,
};
use crate::contracts::{
    AdmissionStatus, AssetQuantity, CandleObservation, CandleRecord, CausalExecutionPolicy,
    DatasetSnapshot, PriceKrw, QuoteAmount, StrategyKind,
};
use backcraft_engine::engine::test_support::{buy_and_hold_fixture, mtf_dataset};

/// Hourly KRW-BTC bars 2025-01-01..2025-01-04 without the bars of
/// 2025-01-02T12:00Z..15:00Z, recorded as a no-trade span.
fn h1_with_no_trade_span() -> DatasetSnapshot {
    let (start, end) = (time("2025-01-02T12:00:00Z"), time("2025-01-02T15:00:00Z"));
    let origin = time("2025-01-01T00:00:00Z");
    let rows = (0_i64..72)
        .map(|hour| {
            let open_time = UtcTimestamp(origin.0 + chrono::Duration::hours(hour));
            let close = Decimal::from(100 + hour);
            CandleObservation {
                id: crate::contracts::ObservationId::from_seed(&format!("stale-plan-h1-{hour}")),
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
                content_digest: ContentHash::of_bytes(format!("stale-plan-h1-{hour}").as_bytes()),
                raw_object_ids: Vec::new(),
                constituent_ids: Vec::new(),
            }
        })
        .filter(|row| row.candle.open_time_utc < start || row.candle.open_time_utc >= end)
        .collect::<Vec<_>>();
    let mut dataset = mtf_dataset("dataset-h1-stale-plan", rows);
    dataset.manifest.quality_issues = vec![crate::contracts::QualityIssue {
        kind: crate::contracts::QualityKind::ZeroVolume,
        severity: crate::contracts::QualitySeverity::Warning,
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        start,
        end,
        count: 3,
        raw_object_ids: Vec::new(),
        detail: "Upbit omits no-trade intervals".into(),
    }];
    dataset
}

/// `close > SMA(24)` hourly over 2025-01-03T00:00Z..06:00Z: its decision
/// warm-up covers the no-trade span.
fn sma_request(dataset: &DatasetSnapshot) -> (PlanRequest, FrozenPolicyRevision) {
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
                        indicator: PolicyIndicatorKind::Sma { window: 24 },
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
        policy_id: crate::contracts::PolicyId::new("policy-stale-plan").expect("policy id"),
        revision_id: crate::contracts::PolicyRevisionId::new("policy-revision-stale-plan")
            .expect("revision id"),
        definition_digest: ContentHash::of_value(&definition).expect("definition digest"),
    };
    let frozen = FrozenPolicyRevision {
        reference: reference.clone(),
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::Builtin,
        definition,
    };
    let (base, _, _, _, _) = buy_and_hold_fixture();
    let mut spec = base.spec;
    spec.schema_version = "3.0".into();
    spec.dataset_ids = vec![dataset.manifest.id.clone()];
    spec.range =
        UtcRange::new(time("2025-01-03T00:00:00Z"), time("2025-01-03T06:00:00Z")).expect("range");
    spec.market_rules.valid_range = spec.range;
    spec.strategies.clear();
    spec.policy_selections = vec![reference];
    spec.causal_execution = Some(CausalExecutionPolicy::DeclaredPolicyWarmup);
    spec.capital_mode = Some(crate::contracts::CapitalMode::IndependentModels);
    spec.decision_interval = CandleInterval::H1;
    spec.execution_resolution = CandleInterval::H1;
    let request = PlanRequest {
        request_id: RequestId::new("stale-plan-request").expect("request id"),
        spec,
    };
    (request, frozen)
}

#[test]
fn replanning_a_plan_an_earlier_planner_admitted_names_the_current_data_gap() {
    let dataset = h1_with_no_trade_span();
    let (request, frozen) = sma_request(&dataset);
    let current = backcraft_research::planning::resolve_with_policies(
        &request.spec,
        std::slice::from_ref(&dataset),
        None,
        &[frozen],
    )
    .expect("current plan");
    assert_eq!(current.admissions[0].status, AdmissionStatus::BlockedData);
    let gap_reason = current.admissions[0].reasons[0].clone();
    assert!(
        gap_reason.starts_with("BLOCKED_DATA[DATA_GAP]:"),
        "{gap_reason}"
    );

    // The row an earlier planner wrote for the same inputs: same id, ELIGIBLE.
    let mut earlier = current.clone();
    for admission in &mut earlier.admissions {
        admission.status = AdmissionStatus::Eligible;
        admission.reasons.clear();
    }
    let earlier_json = serde_json::to_string(&earlier).expect("earlier plan json");
    let root = TempRoot::new("stale-plan-verdict");
    let mut store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute(
            "INSERT INTO plans(id,request_id,config_digest,input_digest,evidence_snapshot_id,\
             original_request_json,resolved_plan_json) VALUES (?1,?2,?3,?4,NULL,?5,?6)",
            params![
                earlier.id.as_str(),
                request.request_id.as_str(),
                earlier.config_digest.as_str(),
                earlier.input_digest.as_str(),
                serde_json::to_string(&request).expect("request json"),
                earlier_json,
            ],
        )
        .expect("insert earlier plan row");

    let error = store
        .save_plan(&request, &current)
        .expect_err("the stored plan has a different verdict");
    let LabError::Conflict(message) = &error else {
        panic!("expected a conflict, got {error:?}");
    };
    assert!(
        message.starts_with("stored plan was produced by an earlier planner: "),
        "{message}"
    );
    assert!(message.contains(current.id.as_str()), "{message}");
    assert!(message.contains(&gap_reason), "{message}");
    assert!(message.contains("change range or dataset_ids"), "{message}");

    let hint = error.actionable_hint();
    assert_eq!(hint.error_code, "CONFLICT");
    assert_eq!(hint.offending_field.as_deref(), Some("plan_id"));
    let requested = hint.requested.expect("current verdict");
    assert!(requested.contains("BLOCKED_DATA"), "{requested}");
    assert!(requested.contains(&gap_reason), "{requested}");
    assert!(hint.minimal_fix_hint.contains("still exists"));

    // A research suite blocked by this error records `error.to_string()`
    // cut at 1,024 characters; the whole text fits.
    assert!(error.to_string().chars().count() <= 1_024, "{error}");

    let stored: String = store
        .connection
        .query_row(
            "SELECT resolved_plan_json FROM plans WHERE id=?1",
            [current.id.as_str()],
            |row| row.get(0),
        )
        .expect("stored row");
    assert_eq!(stored, earlier_json);
}
