use super::tests::fixture;
use crate::reporting::debrief::{
    AccountDailySettlementInput, AccountDailySettlementSessionInput, AccountReceiptMatchContext,
    project_account_daily_settlement, project_automation_debrief,
    project_automation_debrief_with_context,
};
use backcraft_contracts::{
    AccountExternalAssetFlow, AccountExternalFlowEvidence, AlexandriaDebriefReceipt,
    AlexandriaSessionDigest, AssetQuantity, AutomationDailyDebriefCompleteness,
    AutomationDailyDebriefUnavailableReason as Unavailable, AutomationFillView,
    AutomationOrderIdentifier, AutomationOrderState, AutomationOrderView, AutomationReviewFee,
    AutomationReviewFill, AutomationReviewOrder, AutomationReviewSnapshot, AutomationSessionId,
    AutomationSessionMode, AutomationSide, CandleRecord, ContentHash, DebriefEquityAssetEvidence,
    DebriefEquityMarkBasis, DebriefEquityObservation, DebriefSourceDigestVersion, MarketId,
    ObservationId, PriceKrw, QuoteAmount, SignedAmount, UtcTimestamp,
    alexandria_daily_debrief_logical_key, observation_digest,
};
use rust_decimal::Decimal;

fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("fixture timestamp")
}

fn amount(value: &str) -> QuoteAmount {
    QuoteAmount::new(Decimal::from_str_exact(value).expect("fixture decimal"))
        .expect("valid quote amount")
}

fn quote_asset(quantity: &str) -> DebriefEquityAssetEvidence {
    DebriefEquityAssetEvidence {
        currency: "KRW".into(),
        quantity: AssetQuantity::new(Decimal::from_str_exact(quantity).expect("quantity"))
            .expect("valid quantity"),
        mark_basis: Some(DebriefEquityMarkBasis::QuoteCurrencyParity),
        mark_price_krw: Some(PriceKrw::new(Decimal::ONE).expect("parity")),
        mark_close_at_utc: None,
        mark_observation_id: None,
        mark_content_digest: None,
        value_krw: Some(amount(quantity)),
        unavailable_reason: None,
    }
}

fn zero_asset(currency: &str) -> DebriefEquityAssetEvidence {
    DebriefEquityAssetEvidence {
        currency: currency.into(),
        quantity: AssetQuantity::new(Decimal::ZERO).expect("zero quantity"),
        mark_basis: Some(DebriefEquityMarkBasis::ZeroBalance),
        mark_price_krw: None,
        mark_close_at_utc: None,
        mark_observation_id: None,
        mark_content_digest: None,
        value_krw: Some(amount("0")),
        unavailable_reason: None,
    }
}

fn marked_asset(
    currency: &str,
    quantity: &str,
    price: u32,
    mark_at: UtcTimestamp,
    mark_id: ObservationId,
    mark_digest: ContentHash,
) -> DebriefEquityAssetEvidence {
    let quantity = Decimal::from_str_exact(quantity).expect("quantity");
    let price = Decimal::from(price);
    DebriefEquityAssetEvidence {
        currency: currency.into(),
        quantity: AssetQuantity::new(quantity).expect("valid quantity"),
        mark_basis: Some(DebriefEquityMarkBasis::FinalizedCandleClose),
        mark_price_krw: Some(PriceKrw::new(price).expect("mark")),
        mark_close_at_utc: Some(mark_at),
        mark_observation_id: Some(mark_id),
        mark_content_digest: Some(mark_digest),
        value_krw: Some(QuoteAmount::new(quantity * price).expect("mark value")),
        unavailable_reason: None,
    }
}

