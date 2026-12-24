use super::*;
use backcraft_contracts::*;
use rust_decimal::Decimal;
use serde_json::json;
use std::str::FromStr;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).expect("fixture decimal")
}
fn ts(hour: u32, minute: u32) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(&format!("2026-01-01T{hour:02}:{minute:02}:00Z"))
        .expect("fixture timestamp")
}

#[expect(
    clippy::too_many_lines,
    reason = "One explicit hand-computed fixture spells out linked typed candles, partial fills, fees and opening evidence"
)]
pub(super) fn fixture() -> AutomationReviewSnapshot {
    let frozen_policy = backcraft_engine::engine::test_support::always_long_policy("review");
    let policy_ref = frozen_policy.reference.clone();
    let session = AutomationReviewSession {
        session_id: AutomationSessionId::from_seed("review"), mode: AutomationSessionMode::Mock,
        state: AutomationSessionState::Stopped, policy_ref,
        market: MarketId::parse_upbit("KRW-BTC").expect("market"), decision_interval: CandleInterval::H1,
        risk: serde_json::from_value(json!({"max_order_notional_krw":"1000","max_daily_notional_krw":"10000","max_asset_exposure_krw":"10000","max_daily_loss_krw":"1000","max_open_orders":3,"max_orders_per_interval":3,"max_balance_age_seconds":30,"max_feed_age_seconds":30})).expect("risk"),
        created_at_utc: ts(0,0), updated_at_utc: ts(3,0),
    };
    let mut snapshot = AutomationReviewSnapshot {
        session,
        frozen_policy,
        candles: vec![],
        decisions: vec![],
        orders: vec![],
        fills: vec![],
        fee_accruals: vec![],
        events: vec![],
        opening_inventory: Some(AutomationReviewOpeningInventory {
            snapshot_sequence: 1,
            source_mode: AutomationSessionMode::Mock,
            observed_at_utc: UtcTimestamp(ts(1, 0).0 - chrono::Duration::seconds(5)),
            base_quantity: AssetQuantity::new(Decimal::ZERO).expect("opening quantity"),
            balances_digest: ContentHash::of_value(&opening_balances()).expect("opening digest"),
        }),
        position_releases: Vec::new(),
    };
    for (hour, price, action) in [
        (1, "100", AutomationReviewAction::Buy),
        (2, "150", AutomationReviewAction::Sell),
        (3, "140", AutomationReviewAction::Hold),
    ] {
        let candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::H1,
            open_time_utc: ts(hour - 1, 0),
            close_time_utc: ts(hour, 0),
            open: PriceKrw::new(dec(price)).expect("price"),
            high: PriceKrw::new(dec(price)).expect("price"),
            low: PriceKrw::new(dec(price)).expect("price"),
            close: PriceKrw::new(dec(price)).expect("price"),
            volume: AssetQuantity::new(Decimal::ONE).expect("volume"),
            quote_turnover: QuoteAmount::new(dec(price)).expect("turnover"),
            completed: true,
        };
        let digest = observation_digest(&candle).expect("digest");
        let observation = CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: vec![],
            constituent_ids: vec![],
        };
        let evaluation = json!({"decision_time_utc":ts(hour,0),"policy_ref":snapshot.session.policy_ref,"reasons":["POLICY_RULE_MATCHED"],"indicators":{"close":price},"policy_trace":{"matched_rule_id":"entry","state_before":[],"state_after":[]}});
        snapshot.decisions.push(AutomationDecisionRecord {
            session_id: snapshot.session.session_id.clone(),
            intent_id: AutomationIntentId::from_seed(&format!("intent-{hour}")),
            observation_id: observation.id.clone(),
            decision_time_utc: ts(hour, 0),
            recorded_at_utc: ts(hour, 0),
            action,
            state: if hour == 3 {
                "NO_ACTION"
            } else {
                "ORDER_RECONCILED"
            }
            .into(),
            candle: observation,
            evaluation_digest: ContentHash::of_value(&evaluation).expect("eval digest"),
            evaluation,
        });
    }
    for (hour, side, funds, qty, fee, count) in [
        (1, AutomationSide::Bid, "200", "2", "2", 2),
        (2, AutomationSide::Ask, "150", "1", "1.5", 1),
    ] {
        let intent = snapshot.decisions[(hour - 1) as usize].intent_id.clone();
        let id = AutomationOrderIdentifier::from_intent(&intent);
        let order = AutomationOrderView {
            client_identifier: id.clone(),
            intent_id: intent,
            market: snapshot.session.market.clone(),
            side,
            state: AutomationOrderState::Filled,
            venue_order_uuid: Some(format!("mock-order-{hour}")),
            requested_notional_krw: QuoteAmount::new(dec(funds)).expect("funds"),
            reserved_fee_krw: QuoteAmount::new(dec(fee)).expect("fee"),
            executed_volume: AssetQuantity::new(dec(qty)).expect("qty"),
            paid_fee_krw: QuoteAmount::new(dec(fee)).expect("fee"),
            locked_quote_krw: None,
            locked_base: None,
            trade_count: count,
            created_at_utc: ts(hour, 0),
            updated_at_utc: ts(hour, 1),
        };
        snapshot.orders.push(AutomationReviewOrder {
            order,
            decision_mark_krw: PriceKrw::new(dec(if hour == 1 { "100" } else { "150" }))
                .expect("mark"),
            venue_created_at_utc: Some(ts(hour, 0)),
        });
        snapshot.fee_accruals.push(AutomationReviewFee {
            client_identifier: id.clone(),
            sequence: 1,
            delta_paid_fee_krw: QuoteAmount::new(dec(fee)).expect("fee"),
            cumulative_paid_fee_krw: QuoteAmount::new(dec(fee)).expect("fee"),
            observed_at_utc: ts(hour, 1),
        });
        for index in 0..count {
            let trade = AutomationFillView {
                trade_uuid: format!("mock-trade-{hour}-{index}"),
                client_identifier: id.clone(),
                market: snapshot.session.market.clone(),
                side,
                price_krw: PriceKrw::new(dec(if hour == 1 { "100" } else { "150" }))
                    .expect("price"),
                volume: AssetQuantity::new(Decimal::ONE).expect("qty"),
                funds_krw: QuoteAmount::new(dec(if hour == 1 { "100" } else { "150" }))
                    .expect("funds"),
                observed_at_utc: ts(hour, 1),
            };
            snapshot.fills.push(AutomationReviewFill {
                fill: trade,
                stored_trade_time_utc: ts(hour, 1),
                recorded_at_utc: ts(hour, 1),
                source_digest: ContentHash::of_bytes(b"synthetic mock fill"),
                receipt_sequence: Some(
                    u64::try_from(snapshot.fills.len()).expect("fill count") + 1,
                ),
                receipt_order_inferred: false,
            });
        }
    }
    let mut warmup = snapshot.decisions[0].candle.clone();
    warmup.candle.open_time_utc =
        UtcTimestamp(warmup.candle.open_time_utc.0 - chrono::Duration::hours(1));
    warmup.candle.close_time_utc =
        UtcTimestamp(warmup.candle.close_time_utc.0 - chrono::Duration::hours(1));
    warmup.content_digest = observation_digest(&warmup.candle).expect("warmup digest");
    warmup.id = ObservationId::from_seed(warmup.content_digest.as_str());
    snapshot.candles.push(warmup);
    snapshot
        .candles
        .extend(snapshot.decisions.iter().map(|d| d.candle.clone()));
    refresh_events(&mut snapshot);
    snapshot
}

