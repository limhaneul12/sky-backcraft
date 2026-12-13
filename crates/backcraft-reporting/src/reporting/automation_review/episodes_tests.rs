use super::*;
use backcraft_contracts::AutomationReviewAction::{Buy, Hold, Sell};
use backcraft_contracts::AutomationSide::{Ask, Bid};
use backcraft_contracts::*;
use rust_decimal::Decimal;
use serde_json::json;
use std::collections::BTreeMap;
use std::str::FromStr;

fn dec(value: &str) -> Decimal {
    Decimal::from_str(value).expect("valid fixture decimal")
}

fn ts(hour: u32, minute: u32, second: u32) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(&format!("2026-01-01T{hour:02}:{minute:02}:{second:02}Z"))
        .expect("valid fixture timestamp")
}

fn opening_balances_digest() -> ContentHash {
    let balances: Vec<backcraft_contracts::venue::VenueAccountBalance> = serde_json::from_value(
        json!([
            {"currency":"KRW","balance":"5000000","locked":"0","avg_buy_price":"0","avg_buy_price_modified":false,"unit_currency":"KRW"},
            {"currency":"BTC","balance":"0","locked":"0","avg_buy_price":"0","avg_buy_price_modified":false,"unit_currency":"KRW"}
        ]),
    )
    .expect("typed opening balances");
    ContentHash::of_value(&balances).expect("opening balances digest")
}

#[derive(Clone, Copy)]
struct CandleSpec<'a> {
    open_hour: u32,
    ohlc: [&'a str; 4],
    action: AutomationReviewAction,
    reason: &'a str,
}

fn bar<'a>(
    open_hour: u32,
    ohlc: [&'a str; 4],
    action: AutomationReviewAction,
    reason: &'a str,
) -> CandleSpec<'a> {
    CandleSpec {
        open_hour,
        ohlc,
        action,
        reason,
    }
}

struct OrderSpec<'a> {
    hour: u32,
    side: AutomationSide,
    mark: &'a str,
    fee: &'a str,
    price: &'a str,
    vol: &'a str,
    funds: &'a str,
    at: UtcTimestamp,
}

#[expect(
    clippy::too_many_arguments,
    reason = "compact test fixture builder keeps hand-computed trade fixtures readable and under line limits"
)]
fn ord<'a>(
    hour: u32,
    side: AutomationSide,
    mark: &'a str,
    fee: &'a str,
    price: &'a str,
    vol: &'a str,
    funds: &'a str,
    at: UtcTimestamp,
) -> OrderSpec<'a> {
    OrderSpec {
        hour,
        side,
        mark,
        fee,
        price,
        vol,
        funds,
        at,
    }
}

