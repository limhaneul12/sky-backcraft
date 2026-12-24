use super::passive_fill_matches_limit;
use backcraft_contracts::{PriceKrw, Side, SimulatedOrderType};
use rust_decimal::Decimal;

fn dec(value: &str) -> Decimal {
    value.parse().expect("literal decimal")
}

#[test]
fn passive_limit_requires_buy_side_and_exact_requested_price() {
    let limit = PriceKrw::new(dec("100")).expect("limit price");
    let above_limit = PriceKrw::new(dec("100.01")).expect("fill price");
    assert!(passive_fill_matches_limit(
        SimulatedOrderType::PassiveBuyLimit,
        Side::Buy,
        Some(limit),
        Side::Buy,
        limit,
    ));
    assert!(!passive_fill_matches_limit(
        SimulatedOrderType::PassiveBuyLimit,
        Side::Buy,
        Some(limit),
        Side::Buy,
        above_limit,
    ));
    assert!(!passive_fill_matches_limit(
        SimulatedOrderType::PassiveBuyLimit,
        Side::Sell,
        Some(limit),
        Side::Sell,
        limit,
    ));
}

#[test]
#[allow(clippy::too_many_lines)] // Single end-to-end fixture verifies baseline pass plus tampered stop price, deleted exit, and cooldown violation.
fn paper_verifier_rejects_tampered_stop_price_deleted_exit_and_cooldown_violation()
-> Result<(), Box<dyn std::error::Error>> {
    use super::{StoredEventRow, verify_paper_session};
    use crate::paper::test_support::{simple_rules, ts, zero_cost_policy};
    use crate::paper::{PaperMarketCheckpoint, materialize_candle_event};
    use backcraft_contracts::{
        AssetQuantity, CandleInterval, CandleObservation, CandleRecord, ExecutionPolicy,
        IntrabarPathPolicy, MarketId, ObservationId, PaperSessionId, PaperSessionMode,
        PaperSessionState, PaperSessionView, PaperVerificationStatus, PositionProtectionPolicy,
        QuoteAmount, RawObjectId, RequestId, UtcTimestamp, VerifiedProviderCoverage, Weight,
        observation_digest,
    };
    use std::collections::BTreeMap;

    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let session_id = PaperSessionId::new("paper-verify-prot")?;
    let revision = backcraft_engine::engine::test_support::always_long_policy("paper-verify-prot");
    let protection = PositionProtectionPolicy {
        hard_stop_loss_bps: Some(500),
        take_profit_bps: None,
        trailing_stop_bps: None,
        intrabar_path: IntrabarPathPolicy::PessimisticFirst,
        reentry_cooldown_bars: Some(1),
    };
    let started_at = ts("2025-01-01T00:00:00Z");
    let mut checkpoint = PaperMarketCheckpoint::new(
        &session_id,
        btc.clone(),
        &revision,
        CandleInterval::H1,
        CandleInterval::H1,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("10000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )?
    .with_protection(Some(protection.clone()))?;

    let ohlc = [
        ("1000", "1010", "990", "1000"), // bar0: warmup
        ("1000", "1005", "900", "960"),  // bar1: entry 1000 + hard stop at 950
        ("1000", "1010", "990", "1000"), // bar2: cooldown bar (held at 0)
    ];
    let mut observations = BTreeMap::new();
    let mut ordered_obs = Vec::new();
    let mut event_rows = Vec::new();
    let mut seq = 0_u64;
    for (idx, (open, high, low, close)) in ohlc.iter().enumerate() {
        let open_at =
            UtcTimestamp(started_at.0 + CandleInterval::H1.duration() * i32::try_from(idx)?);
        let close_at = UtcTimestamp(open_at.0 + CandleInterval::H1.duration());
        let candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::H1,
            open_time_utc: open_at,
            close_time_utc: close_at,
            open: PriceKrw::new(dec(open))?,
            high: PriceKrw::new(dec(high))?,
            low: PriceKrw::new(dec(low))?,
            close: PriceKrw::new(dec(close))?,
            volume: AssetQuantity::new(dec("10000"))?,
            quote_turnover: QuoteAmount::new(dec("10000000"))?,
            completed: true,
        };
        let digest = observation_digest(&candle)?;
        let obs = CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: vec![RawObjectId::from_seed(&format!("raw-vp-{idx}"))],
            constituent_ids: Vec::new(),
        };
        observations.insert(obs.id.clone(), obs.clone());
        ordered_obs.push(obs.clone());
        let outcome = checkpoint.step_bar(&obs, &BTreeMap::new(), obs.candle.close_time_utc)?;
        for pending in outcome.events {
            seq += 1;
            let event = materialize_candle_event(seq, pending);
            event_rows.push(StoredEventRow {
                sql_sequence: i64::try_from(seq)?,
                sql_market: Some(btc.code()),
                sql_kind: "CANDLE_PROCESSED".into(),
                event,
            });
        }
    }

    let snapshot = checkpoint.to_market_snapshot()?;
    let session = PaperSessionView {
        session_id: session_id.clone(),
        origin_request_id: RequestId::new("req-paper-verify-prot")?,
        state: PaperSessionState::Running,
        sequence: seq,
        policy_ref: revision.reference.clone(),
        decision_interval: CandleInterval::H1,
        execution_resolution: CandleInterval::H1,
        orderbook_execution: None,
        protection: Some(protection.clone()),
        mode: PaperSessionMode::Simulated,
        created_at: started_at,
        started_at,
        paused_at: None,
        stopped_at: None,
        last_evaluated_at: checkpoint.last_source_event_at,
        event_count: seq,
        markets: vec![snapshot],
        recovery_cause: None,
        recovery_detail: None,
    };
    let checkpoints = vec![(btc.code(), i64::try_from(seq)?, checkpoint.clone())];
    let coverage = VerifiedProviderCoverage::empty();

    let clean = verify_paper_session(
        &session,
        (i64::try_from(seq)?, i64::try_from(seq)?),
        &event_rows,
        &checkpoints,
        &observations,
        &coverage,
    );
    assert_eq!(
        clean[&btc].status,
        PaperVerificationStatus::Pass,
        "untampered protected session must pass: {}",
        clean[&btc].reason
    );

    // 1. Tamper stop fill price -> PROTECTION_FILL_PRICE_MISMATCH
    let mut bad_price_rows: Vec<StoredEventRow> = event_rows
        .iter()
        .map(|row| StoredEventRow {
            sql_sequence: row.sql_sequence,
            sql_market: row.sql_market.clone(),
            sql_kind: row.sql_kind.clone(),
            event: row.event.clone(),
        })
        .collect();
    bad_price_rows[1].event.fills[1].price = PriceKrw::new(dec("960"))?;
    let bad_price = verify_paper_session(
        &session,
        (i64::try_from(seq)?, i64::try_from(seq)?),
        &bad_price_rows,
        &checkpoints,
        &observations,
        &coverage,
    );
    assert_eq!(bad_price[&btc].status, PaperVerificationStatus::Fail);
    assert!(
        bad_price[&btc]
            .reason
            .contains("PROTECTION_FILL_PRICE_MISMATCH"),
        "expected PROTECTION_FILL_PRICE_MISMATCH, got {}",
        bad_price[&btc].reason
    );

    // 2. Omit mandatory stop exit while keeping accounting self-consistent -> PROTECTION_EXIT_MISSING
    let mut omitted_cp = PaperMarketCheckpoint::new(
        &session_id,
        btc.clone(),
        &revision,
        CandleInterval::H1,
        CandleInterval::H1,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("10000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )?;
    let mut omitted_rows = Vec::new();
    let mut omitted_seq = 0_u64;
    for obs in &ordered_obs {
        let outcome = omitted_cp.step_bar(obs, &BTreeMap::new(), obs.candle.close_time_utc)?;
        for pending in outcome.events {
            omitted_seq += 1;
            omitted_rows.push(StoredEventRow {
                sql_sequence: i64::try_from(omitted_seq)?,
                sql_market: Some(btc.code()),
                sql_kind: "CANDLE_PROCESSED".into(),
                event: materialize_candle_event(omitted_seq, pending),
            });
        }
    }
    let omitted_snapshot = omitted_cp.to_market_snapshot()?;
    omitted_cp.plan.spec.protection = Some(protection.clone());
    let mut omitted_session = session.clone();
    omitted_session.sequence = omitted_seq;
    omitted_session.event_count = omitted_seq;
    omitted_session.markets = vec![omitted_snapshot];
    let omitted_checkpoints = vec![(btc.code(), i64::try_from(omitted_seq)?, omitted_cp)];
    let missing_exit = verify_paper_session(
        &omitted_session,
        (i64::try_from(omitted_seq)?, i64::try_from(omitted_seq)?),
        &omitted_rows,
        &omitted_checkpoints,
        &observations,
        &coverage,
    );
    assert_eq!(missing_exit[&btc].status, PaperVerificationStatus::Fail);
    assert!(
        missing_exit[&btc]
            .reason
            .contains("PROTECTION_EXIT_MISSING"),
        "expected PROTECTION_EXIT_MISSING, got {}",
        missing_exit[&btc].reason
    );

    // 3. Violate active cooldown on post-stop decision -> PROTECTION_COOLDOWN_VIOLATION
    let mut bad_cooldown_rows: Vec<StoredEventRow> = event_rows
        .iter()
        .map(|row| StoredEventRow {
            sql_sequence: row.sql_sequence,
            sql_market: row.sql_market.clone(),
            sql_kind: row.sql_kind.clone(),
            event: row.event.clone(),
        })
        .collect();
    bad_cooldown_rows[2].event.signals[0].constrained_target_weight = Weight::new(Decimal::ONE)?;
    let bad_cooldown = verify_paper_session(
        &session,
        (i64::try_from(seq)?, i64::try_from(seq)?),
        &bad_cooldown_rows,
        &checkpoints,
        &observations,
        &coverage,
    );
    assert_eq!(bad_cooldown[&btc].status, PaperVerificationStatus::Fail);
    assert!(
        bad_cooldown[&btc]
            .reason
            .contains("PROTECTION_COOLDOWN_VIOLATION"),
        "expected PROTECTION_COOLDOWN_VIOLATION, got {}",
        bad_cooldown[&btc].reason
    );
    Ok(())
}