fn equity(
    sequence: u64,
    observed_at_utc: UtcTimestamp,
    assets: Vec<DebriefEquityAssetEvidence>,
    total: &str,
) -> DebriefEquityObservation {
    DebriefEquityObservation {
        account_identity: "mock:upbit-default".into(),
        mode: AutomationSessionMode::Mock,
        snapshot_sequence: sequence,
        observed_at_utc,
        recorded_at_utc: observed_at_utc,
        balances_digest: ContentHash::of_value(&assets).expect("balance digest"),
        equity_krw: Some(amount(total)),
        unavailable_reason: None,
        assets,
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one boundary fixture proves late receipt inclusion, balance reconciliation and receipt fencing"
)]
fn historical_debrief_counts_late_receipt_and_binds_idempotent_digest_to_day_facts() {
    let mut snapshot = fixture();
    let day = "2026-01-01";
    let (day_start, day_end) =
        crate::reporting::metrics::kst_day_utc_bounds(day).expect("KST bounds");
    snapshot.fills[0].recorded_at_utc = time("2026-01-01T16:00:00Z");

    let mut closing_mark = snapshot.candles.last().expect("fixture candle").clone();
    closing_mark.candle.open_time_utc = UtcTimestamp(day_end.0 - chrono::Duration::hours(1));
    closing_mark.candle.close_time_utc = day_end;
    closing_mark.candle.open = PriceKrw::new(Decimal::from(140)).expect("open");
    closing_mark.candle.high = PriceKrw::new(Decimal::from(140)).expect("high");
    closing_mark.candle.low = PriceKrw::new(Decimal::from(140)).expect("low");
    closing_mark.candle.close = PriceKrw::new(Decimal::from(140)).expect("close");
    closing_mark.content_digest =
        backcraft_contracts::observation_digest(&closing_mark.candle).expect("mark digest");
    closing_mark.id = ObservationId::from_seed(closing_mark.content_digest.as_str());
    let closing_mark_id = closing_mark.id.clone();
    let closing_mark_digest = closing_mark.content_digest.clone();
    snapshot.candles.push(closing_mark);

    let opening = equity(
        1,
        day_start,
        vec![quote_asset("1000"), zero_asset("BTC")],
        "1000",
    );
    let closing = equity(
        2,
        day_end,
        vec![
            quote_asset("946.5"),
            marked_asset(
                "BTC",
                "1",
                140,
                day_end,
                closing_mark_id,
                closing_mark_digest,
            ),
        ],
        "1086.5",
    );
    let as_of = time("2026-01-01T20:00:00Z");
    let report = project_automation_debrief(
        &snapshot,
        "mock:upbit-default",
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        None,
    )
    .expect("historical debrief");
    assert_eq!(report.executed_fill_count, 3);
    assert_eq!(report.late_received_fill_count, 1);
    assert_eq!(
        report.intraday_realized_pnl_krw.expect("realized").get(),
        Decimal::new(475, 1)
    );
    assert_eq!(
        report.intraday_net_pnl_krw.expect("net PnL").get(),
        Decimal::new(865, 1)
    );
    assert_eq!(
        report.intraday_fees_krw.expect("fees").get(),
        Decimal::new(35, 1)
    );
    assert_eq!(
        report
            .account_equity_change_krw
            .expect("equity change")
            .get(),
        Decimal::new(865, 1)
    );
    assert_eq!(report.balance_reconciled, Some(true));
    assert_eq!(
        report.completeness,
        AutomationDailyDebriefCompleteness::CompleteWithTrades
    );

    let mut receipt = AlexandriaDebriefReceipt {
        mode: AutomationSessionMode::Mock,
        account_identity: "mock:upbit-default".into(),
        kst_date: day.into(),
        logical_key: alexandria_daily_debrief_logical_key("mock:upbit-default", day)
            .expect("logical key"),
        source_digest: report.source_digest.clone(),
        source_digest_version: None,
        session_digests: Vec::new(),
        supersedes_source_digest: None,
        note_id: "alexandria-note-1".into(),
        note_content_hash: ContentHash::of_bytes(b"stored daily note"),
        canonical_identity_resolved: Some(true),
        source_readable: Some(true),
        indexed: Some(true),
        duplicate_safe: Some(true),
        vector_indexed: None,
        graph_linked: None,
        temporal_linked: None,
        provider_verified_at_utc: Some(time("2026-01-01T17:00:00Z")),
        observed_at_utc: as_of,
    };
    let with_receipt = project_automation_debrief(
        &snapshot,
        "mock:upbit-default",
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        Some(&receipt),
    )
    .expect("matching receipt");
    assert_eq!(with_receipt.alexandria_receipt, Some(receipt.clone()));

    let later_readback = project_automation_debrief(
        &snapshot,
        "mock:upbit-default",
        day,
        time("2026-01-01T21:00:00Z"),
        Some(&opening),
        Some(&closing),
        None,
    )
    .expect("repeat readback");
    assert_eq!(later_readback.source_digest, report.source_digest);

    receipt.source_digest = ContentHash::of_bytes(b"different daily facts");
    let mismatched = project_automation_debrief(
        &snapshot,
        "mock:upbit-default",
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        Some(&receipt),
    )
    .expect("stale receipt remains partial evidence");
    assert!(mismatched.alexandria_receipt.is_none());
    assert!(mismatched.unavailable_reasons.contains(
        &backcraft_contracts::AutomationDailyDebriefUnavailableReason::NoMatchingAlexandriaReceipt
    ));
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "builds one deterministic flat round-trip session fixture with exact hand-computed PnL and fees"
)]
fn round_trip_session_snapshot(
    session_seed: &str,
    market_code: &str,
    mode: AutomationSessionMode,
    buy_price: i64,
    sell_price: i64,
    qty: i64,
    buy_fee: i64,
    sell_fee: i64,
    base_receipt_seq: u64,
) -> AutomationReviewSnapshot {
    let mut snapshot = fixture();
    let session_id = AutomationSessionId::new(session_seed).expect("session id");
    let market = MarketId::parse_upbit(market_code).expect("market");
    snapshot.session.session_id = session_id.clone();
    snapshot.session.mode = mode;
    snapshot.session.market = market.clone();
    if let Some(opening) = snapshot.opening_inventory.as_mut() {
        opening.source_mode = mode;
    }

    let buy_funds = buy_price * qty;
    let sell_funds = sell_price * qty;
    snapshot.candles.clear();
    snapshot.decisions.clear();
    snapshot.orders.clear();
    snapshot.fills.clear();
    snapshot.fee_accruals.clear();
    snapshot.events.clear();

    for (hour, price_val, action) in [
        (
            1_u32,
            buy_price,
            backcraft_contracts::AutomationReviewAction::Buy,
        ),
        (
            2_u32,
            sell_price,
            backcraft_contracts::AutomationReviewAction::Sell,
        ),
        (
            3_u32,
            sell_price,
            backcraft_contracts::AutomationReviewAction::Hold,
        ),
    ] {
        let open_at = time(&format!("2026-01-01T{:02}:00:00Z", hour - 1));
        let close_at = time(&format!("2026-01-01T{hour:02}:00:00Z"));
        let price = PriceKrw::new(Decimal::from(price_val)).expect("price");
        let candle = CandleRecord {
            market: market_code.into(),
            interval: snapshot.session.decision_interval,
            open_time_utc: open_at,
            close_time_utc: close_at,
            open: price,
            high: price,
            low: price,
            close: price,
            volume: AssetQuantity::new(Decimal::from(qty)).expect("volume"),
            quote_turnover: QuoteAmount::new(Decimal::from(price_val * qty)).expect("turnover"),
            completed: true,
        };
        let digest = observation_digest(&candle).expect("candle digest");
        let observation = backcraft_contracts::CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        };
        snapshot.candles.push(observation.clone());
        let evaluation = serde_json::json!({
            "decision_time_utc": close_at,
            "policy_ref": snapshot.session.policy_ref,
            "reasons": ["POLICY_RULE_MATCHED"],
            "indicators": { "close": price_val.to_string() },
            "policy_trace": { "matched_rule_id": "entry", "state_before": [], "state_after": [] }
        });
        let intent_id = backcraft_contracts::AutomationIntentId::from_seed(&format!(
            "{session_seed}-intent-{hour}"
        ));
        snapshot
            .decisions
            .push(backcraft_contracts::AutomationDecisionRecord {
                session_id: session_id.clone(),
                intent_id,
                observation_id: observation.id.clone(),
                decision_time_utc: close_at,
                recorded_at_utc: close_at,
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

    for (index, (hour, side, price_val, funds_val, fee_val)) in [
        (1_u32, AutomationSide::Bid, buy_price, buy_funds, buy_fee),
        (2_u32, AutomationSide::Ask, sell_price, sell_funds, sell_fee),
    ]
    .into_iter()
    .enumerate()
    {
        let intent_id = snapshot.decisions[(hour - 1) as usize].intent_id.clone();
        let client_id = AutomationOrderIdentifier::from_intent(&intent_id);
        let created_at = time(&format!("2026-01-01T{hour:02}:00:00Z"));
        let updated_at = time(&format!("2026-01-01T{hour:02}:01:00Z"));
        let order = AutomationOrderView {
            client_identifier: client_id.clone(),
            intent_id,
            market: market.clone(),
            side,
            state: AutomationOrderState::Filled,
            venue_order_uuid: Some(format!("{session_seed}-order-{hour}")),
            requested_notional_krw: QuoteAmount::new(Decimal::from(funds_val)).expect("funds"),
            reserved_fee_krw: QuoteAmount::new(Decimal::from(fee_val)).expect("fee"),
            executed_volume: AssetQuantity::new(Decimal::from(qty)).expect("qty"),
            paid_fee_krw: QuoteAmount::new(Decimal::from(fee_val)).expect("fee"),
            locked_quote_krw: None,
            locked_base: None,
            trade_count: 1,
            created_at_utc: created_at,
            updated_at_utc: updated_at,
        };
        snapshot.orders.push(AutomationReviewOrder {
            order,
            decision_mark_krw: PriceKrw::new(Decimal::from(price_val)).expect("decision mark"),
            venue_created_at_utc: Some(created_at),
        });
        snapshot.fee_accruals.push(AutomationReviewFee {
            client_identifier: client_id.clone(),
            sequence: 1,
            delta_paid_fee_krw: QuoteAmount::new(Decimal::from(fee_val)).expect("fee"),
            cumulative_paid_fee_krw: QuoteAmount::new(Decimal::from(fee_val)).expect("fee"),
            observed_at_utc: updated_at,
        });
        let trade_uuid = format!("{session_seed}-fill-{hour}");
        snapshot.fills.push(AutomationReviewFill {
            fill: AutomationFillView {
                trade_uuid: trade_uuid.clone(),
                client_identifier: client_id,
                market: market.clone(),
                side,
                price_krw: PriceKrw::new(Decimal::from(price_val)).expect("fill price"),
                volume: AssetQuantity::new(Decimal::from(qty)).expect("fill qty"),
                funds_krw: QuoteAmount::new(Decimal::from(funds_val)).expect("fill funds"),
                observed_at_utc: updated_at,
            },
            stored_trade_time_utc: updated_at,
            recorded_at_utc: updated_at,
            source_digest: ContentHash::of_bytes(trade_uuid.as_bytes()),
            receipt_sequence: Some(base_receipt_seq + index as u64),
            receipt_order_inferred: false,
        });
    }
    snapshot
}

fn live_equity(
    account_identity: &str,
    sequence: u64,
    observed_at_utc: UtcTimestamp,
    assets: Vec<DebriefEquityAssetEvidence>,
    total: &str,
) -> DebriefEquityObservation {
    DebriefEquityObservation {
        account_identity: account_identity.into(),
        mode: AutomationSessionMode::Live,
        snapshot_sequence: sequence,
        observed_at_utc,
        recorded_at_utc: observed_at_utc,
        balances_digest: ContentHash::of_value(&assets).expect("balance digest"),
        equity_krw: Some(amount(total)),
        unavailable_reason: None,
        assets,
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies exact Stage C 07 3-session + external flow fixture, non-tautological residual drift, and independent non-strategy coin valuation"
)]
fn account_daily_settlement_decomposes_three_sessions_external_flows_and_catches_drift() {
    let account = format!("live:upbit:{}", "a".repeat(64));
    let day = "2026-01-01";
    let (day_start, day_end) =
        crate::reporting::metrics::kst_day_utc_bounds(day).expect("KST bounds");
    let as_of = time("2026-01-01T16:00:00Z");

    // Exact plan fixture:
    // - KRW-BTC: buy 1 @ 100,000 (+500 fee) -> sell 1 @ 131,000 (+500 fee) => net +30,000 KRW
    // - KRW-ETH: buy 1 @ 50,000 (+250 fee)  -> sell 1 @ 40,500 (+250 fee)  => net -10,000 KRW
    // - KRW-XRP: buy 100 @ 1,000 (+500 fee) -> sell 100 @ 1,210 (+500 fee) => net +20,000 KRW
    // Total strategy net PnL = +40,000 KRW; total fees = 2,500 KRW.
    // Acknowledged external KRW deposit = +100,000 KRW; other non-strategy changes = 0 KRW.
    // Account equity change = +140,000 KRW => reconciliation residual = 0 KRW.
    let btc = round_trip_session_snapshot(
        "sess-btc",
        "KRW-BTC",
        AutomationSessionMode::Live,
        100_000,
        131_000,
        1,
        500,
        500,
        1,
    );
    let eth = round_trip_session_snapshot(
        "sess-eth",
        "KRW-ETH",
        AutomationSessionMode::Live,
        50_000,
        40_500,
        1,
        250,
        250,
        10,
    );
    let xrp = round_trip_session_snapshot(
        "sess-xrp",
        "KRW-XRP",
        AutomationSessionMode::Live,
        1_000,
        1_210,
        100,
        500,
        500,
        20,
    );
    let opening = live_equity(
        &account,
        1,
        day_start,
        vec![
            quote_asset("1000000"),
            zero_asset("BTC"),
            zero_asset("ETH"),
            zero_asset("XRP"),
        ],
        "1000000",
    );
    let closing = live_equity(
        &account,
        2,
        day_end,
        vec![
            quote_asset("1140000"),
            zero_asset("BTC"),
            zero_asset("ETH"),
            zero_asset("XRP"),
        ],
        "1140000",
    );
    let deposit_100k = AccountExternalFlowEvidence {
        krw_flow_krw: SignedAmount::new(Decimal::from(100_000)).expect("deposit"),
        asset_flows: Vec::new(),
        net_external_flows_krw: SignedAmount::new(Decimal::from(100_000)).expect("net flow"),
        acknowledgement_count: 1,
    };
    let sessions = [
        AccountDailySettlementSessionInput::Full(&xrp),
        AccountDailySettlementSessionInput::Full(&btc),
        AccountDailySettlementSessionInput::Full(&eth),
    ];

    let settlement = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: &account,
        mode: AutomationSessionMode::Live,
        kst_date: day,
        observed_at_utc: as_of,
        opening_equity: Some(&opening),
        observed_equity: Some(&closing),
        external_flows: Some(&deposit_100k),
        sessions: &sessions,
        alexandria_receipt: None,
    })
    .expect("composite settlement");

    assert_eq!(
        settlement.completeness,
        AutomationDailyDebriefCompleteness::CompleteWithTrades
    );
    assert_eq!(
        settlement
            .strategy_net_pnl_total_krw
            .expect("strategy total")
            .get(),
        Decimal::from(40_000)
    );
    assert_eq!(
        settlement
            .strategy_realized_pnl_total_krw
            .expect("realized total")
            .get(),
        Decimal::from(40_000)
    );
    assert_eq!(
        settlement
            .strategy_fees_total_krw
            .expect("fees total")
            .get(),
        Decimal::from(2_500)
    );
    assert_eq!(
        settlement
            .net_external_flows_krw
            .expect("external flows")
            .get(),
        Decimal::from(100_000)
    );
    assert_eq!(
        settlement
            .non_strategy_valuation_delta_krw
            .expect("non-strategy delta")
            .get(),
        Decimal::ZERO
    );
    assert_eq!(
        settlement
            .account_equity_change_krw
            .expect("equity change")
            .get(),
        Decimal::from(140_000)
    );
    assert_eq!(
        settlement
            .reconciliation_residual_krw
            .expect("residual")
            .get(),
        Decimal::ZERO
    );
    assert_eq!(settlement.balance_reconciled, Some(true));
    assert_eq!(settlement.executed_fill_count, 6);

    // Per-session items are canonically sorted and carry ONLY their own PnL — never whole-account PnL.
    assert_eq!(settlement.sessions.len(), 3);
    assert_eq!(settlement.sessions[0].session_id.as_str(), "sess-btc");
    assert_eq!(
        settlement.sessions[0]
            .intraday_net_pnl_krw
            .expect("btc")
            .get(),
        Decimal::from(30_000)
    );
    assert_eq!(settlement.sessions[1].session_id.as_str(), "sess-eth");
    assert_eq!(
        settlement.sessions[1]
            .intraday_net_pnl_krw
            .expect("eth")
            .get(),
        Decimal::from(-10_000)
    );
    assert_eq!(settlement.sessions[2].session_id.as_str(), "sess-xrp");
    assert_eq!(
        settlement.sessions[2]
            .intraday_net_pnl_krw
            .expect("xrp")
            .get(),
        Decimal::from(20_000)
    );

    // Negative non-tautology proof: inject unexplained +5,000 KRW drift at close -> residual == +5,000 (NOT 0!).
    let drifted_closing = live_equity(
        &account,
        2,
        day_end,
        vec![
            quote_asset("1145000"),
            zero_asset("BTC"),
            zero_asset("ETH"),
            zero_asset("XRP"),
        ],
        "1145000",
    );
    let drifted = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: &account,
        mode: AutomationSessionMode::Live,
        kst_date: day,
        observed_at_utc: as_of,
        opening_equity: Some(&opening),
        observed_equity: Some(&drifted_closing),
        external_flows: Some(&deposit_100k),
        sessions: &sessions,
        alexandria_receipt: None,
    })
    .expect("drifted settlement");
    assert_eq!(
        drifted
            .account_equity_change_krw
            .expect("equity change")
            .get(),
        Decimal::from(145_000)
    );
    assert_eq!(
        drifted
            .non_strategy_valuation_delta_krw
            .expect("non-strategy")
            .get(),
        Decimal::ZERO
    );
    assert_eq!(
        drifted.reconciliation_residual_krw.expect("residual").get(),
        Decimal::from(5_000)
    );
    assert_eq!(drifted.balance_reconciled, Some(false));

    // Independent non-strategy coin valuation + external coin flow + unacknowledged manual coin sale proof:
    // User starts with 2 SOL @ 100,000 (200,000 KRW), acknowledges +1 SOL inflow @ 110,000 (110,000 KRW),
    // closing SOL mark = 120,000 => non_strategy_valuation_delta = (2+1)*120,000 - 2*100,000 - 110,000 = +50,000.
    let sol_open_id = ObservationId::from_seed("sol-open-mark");
    let sol_open_digest = ContentHash::of_bytes(b"sol-open-mark");
    let sol_close_id = ObservationId::from_seed("sol-close-mark");
    let sol_close_digest = ContentHash::of_bytes(b"sol-close-mark");
    let opening_with_sol = live_equity(
        &account,
        1,
        day_start,
        vec![
            quote_asset("1000000"),
            marked_asset("SOL", "2", 100_000, day_start, sol_open_id, sol_open_digest),
        ],
        "1200000",
    );
    // Clean close: KRW 1,140,000 + 3 SOL @ 120,000 (360,000) = 1,500,000 => change +300,000
    // = strategy (+40,000) + flows (+100,000 KRW + 110,000 SOL = +210,000) + non_strategy (+50,000) => residual 0.
    let closing_with_sol_clean = live_equity(
        &account,
        2,
        day_end,
        vec![
            quote_asset("1140000"),
            marked_asset(
                "SOL",
                "3",
                120_000,
                day_end,
                sol_close_id.clone(),
                sol_close_digest.clone(),
            ),
        ],
        "1500000",
    );
    let combined_flows = AccountExternalFlowEvidence {
        krw_flow_krw: SignedAmount::new(Decimal::from(100_000)).expect("krw"),
        asset_flows: vec![AccountExternalAssetFlow {
            currency: "SOL".into(),
            quantity: SignedAmount::new(Decimal::ONE).expect("sol qty"),
            value_krw: SignedAmount::new(Decimal::from(110_000)).expect("sol val"),
        }],
        net_external_flows_krw: SignedAmount::new(Decimal::from(210_000)).expect("total flows"),
        acknowledgement_count: 2,
    };
    let clean_sol = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: &account,
        mode: AutomationSessionMode::Live,
        kst_date: day,
        observed_at_utc: as_of,
        opening_equity: Some(&opening_with_sol),
        observed_equity: Some(&closing_with_sol_clean),
        external_flows: Some(&combined_flows),
        sessions: &sessions,
        alexandria_receipt: None,
    })
    .expect("clean SOL settlement");
    assert_eq!(
        clean_sol
            .non_strategy_valuation_delta_krw
            .expect("sol delta")
            .get(),
        Decimal::from(50_000)
    );
    assert_eq!(
        clean_sol
            .reconciliation_residual_krw
            .expect("sol residual")
            .get(),
        Decimal::ZERO
    );

    // Unacknowledged manual sale of 0.5 SOL at 110,000 KRW (instead of holding to 120,000 close):
    // closing has 2.5 SOL @ 120,000 (300,000) + 1,195,000 KRW = 1,495,000 (-5,000 vs clean close).
    // non_strategy_valuation_delta must STILL be +50,000 (never reading closing Q_acct(SOL) = 2.5!),
    // exposing exact -5,000 KRW residual!
    let closing_manual_sale = live_equity(
        &account,
        2,
        day_end,
        vec![
            quote_asset("1195000"),
            marked_asset(
                "SOL",
                "2.5",
                120_000,
                day_end,
                sol_close_id,
                sol_close_digest,
            ),
        ],
        "1495000",
    );
    let manual_drift = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: &account,
        mode: AutomationSessionMode::Live,
        kst_date: day,
        observed_at_utc: as_of,
        opening_equity: Some(&opening_with_sol),
        observed_equity: Some(&closing_manual_sale),
        external_flows: Some(&combined_flows),
        sessions: &sessions,
        alexandria_receipt: None,
    })
    .expect("manual sale drift settlement");
    assert_eq!(
        manual_drift
            .non_strategy_valuation_delta_krw
            .expect("independent non-strategy delta")
            .get(),
        Decimal::from(50_000)
    );
    assert_eq!(
        manual_drift
            .reconciliation_residual_krw
            .expect("drift residual")
            .get(),
        Decimal::from(-5_000)
    );
    assert_eq!(manual_drift.balance_reconciled, Some(false));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "verifies multi-session non-masking, pre-v31 digest boundary detection, partial cutoff, and late-fill amendment lifecycle"
)]
fn settlement_enforces_multisession_non_masking_pre_v31_boundary_and_late_fill_amendment() {
    let account = "mock:upbit-default";
    let day = "2026-01-01";
    let (day_start, day_end) =
        crate::reporting::metrics::kst_day_utc_bounds(day).expect("KST bounds");
    let as_of = time("2026-01-01T16:00:00Z");

    let mut btc = round_trip_session_snapshot(
        "sess-btc",
        "KRW-BTC",
        AutomationSessionMode::Mock,
        100_000,
        131_000,
        1,
        500,
        500,
        1,
    );
    let eth = round_trip_session_snapshot(
        "sess-eth",
        "KRW-ETH",
        AutomationSessionMode::Mock,
        50_000,
        40_500,
        1,
        250,
        250,
        10,
    );
    let opening = equity(1, day_start, vec![quote_asset("1000000")], "1000000");
    let closing = equity(2, day_end, vec![quote_asset("1020000")], "1020000");
    let sessions = [
        AccountDailySettlementSessionInput::Full(&btc),
        AccountDailySettlementSessionInput::Full(&eth),
    ];

    // 1. Missing exact midnight observation -> PartialCutoff, never substituting current balance.
    let non_midnight_close = equity(
        2,
        time("2026-01-01T15:30:00Z"),
        vec![quote_asset("1020000")],
        "1020000",
    );
    let partial = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: account,
        mode: AutomationSessionMode::Mock,
        kst_date: day,
        observed_at_utc: as_of,
        opening_equity: Some(&opening),
        observed_equity: Some(&non_midnight_close),
        external_flows: None,
        sessions: &sessions,
        alexandria_receipt: None,
    })
    .expect("partial cutoff");
    assert_eq!(
        partial.completeness,
        AutomationDailyDebriefCompleteness::PartialCutoff
    );
    assert!(partial.account_equity_change_krw.is_none());
    assert!(partial.reconciliation_residual_krw.is_none());
    assert!(
        partial
            .unavailable_reasons
            .contains(&Unavailable::OpeningEquityObservationNotAtKstBoundary)
    );

    // 2. Full composite settlement and receipt matching vs non-masking.
    let base = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: account,
        mode: AutomationSessionMode::Mock,
        kst_date: day,
        observed_at_utc: as_of,
        opening_equity: Some(&opening),
        observed_equity: Some(&closing),
        external_flows: None,
        sessions: &sessions,
        alexandria_receipt: None,
    })
    .expect("base composite settlement");
    let logical_key = alexandria_daily_debrief_logical_key(account, day).expect("logical key");
    let full_session_digests: Vec<AlexandriaSessionDigest> = base
        .sessions
        .iter()
        .map(|item| AlexandriaSessionDigest {
            session_id: item.session_id.clone(),
            source_digest: item.source_digest.clone(),
            source_digest_version: Some(item.source_digest_version),
        })
        .collect();

    // Receipt covering ONLY BTC must NOT verify ETH, composite settlement, or BTC in a 2-session account!
    let btc_only_receipt = AlexandriaDebriefReceipt {
        mode: AutomationSessionMode::Mock,
        account_identity: account.into(),
        kst_date: day.into(),
        logical_key: logical_key.clone(),
        source_digest: base.sessions[0].source_digest.clone(),
        source_digest_version: Some(DebriefSourceDigestVersion::V31ReceiptSequence),
        session_digests: vec![full_session_digests[0].clone()],
        supersedes_source_digest: None,
        note_id: "alex-note-20260101".into(),
        note_content_hash: ContentHash::of_bytes(b"btc only"),
        canonical_identity_resolved: Some(true),
        source_readable: Some(true),
        indexed: Some(true),
        duplicate_safe: Some(true),
        vector_indexed: None,
        graph_linked: None,
        temporal_linked: None,
        provider_verified_at_utc: Some(as_of),
        observed_at_utc: as_of,
    };
    let partial_settlement = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: account,
        mode: AutomationSessionMode::Mock,
        kst_date: day,
        observed_at_utc: as_of,
        opening_equity: Some(&opening),
        observed_equity: Some(&closing),
        external_flows: None,
        sessions: &sessions,
        alexandria_receipt: Some(&btc_only_receipt),
    })
    .expect("partial receipt check");
    assert!(partial_settlement.alexandria_receipt.is_none());
    assert!(
        partial_settlement
            .unavailable_reasons
            .contains(&Unavailable::AlexandriaReceiptPartialSessionCoverage)
    );

    let ctx = AccountReceiptMatchContext {
        account_settlement_digest: &base.source_digest,
        account_session_digests: &full_session_digests,
    };
    let btc_debrief_partial = project_automation_debrief_with_context(
        &btc,
        account,
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        Some(&btc_only_receipt),
        Some(ctx),
    )
    .expect("btc debrief with partial receipt");
    assert!(btc_debrief_partial.alexandria_receipt.is_none());
    assert!(
        btc_debrief_partial
            .unavailable_reasons
            .contains(&Unavailable::AlexandriaReceiptPartialSessionCoverage)
    );
    let eth_debrief_partial = project_automation_debrief_with_context(
        &eth,
        account,
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        Some(&btc_only_receipt),
        Some(ctx),
    )
    .expect("eth debrief with partial receipt");
    assert!(eth_debrief_partial.alexandria_receipt.is_none());
    assert!(
        eth_debrief_partial
            .unavailable_reasons
            .contains(&Unavailable::AlexandriaReceiptPartialSessionCoverage)
    );

    // Full composite receipt verifies settlement AND every covered session debrief!
    let full_receipt = AlexandriaDebriefReceipt {
        source_digest: base.source_digest.clone(),
        source_digest_version: Some(DebriefSourceDigestVersion::AccountCompositeV1),
        session_digests: full_session_digests.clone(),
        note_content_hash: ContentHash::of_bytes(b"full composite note"),
        ..btc_only_receipt.clone()
    };
    let verified = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: account,
        mode: AutomationSessionMode::Mock,
        kst_date: day,
        observed_at_utc: as_of,
        opening_equity: Some(&opening),
        observed_equity: Some(&closing),
        external_flows: None,
        sessions: &sessions,
        alexandria_receipt: Some(&full_receipt),
    })
    .expect("verified composite settlement");
    assert_eq!(verified.alexandria_receipt, Some(full_receipt.clone()));
    assert!(!verified.amendment_required);

    let eth_verified = project_automation_debrief_with_context(
        &eth,
        account,
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        Some(&full_receipt),
        Some(ctx),
    )
    .expect("eth debrief verified by composite receipt");
    assert_eq!(eth_verified.alexandria_receipt, Some(full_receipt.clone()));

    // 3. Migration 0031 pre-v31 digest boundary detection (fail closed with explicit reason).
    let mut pre_v31_btc = btc.clone();
    for fill in &mut pre_v31_btc.fills {
        fill.receipt_sequence = None;
        fill.receipt_order_inferred = false;
    }
    let pre_v31_debrief = project_automation_debrief(
        &pre_v31_btc,
        account,
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        None,
    )
    .expect("pre-v31 digest projection");
    assert_eq!(
        pre_v31_debrief.source_digest_version,
        Some(DebriefSourceDigestVersion::PreV31FillOrder)
    );
    assert_ne!(
        pre_v31_debrief.source_digest,
        base.sessions[0].source_digest
    );
    let legacy_receipt = AlexandriaDebriefReceipt {
        source_digest: pre_v31_debrief.source_digest,
        source_digest_version: None,
        session_digests: Vec::new(),
        supersedes_source_digest: None,
        ..full_receipt.clone()
    };
    let post_v31_checked = project_automation_debrief(
        &btc,
        account,
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        Some(&legacy_receipt),
    )
    .expect("post-v31 boundary check");
    assert!(post_v31_checked.alexandria_receipt.is_none());
    assert!(
        post_v31_checked
            .unavailable_reasons
            .contains(&Unavailable::AlexandriaReceiptPreV31DigestBoundary)
    );

    // 4. Late-fill amendment (`정정본`) on original trade KST date:
    // Simulate a late fill recorded at 18:00Z (after full_receipt at 16:00Z) whose trade time is in 2026-01-01.
    btc.fills[1].recorded_at_utc = time("2026-01-01T18:00:00Z");
    let amended_sessions = [
        AccountDailySettlementSessionInput::Full(&btc),
        AccountDailySettlementSessionInput::Full(&eth),
    ];
    let after_late_fill = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: account,
        mode: AutomationSessionMode::Mock,
        kst_date: day,
        observed_at_utc: time("2026-01-01T18:30:00Z"),
        opening_equity: Some(&opening),
        observed_equity: Some(&closing),
        external_flows: None,
        sessions: &amended_sessions,
        alexandria_receipt: Some(&full_receipt),
    })
    .expect("late-fill settlement");
    assert_eq!(after_late_fill.late_received_fill_count, 1);
    assert!(after_late_fill.alexandria_receipt.is_none());
    assert!(after_late_fill.amendment_required);
    assert_eq!(
        after_late_fill.prior_verified_source_digest,
        Some(full_receipt.source_digest.clone())
    );
    assert_eq!(
        after_late_fill.superseded_alexandria_receipt,
        Some(full_receipt.clone())
    );

    let amended_receipt = AlexandriaDebriefReceipt {
        source_digest: after_late_fill.source_digest.clone(),
        source_digest_version: Some(DebriefSourceDigestVersion::AccountCompositeV1),
        session_digests: after_late_fill
            .sessions
            .iter()
            .map(|item| AlexandriaSessionDigest {
                session_id: item.session_id.clone(),
                source_digest: item.source_digest.clone(),
                source_digest_version: Some(item.source_digest_version),
            })
            .collect(),
        supersedes_source_digest: Some(full_receipt.source_digest),
        note_content_hash: ContentHash::of_bytes(b"amended note"),
        provider_verified_at_utc: Some(time("2026-01-01T18:25:00Z")),
        observed_at_utc: time("2026-01-01T18:30:00Z"),
        ..full_receipt
    };
    let resolved_amendment = project_account_daily_settlement(&AccountDailySettlementInput {
        account_identity: account,
        mode: AutomationSessionMode::Mock,
        kst_date: day,
        observed_at_utc: time("2026-01-01T18:30:00Z"),
        opening_equity: Some(&opening),
        observed_equity: Some(&closing),
        external_flows: None,
        sessions: &amended_sessions,
        alexandria_receipt: Some(&amended_receipt),
    })
    .expect("amended settlement verified");
    assert_eq!(resolved_amendment.alexandria_receipt, Some(amended_receipt));
    assert!(!resolved_amendment.amendment_required);
}