fn build_session_and_policy(
    candle_specs: &[CandleSpec<'_>],
) -> (AutomationReviewSession, FrozenPolicyRevision) {
    let (policy_id, family, definition) = builtin_policy_definitions().expect("seeds").remove(0);
    let policy_ref = PolicyRevisionRef {
        policy_id,
        revision_id: PolicyRevisionId::from_seed("episode-review"),
        definition_digest: ContentHash::of_value(&definition).expect("policy digest"),
    };
    let max_hour = candle_specs
        .iter()
        .map(|spec| spec.open_hour + 1)
        .max()
        .unwrap_or(1);
    let session = AutomationReviewSession {
        session_id: AutomationSessionId::from_seed("episode-review"),
        mode: AutomationSessionMode::Mock,
        state: AutomationSessionState::Stopped,
        policy_ref: policy_ref.clone(),
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        decision_interval: CandleInterval::H1,
        risk: serde_json::from_value(json!({
            "max_order_notional_krw": "2000000",
            "max_daily_notional_krw": "10000000",
            "max_asset_exposure_krw": "10000000",
            "max_daily_loss_krw": "1000000",
            "max_open_orders": 5,
            "max_orders_per_interval": 5,
            "max_balance_age_seconds": 60,
            "max_feed_age_seconds": 60
        }))
        .expect("risk policy"),
        created_at_utc: ts(0, 0, 0),
        updated_at_utc: ts(max_hour, 5, 0),
    };
    let frozen_policy = FrozenPolicyRevision {
        reference: policy_ref,
        revision_number: 1,
        parent_revision_id: None,
        family,
        origin: PolicyOrigin::Builtin,
        definition,
    };
    (session, frozen_policy)
}

fn build_candles_and_decisions(
    session: &AutomationReviewSession,
    candle_specs: &[CandleSpec<'_>],
) -> (
    Vec<CandleObservation>,
    Vec<AutomationDecisionRecord>,
    BTreeMap<u32, AutomationIntentId>,
) {
    let mut candles = Vec::new();
    let mut decisions = Vec::new();
    let mut intents = BTreeMap::new();
    for spec in candle_specs {
        let close_hour = spec.open_hour + 1;
        let [o, h, l, c] = spec.ohlc;
        let candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::H1,
            open_time_utc: ts(spec.open_hour, 0, 0),
            close_time_utc: ts(close_hour, 0, 0),
            open: PriceKrw::new(dec(o)).expect("open"),
            high: PriceKrw::new(dec(h)).expect("high"),
            low: PriceKrw::new(dec(l)).expect("low"),
            close: PriceKrw::new(dec(c)).expect("close"),
            volume: AssetQuantity::new(Decimal::from(10)).expect("volume"),
            quote_turnover: QuoteAmount::new(dec(c) * Decimal::from(10)).expect("turnover"),
            completed: true,
        };
        let digest = observation_digest(&candle).expect("candle digest");
        let obs = CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        };
        let intent_id = AutomationIntentId::from_seed(&format!("ep-intent-{close_hour}"));
        let evaluation = json!({
            "decision_time_utc": ts(close_hour, 0, 0),
            "policy_ref": session.policy_ref,
            "reasons": [spec.reason],
            "indicators": {"close": c},
            "policy_trace": {"matched_rule_id": spec.reason, "state_before": [], "state_after": []}
        });
        decisions.push(AutomationDecisionRecord {
            session_id: session.session_id.clone(),
            intent_id: intent_id.clone(),
            observation_id: obs.id.clone(),
            decision_time_utc: ts(close_hour, 0, 0),
            recorded_at_utc: ts(close_hour, 0, 0),
            action: spec.action,
            state: if spec.action == Hold {
                "NO_ACTION"
            } else {
                "ORDER_RECONCILED"
            }
            .into(),
            candle: obs.clone(),
            evaluation_digest: ContentHash::of_value(&evaluation).expect("eval digest"),
            evaluation,
        });
        intents.insert(close_hour, intent_id);
        candles.push(obs);
    }
    (candles, decisions, intents)
}

