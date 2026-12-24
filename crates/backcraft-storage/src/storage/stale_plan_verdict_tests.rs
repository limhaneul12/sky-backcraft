//! Re-planning inputs whose stored plan an earlier planner resolved
//! differently: the plan id is unchanged, the stored row is untouched, and the
//! conflict says how the plans differ, names the current verdict and gives the
//! remedy that fits the difference.

use super::*;
use backcraft_contracts::policy::{
    BoolExpr, CompareOp, FrozenPolicyRevision, NumericExpr, PolicyDefinition, PolicyIndicator,
    PolicyIndicatorKind, PolicyOrigin, PolicyProgram, PolicyRevisionRef, PolicyRule,
    PolicySignalExpiry, PolicyTarget, RulesProgram,
};
use backcraft_contracts::{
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
                id: backcraft_contracts::ObservationId::from_seed(&format!("stale-plan-h1-{hour}")),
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
    dataset.manifest.quality_issues = vec![backcraft_contracts::QualityIssue {
        kind: backcraft_contracts::QualityKind::ZeroVolume,
        severity: backcraft_contracts::QualitySeverity::Warning,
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
        policy_id: backcraft_contracts::PolicyId::new("policy-stale-plan").expect("policy id"),
        revision_id: backcraft_contracts::PolicyRevisionId::new("policy-revision-stale-plan")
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
    spec.dataset_ids = vec![dataset.manifest.id.clone()];
    spec.range =
        UtcRange::new(time("2025-01-03T00:00:00Z"), time("2025-01-03T06:00:00Z")).expect("range");
    spec.market_rules.valid_range = spec.range;
    spec.policy_selections = vec![reference];
    spec.causal_execution = Some(CausalExecutionPolicy::DeclaredPolicyWarmup);
    spec.capital_mode = Some(backcraft_contracts::CapitalMode::IndependentModels);
    spec.decision_interval = CandleInterval::H1;
    spec.execution_resolution = CandleInterval::H1;
    let request = PlanRequest {
        request_id: RequestId::new("stale-plan-request").expect("request id"),
        spec,
    };
    (request, frozen)
}

/// The current planner's plan for the gap fixture: its one model is
/// `BLOCKED_DATA` with a `DATA_GAP` reason.
fn current_plan() -> (PlanRequest, ResolvedPlan) {
    let dataset = h1_with_no_trade_span();
    let (request, frozen) = sma_request(&dataset);
    let current = backcraft_research::planning::resolve_with_policies(
        &request.spec,
        std::slice::from_ref(&dataset),
        &[frozen],
    )
    .expect("current plan");
    assert_eq!(current.admissions[0].status, AdmissionStatus::BlockedData);
    assert!(
        current.admissions[0].reasons[0].starts_with("BLOCKED_DATA[DATA_GAP]:"),
        "{:?}",
        current.admissions[0].reasons
    );
    (request, current)
}

fn admitted(plan: &ResolvedPlan) -> ResolvedPlan {
    let mut plan = plan.clone();
    for admission in &mut plan.admissions {
        admission.status = AdmissionStatus::Eligible;
        admission.reasons.clear();
    }
    plan
}

/// Store `stored` as the row an earlier planner wrote, re-plan to `current`
/// and return the conflict; the stored row must come back byte for byte.
fn replan_conflict(
    label: &str,
    request: &PlanRequest,
    stored: &ResolvedPlan,
    current: &ResolvedPlan,
) -> LabError {
    assert_eq!(stored.id, current.id);
    let stored_json = serde_json::to_string(stored).expect("stored plan json");
    let root = TempRoot::new(label);
    let mut store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute(
            "INSERT INTO plans(id,request_id,config_digest,input_digest,\
             original_request_json,resolved_plan_json) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                stored.id.as_str(),
                request.request_id.as_str(),
                stored.config_digest.as_str(),
                stored.input_digest.as_str(),
                serde_json::to_string(request).expect("request json"),
                stored_json,
            ],
        )
        .expect("insert earlier plan row");
    let error = store
        .save_plan(request, current)
        .expect_err("the stored plan differs");
    let LabError::Conflict(message) = &error else {
        panic!("expected a conflict, got {error:?}");
    };
    assert!(
        message.starts_with("stored plan was produced by an earlier planner: "),
        "{message}"
    );
    assert!(message.contains(current.id.as_str()), "{message}");
    // A research suite blocked by this error records `error.to_string()`
    // cut at 1,024 characters; the whole text fits.
    assert!(error.to_string().chars().count() <= 1_024, "{error}");
    let hint = error.actionable_hint();
    assert_eq!(hint.error_code, "CONFLICT");
    assert_eq!(hint.offending_field.as_deref(), Some("plan_id"));
    assert!(hint.minimal_fix_hint.contains("still exists"), "{hint:?}");

    let reread: String = store
        .connection
        .query_row(
            "SELECT resolved_plan_json FROM plans WHERE id=?1",
            [current.id.as_str()],
            |row| row.get(0),
        )
        .expect("stored row");
    assert_eq!(reread, stored_json);
    error
}

#[test]
fn the_conflict_names_how_the_stored_plan_differs_and_the_remedy_that_fits() {
    let (request, blocked) = current_plan();
    let gap_reason = blocked.admissions[0].reasons[0].clone();
    let mut details = blocked.clone();
    details.estimated_events += 1;
    details.warnings.push("an earlier planner's note".into());
    // (label, stored, current, phrases the message carries, phrases the requested verdict
    // carries, the whole requested verdict where it is fixed)
    let cases = [
        (
            "stale-plan-stricter",
            admitted(&blocked),
            blocked.clone(),
            vec![
                "a run of the stored plan fails with the current reason",
                "change range or dataset_ids to plan again",
                gap_reason.as_str(),
            ],
            vec!["BLOCKED_DATA", gap_reason.as_str()],
            None,
        ),
        (
            "stale-plan-looser",
            blocked.clone(),
            admitted(&blocked),
            vec![
                "blocks less than the stored plan",
                "change range or dataset_ids to get a plan with the current verdict",
            ],
            Vec::new(),
            Some("all 1 model(s) ELIGIBLE"),
        ),
        (
            "stale-plan-details",
            details,
            blocked.clone(),
            vec![
                "only non-blocking details (warnings or estimates) differ",
                "run the stored plan by plan_id",
            ],
            Vec::new(),
            None,
        ),
    ];
    for (label, stored, current, says, requests, requested_exactly) in cases {
        let error = replan_conflict(label, &request, &stored, &current);
        let message = error.to_string();
        // Only a stricter current verdict may claim the stored plan fails.
        assert_eq!(
            message.contains("fails"),
            label == "stale-plan-stricter",
            "{label}: {message}"
        );
        for phrase in says {
            assert!(message.contains(phrase), "{label}: {message}");
        }
        let requested = error.actionable_hint().requested;
        for phrase in requests {
            assert!(
                requested
                    .as_deref()
                    .is_some_and(|verdict| verdict.contains(phrase)),
                "{label}: {requested:?}"
            );
        }
        if let Some(exact) = requested_exactly {
            assert_eq!(requested.as_deref(), Some(exact), "{label}");
        }
    }
}