fn refresh_events(s: &mut AutomationReviewSnapshot) {
    s.events.clear();
    for candle in &s.candles {
        s.events.push(AutomationEvent {session_id:s.session.session_id.clone(),sequence:u64::try_from(s.events.len()+1).expect("sequence"),kind:AutomationEventKind::CandleObserved,at_utc:candle.candle.close_time_utc,detail:json!({"observation_id":candle.id,"close_time_utc":candle.candle.close_time_utc,"content_digest":candle.content_digest})});
        for d in s.decisions.iter().filter(|d| d.observation_id == candle.id) {
            s.events.push(AutomationEvent {session_id:s.session.session_id.clone(),sequence:u64::try_from(s.events.len()+1).expect("sequence"),kind:AutomationEventKind::SignalObserved,at_utc:d.recorded_at_utc,detail:json!({"intent_id":d.intent_id,"action":d.action,"decision_time_utc":d.decision_time_utc,"evaluation_digest":d.evaluation_digest})});
        }
    }
}

fn fixture_with_decision_count(decision_count: u32) -> AutomationReviewSnapshot {
    assert!(decision_count >= 3);
    let mut snapshot = fixture();
    let base = ts(0, 0);
    for index in 3..decision_count {
        let open_at = UtcTimestamp(base.0 + chrono::Duration::hours(i64::from(index)));
        let close_at = UtcTimestamp(open_at.0 + CandleInterval::H1.duration());
        let close_text = close_at
            .0
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let close = Decimal::from(100 + i64::from(index % 20));
        let candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::H1,
            open_time_utc: open_at,
            close_time_utc: close_at,
            open: PriceKrw::new(close - Decimal::ONE).expect("probe open"),
            high: PriceKrw::new(close + Decimal::ONE).expect("probe high"),
            low: PriceKrw::new(close - Decimal::from(2)).expect("probe low"),
            close: PriceKrw::new(close).expect("probe close"),
            volume: AssetQuantity::new(Decimal::from(5)).expect("probe volume"),
            quote_turnover: QuoteAmount::new(close * Decimal::from(5)).expect("probe turnover"),
            completed: true,
        };
        let digest = observation_digest(&candle).expect("probe candle digest");
        let observation = CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        };
        let evaluation = json!({
            "decision_time_utc": close_text,
            "reasons": ["PROBE_HOLD"],
            "indicators": {"ema": "101.25", "volatility": "0.02"},
            "policy_trace": {"matched_rule_id": "PROBE_HOLD"},
        });
        snapshot.decisions.push(AutomationDecisionRecord {
            session_id: snapshot.session.session_id.clone(),
            intent_id: AutomationIntentId::from_seed(&format!("export-probe-{index}")),
            observation_id: observation.id.clone(),
            decision_time_utc: close_at,
            recorded_at_utc: close_at,
            action: AutomationReviewAction::Hold,
            state: "NO_ACTION".into(),
            candle: observation.clone(),
            evaluation_digest: ContentHash::of_value(&evaluation).expect("probe evaluation digest"),
            evaluation,
        });
        snapshot.candles.push(observation);
    }
    let last_close = UtcTimestamp(base.0 + chrono::Duration::hours(i64::from(decision_count)));
    snapshot.session.updated_at_utc = UtcTimestamp(last_close.0 + chrono::Duration::seconds(1));
    refresh_events(&mut snapshot);
    snapshot
}

