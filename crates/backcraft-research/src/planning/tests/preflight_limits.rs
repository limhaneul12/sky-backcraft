//! Preflight request sizing against the run and per-model event limits.

use super::ts;
use crate::planning::preflight_experiment_spec;
use backcraft_contracts::{
    CandleInterval, ContentHash, ExperimentSpec, LabError, LimitItem, MarketId, PolicyId,
    PolicyRevisionId, PolicyRevisionRef, UtcRange,
};

fn replay_spec(range: UtcRange) -> Result<ExperimentSpec, LabError> {
    let policy_ref = PolicyRevisionRef {
        policy_id: PolicyId::new("policy-preflight-1")?,
        revision_id: PolicyRevisionId::new("rev-preflight-1")?,
        definition_digest: ContentHash::of_bytes(b"preflight-policy-1"),
    };
    Ok(serde_json::from_value(serde_json::json!({
        "schema_version": "2.0",
        "dataset_ids": ["dataset-segment-test"],
        "markets": ["KRW-BTC"],
        "range": range,
        "policy_selections": [policy_ref],
        "decision_interval": "m1",
        "execution_resolution": "m1",
        "latency_ms": 0,
        "initial_cash": "1000",
        "costs": {
            "buy_fee_bps":"5", "sell_fee_bps":"5", "maker_fee_bps":"5",
            "half_spread_bps":"0", "slippage_bps":"0", "impact_bps":"0",
            "assumption_label":"hermetic replay fixture"
        },
        "execution": {"kind":"NEXT_BAR_OPEN", "participation_cap":"1"},
        "market_rules": {
            "id":"segment-test-rules", "provenance":"EXPLICIT_SCENARIO",
            "valid_range":range, "observed_at":range.start(), "source_refs":["fixture"],
            "assumption_label":"hermetic replay fixture", "min_notional":"1",
            "quantity_step":"0.0001", "ticks":[{"lower_bound":"0", "tick":"1"}]
        },
        "terminal_policy":"MARK_TO_MARKET",
        "report_clock":{"timezone":"UTC", "min_annualization_days":1, "risk_free_annual":0.0},
        "seed":7
    }))?)
}

#[test]
fn preflight_projects_execution_and_decision_events() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = replay_spec(UtcRange::new(ts(0)?, ts(3600)?)?)?;
    spec.decision_interval = CandleInterval::M5;
    let result = preflight_experiment_spec(&spec)?;
    assert_eq!(result.request_size.model_count, Some(1));
    assert_eq!(result.request_size.run_events, Some(12 * 12 + 60));
    assert!(result.within_limits);
    assert!(result.exceeded_limits.is_empty());
    Ok(())
}

#[test]
fn preflight_reports_only_the_exceeded_run_cap() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = replay_spec(UtcRange::new(ts(0)?, ts(6000 * 60)?)?)?;
    spec.markets.push(MarketId::parse_upbit("KRW-ETH")?);
    spec.markets.push(MarketId::parse_upbit("KRW-XRP")?);
    spec.policy_selections.push(PolicyRevisionRef {
        policy_id: PolicyId::new("policy-preflight-2")?,
        revision_id: PolicyRevisionId::new("rev-preflight-2")?,
        definition_digest: ContentHash::of_bytes(b"preflight-policy-2"),
    });
    let result = preflight_experiment_spec(&spec)?;
    assert!(!result.within_limits);
    assert_eq!(result.request_size.max_model_events, Some(78_000));
    assert_eq!(result.request_size.run_events, Some(468_000));
    let [limit] = result.exceeded_limits.as_slice() else {
        panic!("expected exactly the run limit");
    };
    assert_eq!(limit.item, LimitItem::RunEvents);
    assert_eq!(limit.excess, 68_000);
    assert!(!limit.reduction_conditions.is_empty());
    Ok(())
}

#[test]
fn preflight_rejects_empty_markets() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec = replay_spec(UtcRange::new(ts(0)?, ts(60)?)?)?;
    spec.markets.clear();
    assert!(matches!(
        preflight_experiment_spec(&spec),
        Err(LabError::InvalidConfig(_))
    ));
    Ok(())
}

#[test]
fn preflight_accepts_exact_model_threshold() -> Result<(), Box<dyn std::error::Error>> {
    let end = 6250 * 4 * 3600;
    let mut spec = replay_spec(UtcRange::new(ts(0)?, ts(end)?)?)?;
    spec.decision_interval = CandleInterval::H4;
    spec.execution_resolution = CandleInterval::H1;
    let at_cap = preflight_experiment_spec(&spec)?;
    assert_eq!(
        at_cap.request_size.max_model_events,
        Some(at_cap.active_limits.model_events)
    );
    assert!(at_cap.within_limits);

    spec.range = UtcRange::new(ts(0)?, ts(end + 4 * 3600)?)?;
    spec.market_rules.valid_range = spec.range;
    let above_cap = preflight_experiment_spec(&spec)?;
    assert!(!above_cap.within_limits);
    let [limit] = above_cap.exceeded_limits.as_slice() else {
        panic!("expected exactly the per-model limit");
    };
    assert_eq!(limit.item, LimitItem::ModelEvents);
    assert_eq!(limit.excess, 16);
    Ok(())
}
