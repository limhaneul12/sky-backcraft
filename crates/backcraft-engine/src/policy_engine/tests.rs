use super::test_support::{cash, definition, frozen_revision, market, time};
use super::*;
use backcraft_contracts::policy::{
    PolicyDefinition, PolicyIndicator, PolicyIndicatorKind, PolicySignalExpiry, PolicyTarget,
    RulesProgram,
};
use backcraft_contracts::{
    AssetQuantity, CandleRecord, ContentHash, FrozenPolicyRevision, ObservationId,
    PolicyRevisionRef, PriceKrw, ProviderAbsenceAnchor, ProviderAbsenceSnapshotRef,
    ProviderAbsenceSpan, QuoteAmount, RawObjectId, observation_digest,
};
use chrono::{Duration, TimeZone, Utc};

#[test]
fn legacy_policy_trace_and_empty_role_metadata_roundtrip_without_new_fields() {
    let old_trace = serde_json::json!({
        "matched_rule_id": null,
        "state_before": [],
        "state_after": [],
        "evidence": null
    });
    let decoded_trace: backcraft_contracts::PolicyTrace =
        serde_json::from_value(old_trace.clone()).expect("legacy policy trace JSON");
    assert_eq!(
        serde_json::to_value(decoded_trace).expect("serialize legacy trace"),
        old_trace
    );

    let old_definition = definition(RulesProgram {
        indicators: Vec::new(),
        states: Vec::new(),
        rules: Vec::new(),
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    });
    let old_definition_json =
        serde_json::to_value(&old_definition).expect("serialize legacy policy definition");
    let decoded_definition: PolicyDefinition =
        serde_json::from_value(old_definition_json.clone()).expect("legacy policy definition JSON");
    assert_eq!(
        serde_json::to_value(decoded_definition).expect("serialize roundtripped definition"),
        old_definition_json
    );
    assert!(
        old_definition_json["program"]["program"]
            .get("condition_roles")
            .is_none()
    );
}

pub(super) fn observation(index: i64, close: i64) -> CandleObservation {
    let open = UtcTimestamp(
        Utc.with_ymd_and_hms(2024, 1, 1, 0, 0, 0)
            .single()
            .expect("time")
            + Duration::hours(index),
    );
    let price = PriceKrw::new(Decimal::from(close)).expect("price");
    CandleObservation {
        id: ObservationId::new(format!("policy-obs-{index}")).expect("id"),
        candle: CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::H1,
            open_time_utc: open,
            close_time_utc: UtcTimestamp(open.0 + Duration::hours(1)),
            open: price,
            high: PriceKrw::new(Decimal::from(close + 1)).expect("high"),
            low: PriceKrw::new(Decimal::from(close - 1)).expect("low"),
            close: price,
            volume: AssetQuantity::new(Decimal::ONE).expect("volume"),
            quote_turnover: QuoteAmount::new(Decimal::from(close)).expect("turnover"),
            completed: true,
        },
        content_digest: ContentHash::of_bytes(format!("policy-{index}").as_bytes()),
        raw_object_ids: vec![RawObjectId::new(format!("policy-raw-{index}")).expect("raw")],
        constituent_ids: Vec::new(),
    }
}

pub(super) fn canonical_observation(index: i64, close: i64) -> CandleObservation {
    let mut result = observation(index, close);
    result.content_digest = observation_digest(&result.candle).expect("observation digest");
    result.id = ObservationId::from_seed(result.content_digest.as_str());
    result
}