#[test]
fn hand_computed_partial_fill_cost_basis_is_not_cashflow() {
    // Buy 2*100 plus fee2; sell 1*150 less fee1.5. Cost/unit101.
    let report = build_performance(&fixture()).expect("report");
    assert_eq!(
        report.realized_pnl_krw.value.expect("realized").get(),
        dec("47.5")
    );
    assert_eq!(
        report.unrealized_pnl_krw.value.expect("marked").get(),
        dec("39")
    );
    assert_eq!(
        report.total_pnl_krw.value.expect("total").get(),
        dec("86.5")
    );
    assert_eq!(report.net_quote_cashflow_krw.get(), dec("-53.5"));
    assert_eq!(
        report.remaining_volume.expect("inventory").get(),
        Decimal::ONE
    );
    assert_eq!(report.remaining_cost_krw.expect("cost").get(), dec("101"));
    assert_eq!(
        report.mark_observation_id,
        Some(fixture().decisions[2].candle.id.clone())
    );
    assert_eq!(
        report.mark_content_digest,
        Some(fixture().decisions[2].candle.content_digest.clone())
    );
    assert!(report.return_ratio.value.is_none());
    assert!(report.max_drawdown_ratio.unavailable_reason.is_some());
}

#[test]
fn a_released_position_is_listed_unpriced_and_leaves_realized_pnl_unchanged() {
    let mut s = fixture();
    let before = build_performance(&s).expect("report before release");
    let stored = serde_json::to_value(&s).expect("snapshot json");
    assert!(
        stored.get("position_releases").is_none(),
        "no release keeps stored bytes"
    );
    s.position_releases.push(AutomationReviewPositionRelease {
        request_id: RequestId::new("release-1").expect("request id"),
        quantity: AssetQuantity::new(Decimal::ONE).expect("quantity"),
        released_at_utc: ts(3, 0),
        reason: "sold on the exchange by hand".into(),
    });
    let report = build_performance(&s).expect("released report");
    assert_eq!(
        report.remaining_volume.expect("position").get(),
        Decimal::ZERO
    );
    assert_eq!(
        report.remaining_cost_krw.expect("cost").get(),
        Decimal::ZERO
    );
    assert_eq!(report.realized_pnl_krw.value, before.realized_pnl_krw.value);
    assert_eq!(report.sell_funds_krw.get(), before.sell_funds_krw.get());
    assert_eq!(report.fill_count, before.fill_count);
    assert!(report.total_pnl_krw.value.is_none());
    assert_eq!(
        report.total_pnl_krw.unavailable_reason.as_deref(),
        Some("POSITION_RELEASED_UNPRICED")
    );
    assert_eq!(report.position_releases[0].quantity.get(), Decimal::ONE);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("not sold by the app") && w.contains("incomplete"))
    );
}