fn build_orders_and_fills(
    session: &AutomationReviewSession,
    order_specs: &[OrderSpec<'_>],
    intents: &BTreeMap<u32, AutomationIntentId>,
) -> (
    Vec<AutomationReviewOrder>,
    Vec<AutomationReviewFill>,
    Vec<AutomationReviewFee>,
) {
    let mut orders = Vec::new();
    let mut fills = Vec::new();
    let mut fee_accruals = Vec::new();
    for (idx, spec) in order_specs.iter().enumerate() {
        let intent_id = intents.get(&spec.hour).expect("decision").clone();
        let id = AutomationOrderIdentifier::from_intent(&intent_id);
        let paid_fee = dec(spec.fee);
        let created = ts(spec.hour, 0, 0);
        fills.push(AutomationReviewFill {
            fill: AutomationFillView {
                trade_uuid: format!("ep-fill-{idx}"),
                client_identifier: id.clone(),
                market: session.market.clone(),
                side: spec.side,
                price_krw: PriceKrw::new(dec(spec.price)).expect("price"),
                volume: AssetQuantity::new(dec(spec.vol)).expect("vol"),
                funds_krw: QuoteAmount::new(dec(spec.funds)).expect("funds"),
                observed_at_utc: spec.at,
            },
            stored_trade_time_utc: spec.at,
            recorded_at_utc: spec.at,
            source_digest: ContentHash::of_bytes(format!("fill-src-{idx}").as_bytes()),
            receipt_sequence: Some(u64::try_from(idx + 1).expect("seq")),
            receipt_order_inferred: false,
        });
        orders.push(AutomationReviewOrder {
            order: AutomationOrderView {
                client_identifier: id.clone(),
                intent_id,
                market: session.market.clone(),
                side: spec.side,
                state: AutomationOrderState::Filled,
                venue_order_uuid: Some(format!("venue-order-{idx}")),
                requested_notional_krw: QuoteAmount::new(dec(spec.funds)).expect("notional"),
                reserved_fee_krw: QuoteAmount::new(paid_fee).expect("reserved fee"),
                executed_volume: AssetQuantity::new(dec(spec.vol)).expect("exec vol"),
                paid_fee_krw: QuoteAmount::new(paid_fee).expect("paid fee"),
                locked_quote_krw: None,
                locked_base: None,
                trade_count: 1,
                created_at_utc: created,
                updated_at_utc: spec.at.max(created),
            },
            decision_mark_krw: PriceKrw::new(dec(spec.mark)).expect("mark"),
            venue_created_at_utc: Some(created),
        });
        if paid_fee > Decimal::ZERO {
            fee_accruals.push(AutomationReviewFee {
                client_identifier: id,
                sequence: 1,
                delta_paid_fee_krw: QuoteAmount::new(paid_fee).expect("fee delta"),
                cumulative_paid_fee_krw: QuoteAmount::new(paid_fee).expect("fee cum"),
                observed_at_utc: spec.at,
            });
        }
    }
    (orders, fills, fee_accruals)
}

fn build_snapshot(
    candle_specs: &[CandleSpec<'_>],
    order_specs: &[OrderSpec<'_>],
    include_opening_zero: bool,
) -> AutomationReviewSnapshot {
    let (session, frozen_policy) = build_session_and_policy(candle_specs);
    let (candles, decisions, intents) = build_candles_and_decisions(&session, candle_specs);
    let (orders, fills, fee_accruals) = build_orders_and_fills(&session, order_specs, &intents);
    let opening_inventory = include_opening_zero.then_some(()).and_then(|()| {
        orders
            .iter()
            .map(|row| row.order.created_at_utc)
            .min()
            .map(|first_order| AutomationReviewOpeningInventory {
                snapshot_sequence: 1,
                source_mode: AutomationSessionMode::Mock,
                observed_at_utc: UtcTimestamp(first_order.0 - chrono::Duration::seconds(5)),
                base_quantity: AssetQuantity::new(Decimal::ZERO).expect("zero opening"),
                balances_digest: opening_balances_digest(),
            })
    });
    AutomationReviewSnapshot {
        session,
        frozen_policy,
        candles,
        decisions,
        orders,
        fills,
        fee_accruals,
        events: Vec::new(),
        opening_inventory,
        position_releases: Vec::new(),
    }
}

fn acceptance_snapshot() -> AutomationReviewSnapshot {
    let candles = [
        bar(0, ["120000", "135000", "118000", "135000"], Buy, "BREAKOUT"),
        bar(1, ["125000", "130000", "115000", "128000"], Buy, "SCALE_IN"),
        bar(
            2,
            ["150000", "165000", "148000", "160000"],
            Sell,
            "REBALANCE",
        ),
        bar(
            3,
            ["160000", "190000", "155000", "180000"],
            Sell,
            "BAND_EXIT",
        ),
    ];
    let orders = [
        ord(
            1,
            Bid,
            "135000",
            "500",
            "125000",
            "8",
            "1000000",
            ts(1, 0, 0),
        ),
        ord(
            2,
            Bid,
            "260000",
            "250",
            "250000",
            "2",
            "500000",
            ts(2, 0, 0),
        ),
        ord(
            3,
            Ask,
            "160000",
            "400",
            "160000",
            "5",
            "800000",
            ts(3, 0, 0),
        ),
        ord(
            4,
            Ask,
            "160000",
            "450",
            "180000",
            "5",
            "900000",
            ts(4, 0, 0),
        ),
    ];
    build_snapshot(&candles, &orders, true)
}

#[test]
fn acceptance_split_buy_and_split_sell_reconciles_single_episode_exact_pnl_and_single_fee()
-> Result<(), LabError> {
    // Plan §3 06 fixture: split buy 1,000,000 + 500,000; split sell 800,000 + 900,000.
    // Gross = +200,000 KRW; actual fees = 500+250+400+450 = 1,600 (once); Net = +198,400 KRW.
    // Entry diff: 150,000 - 160,000 = -10,000 KRW = -625 bps (100 bps = 0.01); Exit diff: +625 bps.
    // MFE = +250,000 (bar 2), MAE = -80,000 (bar 0) -> MaeBeforeMfe; fee drawdown 450 / 1,699,600.
    let snapshot = acceptance_snapshot();
    let report = build_trade_episodes(&snapshot)?;
    let perf = build_performance(&snapshot)?;

    assert_eq!(
        report.schema_version,
        AUTOMATION_TRADE_EPISODES_SCHEMA_VERSION
    );
    assert!(report.unavailable_reason.is_none());
    assert_eq!(report.episodes.len(), 1);
    let ep = &report.episodes[0];
    assert_eq!(ep.status, AutomationTradeEpisodeStatus::Closed);
    assert_eq!(ep.holding_duration_seconds, Some(10_800));
    assert_eq!(ep.entry_reasons, vec!["BREAKOUT", "SCALE_IN"]);
    assert_eq!(ep.exit_reasons, vec!["REBALANCE", "BAND_EXIT"]);
    assert_eq!(
        ep.average_entry_price_krw.expect("entry").get(),
        dec("150000")
    );
    assert_eq!(
        ep.average_exit_price_krw.expect("exit").get(),
        dec("170000")
    );
    assert_eq!(ep.entry_price_diff_krw.expect("ediff").get(), dec("-10000"));
    assert_eq!(ep.entry_price_diff_bps.expect("ebps").get(), dec("-625"));
    assert_eq!(ep.exit_price_diff_krw.expect("xdiff").get(), dec("10000"));
    assert_eq!(ep.exit_price_diff_bps.expect("xbps").get(), dec("625"));
    assert_eq!(ep.paid_fees_krw.expect("fees").get(), dec("1600"));
    assert_eq!(
        ep.gross_realized_pnl_krw.expect("gross").get(),
        dec("200000")
    );
    assert_eq!(ep.net_realized_pnl_krw.expect("net").get(), dec("198400"));
    assert_eq!(ep.net_realized_pnl_krw, perf.realized_pnl_krw.value);
    assert_eq!(ep.mfe_krw.expect("mfe").get(), dec("250000"));
    assert_eq!(ep.mae_krw.expect("mae").get(), dec("-80000"));
    assert_eq!(
        ep.excursion_sequence,
        AutomationIntrabarExcursionSequence::MaeBeforeMfe
    );

    let s = &report.summary;
    assert_eq!(
        (
            s.closed_episode_count,
            s.winning_episode_count,
            s.losing_episode_count
        ),
        (1, 1, 0)
    );
    assert_eq!(
        s.return_denominator_krw.expect("denom").get(),
        dec("1500750")
    );
    assert_eq!(
        s.period_return_ratio.value.expect("ret").get(),
        dec("198400") / dec("1500750")
    );
    assert_eq!(
        s.max_drawdown_ratio.value.expect("mdd").get(),
        dec("450") / dec("1699600")
    );
    assert_eq!(s.win_rate_ratio.value.expect("wr").get(), Decimal::ONE);
    assert_eq!(
        s.payoff_ratio.unavailable_reason.as_deref(),
        Some("NO_LOSING_EPISODES")
    );
    assert_eq!(s.expectancy_krw.value.expect("exp").get(), dec("198400"));
    assert_eq!(perf.episode_summary.as_ref(), Some(s));
    Ok(())
}

fn multi_episode_snapshot() -> AutomationReviewSnapshot {
    let candles = [
        bar(0, ["100000", "100000", "100000", "100000"], Buy, "E1_BUY"),
        bar(1, ["100000", "120000", "99000", "120000"], Sell, "E1_SELL"),
        bar(2, ["120000", "120000", "100000", "100000"], Buy, "E2_BUY"),
        bar(3, ["100000", "101000", "90000", "90000"], Sell, "E2_SELL"),
        bar(4, ["90000", "100000", "90000", "100000"], Buy, "E3_BUY"),
        bar(
            5,
            ["100000", "120000", "98000", "120000"],
            Sell,
            "E3_PARTIAL",
        ),
        bar(6, ["120000", "121000", "108000", "110000"], Hold, "HOLD"),
    ];
    let orders = [
        ord(
            1,
            Bid,
            "100000",
            "500",
            "100000",
            "10",
            "1000000",
            ts(1, 0, 0),
        ),
        ord(
            2,
            Ask,
            "120000",
            "500",
            "120000",
            "10",
            "1200000",
            ts(2, 0, 0),
        ),
        ord(
            3,
            Bid,
            "100000",
            "500",
            "100000",
            "10",
            "1000000",
            ts(3, 0, 0),
        ),
        ord(4, Ask, "90000", "500", "90000", "10", "900000", ts(4, 0, 0)),
        ord(
            5,
            Bid,
            "100000",
            "500",
            "100000",
            "10",
            "1000000",
            ts(5, 0, 0),
        ),
        ord(
            6,
            Ask,
            "120000",
            "300",
            "120000",
            "5",
            "600000",
            ts(6, 0, 0),
        ),
    ];
    build_snapshot(&candles, &orders, true)
}

#[test]
fn multi_episode_stats_exclude_open_episode_and_conserve_total_realized_pnl() -> Result<(), LabError>
{
    // Ep 1 win +199,000; Ep 2 loss -101,000; Ep 3 Open (partial sell net +99,450, unrealized +49,750).
    // Closed stats exclude Ep 3: win_rate=0.5, payoff=199000/101000, expectancy=49000, mdd=101500/1200000.
    let snapshot = multi_episode_snapshot();
    let report = build_trade_episodes(&snapshot)?;
    let perf = build_performance(&snapshot)?;

    assert_eq!(report.episodes.len(), 3);
    assert_eq!(
        report.episodes[2].status,
        AutomationTradeEpisodeStatus::Open
    );
    assert_eq!(report.episodes[2].remaining_volume.get(), dec("5"));
    assert!(report.episodes[2].net_realized_pnl_krw.is_none());
    assert_eq!(
        report.episodes[2]
            .partial_realized_net_pnl_krw
            .expect("p")
            .get(),
        dec("99450")
    );

    let total_ep_realized: Decimal = report
        .episodes
        .iter()
        .map(|ep| {
            ep.net_realized_pnl_krw
                .or(ep.partial_realized_net_pnl_krw)
                .map_or(Decimal::ZERO, SignedAmount::get)
        })
        .sum();
    assert_eq!(
        total_ep_realized,
        perf.realized_pnl_krw.value.expect("perf").get()
    );

    let s = &report.summary;
    assert_eq!(
        (
            s.closed_episode_count,
            s.winning_episode_count,
            s.losing_episode_count,
            s.open_episode_count
        ),
        (2, 1, 1, 1)
    );
    assert_eq!(s.win_rate_ratio.value.expect("wr").get(), dec("0.5"));
    assert_eq!(
        s.payoff_ratio.value.expect("pf").get(),
        dec("199000") / dec("101000")
    );
    assert_eq!(s.expectancy_krw.value.expect("exp").get(), dec("49000"));
    assert_eq!(
        s.period_return_ratio.value.expect("ret").get(),
        dec("247200") / dec("1000500")
    );
    assert_eq!(
        s.max_drawdown_ratio.value.expect("mdd").get(),
        dec("101500") / dec("1200000")
    );
    Ok(())
}

#[test]
fn external_position_release_is_excluded_from_closed_stats_and_fails_return_closed()
-> Result<(), LabError> {
    let candles = [
        bar(0, ["100000", "100000", "100000", "100000"], Buy, "E1_BUY"),
        bar(1, ["100000", "110000", "99000", "110000"], Sell, "E1_SELL"),
        bar(2, ["110000", "110000", "100000", "100000"], Buy, "E2_BUY"),
        bar(3, ["100000", "105000", "95000", "102000"], Hold, "HOLD"),
    ];
    let orders = [
        ord(1, Bid, "100000", "0", "100000", "1", "100000", ts(1, 0, 0)),
        ord(2, Ask, "110000", "0", "110000", "1", "110000", ts(2, 0, 0)),
        ord(3, Bid, "100000", "0", "100000", "2", "200000", ts(3, 0, 0)),
    ];
    let mut snapshot = build_snapshot(&candles, &orders, true);
    snapshot
        .position_releases
        .push(AutomationReviewPositionRelease {
            request_id: RequestId::new("release-ext-1")?,
            quantity: AssetQuantity::new(dec("2"))?,
            released_at_utc: ts(4, 0, 0),
            reason: "sold outside app".into(),
        });

    let report = build_trade_episodes(&snapshot)?;
    assert_eq!(
        report.episodes[1].status,
        AutomationTradeEpisodeStatus::ExternallyReleased
    );
    assert_eq!(report.episodes[1].released_volume.get(), dec("2"));
    assert!(report.episodes[1].net_realized_pnl_krw.is_none());
    assert_eq!(
        report.episodes[1].excursion_unavailable_reason.as_deref(),
        Some("POSITION_RELEASED_UNPRICED")
    );

    let s = &report.summary;
    assert_eq!(
        (
            s.closed_episode_count,
            s.winning_episode_count,
            s.excluded_external_release_count
        ),
        (1, 1, 1)
    );
    assert_eq!(s.win_rate_ratio.value.expect("wr").get(), Decimal::ONE);
    assert_eq!(s.expectancy_krw.value.expect("exp").get(), dec("10000"));
    assert_eq!(
        s.period_return_ratio.unavailable_reason.as_deref(),
        Some("POSITION_RELEASED_UNPRICED")
    );
    assert_eq!(
        s.max_drawdown_ratio.unavailable_reason.as_deref(),
        Some("POSITION_RELEASED_UNPRICED")
    );
    Ok(())
}

#[test]
fn fails_closed_on_missing_or_nonzero_opening_inventory_uncertain_order_and_unresolved_coverage()
-> Result<(), LabError> {
    let base = super::tests::fixture();

    let mut missing = base.clone();
    missing.opening_inventory = None;
    let r_missing = build_trade_episodes(&missing)?;
    assert!(r_missing.episodes.is_empty());
    assert_eq!(
        r_missing.unavailable_reason.as_deref(),
        Some("OPENING_INVENTORY_UNVERIFIED")
    );

    let mut nonzero = base.clone();
    nonzero
        .opening_inventory
        .as_mut()
        .expect("opening")
        .base_quantity = AssetQuantity::new(Decimal::ONE)?;
    let r_nonzero = build_trade_episodes(&nonzero)?;
    assert!(r_nonzero.episodes.is_empty());
    assert_eq!(
        r_nonzero.unavailable_reason.as_deref(),
        Some("OPENING_INVENTORY_COST_UNKNOWN")
    );

    let mut unresolved = base;
    unresolved.orders[0].order.state = AutomationOrderState::PartiallyFilled;
    let r_unresolved = build_trade_episodes(&unresolved)?;
    assert!(r_unresolved.episodes.is_empty());
    assert_eq!(
        r_unresolved.unavailable_reason.as_deref(),
        Some("UNRECONCILED_ORDER_OR_FILL_COVERAGE")
    );

    let candles = [
        bar(0, ["100", "100", "100", "100"], Buy, "B"),
        bar(1, ["100", "100", "100", "100"], Sell, "S"),
    ];
    let orders = [
        ord(1, Bid, "100", "0", "100", "1", "100", ts(2, 1, 0)),
        ord(2, Ask, "100", "0", "100", "1", "100", ts(2, 1, 0)),
    ];
    let mut uncertain = build_snapshot(&candles, &orders, true);
    for fill in &mut uncertain.fills {
        fill.receipt_order_inferred = true;
    }
    let r_uncertain = build_trade_episodes(&uncertain)?;
    assert!(r_uncertain.episodes.is_empty());
    assert_eq!(
        r_uncertain.unavailable_reason.as_deref(),
        Some("FILL_RECEIPT_ORDER_UNCERTAIN")
    );
    Ok(())
}

#[test]
fn zero_trade_closed_session_reports_verified_empty_journal_with_explicit_reasons()
-> Result<(), LabError> {
    let candles = [
        bar(
            0,
            ["100000", "105000", "99000", "102000"],
            Hold,
            "HOLD_STATE",
        ),
        bar(
            1,
            ["102000", "104000", "101000", "103000"],
            Hold,
            "HOLD_STATE",
        ),
    ];
    let report = build_trade_episodes(&build_snapshot(&candles, &[], false))?;
    assert!(report.unavailable_reason.is_none());
    assert!(report.episodes.is_empty());
    let s = &report.summary;
    assert_eq!((s.total_episode_count, s.closed_episode_count), (0, 0));
    assert_eq!(
        s.win_rate_ratio.unavailable_reason.as_deref(),
        Some("NO_CLOSED_EPISODES")
    );
    assert_eq!(
        s.payoff_ratio.unavailable_reason.as_deref(),
        Some("NO_CLOSED_EPISODES")
    );
    assert_eq!(
        s.expectancy_krw.unavailable_reason.as_deref(),
        Some("NO_CLOSED_EPISODES")
    );
    assert_eq!(
        s.period_return_ratio.unavailable_reason.as_deref(),
        Some("ZERO_DEPLOYED_CAPITAL_NO_TRADES")
    );
    assert_eq!(
        s.max_drawdown_ratio.unavailable_reason.as_deref(),
        Some("ZERO_DEPLOYED_CAPITAL_NO_TRADES")
    );
    Ok(())
}

#[test]
fn excursion_causality_proves_ordering_contained_envelope_and_pit_invariance()
-> Result<(), LabError> {
    let base_candles = [
        bar(0, ["100000", "100000", "100000", "100000"], Buy, "ENTRY"),
        bar(1, ["100000", "120000", "99000", "110000"], Hold, "HOLD"),
        bar(2, ["110000", "112000", "90000", "105000"], Sell, "EXIT"),
    ];
    let clean_orders = [
        ord(
            1,
            Bid,
            "100000",
            "0",
            "100000",
            "10",
            "1000000",
            ts(1, 0, 0),
        ),
        ord(
            3,
            Ask,
            "105000",
            "0",
            "105000",
            "10",
            "1050000",
            ts(3, 0, 0),
        ),
    ];
    let ep_clean =
        &build_trade_episodes(&build_snapshot(&base_candles, &clean_orders, true))?.episodes[0];
    assert_eq!(ep_clean.mfe_krw.expect("mfe").get(), dec("200000"));
    assert_eq!(ep_clean.mfe_bps.expect("mfe bps").get(), dec("2000"));
    assert_eq!(ep_clean.mae_krw.expect("mae").get(), dec("-100000"));
    assert_eq!(ep_clean.mae_bps.expect("mae bps").get(), dec("-1000"));
    assert_eq!(
        ep_clean.excursion_sequence,
        AutomationIntrabarExcursionSequence::MfeBeforeMae
    );

    let mut pit_candles = base_candles.to_vec();
    pit_candles.push(bar(
        3,
        ["105000", "500000", "10000", "200000"],
        Hold,
        "FUTURE",
    ));
    assert_eq!(
        build_trade_episodes(&build_snapshot(&pit_candles, &clean_orders, true))?.episodes[0],
        *ep_clean
    );

    let contained_candles = [
        bar(0, ["100000", "100000", "100000", "100000"], Buy, "ENTRY"),
        bar(1, ["100000", "104000", "98000", "103000"], Hold, "H1"),
        bar(2, ["103000", "120000", "97000", "110000"], Hold, "H2"),
        bar(3, ["110000", "112000", "90000", "105000"], Sell, "EXIT"),
        bar(4, ["105000", "108000", "101000", "106000"], Hold, "H4"),
    ];
    let contained_orders = [
        ord(
            1,
            Bid,
            "100000",
            "0",
            "100000",
            "10",
            "1000000",
            ts(1, 15, 0),
        ),
        ord(
            4,
            Ask,
            "105000",
            "0",
            "105000",
            "10",
            "1050000",
            ts(4, 15, 0),
        ),
    ];
    let ep_contained =
        &build_trade_episodes(&build_snapshot(&contained_candles, &contained_orders, true))?
            .episodes[0];
    assert_eq!(ep_contained.mfe_krw.expect("mfe").get(), dec("200000"));
    assert_eq!(ep_contained.mae_krw.expect("mae").get(), dec("-100000"));
    assert_eq!(
        ep_contained.excursion_sequence,
        AutomationIntrabarExcursionSequence::MfeBeforeMae
    );
    Ok(())
}

#[test]
fn excursion_causality_fails_closed_on_same_candle_intrabar_scale_and_missing_gaps()
-> Result<(), LabError> {
    let clean_orders = [
        ord(
            1,
            Bid,
            "100000",
            "0",
            "100000",
            "10",
            "1000000",
            ts(1, 0, 0),
        ),
        ord(
            3,
            Ask,
            "105000",
            "0",
            "105000",
            "10",
            "1050000",
            ts(3, 0, 0),
        ),
    ];
    let same_bar_extremes = [
        bar(0, ["100000", "100000", "100000", "100000"], Buy, "ENTRY"),
        bar(1, ["100000", "120000", "85000", "105000"], Hold, "HOLD"),
        bar(2, ["105000", "110000", "95000", "105000"], Sell, "EXIT"),
    ];
    let r_same = build_trade_episodes(&build_snapshot(&same_bar_extremes, &clean_orders, true))?;
    assert_eq!(
        r_same.episodes[0].excursion_sequence,
        AutomationIntrabarExcursionSequence::UnknownIntrabarResolution
    );

    let same_bar_orders = [
        ord(
            1,
            Bid,
            "100000",
            "0",
            "100000",
            "10",
            "1000000",
            ts(1, 10, 0),
        ),
        ord(
            2,
            Ask,
            "105000",
            "0",
            "105000",
            "10",
            "1050000",
            ts(1, 50, 0),
        ),
    ];
    let r_intrabar =
        build_trade_episodes(&build_snapshot(&same_bar_extremes, &same_bar_orders, true))?;
    assert_eq!(
        r_intrabar.episodes[0]
            .excursion_unavailable_reason
            .as_deref(),
        Some("INTRABAR_ORDER_AMBIGUOUS")
    );

    let partial_candles = [
        bar(0, ["100000", "100000", "100000", "100000"], Buy, "ENTRY"),
        bar(1, ["100000", "130000", "99000", "105000"], Hold, "HOLD"),
        bar(2, ["105000", "115000", "95000", "105000"], Sell, "EXIT"),
    ];
    let partial_orders = [
        ord(
            1,
            Bid,
            "100000",
            "0",
            "100000",
            "10",
            "1000000",
            ts(1, 15, 0),
        ),
        ord(
            3,
            Ask,
            "105000",
            "0",
            "105000",
            "10",
            "1050000",
            ts(3, 0, 0),
        ),
    ];
    let r_partial = build_trade_episodes(&build_snapshot(&partial_candles, &partial_orders, true))?;
    assert_eq!(
        r_partial.episodes[0]
            .excursion_unavailable_reason
            .as_deref(),
        Some("INTRABAR_ORDER_AMBIGUOUS")
    );
    Ok(())
}

#[test]
fn excursion_causality_fails_closed_on_intrabar_scale_in_and_missing_candle_gaps()
-> Result<(), LabError> {
    let clean_orders = [
        ord(
            1,
            Bid,
            "100000",
            "0",
            "100000",
            "10",
            "1000000",
            ts(1, 0, 0),
        ),
        ord(
            3,
            Ask,
            "105000",
            "0",
            "105000",
            "10",
            "1050000",
            ts(3, 0, 0),
        ),
    ];
    let scale_candles = [
        bar(0, ["100", "100", "100", "100"], Buy, "B1"),
        bar(1, ["100", "120", "95", "110"], Buy, "B2"),
        bar(2, ["110", "122", "105", "120"], Hold, "H"),
        bar(3, ["120", "130", "118", "125"], Sell, "S"),
    ];
    let scale_orders = [
        ord(1, Bid, "100", "0", "100", "1", "100", ts(1, 0, 0)),
        ord(2, Bid, "120", "0", "120", "1", "120", ts(2, 30, 0)),
        ord(4, Ask, "125", "0", "125", "2", "250", ts(4, 0, 0)),
    ];
    let r_scale = build_trade_episodes(&build_snapshot(&scale_candles, &scale_orders, true))?;
    assert_eq!(
        r_scale.episodes[0].excursion_unavailable_reason.as_deref(),
        Some("INTRABAR_ORDER_AMBIGUOUS")
    );

    let gap_candles = [
        bar(0, ["100000", "100000", "100000", "100000"], Buy, "ENTRY"),
        bar(2, ["110000", "115000", "95000", "105000"], Sell, "EXIT"),
    ];
    let r_gap = build_trade_episodes(&build_snapshot(&gap_candles, &clean_orders, true))?;
    assert_eq!(
        r_gap.episodes[0].excursion_unavailable_reason.as_deref(),
        Some("MISSING_HOLDING_CANDLE_COVERAGE")
    );
    assert_eq!(
        r_gap
            .summary
            .max_drawdown_ratio
            .unavailable_reason
            .as_deref(),
        Some("MISSING_HOLDING_CANDLE_COVERAGE")
    );
    Ok(())
}

#[test]
fn tied_same_second_round_trip_uses_receipt_sequence_order_invariantly() -> Result<(), LabError> {
    let candles = [
        bar(0, ["10", "10", "10", "10"], Buy, "B"),
        bar(1, ["10", "10", "10", "10"], Sell, "S"),
        bar(2, ["10", "10", "10", "10"], Hold, "H"),
    ];
    let orders = [
        ord(1, Bid, "10", "0", "10", "500", "5000", ts(2, 1, 0)),
        ord(2, Ask, "10", "0", "10", "500", "5000", ts(2, 1, 0)),
    ];
    let mut snapshot = build_snapshot(&candles, &orders, true);
    snapshot.fills[0].fill.trade_uuid = "ffff-buy".into();
    snapshot.fills[1].fill.trade_uuid = "0000-sell".into();
    let forward = build_trade_episodes(&snapshot)?;
    snapshot.fills.reverse();
    let reversed = build_trade_episodes(&snapshot)?;

    assert_eq!(forward.episodes, reversed.episodes);
    assert_eq!(forward.summary, reversed.summary);
    assert_eq!(forward.episodes[0].holding_duration_seconds, Some(0));
    assert_eq!(
        forward.episodes[0]
            .net_realized_pnl_krw
            .expect("flat")
            .get(),
        Decimal::ZERO
    );
    assert_eq!(
        forward.episodes[0].excursion_unavailable_reason.as_deref(),
        Some("INTRABAR_ORDER_AMBIGUOUS")
    );
    assert_eq!(forward.summary.breakeven_episode_count, 1);
    assert_eq!(
        forward.summary.payoff_ratio.unavailable_reason.as_deref(),
        Some("NO_WINNING_OR_LOSING_EPISODES")
    );
    Ok(())
}