fn verified_span(
    market: MarketId,
    interval: CandleInterval,
    start: UtcTimestamp,
    end: UtcTimestamp,
    proof_seed: &str,
) -> ProviderAbsenceSpan {
    let pre_open = UtcTimestamp(start.0 - interval.duration());
    let fetched_at = time("2024-01-02T00:00:01Z");
    ProviderAbsenceSpan {
        proof_id: ContentHash::of_bytes(proof_seed.as_bytes()),
        market,
        interval,
        start_utc: start,
        end_utc: end,
        pre_anchor: ProviderAbsenceAnchor {
            observation_id: ObservationId::from_seed(&format!("{proof_seed}-pre")),
            open_time_utc: pre_open,
            content_digest: ContentHash::of_bytes(format!("{proof_seed}-pre").as_bytes()),
        },
        post_anchor: ProviderAbsenceAnchor {
            observation_id: ObservationId::from_seed(&format!("{proof_seed}-post")),
            open_time_utc: end,
            content_digest: ContentHash::of_bytes(format!("{proof_seed}-post").as_bytes()),
        },
        snapshots: [
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::from_seed(&format!("{proof_seed}-raw-1")),
                fetched_at_utc: fetched_at,
                body_digest: ContentHash::of_bytes(b"verified source page"),
            },
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::from_seed(&format!("{proof_seed}-raw-2")),
                fetched_at_utc: UtcTimestamp(fetched_at.0 + Duration::seconds(1)),
                // Identical body hashes are valid independent reads.
                body_digest: ContentHash::of_bytes(b"verified source page"),
            },
        ],
    }
}

pub(super) fn verified_coverage(
    gap_market: MarketId,
    interval: CandleInterval,
    start: UtcTimestamp,
    end: UtcTimestamp,
    proof_seed: &str,
) -> VerifiedProviderCoverage {
    VerifiedProviderCoverage::trust_storage_verified_spans(vec![verified_span(
        gap_market, interval, start, end, proof_seed,
    )])
    .expect("verified fixture coverage")
}

pub(super) fn close_indicator() -> PolicyIndicator {
    PolicyIndicator {
        id: "close".into(),
        indicator: PolicyIndicatorKind::Close,
        source_interval: None,
        source_market: None,
    }
}