#[test]
fn tied_buy_and_sale_use_local_receipt_sequence_in_reports_debrief_and_csv() -> Result<(), LabError>
{
    let mut snapshot = same_second_round_trip()?;
    // Neither caller order nor lexical UUID order is the execution order.
    snapshot.fills.reverse();
    let report = build_performance(&snapshot)?;
    assert_eq!(report.remaining_volume.expect("flat").get(), Decimal::ZERO);
    assert_eq!(
        report.realized_pnl_krw.value.expect("realized").get(),
        Decimal::ZERO
    );
    assert_eq!(
        report.total_pnl_krw.value.expect("net").get(),
        Decimal::ZERO
    );
    let daily = |s: &AutomationReviewSnapshot| {
        crate::reporting::debrief::project_automation_debrief(
            s,
            "mock:upbit-default",
            "2026-01-01",
            ts(3, 0),
            None,
            None,
            None,
        )
    };
    let day = daily(&snapshot)?;
    assert_eq!(
        day.intraday_realized_pnl_krw.expect("realized").get(),
        Decimal::ZERO
    );
    assert_eq!(day.intraday_net_pnl_krw.expect("net").get(), Decimal::ZERO);
    let manifest = export_manifest(&snapshot)?;
    let csv = manifest
        .files
        .iter()
        .find(|file| file.file == AutomationReviewFile::FillsCsv)
        .expect("fills");
    let chunk = export_read(
        &snapshot,
        csv.file,
        0,
        &csv.sha256,
        &manifest.snapshot_digest,
    )?;
    let text = String::from_utf8(decode_hex(&chunk.data_hex)).expect("CSV");
    let rows = text.lines().collect::<Vec<_>>();
    assert!(
        rows[0].contains("\"receipt_sequence\",\"receipt_order_inferred\",\"allocated_fee_krw\"")
    );
    assert!(rows[1].contains("ffff-buy") && rows[1].ends_with("\"1\",\"false\",\"0\""));
    assert!(rows[2].contains("0000-sell") && rows[2].ends_with("\"3\",\"false\",\"0\""));

    snapshot.fills.reverse();
    assert_eq!(
        build_performance(&snapshot)?.snapshot_digest,
        report.snapshot_digest
    );
    assert_eq!(daily(&snapshot)?.source_digest, day.source_digest);
    snapshot.fills[1].receipt_sequence = snapshot.fills[0].receipt_sequence;
    assert!(matches!(
        build_performance(&snapshot),
        Err(LabError::DataCorrupt(_))
    ));
    Ok(())
}

fn same_second_round_trip() -> Result<AutomationReviewSnapshot, LabError> {
    let mut s = fixture();
    s.fills.remove(1);
    s.fee_accruals.clear();
    for (order, row) in s.orders.iter_mut().zip(&mut s.fills) {
        order.order.executed_volume = AssetQuantity::new(dec("500"))?;
        order.order.paid_fee_krw = QuoteAmount::new(Decimal::ZERO)?;
        order.order.requested_notional_krw = QuoteAmount::new(dec("5000"))?;
        order.order.trade_count = 1;
        order.order.updated_at_utc = ts(2, 1);
        row.fill.trade_uuid = match row.fill.side {
            AutomationSide::Bid => "ffff-buy",
            AutomationSide::Ask => "0000-sell",
        }
        .into();
        row.fill.price_krw = PriceKrw::new(dec("10"))?;
        row.fill.volume = order.order.executed_volume;
        row.fill.funds_krw = order.order.requested_notional_krw;
        row.fill.observed_at_utc = ts(2, 1);
        row.recorded_at_utc = ts(2, 1);
        row.stored_trade_time_utc = ts(2, 1);
    }
    Ok(s)
}

#[test]
fn ambiguous_legacy_ties_keep_cash_flows_but_do_not_claim_an_execution_order()
-> Result<(), LabError> {
    for migrated in [true, false] {
        let mut snapshot = same_second_round_trip()?;
        for row in &mut snapshot.fills {
            if migrated {
                row.receipt_order_inferred = true;
            } else {
                row.receipt_sequence = None;
            }
        }
        let json = serde_json::to_value(&snapshot)?;
        if !migrated {
            assert!(json["fills"][0].get("receipt_sequence").is_none());
            assert!(json["fills"][0].get("receipt_order_inferred").is_none());
        }
        let restored: AutomationReviewSnapshot = serde_json::from_value(json)?;
        let report = build_performance(&restored)?;
        assert_eq!(report.net_quote_cashflow_krw.get(), Decimal::ZERO);
        assert_eq!(
            report.realized_pnl_krw.unavailable_reason.as_deref(),
            Some("FILL_RECEIPT_ORDER_UNCERTAIN")
        );
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w == "FILL_RECEIPT_ORDER_UNCERTAIN")
        );
        let day = crate::reporting::debrief::project_automation_debrief(
            &restored,
            "mock:upbit-default",
            "2026-01-01",
            ts(3, 0),
            None,
            None,
            None,
        )?;
        assert!(day.intraday_realized_pnl_krw.is_none());
        assert!(
            day.unavailable_reasons
                .contains(&AutomationDailyDebriefUnavailableReason::SessionAttributionUnavailable)
        );
        assert_eq!(
            day.completeness,
            AutomationDailyDebriefCompleteness::PartialCutoff
        );
    }
    Ok(())
}

#[test]
fn uneven_fill_fee_residual_and_weighted_average_conserve_exact_total_cost() {
    let mut s = fixture();
    // Buy 1@100 + 1@200, total fee1: fee shares are 1/3 and final residual.
    s.fills[1].fill.price_krw = PriceKrw::new(dec("200")).expect("price");
    s.fills[1].fill.funds_krw = QuoteAmount::new(dec("200")).expect("funds");
    s.orders[0].order.requested_notional_krw = QuoteAmount::new(dec("300")).expect("funds");
    s.orders[0].order.paid_fee_krw = QuoteAmount::new(Decimal::ONE).expect("fee");
    s.fee_accruals[0].delta_paid_fee_krw = QuoteAmount::new(Decimal::ONE).expect("fee");
    s.fee_accruals[0].cumulative_paid_fee_krw = QuoteAmount::new(Decimal::ONE).expect("fee");
    s.fills[2].fill.price_krw = PriceKrw::new(dec("180")).expect("price");
    s.fills[2].fill.funds_krw = QuoteAmount::new(dec("180")).expect("funds");
    s.orders[1].order.paid_fee_krw = QuoteAmount::new(dec("0.18")).expect("fee");
    s.fee_accruals[1].delta_paid_fee_krw = QuoteAmount::new(dec("0.18")).expect("fee");
    s.fee_accruals[1].cumulative_paid_fee_krw = QuoteAmount::new(dec("0.18")).expect("fee");
    let partial = build_performance(&s).expect("weighted report");
    assert_eq!(
        partial.realized_pnl_krw.value.expect("realized").get(),
        dec("29.32")
    );
    assert_eq!(
        partial.remaining_cost_krw.expect("cost").get(),
        dec("150.5")
    );
    // Fully close both units. 360 proceeds - 300 funds - 1 buy fee - .36 sell fee.
    s.fills[2].fill.volume = AssetQuantity::new(dec("2")).expect("volume");
    s.fills[2].fill.funds_krw = QuoteAmount::new(dec("360")).expect("funds");
    s.orders[1].order.executed_volume = AssetQuantity::new(dec("2")).expect("volume");
    s.orders[1].order.paid_fee_krw = QuoteAmount::new(dec("0.36")).expect("fee");
    s.fee_accruals[1].delta_paid_fee_krw = QuoteAmount::new(dec("0.36")).expect("fee");
    s.fee_accruals[1].cumulative_paid_fee_krw = QuoteAmount::new(dec("0.36")).expect("fee");
    let flat = build_performance(&s).expect("flat report");
    assert_eq!(
        flat.realized_pnl_krw.value.expect("realized").get(),
        dec("58.64")
    );
    assert_eq!(flat.net_quote_cashflow_krw.get(), dec("58.64"));
    assert_eq!(flat.remaining_cost_krw.expect("cost").get(), Decimal::ZERO);
    assert_eq!(flat.paid_fees_krw.get(), dec("1.36"));
}

#[test]
fn unknown_opening_inventory_and_unreconciled_orders_do_not_invent_profit() {
    let mut missing = fixture();
    missing.opening_inventory = None;
    assert_eq!(
        build_performance(&missing)
            .expect("unknown opening")
            .realized_pnl_krw
            .unavailable_reason
            .as_deref(),
        Some("OPENING_INVENTORY_UNVERIFIED")
    );
    let mut owned_and_inherited = fixture();
    owned_and_inherited
        .opening_inventory
        .as_mut()
        .expect("reference")
        .base_quantity = AssetQuantity::new(Decimal::ONE).expect("inherited");
    assert!(
        build_performance(&owned_and_inherited)
            .expect("inherited reference")
            .total_pnl_krw
            .value
            .is_none()
    );
    let mut inherited = fixture();
    inherited
        .fills
        .retain(|f| f.fill.side == AutomationSide::Ask);
    inherited
        .orders
        .retain(|o| o.order.side == AutomationSide::Ask);
    inherited
        .fee_accruals
        .retain(|f| f.client_identifier == inherited.orders[0].order.client_identifier);
    inherited
        .opening_inventory
        .as_mut()
        .expect("reference")
        .observed_at_utc = UtcTimestamp(ts(2, 0).0 - chrono::Duration::seconds(5));
    let report = build_performance(&inherited).expect("report with missing basis");
    assert!(report.realized_pnl_krw.value.is_none());
    assert_eq!(
        report.realized_pnl_krw.unavailable_reason.as_deref(),
        Some("OPENING_INVENTORY_COST_UNKNOWN")
    );
    let mut pending = fixture();
    pending.orders[0].order.state = AutomationOrderState::PartiallyFilled;
    assert!(
        build_performance(&pending)
            .expect("provisional report")
            .total_pnl_krw
            .value
            .is_none()
    );
    let mut no_mark = fixture();
    no_mark.decisions.pop();
    no_mark.candles.pop();
    no_mark
        .fills
        .last_mut()
        .expect("sell fill")
        .stored_trade_time_utc = ts(2, 0);
    refresh_events(&mut no_mark);
    assert!(
        build_performance(&no_mark)
            .expect("unmarked report")
            .unrealized_pnl_krw
            .value
            .is_none()
    );
}