#[test]
#[expect(
    clippy::float_cmp,
    reason = "one deterministic policy journey proves dense defaults, fail-closed mutation, actual-bar count, and carried SMA state"
)]
fn verified_decision_gap_uses_only_actual_bars_and_preserves_dense_defaults() -> Result<(), LabError>
{
    let definition = definition(RulesProgram {
        indicators: vec![PolicyIndicator {
            id: "close_sma".into(),
            indicator: PolicyIndicatorKind::Sma { window: 2 },
            source_interval: None,
            source_market: None,
        }],
        states: Vec::new(),
        rules: Vec::new(),
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::EndOfRange,
        condition_roles: Vec::new(),
    });
    let revision = frozen_revision(definition, "verified-decision-gap");
    let mut evaluator =
        PolicyEvaluator::compile_frozen_revision(&revision, market(), CandleInterval::H1)?;
    let previous = canonical_observation(17, 100);
    let next = canonical_observation(22, 110);
    assert!(evaluator.observe(&previous, cash(), None)?.is_none());
    let before_gap = serde_json::to_value(&evaluator)?;

    assert!(matches!(
        evaluator.observe(&next, cash(), None),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(serde_json::to_value(&evaluator)?, before_gap);

    let one_slot_short = verified_coverage(
        market(),
        CandleInterval::H1,
        time("2024-01-01T18:00:00Z"),
        time("2024-01-01T21:00:00Z"),
        "one-uncovered-h1-slot",
    );
    assert!(matches!(
        evaluator.observe_with_provider_coverage(&next, cash(), None, &one_slot_short),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(serde_json::to_value(&evaluator)?, before_gap);

    let wrong_market_coverage = verified_coverage(
        MarketId::parse_upbit("KRW-ETH")?,
        CandleInterval::H1,
        time("2024-01-01T18:00:00Z"),
        time("2024-01-01T22:00:00Z"),
        "wrong-market-gap",
    );
    assert!(matches!(
        evaluator.observe_with_provider_coverage(&next, cash(), None, &wrong_market_coverage),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(serde_json::to_value(&evaluator)?, before_gap);

    let coverage = verified_coverage(
        market(),
        CandleInterval::H1,
        time("2024-01-01T18:00:00Z"),
        time("2024-01-01T22:00:00Z"),
        "verified-h1-gap",
    );
    let result = evaluator
        .observe_with_provider_coverage(&next, cash(), None, &coverage)?
        .expect("second actual bar meets SMA warmup");
    assert_eq!(result.indicators.completed_bars_seen, 2);
    assert_eq!(evaluator.completed_bars_seen(), 2);
    let sma = result
        .indicators
        .policy_values
        .iter()
        .find(|value| value.id == "close_sma")
        .expect("SMA value from two actual closes");
    assert_eq!(sma.value, 105.0);
    Ok(())
}

fn parse_ts(rfc3339: &str) -> UtcTimestamp {
    UtcTimestamp(
        chrono::DateTime::parse_from_rfc3339(rfc3339)
            .expect("valid rfc3339 timestamp")
            .with_timezone(&chrono::Utc),
    )
}

#[test]
fn first_eligible_execution_open_and_order_signal_expiry_resolve_latency_collision() {
    let def = definition(RulesProgram {
        indicators: vec![close_indicator()],
        states: Vec::new(),
        rules: Vec::new(),
        fallback: PolicyTarget::Hold,
        signal_expiry: PolicySignalExpiry::DecisionBars { bars: 1 },
        condition_roles: Vec::new(),
    });
    let rev = FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: backcraft_contracts::PolicyId::new("policy-scalp").expect("id"),
            revision_id: backcraft_contracts::PolicyRevisionId::new("rev-scalp").expect("rev"),
            definition_digest: backcraft_contracts::ContentHash::of_value(&def).expect("digest"),
        },
        revision_number: 1,
        parent_revision_id: None,
        family: backcraft_contracts::StrategyKind::Other,
        origin: backcraft_contracts::PolicyOrigin::User,
        definition: def,
    };
    let evaluator =
        PolicyEvaluator::compile_frozen_revision(&rev, market(), CandleInterval::M1).expect("eval");
    let t0 = parse_ts("2026-10-31T01:10:00Z");
    let range_end = parse_ts("2026-10-31T02:00:00Z");

    // 1. latency_ms == 0: order_signal_expiry is byte-for-byte identical to signal_expiry
    let sig_exp = evaluator
        .signal_expiry(t0, CandleInterval::M1, range_end)
        .expect("sig_exp");
    let ord_exp_zero = evaluator
        .order_signal_expiry(t0, t0, CandleInterval::M1, CandleInterval::M1, range_end)
        .expect("ord_exp_zero");
    assert_eq!(sig_exp, ord_exp_zero);
    assert_eq!(ord_exp_zero, parse_ts("2026-10-31T01:11:00Z"));

    // 2. M1/M1 with latency_ms == 250 (reproducing XRP M1 Scalp PAPER v1):
    let effective_250ms = UtcTimestamp(t0.0 + chrono::Duration::milliseconds(250));
    let first_open_m1 =
        first_eligible_execution_open(t0, effective_250ms, CandleInterval::M1).expect("first_open");
    assert_eq!(first_open_m1, parse_ts("2026-10-31T01:11:00Z"));
    let ord_exp_250ms = evaluator
        .order_signal_expiry(
            t0,
            effective_250ms,
            CandleInterval::M1,
            CandleInterval::M1,
            range_end,
        )
        .expect("ord_exp_250ms");
    assert_eq!(ord_exp_250ms, parse_ts("2026-10-31T01:12:00Z"));
    assert!(first_open_m1 >= effective_250ms && first_open_m1 < ord_exp_250ms);

    // 3. M5/M5 vs M5/M1 with latency_ms == 60_000 (1 minute):
    let effective_60s = UtcTimestamp(t0.0 + chrono::Duration::seconds(60));
    let ord_exp_m5_m5 = evaluator
        .order_signal_expiry(
            t0,
            effective_60s,
            CandleInterval::M5,
            CandleInterval::M5,
            range_end,
        )
        .expect("m5/m5");
    assert_eq!(ord_exp_m5_m5, parse_ts("2026-10-31T01:20:00Z"));
    let ord_exp_m5_m1 = evaluator
        .order_signal_expiry(
            t0,
            effective_60s,
            CandleInterval::M5,
            CandleInterval::M1,
            range_end,
        )
        .expect("m5/m1");
    assert_eq!(ord_exp_m5_m1, parse_ts("2026-10-31T01:16:00Z"));
}