#[test]
fn export_chunks_pin_snapshot_and_preserve_csv_text_safely() {
    let mut snapshot = fixture_with_decision_count(205);
    snapshot.decisions[0].evaluation["reasons"] = json!(["=HYPERLINK(\"bad\")\nnext,line"]);
    snapshot.decisions[0].evaluation_digest =
        ContentHash::of_value(&snapshot.decisions[0].evaluation).expect("digest");
    refresh_events(&mut snapshot);
    let manifest = export_manifest(&snapshot).expect("manifest");
    assert_eq!(manifest.files.len(), 6);
    assert!(
        manifest
            .files
            .iter()
            .any(|file| file.bytes
                > u64::try_from(AUTOMATION_REVIEW_CHUNK_BYTES).expect("chunk size")),
        "fixture spans more than one export chunk"
    );
    let mut decisions_csv = None;
    for file in &manifest.files {
        let mut offset = 0_u64;
        let mut reconstructed = Vec::new();
        loop {
            let chunk = export_read(
                &snapshot,
                file.file,
                offset,
                &file.sha256,
                &manifest.snapshot_digest,
            )
            .expect("read pinned export chunk");
            assert_eq!(chunk.snapshot_digest, manifest.snapshot_digest);
            assert_eq!(chunk.sha256, file.sha256);
            assert_eq!(chunk.total_bytes, file.bytes);
            assert_eq!(chunk.offset, offset);
            assert_eq!(chunk.data_hex.len() % 2, 0);
            let bytes = decode_hex(&chunk.data_hex);
            assert_eq!(
                chunk.bytes,
                u64::try_from(bytes.len()).expect("chunk length fits wire count")
            );
            assert_eq!(ContentHash::of_bytes(&bytes), chunk.chunk_sha256);
            reconstructed.extend_from_slice(&bytes);
            match chunk.next_offset {
                Some(next_offset) => {
                    assert_eq!(next_offset, offset + chunk.bytes);
                    assert!(next_offset > offset);
                    offset = next_offset;
                }
                None => break,
            }
        }
        assert_eq!(
            u64::try_from(reconstructed.len()).expect("file length fits wire count"),
            file.bytes
        );
        assert_eq!(ContentHash::of_bytes(&reconstructed), file.sha256);
        if file.file == AutomationReviewFile::DecisionsCsv {
            decisions_csv = Some(reconstructed);
        }
    }
    let text = String::from_utf8(decisions_csv.expect("decisions CSV manifest entry"))
        .expect("CSV is UTF-8");
    assert!(text.contains("'=HYPERLINK"));
    assert!(text.contains("\r\n"));
    let first_file = &manifest.files[0];
    let wrong_file_hash = ContentHash::of_bytes(b"wrong export hash");
    assert!(matches!(
        export_read(
            &snapshot,
            first_file.file,
            u64::MAX,
            &wrong_file_hash,
            &manifest.snapshot_digest,
        ),
        Err(LabError::InputHashMismatch(_))
    ));
    snapshot.session.updated_at_utc =
        UtcTimestamp(snapshot.session.updated_at_utc.0 + chrono::Duration::seconds(1));
    let csv = manifest
        .files
        .iter()
        .find(|file| file.file == AutomationReviewFile::DecisionsCsv)
        .expect("decisions CSV entry");
    assert!(matches!(
        export_read(
            &snapshot,
            csv.file,
            0,
            &csv.sha256,
            &manifest.snapshot_digest
        ),
        Err(LabError::InputHashMismatch(_))
    ));
}

fn decode_hex(s: &str) -> Vec<u8> {
    s.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect()
}

#[test]
fn persisted_evaluation_and_candle_corruption_are_rejected() {
    let mut noncanonical = fixture();
    noncanonical.decisions[0].observation_id = ObservationId::from_seed("noncanonical");
    noncanonical.decisions[0].candle.id = noncanonical.decisions[0].observation_id.clone();
    assert!(matches!(
        build_performance(&noncanonical),
        Err(LabError::DataCorrupt(_))
    ));
    let mut s = fixture();
    s.decisions[0].evaluation["indicators"] = json!({"changed":42});
    assert!(matches!(
        build_performance(&s),
        Err(LabError::DataCorrupt(_))
    ));
    let mut s = fixture();
    s.decisions[0].candle.candle.completed = false;
    assert!(matches!(export_manifest(&s), Err(LabError::DataCorrupt(_))));
}

#[test]
#[ignore = "explicit synthetic review wire-fixture export; never operating data"]
fn export_review_wire_fixture() {
    let output = std::env::var("SKY_BACKCRAFT_REVIEW_FIXTURE_OUTPUT")
        .expect("explicit fixture output directory");
    let output = std::path::Path::new(&output);
    assert!(!output.exists(), "never replace fixture output");
    std::fs::create_dir_all(output).expect("fixture output directory");
    let snapshot = fixture();
    let manifest = export_manifest(&snapshot).expect("manifest");
    let detail = AutomationDecisionDetail {
        recorded_decision: None,
        session: snapshot.session.clone(),
        frozen_policy: snapshot.frozen_policy.clone(),
        decision: snapshot.decisions[0].clone(),
        context_candles: snapshot
            .candles
            .iter()
            .filter(|c| c.candle.close_time_utc <= snapshot.decisions[0].decision_time_utc)
            .cloned()
            .collect(),
        orders: vec![snapshot.orders[0].order.clone()],
        events: snapshot
            .events
            .iter()
            .filter(|event| {
                event
                    .detail
                    .get("intent_id")
                    .and_then(serde_json::Value::as_str)
                    == Some(snapshot.decisions[0].intent_id.as_str())
            })
            .cloned()
            .collect(),
    };
    let page = AutomationDecisionPage {
        next_cursor: None,
        session_id: snapshot.session.session_id.clone(),
        mode: snapshot.session.mode,
        policy_ref: snapshot.session.policy_ref.clone(),
        items: snapshot
            .decisions
            .iter()
            .map(|d| AutomationDecisionSummary {
                intent_id: d.intent_id.clone(),
                observation_id: d.observation_id.clone(),
                decision_time_utc: d.decision_time_utc,
                action: d.action,
                state: d.state.clone(),
            })
            .collect(),
        returned_count: 3,
        total_count: 3,
        next_offset: None,
    };
    let wire = json!({"fixture_scope":{"provider_requests":false,"exchange_effects":false,"production_sqlite_writes":false},
        "snapshot":snapshot,"opening_balances":opening_balances(),"decisions":page,"decision":detail,"performance":build_performance(&snapshot).expect("performance"),"export_manifest":manifest});
    std::fs::write(
        output.join("review-wire.json"),
        serde_json::to_vec_pretty(&wire).expect("wire json"),
    )
    .expect("wire write");
    for file in &manifest.files {
        let mut offset = 0;
        let mut bytes = Vec::new();
        loop {
            let chunk = export_read(
                &snapshot,
                file.file,
                offset,
                &file.sha256,
                &manifest.snapshot_digest,
            )
            .expect("chunk");
            bytes.extend(decode_hex(&chunk.data_hex));
            if let Some(next) = chunk.next_offset {
                offset = next;
            } else {
                break;
            }
        }
        assert_eq!(ContentHash::of_bytes(&bytes), file.sha256);
        std::fs::write(output.join(&file.file_name), bytes).expect("export file write");
    }
}

fn opening_balances() -> Vec<backcraft_contracts::venue::VenueAccountBalance> {
    serde_json::from_value(json!([{"currency":"KRW","balance":"1000","locked":"0","avg_buy_price":"0","avg_buy_price_modified":false,"unit_currency":"KRW"},
        {"currency":"BTC","balance":"0","locked":"0","avg_buy_price":"0","avg_buy_price_modified":false,"unit_currency":"KRW"}])).expect("typed stored balance witness")
}

#[test]
fn replay_warmup_remains_reviewable_without_inflating_policy_signals() {
    let mut snapshot = fixture();
    let mut warmup = snapshot.decisions[2].clone();
    warmup.intent_id = AutomationIntentId::from_seed("pre-start-warmup");
    warmup.candle = snapshot.candles[0].clone();
    warmup.observation_id = warmup.candle.id.clone();
    warmup.decision_time_utc = warmup.candle.candle.close_time_utc;
    warmup.recorded_at_utc = snapshot.session.updated_at_utc;
    warmup.evaluation = json!({"phase":"POLICY_WARMUP","decision_time":warmup.decision_time_utc,"completed_bars_seen":1});
    warmup.evaluation_digest = ContentHash::of_value(&warmup.evaluation).expect("digest");
    snapshot.decisions.push(warmup);
    let report = build_performance(&snapshot).expect("warmup review");
    assert_eq!(report.decision_count, 3);
    assert_eq!(report.hold_signal_count, 1);
    assert_eq!(report.warmup_record_count, 1);
    assert_eq!(report.total_pnl_krw.value.expect("pnl").get(), dec("86.5"));
    let warmup = snapshot.decisions.last_mut().expect("warmup");
    warmup.evaluation = json!({"kind":"POLICY_WARMUP","decision_time":warmup.decision_time_utc,"completed_bars_seen":1});
    warmup.evaluation_digest = ContentHash::of_value(&warmup.evaluation).expect("digest");
    let report = build_performance(&snapshot).expect("in-session warmup shape");
    assert_eq!(report.decision_count, 3);
    assert_eq!(report.hold_signal_count, 1);
    assert_eq!(report.warmup_record_count, 1);
}

#[test]
fn same_time_opening_snapshot_is_ambiguous_even_when_quantity_is_zero() {
    let mut snapshot = fixture();
    snapshot
        .opening_inventory
        .as_mut()
        .expect("opening")
        .observed_at_utc = snapshot.orders[0].order.created_at_utc;
    assert!(matches!(
        build_performance(&snapshot),
        Err(LabError::DataCorrupt(_))
    ));
}

fn synthetic_interior_observation(open: UtcTimestamp, close: UtcTimestamp) -> CandleObservation {
    let px = PriceKrw::new(dec("95")).expect("price");
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::H1,
        open_time_utc: open,
        close_time_utc: close,
        open: px,
        high: px,
        low: px,
        close: px,
        volume: AssetQuantity::new(Decimal::ZERO).expect("zero volume"),
        quote_turnover: QuoteAmount::new(Decimal::ZERO).expect("zero turnover"),
        completed: true,
    };
    let digest = observation_digest(&candle).expect("digest");
    CandleObservation {
        id: ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: vec![],
        constituent_ids: vec![],
    }
}

#[test]
fn synthetic_intrabar_and_tactical_decisions_review_and_reject_tampering() {
    let mut snapshot = fixture();
    let interior = ts(1, 30);
    let observation = synthetic_interior_observation(ts(0, 30), interior);
    let intent_id = AutomationIntentId::from_seed("synthetic-intrabar-stop");
    let evaluation = json!({
        "decision_time_utc": interior,
        "reasons": ["HARD_STOP_LOSS_BREACHED"],
        "intrabar_protection": { "trigger_kind": "HARD_STOP_LOSS_BREACHED" }
    });
    let evaluation_digest = ContentHash::of_value(&evaluation).expect("eval digest");
    snapshot.decisions.push(AutomationDecisionRecord {
        session_id: snapshot.session.session_id.clone(),
        intent_id: intent_id.clone(),
        observation_id: observation.id.clone(),
        decision_time_utc: interior,
        recorded_at_utc: interior,
        action: AutomationReviewAction::Sell,
        state: "REJECTED".into(),
        candle: observation.clone(),
        evaluation_digest: evaluation_digest.clone(),
        evaluation,
    });
    let next_seq = snapshot
        .events
        .iter()
        .map(|e| e.sequence)
        .max()
        .unwrap_or(0)
        + 1;
    snapshot.events.push(AutomationEvent {
        session_id: snapshot.session.session_id.clone(),
        sequence: next_seq,
        kind: AutomationEventKind::SignalObserved,
        at_utc: interior,
        detail: json!({
            "intent_id": intent_id,
            "action": "SELL",
            "decision_time_utc": interior,
            "evaluation_digest": evaluation_digest,
            "intrabar": true
        }),
    });

    assert!(build_performance(&snapshot).is_ok());
    assert!(build_trade_episodes(&snapshot).is_ok());
    assert!(export_manifest(&snapshot).is_ok());

    // 1. Missing synthetic event flag must fail closed.
    let mut missing_flag = snapshot.clone();
    missing_flag
        .events
        .last_mut()
        .expect("event")
        .detail
        .as_object_mut()
        .expect("object")
        .remove("intrabar");
    assert!(matches!(
        build_performance(&missing_flag),
        Err(LabError::DataCorrupt(_))
    ));

    // 2. Synthetic candle leaking into snapshot.candles must fail closed.
    let mut leaked_candle = snapshot.clone();
    leaked_candle.candles.push(observation);
    assert!(matches!(
        build_performance(&leaked_candle),
        Err(LabError::DataCorrupt(_))
    ));

    // 3. Regular (unmarked) decision missing from snapshot.candles must still fail closed.
    let mut unmarked = snapshot;
    let decision = unmarked.decisions.last_mut().expect("decision");
    decision
        .evaluation
        .as_object_mut()
        .expect("eval obj")
        .remove("intrabar_protection");
    decision.evaluation_digest = ContentHash::of_value(&decision.evaluation).expect("digest");
    let updated_digest = decision.evaluation_digest.clone();
    unmarked.events.last_mut().expect("event").detail["evaluation_digest"] = json!(updated_digest);
    assert!(matches!(
        build_performance(&unmarked),
        Err(LabError::DataCorrupt(_))
    ));
}
