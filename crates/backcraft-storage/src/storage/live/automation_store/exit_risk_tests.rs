//! Risk limits never refuse an order that can only reduce the position.

use super::tests::{
    baseline_test_risk_policy, bind_test_allocation, completed_market_observation,
    insert_legacy_test_account_day, insert_test_candle, own_test_coins,
    seed_live_automation_session, seed_running_automation_session,
};
use super::*;
use crate::storage::test_support::TempRoot;
use backcraft_engine::automation::AutomationProofRecheck;

const ACCOUNT: &str = "mock:upbit-default";

fn at(hour: u32, second: i64) -> UtcTimestamp {
    let top = UtcTimestamp::parse_rfc3339(&format!("2026-10-14T{hour:02}:00:00Z"))
        .expect("fixture instant");
    UtcTimestamp(top.0 + chrono::Duration::seconds(second))
}

fn rules(observed_at: UtcTimestamp) -> VerifiedMarketRules {
    VerifiedMarketRules {
        market: "KRW-BTC".into(),
        source_mode: AutomationSessionMode::Mock,
        observed_at_utc: observed_at,
        state: "active".into(),
        bid_types: vec!["price".into(), "limit".into()],
        ask_types: vec!["market".into(), "limit".into()],
        bid_fee: Decimal::new(5, 4),
        ask_fee: Decimal::new(5, 4),
        bid_min_total: Decimal::from(5_000),
        ask_min_total: Decimal::from(5_000),
        max_total: Decimal::from(1_000_000_000),
        bid_price_unit: Some(Decimal::ONE),
        ask_price_unit: Some(Decimal::ONE),
    }
}

/// MOCK account with a 10,000,000 KRW legacy day baseline and a 1,000 KRW mark.
struct Desk {
    _root: TempRoot,
    store: Store,
    session_id: backcraft_contracts::AutomationSessionId,
}

impl Desk {
    fn open(label: &str, risk: &AutomationRiskPolicy) -> Result<Self, LabError> {
        let root = TempRoot::new(label);
        let mut store = Store::open(&root.0)?;
        let start = at(0, 0);
        store.automation_seed_mock_venue(start)?;
        let session_id =
            seed_running_automation_session(&mut store, label, "KRW-BTC", ACCOUNT, risk, start)?;
        let balances = store.automation_mock_venue_accounts()?;
        insert_legacy_test_account_day(
            &mut store,
            ACCOUNT,
            "2026-10-14",
            "10000000",
            &balances,
            start,
        )?;
        let mark = completed_market_observation(
            "KRW-BTC",
            "2026-10-13T23:00:00Z",
            "2026-10-14T00:00:00Z",
            Decimal::from(1_000),
        )?;
        insert_test_candle(&mut store, &session_id, &mark)?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,\
                     last_feed_received_at_utc=?1 WHERE session_id=?2",
                params![start.to_rfc3339(), session_id.as_str()],
            )
            .map_err(sql_error)?;
        store.automation_record_account_snapshot(
            ACCOUNT,
            AutomationSessionMode::Mock,
            start,
            start,
            &balances,
        )?;
        Ok(Self {
            _root: root,
            store,
            session_id,
        })
    }

    fn snapshot(&mut self, now: UtcTimestamp) -> Result<(), LabError> {
        let balances = self.store.automation_mock_venue_accounts()?;
        self.store.automation_record_account_snapshot(
            ACCOUNT,
            AutomationSessionMode::Mock,
            now,
            now,
            &balances,
        )
    }

    fn btc_held(&self) -> Result<Decimal, LabError> {
        Ok(self
            .store
            .automation_mock_venue_accounts()?
            .into_iter()
            .find(|row| row.currency == "BTC")
            .map_or(Decimal::ZERO, |row| row.balance))
    }

    /// Record the strategy decision for the H1 bar closing at `hour`.
    fn decide(
        &mut self,
        hour: u32,
        price: i64,
        action: &str,
    ) -> Result<(AutomationIntentId, CandleObservation, serde_json::Value), LabError> {
        self.decide_at(hour, price, action, 1)
    }

    /// As [`Self::decide`], recorded and snapshotted `second` after the close.
    fn decide_at(
        &mut self,
        hour: u32,
        price: i64,
        action: &str,
        second: i64,
    ) -> Result<(AutomationIntentId, CandleObservation, serde_json::Value), LabError> {
        let observation = completed_market_observation(
            "KRW-BTC",
            &at(hour - 1, 0).to_rfc3339(),
            &at(hour, 0).to_rfc3339(),
            Decimal::from(price),
        )?;
        let intent_id =
            AutomationIntentId::from_seed(&format!("{}:{hour}:{action}", self.session_id.as_str()));
        let evaluation = serde_json::json!({
            "decision_time_utc": at(hour, 0),
            "constrained_target_weight": if action == "SELL" { 0.0 } else { 0.01 },
        });
        assert!(self.store.automation_record_decision(
            &self.session_id,
            &observation,
            &format!(r#"{{"cursor":{hour}}}"#),
            &intent_id,
            action,
            &evaluation,
            at(hour, second),
        )?);
        self.snapshot(at(hour, second))?;
        Ok((intent_id, observation, evaluation))
    }

    fn admit(
        &mut self,
        decision: &(AutomationIntentId, CandleObservation, serde_json::Value),
        order: AutomationOrderKind,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderView, LabError> {
        let (intent_id, observation, evaluation) = decision;
        let mark = observation.candle.close;
        let fee = Decimal::new(5, 4);
        let (side, notional, quote_reserve, asset_reserve) = match &order {
            AutomationOrderKind::MarketBuy { budget } => (
                backcraft_contracts::AutomationSide::Bid,
                budget.get(),
                budget.get() + budget.get() * fee,
                Decimal::ZERO,
            ),
            AutomationOrderKind::MarketSell { volume } => (
                backcraft_contracts::AutomationSide::Ask,
                volume.get() * mark.get(),
                Decimal::ZERO,
                volume.get(),
            ),
            AutomationOrderKind::Limit { .. } => unreachable!("strategy orders are market orders"),
        };
        self.store.automation_admit_order(
            AutomationOrderAdmission {
                session_id: self.session_id.clone(),
                intent_id: intent_id.clone(),
                request: AutomationOrderRequest {
                    client_identifier: AutomationOrderIdentifier::from_intent(intent_id),
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    side,
                    order,
                },
                decision_mark: mark,
                decision_time: observation.candle.close_time_utc,
                requested_notional: QuoteAmount::new(notional)?,
                quote_reserve: QuoteAmount::new(quote_reserve)?,
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(asset_reserve)?,
                fee_reserve: QuoteAmount::new(notional * fee)?,
                rules: rules(now),
                evaluation_json: evaluation.clone(),
            },
            now,
        )
    }

    fn buy(
        &mut self,
        decision: &(AutomationIntentId, CandleObservation, serde_json::Value),
        budget: i64,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderView, LabError> {
        self.admit(
            decision,
            AutomationOrderKind::MarketBuy {
                budget: QuoteAmount::new(Decimal::from(budget))?,
            },
            now,
        )
    }

    fn sell(
        &mut self,
        decision: &(AutomationIntentId, CandleObservation, serde_json::Value),
        volume: Decimal,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderView, LabError> {
        self.admit(
            decision,
            AutomationOrderKind::MarketSell {
                volume: AssetQuantity::new(volume)?,
            },
            now,
        )
    }

    /// Claim, send to the durable mock venue, and reconcile the fill.
    fn send(
        &mut self,
        order: &AutomationOrderView,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderView, LabError> {
        let dispatch = self.store.automation_claim_order_for_send(
            &order.client_identifier,
            &rules(now),
            now,
        )?;
        let detail = self.store.automation_mock_submit_order(
            &dispatch.request,
            dispatch.decision_mark,
            now,
        )?;
        let filled = self.store.automation_reconcile_order(&detail, now)?;
        self.snapshot(now)?;
        Ok(filled)
    }

    /// Enter 90,000 KRW at 1,000 KRW on the 01:00 bar: 90 BTC held.
    fn enter(&mut self) -> Result<(), LabError> {
        let entry = self.decide(1, 1_000, "BUY")?;
        let order = self.buy(&entry, 90_000, at(1, 2))?;
        assert_eq!(
            self.send(&order, at(1, 2))?.state,
            AutomationOrderState::Filled
        );
        assert_eq!(self.btc_held()?, Decimal::from(90));
        Ok(())
    }
}

fn risk(adjust: impl FnOnce(&mut AutomationRiskPolicy)) -> Result<AutomationRiskPolicy, LabError> {
    let mut risk = baseline_test_risk_policy()?;
    risk.max_open_orders = 1;
    risk.max_orders_per_interval = 1;
    adjust(&mut risk);
    Ok(risk)
}

fn conflict_mentions(result: &Result<AutomationOrderView, LabError>, text: &str) -> bool {
    matches!(result, Err(LabError::Conflict(message)) if message.contains(text))
}

#[test]
fn stop_exit_is_admitted_and_sent_after_the_loss_limit_trips_and_entries_stay_refused()
-> Result<(), LabError> {
    // Loss limit 50,000; one order open and one per decision bar, as an m1
    // session would run, so the entry's own order cannot starve the exit.
    let mut desk = Desk::open("loss-limit-e2e", &risk(|_| {})?)?;
    desk.enter()?;

    // 02:00 closes at 400: equity 9,945,955 is 54,045 under the baseline.
    let stop = desk.decide(2, 400, "SELL")?;
    let risk_view = desk
        .store
        .automation_get_session(&desk.session_id, at(2, 2))?
        .account_risk
        .expect("risk projection");
    assert!(risk_view.effective_loss.admission_blocked);
    assert_eq!(
        risk_view.effective_loss.block_reasons,
        vec!["DAILY_LOSS_LIMIT_REACHED".to_owned()]
    );
    let exit = desk.sell(&stop, Decimal::from(90), at(2, 2))?;
    assert_eq!(exit.state, AutomationOrderState::Reserved);
    assert_eq!(
        desk.send(&exit, at(2, 3))?.state,
        AutomationOrderState::Filled
    );
    assert_eq!(desk.btc_held()?, Decimal::ZERO);
    let view = desk
        .store
        .automation_get_session(&desk.session_id, at(2, 4))?;
    assert_eq!(view.state, AutomationSessionState::Running);

    // The loss stays realised; a later entry signal is refused.
    let entry = desk.decide(3, 400, "BUY")?;
    let refused = desk.buy(&entry, 10_000, at(3, 2));
    assert!(
        conflict_mentions(&refused, "daily-loss limit"),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn exit_is_admitted_and_sent_when_the_daily_notional_cap_is_used_up() -> Result<(), LabError> {
    let mut desk = Desk::open(
        "daily-notional",
        &risk(|risk| {
            risk.max_daily_notional_krw = QuoteAmount::new(Decimal::from(100_000)).expect("cap");
        })?,
    )?;
    desk.enter()?;
    let exit_signal = desk.decide(2, 1_000, "SELL")?;
    let exit = desk.sell(&exit_signal, Decimal::from(90), at(2, 2))?;
    assert_eq!(
        desk.send(&exit, at(2, 3))?.state,
        AutomationOrderState::Filled
    );
    // Accounting is unchanged: the exit counts toward daily usage.
    let used = desk
        .store
        .automation_get_session(&desk.session_id, at(2, 4))?
        .account_risk
        .and_then(|risk| risk.risk.daily_notional_used_krw)
        .expect("daily usage");
    assert_eq!(used.get(), Decimal::from(180_000));

    let entry = desk.decide(3, 1_000, "BUY")?;
    let refused = desk.buy(&entry, 10_000, at(3, 2));
    assert!(conflict_mentions(&refused, "daily notional"), "{refused:?}");
    Ok(())
}

#[test]
fn reducing_sell_is_admitted_while_exposure_stays_above_the_cap() -> Result<(), LabError> {
    let mut desk = Desk::open(
        "exposure",
        &risk(|risk| {
            risk.max_asset_exposure_krw = QuoteAmount::new(Decimal::from(100_000)).expect("cap");
        })?,
    )?;
    desk.enter()?;
    // 90 BTC at 1,200 is 108,000 of exposure; selling 5 still leaves 102,000.
    let trim = desk.decide(2, 1_200, "SELL")?;
    let order = desk.sell(&trim, Decimal::from(5), at(2, 2))?;
    assert_eq!(
        desk.send(&order, at(2, 3))?.state,
        AutomationOrderState::Filled
    );
    assert_eq!(desk.btc_held()?, Decimal::from(85));

    let entry = desk.decide(3, 1_200, "BUY")?;
    let refused = desk.buy(&entry, 10_000, at(3, 2));
    assert!(conflict_mentions(&refused, "asset-exposure"), "{refused:?}");
    Ok(())
}

#[test]
fn full_exit_of_an_appreciated_position_is_not_refused_by_the_per_order_cap() -> Result<(), LabError>
{
    // Per-order cap 100,000: bought 90,000, now worth 108,000.
    let mut desk = Desk::open("per-order-cap", &risk(|_| {})?)?;
    desk.enter()?;
    let exit_signal = desk.decide(2, 1_200, "SELL")?;
    let exit = desk.sell(&exit_signal, Decimal::from(90), at(2, 2))?;
    assert_eq!(exit.requested_notional_krw.get(), Decimal::from(108_000));
    assert_eq!(
        desk.send(&exit, at(2, 3))?.state,
        AutomationOrderState::Filled
    );
    assert_eq!(desk.btc_held()?, Decimal::ZERO);

    let entry = desk.decide(3, 1_200, "BUY")?;
    let refused = desk.buy(&entry, 100_001, at(3, 2));
    assert!(
        conflict_mentions(&refused, "exceeds risk bounds"),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn oversells_and_stale_or_competing_sells_keep_every_existing_rule() -> Result<(), LabError> {
    let mut desk = Desk::open(
        "oversell",
        &risk(|risk| {
            risk.max_daily_notional_krw = QuoteAmount::new(Decimal::from(100_000)).expect("cap");
            risk.max_open_orders = 2;
        })?,
    )?;
    desk.enter()?;
    let exit_signal = desk.decide(2, 1_000, "SELL")?;
    // More than held: not risk-reducing; refused exactly as before.
    let oversell = desk.sell(&exit_signal, Decimal::from(91), at(2, 2));
    assert!(
        conflict_mentions(&oversell, "insufficient unreserved base asset"),
        "{oversell:?}"
    );
    // Stale balance evidence still refuses an exit.
    let stale = desk.sell(&exit_signal, Decimal::from(90), at(2, 62));
    assert!(
        matches!(stale, Err(LabError::BlockedEvidence(_))),
        "{stale:?}"
    );
    // A reserved exit already claims the holding: a second sell (6,000 KRW,
    // above the venue minimum) would oversell and is refused as before.
    let exit = desk.sell(&exit_signal, Decimal::from(90), at(2, 2))?;
    assert_eq!(exit.state, AutomationOrderState::Reserved);
    let competing = desk.decide(3, 1_000, "SELL")?;
    let second = desk.sell(&competing, Decimal::from(6), at(3, 2));
    assert!(
        conflict_mentions(&second, "insufficient unreserved base asset"),
        "{second:?}"
    );
    Ok(())
}

#[test]
fn only_a_sell_within_the_unclaimed_holding_of_the_session_market_is_reducing()
-> Result<(), LabError> {
    let mut desk = Desk::open("classifier", &risk(|_| {})?)?;
    desk.enter()?;
    let balances = desk.store.automation_mock_venue_accounts()?;
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let request = |seed: &str, market: &str, side, order| -> Result<_, LabError> {
        Ok(AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(
                &AutomationIntentId::from_seed(seed),
            ),
            market: MarketId::parse_upbit(market)?,
            side,
            order,
        })
    };
    let sell = |volume: i64| -> Result<AutomationOrderKind, LabError> {
        Ok(AutomationOrderKind::MarketSell {
            volume: AssetQuantity::new(Decimal::from(volume))?,
        })
    };
    let ask = backcraft_contracts::AutomationSide::Ask;
    let reducing =
        |desk: &Desk, request: &AutomationOrderRequest, balances: &[UpbitAccountBalance]| {
            super::exit_risk::is_risk_reducing_order(
                &desk.store.connection,
                ACCOUNT,
                &btc,
                request,
                balances,
            )
        };
    assert!(reducing(
        &desk,
        &request("full", "KRW-BTC", ask, sell(90)?)?,
        &balances
    )?);
    // Oversell, another market, a buy, and an unknown holding are not.
    assert!(!reducing(
        &desk,
        &request("over", "KRW-BTC", ask, sell(91)?)?,
        &balances
    )?);
    assert!(!reducing(
        &desk,
        &request("eth", "KRW-ETH", ask, sell(1)?)?,
        &balances
    )?);
    let buy = AutomationOrderKind::MarketBuy {
        budget: QuoteAmount::new(Decimal::from(10_000))?,
    };
    assert!(!reducing(
        &desk,
        &request(
            "buy",
            "KRW-BTC",
            backcraft_contracts::AutomationSide::Bid,
            buy
        )?,
        &balances
    )?);
    let without_btc: Vec<_> = balances
        .iter()
        .filter(|row| row.currency != "BTC")
        .cloned()
        .collect();
    assert!(!reducing(
        &desk,
        &request("unknown", "KRW-BTC", ask, sell(1)?)?,
        &without_btc
    )?);

    // A reserved sell claims its volume from every other sell, not from itself.
    let exit_signal = desk.decide(2, 1_000, "SELL")?;
    let reserved = desk.sell(&exit_signal, Decimal::from(85), at(2, 2))?;
    let own = request("own", "KRW-BTC", ask, sell(85)?)?;
    let own = AutomationOrderRequest {
        client_identifier: reserved.client_identifier.clone(),
        ..own
    };
    assert!(reducing(&desk, &own, &balances)?);
    assert!(reducing(
        &desk,
        &request("rest", "KRW-BTC", ask, sell(5)?)?,
        &balances
    )?);
    assert!(!reducing(
        &desk,
        &request("more", "KRW-BTC", ask, sell(6)?)?,
        &balances
    )?);
    Ok(())
}

#[test]
fn an_order_from_the_previous_bar_blocks_a_second_buy_but_waives_an_exit_in_the_close_second()
-> Result<(), LabError> {
    // With `max_orders_per_interval: 1`, `order_usage` counts orders whose
    // intent decision time is at or after `now - interval` (whole-second RFC 3339).
    // At the close second `at(2, 0)` the previous bar's entry is still inside the
    // interval window: a second BUY is refused by the interval limit, while a
    // risk-reducing stop SELL is admitted and sent in the same interval.
    let mut buy_desk = Desk::open("interval-window-buy", &risk(|_| {})?)?;
    buy_desk.enter()?;
    let second_buy = buy_desk.decide_at(2, 1_000, "BUY", 0)?;
    let refused_buy = buy_desk.buy(&second_buy, 90_000, at(2, 0));
    assert!(
        conflict_mentions(&refused_buy, "open-order or interval limit exceeded"),
        "{refused_buy:?}"
    );

    let mut desk = Desk::open("interval-window", &risk(|_| {})?)?;
    desk.enter()?;
    let stop = desk.decide_at(2, 1_000, "SELL", 0)?;
    let exit = desk.sell(&stop, Decimal::from(90), at(2, 0))?;
    assert_eq!(exit.state, AutomationOrderState::Reserved);
    assert_eq!(
        desk.send(&exit, at(2, 0))?.state,
        AutomationOrderState::Filled
    );
    Ok(())
}

#[test]
fn unreserved_cash_excludes_quote_reserved_by_unsent_buys() -> Result<(), LabError> {
    let mut desk = Desk::open("unreserved", &risk(|_| {})?)?;
    let entry = desk.decide(1, 1_000, "BUY")?;
    let mark = entry.1.candle.close;
    let before = desk
        .store
        .automation_account_position(&desk.session_id, mark, at(1, 1))?;
    assert_eq!(before.unreserved_krw.get(), Decimal::from(10_000_000));
    // A RESERVED 90,000 KRW buy claims notional plus its 45 KRW upfront fee.
    let order = desk.buy(&entry, 90_000, at(1, 2))?;
    assert_eq!(order.state, AutomationOrderState::Reserved);
    let after = desk
        .store
        .automation_account_position(&desk.session_id, mark, at(1, 2))?;
    assert_eq!(after.unreserved_krw.get(), Decimal::from(9_909_955));
    // Free KRW in the snapshot itself is unchanged until the venue fills it.
    assert_eq!(after.equity_krw, before.equity_krw);
    Ok(())
}

#[test]
fn a_buy_budget_below_the_venue_minimum_is_refused_and_reserves_nothing() -> Result<(), LabError> {
    // A full-weight buy fitted to 5,000 KRW of unreserved cash at a 0.05% fee
    // becomes 4,997 KRW (see the service's `fit_buy_to_unreserved_cash`).
    let mut desk = Desk::open("below-minimum", &risk(|_| {})?)?;
    let entry = desk.decide(1, 1_000, "BUY")?;
    let refused = desk.buy(&entry, 4_997, at(1, 2));
    assert!(
        conflict_mentions(&refused, "exceeds risk bounds"),
        "{refused:?}"
    );
    let orders: i64 = desk
        .store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1",
            [desk.session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    assert_eq!(orders, 0);
    Ok(())
}

#[test]
fn only_loss_value_reasons_are_waived_for_exits() {
    let waived = |reasons: &[&str]| {
        super::exit_risk::loss_block_waived_for_reducing_order(
            &reasons
                .iter()
                .map(|reason| (*reason).to_owned())
                .collect::<Vec<_>>(),
        )
    };
    assert!(waived(&["DAILY_LOSS_LIMIT_REACHED"]));
    assert!(waived(&[
        "DAILY_LOSS_UNKNOWN",
        "DAILY_START_BASELINE_MISSING"
    ]));
    assert!(waived(&["LIVE_ACTIVATION_LOSS_LIMIT_REACHED"]));
    assert!(waived(&[
        "DAILY_START_BASELINE_BLOCKED",
        "BASELINE:ANY_PROVIDER_REASON"
    ]));
    assert!(!waived(&[
        "DAILY_LOSS_LIMIT_REACHED",
        "LIVE_ACCOUNT_FLOW_UNRECONCILED"
    ]));
    assert!(!waived(&["LIVE_ACTIVATION_ACCOUNT_SNAPSHOT_NOT_FRESH"]));
    assert!(!waived(&["LIVE_ACTIVATION_FEED_NOT_FRESH"]));
    assert!(!waived(&["SOME_FUTURE_REASON"]));
    assert!(!waived(&[]));
}

/// Record that the session consumed an absence proof that does not exist:
/// the per-tick check treats it as withdrawn.
fn consume_withdrawn_proof(desk: &Desk, at_utc: UtcTimestamp) -> Result<(), LabError> {
    let next: i64 = desk
        .store
        .connection
        .query_row(
            "SELECT MAX(sequence)+1 FROM automation_session_events WHERE session_id=?1",
            [desk.session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let proof = ContentHash::of_bytes(b"withdrawn-proof");
    desk.store
        .connection
        .execute(
            "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
             VALUES (?1,?2,'CANDLE_OBSERVED',?3,?4)",
            params![
                desk.session_id.as_str(),
                next,
                at_utc.to_rfc3339(),
                serde_json::json!({"provider_absence_proof_ids":[proof]}).to_string(),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

const CONTRADICTED: &str = "PROVIDER_ABSENCE_PROOF_CONTRADICTED";

/// Order, risk reservation and intent state of one order.
fn order_trail(desk: &Desk, order: &AutomationOrderView) -> Result<[String; 3], LabError> {
    desk.store
        .connection
        .query_row(
            "SELECT o.state,r.state,i.state FROM automation_orders o \
             JOIN automation_risk_reservations r ON r.client_identifier=o.client_identifier \
             JOIN automation_intents i ON i.intent_id=o.intent_id WHERE o.client_identifier=?1",
            [order.client_identifier.as_str()],
            |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]),
        )
        .map_err(sql_error)
}

/// Unreserved KRW and the account's daily notional used, at the 1,000 KRW mark.
fn cash_usage(desk: &Desk, now: UtcTimestamp) -> Result<(Decimal, Option<QuoteAmount>), LabError> {
    let position = desk.store.automation_account_position(
        &desk.session_id,
        backcraft_contracts::PriceKrw::new(Decimal::from(1_000))?,
        now,
    )?;
    Ok((
        position.unreserved_krw.get(),
        daily_notional_used(&desk.store.connection, ACCOUNT, now)?,
    ))
}

/// A 10,000 KRW buy reserved on the 01:00 bar.
fn reserved_entry(label: &str) -> Result<(Desk, AutomationOrderView), LabError> {
    let mut desk = Desk::open(label, &risk(|_| {})?)?;
    let entry = desk.decide(1, 1_000, "BUY")?;
    let order = desk.buy(&entry, 10_000, at(1, 2))?;
    assert_eq!(order.state, AutomationOrderState::Reserved);
    Ok((desk, order))
}

/// The entry's rejection reason, as its intent outcome records it.
fn entry_rejection(desk: &Desk) -> Result<Option<String>, LabError> {
    Ok(desk
        .store
        .automation_test_intent_outcomes(&desk.session_id)?
        .pop()
        .and_then(|outcome| outcome.3))
}

#[test]
fn a_reserved_entry_is_rejected_once_the_session_evidence_is_known_bad() -> Result<(), LabError> {
    // What an ordinary pre-send rejection leaves behind.
    let (mut normal, normal_order) = reserved_entry("normal-rejection")?;
    normal.store.automation_reject_reserved_order(
        &normal_order.client_identifier,
        "FRESH_RULES_REFUSED",
        at(1, 3),
    )?;
    let (mut desk, order) = reserved_entry("bad-evidence-entry")?;
    consume_withdrawn_proof(&desk, at(1, 2))?;
    assert_eq!(
        desk.store
            .automation_fail_closed_withdrawn_absence_proofs(&desk.session_id, at(1, 3))?,
        AutomationProofRecheck::Recovered(CONTRADICTED)
    );
    assert_eq!(
        order_trail(&desk, &order)?,
        ["REJECTED", "RELEASED", "REJECTED"]
    );
    assert_eq!(
        order_trail(&normal, &normal_order)?,
        order_trail(&desk, &order)?
    );
    assert_eq!(entry_rejection(&desk)?.as_deref(), Some(CONTRADICTED));
    assert_eq!(cash_usage(&desk, at(1, 3))?, cash_usage(&normal, at(1, 3))?);
    assert_eq!(
        cash_usage(&desk, at(1, 3))?,
        (
            Decimal::from(10_000_000),
            Some(QuoteAmount::new(Decimal::ZERO)?)
        )
    );
    let view = desk
        .store
        .automation_get_session(&desk.session_id, at(1, 3))?;
    assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(view.recovery_reason.as_deref(), Some(CONTRADICTED));
    assert_eq!(desk.btc_held()?, Decimal::ZERO);
    Ok(())
}

#[test]
fn a_reserved_exit_is_still_sent_before_bad_evidence_stops_the_session() -> Result<(), LabError> {
    let mut desk = Desk::open("bad-evidence-exit", &risk(|_| {})?)?;
    desk.enter()?;
    let stop = desk.decide(2, 1_000, "SELL")?;
    let exit = desk.sell(&stop, Decimal::from(90), at(2, 2))?;
    assert_eq!(exit.state, AutomationOrderState::Reserved);
    consume_withdrawn_proof(&desk, at(2, 2))?;
    // Every tick while the exit is still reserved: kept, RUNNING, and one
    // durable record of why the session will stop.
    for second in [3, 4] {
        assert_eq!(
            desk.store
                .automation_fail_closed_withdrawn_absence_proofs(&desk.session_id, at(2, second))?,
            AutomationProofRecheck::ExitsInFlight(CONTRADICTED)
        );
        let view = desk
            .store
            .automation_get_session(&desk.session_id, at(2, second))?;
        assert_eq!(view.state, AutomationSessionState::Running);
        assert_eq!(view.recovery_reason, None);
        assert_eq!(order_trail(&desk, &exit)?[0], "RESERVED");
    }
    let (_, blocked) = desk
        .store
        .automation_test_checkpoint_and_events(&desk.session_id, "RECOVERY_BLOCKED")?;
    assert_eq!(blocked.len(), 1, "{blocked:?}");
    assert_eq!(blocked[0]["reason"], CONTRADICTED);
    assert_eq!(blocked[0]["stage"], "RESERVED_EXITS_BEFORE_RECOVERY");
    assert_eq!(
        blocked[0]["reserved_exit_identifiers"],
        serde_json::json!([exit.client_identifier])
    );
    assert_eq!(
        desk.send(&exit, at(2, 5))?.state,
        AutomationOrderState::Filled
    );
    assert_eq!(desk.btc_held()?, Decimal::ZERO);
    assert_eq!(
        desk.store
            .automation_fail_closed_withdrawn_absence_proofs(&desk.session_id, at(2, 6))?,
        AutomationProofRecheck::Recovered(CONTRADICTED)
    );
    let view = desk
        .store
        .automation_get_session(&desk.session_id, at(2, 6))?;
    assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(view.recovery_reason.as_deref(), Some(CONTRADICTED));
    Ok(())
}

#[test]
fn a_contradiction_after_admission_stops_the_entry_at_its_send_claim() -> Result<(), LabError> {
    let (mut desk, order) = reserved_entry("claim-evidence-entry")?;
    // Committed after admission and after any tick-level check.
    consume_withdrawn_proof(&desk, at(1, 2))?;
    let claimed = desk.store.automation_claim_order_for_send(
        &order.client_identifier,
        &rules(at(1, 3)),
        at(1, 3),
    );
    assert!(
        matches!(&claimed, Err(LabError::BlockedEvidence(reason)) if reason == CONTRADICTED),
        "{claimed:?}"
    );
    assert_eq!(
        order_trail(&desk, &order)?,
        ["REJECTED", "RELEASED", "REJECTED"]
    );
    assert_eq!(entry_rejection(&desk)?.as_deref(), Some(CONTRADICTED));
    assert_eq!(
        cash_usage(&desk, at(1, 3))?,
        (
            Decimal::from(10_000_000),
            Some(QuoteAmount::new(Decimal::ZERO)?)
        )
    );
    let sent: i64 = desk
        .store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM automation_mock_venue_orders",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    assert_eq!(sent, 0, "nothing reached the venue");

    // The same contradiction never holds an exit back at its claim.
    let mut exit_desk = Desk::open("claim-evidence-exit", &risk(|_| {})?)?;
    exit_desk.enter()?;
    let stop = exit_desk.decide(2, 1_000, "SELL")?;
    let exit = exit_desk.sell(&stop, Decimal::from(90), at(2, 2))?;
    consume_withdrawn_proof(&exit_desk, at(2, 2))?;
    assert_eq!(
        exit_desk.send(&exit, at(2, 3))?.state,
        AutomationOrderState::Filled
    );
    assert_eq!(exit_desk.btc_held()?, Decimal::ZERO);
    Ok(())
}

const LIVE: LiveExecutionPolicy = LiveExecutionPolicy::OperatorEnabled;

/// End the session's window at `until`, written at `now`.
fn set_window_until(
    desk: &mut Desk,
    until: UtcTimestamp,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let expected_sequence = desk
        .store
        .automation_get_session(&desk.session_id, now)?
        .sequence;
    let write = AutomationSessionWrite::SetWindow {
        request_id: RequestId::new("exit-risk-set-window")?,
        session_id: desk.session_id.clone(),
        expected_sequence,
        active_from: None,
        active_until: Some(until),
    };
    desk.store.automation_write(&write, None, None, now)?;
    Ok(())
}

#[test]
fn a_reserved_entry_is_released_at_its_send_claim_once_the_window_has_closed()
-> Result<(), LabError> {
    let with_stop = risk(|risk| risk.hard_stop_loss_bps = Some(300))?;
    let mut desk = Desk::open("window-closed-entry", &with_stop)?;
    let entry = desk.decide(1, 1_000, "BUY")?;
    let order = desk.buy(&entry, 10_000, at(1, 2))?;
    assert_eq!(order.state, AutomationOrderState::Reserved);
    set_window_until(&mut desk, at(1, 3), at(1, 2))?;
    let claimed = desk.store.automation_claim_order_for_send(
        &order.client_identifier,
        &rules(at(1, 3)),
        at(1, 3),
    );
    assert!(
        matches!(&claimed, Err(LabError::BlockedEvidence(reason)) if reason == "OUTSIDE_ACTIVE_WINDOW"),
        "{claimed:?}"
    );
    assert_eq!(
        order_trail(&desk, &order)?,
        ["REJECTED", "RELEASED", "REJECTED"]
    );
    let sent: i64 = desk
        .store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM automation_mock_venue_orders",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    assert_eq!(sent, 0, "nothing reached the venue");

    // A closed window never holds an exit back at its claim.
    let mut exit_desk = Desk::open("window-closed-exit", &with_stop)?;
    exit_desk.enter()?;
    let stop = exit_desk.decide(2, 1_000, "SELL")?;
    let exit = exit_desk.sell(&stop, Decimal::from(90), at(2, 2))?;
    set_window_until(&mut exit_desk, at(2, 3), at(2, 2))?;
    assert_eq!(
        exit_desk.send(&exit, at(2, 3))?.state,
        AutomationOrderState::Filled
    );
    assert_eq!(exit_desk.btc_held()?, Decimal::ZERO);
    Ok(())
}

fn live_rules(observed_at: UtcTimestamp) -> VerifiedMarketRules {
    VerifiedMarketRules {
        source_mode: AutomationSessionMode::Live,
        bid_types: vec!["price".into()],
        ask_types: vec!["market".into()],
        bid_price_unit: None,
        ask_price_unit: None,
        ..rules(observed_at)
    }
}

/// LIVE account holding 10 BTC and 100,000 KRW, with an active trading grant.
/// No order reaches a venue: admission and the send claim are storage only.
struct LiveDesk {
    _root: TempRoot,
    store: Store,
    session_id: backcraft_contracts::AutomationSessionId,
    identity: String,
    /// Policy the account snapshots are recorded under; a disabled one never
    /// captures the activation reference.
    snapshot_policy: LiveExecutionPolicy,
}

impl LiveDesk {
    fn open(
        label: &str,
        activation_loss_limit: Option<i64>,
        snapshot_policy: LiveExecutionPolicy,
    ) -> Result<Self, LabError> {
        let root = TempRoot::new(label);
        let mut store = Store::open(&root.0)?;
        let identity = format!("live:upbit:{}", "c".repeat(64));
        let start = at(0, 0);
        store.apply_trading_control(
            backcraft_upbit::upbit::control::TradingControlAction::Start,
            &format!("{label}-control"),
            0,
            backcraft_upbit::upbit::control::ControlDecisionContext {
                live_trading_enabled: true,
                approval_valid: true,
            },
            &start.to_rfc3339(),
        )?;
        let mut risk = baseline_test_risk_policy()?;
        risk.activation_loss_limit_krw = activation_loss_limit
            .map(|limit| QuoteAmount::new(Decimal::from(limit)))
            .transpose()?;
        risk.max_feed_age_seconds = 3_600;
        risk.max_balance_age_seconds = 3_600;
        risk.max_open_orders = 5;
        risk.max_orders_per_interval = 5;
        risk.hard_stop_loss_bps = Some(500);
        risk.max_orderbook_age_seconds = Some(5);
        risk.max_spread_bps = Some(30);
        risk.max_estimated_slippage_bps = Some(30);
        let session_id = seed_live_automation_session(&mut store, label, &identity, &risk, start)?;
        bind_test_allocation(&mut store, &identity, &session_id, start)?;
        // The session bought the 10 BTC the account holds, before any day
        // baseline a test records, so its exit sells its own coins.
        own_test_coins(
            &mut store,
            &session_id,
            &identity,
            UtcTimestamp(start.0 - chrono::Duration::days(2)),
        )?;
        Ok(Self {
            _root: root,
            store,
            session_id,
            identity,
            snapshot_policy,
        })
    }

    fn balances() -> Vec<UpbitAccountBalance> {
        vec![
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: Decimal::from(10),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::from(1_000),
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: Decimal::from(100_000),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ]
    }

    fn snapshot(&mut self, now: UtcTimestamp) -> Result<(), LabError> {
        let balances = Self::balances();
        self.store.automation_record_account_snapshot_with_policy(
            &self.identity,
            AutomationSessionMode::Live,
            now,
            now,
            &balances,
            self.snapshot_policy,
        )
    }

    fn candle(&mut self, hour: u32, price: i64) -> Result<(), LabError> {
        let observation = completed_market_observation(
            "KRW-BTC",
            &at(hour - 1, 0).to_rfc3339(),
            &at(hour, 0).to_rfc3339(),
            Decimal::from(price),
        )?;
        assert!(self.store.automation_record_candle(
            &self.session_id,
            &observation,
            "{}",
            at(hour, 0)
        )?);
        Ok(())
    }

    fn decide(
        &mut self,
        hour: u32,
        price: i64,
        action: &str,
    ) -> Result<(AutomationIntentId, CandleObservation), LabError> {
        let observation = completed_market_observation(
            "KRW-BTC",
            &at(hour - 1, 0).to_rfc3339(),
            &at(hour, 0).to_rfc3339(),
            Decimal::from(price),
        )?;
        let intent_id =
            AutomationIntentId::from_seed(&format!("{}:{hour}:{action}", self.session_id.as_str()));
        assert!(self.store.automation_record_decision(
            &self.session_id,
            &observation,
            &format!(r#"{{"cursor":{hour}}}"#),
            &intent_id,
            action,
            &serde_json::json!({"decision_time_utc": at(hour, 0)}),
            at(hour, 1),
        )?);
        self.snapshot(at(hour, 1))?;
        Ok((intent_id, observation))
    }

    fn admit(
        &mut self,
        decision: &(AutomationIntentId, CandleObservation),
        side: backcraft_contracts::AutomationSide,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderView, LabError> {
        let (intent_id, observation) = decision;
        let mark = observation.candle.close;
        let fee = Decimal::new(5, 4);
        let (order, notional, quote_reserve, asset_reserve) = match side {
            backcraft_contracts::AutomationSide::Bid => (
                AutomationOrderKind::MarketBuy {
                    budget: QuoteAmount::new(Decimal::from(5_000))?,
                },
                Decimal::from(5_000),
                Decimal::from(5_000) * (Decimal::ONE + fee),
                Decimal::ZERO,
            ),
            backcraft_contracts::AutomationSide::Ask => (
                AutomationOrderKind::MarketSell {
                    volume: AssetQuantity::new(Decimal::from(10))?,
                },
                Decimal::from(10) * mark.get(),
                Decimal::ZERO,
                Decimal::from(10),
            ),
        };
        self.store.automation_admit_order_with_policy(
            AutomationOrderAdmission {
                session_id: self.session_id.clone(),
                intent_id: intent_id.clone(),
                request: AutomationOrderRequest {
                    client_identifier: AutomationOrderIdentifier::from_intent(intent_id),
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    side,
                    order,
                },
                decision_mark: mark,
                decision_time: observation.candle.close_time_utc,
                requested_notional: QuoteAmount::new(notional)?,
                quote_reserve: QuoteAmount::new(quote_reserve)?,
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(asset_reserve)?,
                fee_reserve: QuoteAmount::new(notional * fee)?,
                rules: live_rules(now),
                evaluation_json: serde_json::json!({"decision_time_utc": observation.candle.close_time_utc}),
            },
            now,
            LIVE,
        )
    }

    fn claim(
        &mut self,
        order: &AutomationOrderView,
        now: UtcTimestamp,
    ) -> Result<AutomationOrderDispatch, LabError> {
        self.store.automation_claim_order_for_send_with_policy(
            &order.client_identifier,
            &live_rules(now),
            now,
            LIVE,
        )
    }

    fn block_reasons(&self, now: UtcTimestamp) -> Result<Vec<String>, LabError> {
        Ok(self
            .store
            .automation_get_session_with_policy(&self.session_id, now, LIVE)?
            .account_risk
            .ok_or_else(|| LabError::DataCorrupt("LIVE risk projection missing".into()))?
            .effective_loss
            .block_reasons)
    }

    /// On the bar closing at `hour` an entry is refused by the loss gate; on
    /// the next bar a full exit is admitted and its send claimed.
    fn entry_refused_then_exit_claimed(&mut self, hour: u32, price: i64) -> Result<(), LabError> {
        let entry = self.decide(hour, price, "BUY")?;
        let refused = self.admit(
            &entry,
            backcraft_contracts::AutomationSide::Bid,
            at(hour, 2),
        );
        assert!(
            matches!(&refused, Err(LabError::BlockedEvidence(message)) if message.contains("production effect gate")),
            "{refused:?}"
        );
        self.store
            .automation_reject_intent(&entry.0, "LOSS_GATE_TEST_REFUSAL", at(hour, 2))?;
        let stop = self.decide(hour + 1, price, "SELL")?;
        let exit = self.admit(
            &stop,
            backcraft_contracts::AutomationSide::Ask,
            at(hour + 1, 2),
        )?;
        assert_eq!(exit.state, AutomationOrderState::Reserved);
        let dispatch = self.claim(&exit, at(hour + 1, 3))?;
        assert_eq!(dispatch.request.client_identifier, exit.client_identifier);
        Ok(())
    }
}

#[test]
fn live_activation_loss_limit_reached_admits_and_claims_an_exit_and_refuses_entries()
-> Result<(), LabError> {
    let mut desk = LiveDesk::open("live-activation-limit", Some(1_000), LIVE)?;
    // Reference at 01:00: 10 BTC at 1,000 plus 100,000 KRW = 110,000.
    desk.candle(1, 1_000)?;
    desk.snapshot(at(1, 0))?;
    assert!(desk.block_reasons(at(1, 0))?.is_empty());
    // An entry reserved before the limit trips ...
    let early = desk.decide(2, 1_000, "BUY")?;
    let reserved_entry = desk.admit(&early, backcraft_contracts::AutomationSide::Bid, at(2, 2))?;
    assert_eq!(reserved_entry.state, AutomationOrderState::Reserved);
    // ... then 900: 109,000 is 1,000 under the reference, the limit.
    let entry = desk.decide(3, 900, "BUY")?;
    assert_eq!(
        desk.block_reasons(at(3, 1))?,
        vec!["LIVE_ACTIVATION_LOSS_LIMIT_REACHED".to_owned()]
    );
    let refused = desk.admit(&entry, backcraft_contracts::AutomationSide::Bid, at(3, 2));
    assert!(
        matches!(&refused, Err(LabError::BlockedEvidence(message)) if message.contains("production effect gate")),
        "{refused:?}"
    );
    desk.store
        .automation_reject_intent(&entry.0, "LOSS_GATE_TEST_REFUSAL", at(3, 2))?;
    let stop = desk.decide(4, 900, "SELL")?;
    let exit = desk.admit(&stop, backcraft_contracts::AutomationSide::Ask, at(4, 2))?;
    assert_eq!(exit.state, AutomationOrderState::Reserved);
    // The send claim: the earlier entry is refused, the exit is claimed.
    let late_entry = desk.claim(&reserved_entry, at(4, 3));
    assert!(
        matches!(&late_entry, Err(LabError::BlockedEvidence(message)) if message.contains("activation loss reference")),
        "{late_entry:?}"
    );
    let dispatch = desk.claim(&exit, at(4, 3))?;
    assert_eq!(dispatch.request.client_identifier, exit.client_identifier);
    Ok(())
}

#[test]
fn live_activation_marks_pending_admits_and_claims_an_exit_and_refuses_entries()
-> Result<(), LabError> {
    let mut desk = LiveDesk::open("live-marks-pending", Some(1_000), LIVE)?;
    // The reference is captured at 00:30, before any mark exists for it.
    desk.snapshot(at(0, 1_800))?;
    desk.candle(1, 1_000)?;
    desk.snapshot(at(1, 0))?;
    assert_eq!(
        desk.block_reasons(at(1, 0))?,
        vec!["LIVE_ACTIVATION_REFERENCE_MARKS_PENDING".to_owned()]
    );
    desk.entry_refused_then_exit_claimed(2, 1_000)
}

#[test]
fn live_activation_reference_missing_admits_and_claims_an_exit_and_refuses_entries()
-> Result<(), LabError> {
    // The account's balances are anchored by an earlier day baseline, but no
    // snapshot was recorded with LIVE execution enabled, so no activation
    // reference was captured. Without any anchor the balance-ledger gate
    // refuses every order, exits included, before the loss gate is reached.
    let mut desk = LiveDesk::open(
        "live-reference-missing",
        Some(1_000),
        LiveExecutionPolicy::Disabled,
    )?;
    let identity = desk.identity.clone();
    insert_legacy_test_account_day(
        &mut desk.store,
        &identity,
        "2026-10-14",
        "110000",
        &LiveDesk::balances(),
        at(0, 0),
    )?;
    desk.candle(1, 1_000)?;
    desk.snapshot(at(1, 0))?;
    assert_eq!(
        desk.block_reasons(at(1, 0))?,
        vec!["LIVE_ACTIVATION_REFERENCE_MISSING".to_owned()]
    );
    desk.entry_refused_then_exit_claimed(2, 1_000)
}

#[test]
fn live_daily_baseline_blocked_admits_and_claims_an_exit_and_refuses_entries()
-> Result<(), LabError> {
    // No activation limit: the UTC-day baseline is the loss basis, and a LIVE
    // day-start baseline without provider as-of evidence stays blocked.
    // An earlier day baseline anchors the balance ledger (without one every
    // order, exits included, is refused by the ledger gate).
    let mut desk = LiveDesk::open("live-baseline-blocked", None, LiveExecutionPolicy::Disabled)?;
    let identity = desk.identity.clone();
    insert_legacy_test_account_day(
        &mut desk.store,
        &identity,
        "2026-10-13",
        "110000",
        &LiveDesk::balances(),
        UtcTimestamp(at(0, 0).0 - chrono::Duration::days(1)),
    )?;
    desk.candle(1, 1_000)?;
    desk.snapshot(at(1, 0))?;
    desk.store.automation_write(
        &AutomationSessionWrite::RecordBaseline {
            request_id: RequestId::new("live-baseline-blocked-import")?,
            session_id: desk.session_id.clone(),
            expected_sequence: 1,
            baseline: AutomationAccountDayBaselineInput {
                account_identity: desk.identity.clone(),
                day_utc: "2026-10-14".into(),
                reference_time_utc: at(0, 0),
                source: AutomationBaselineSource::ExchangeObservedDayStart,
                assets: vec![
                    backcraft_contracts::AutomationBaselineAssetInput {
                        currency: "BTC".into(),
                        free: AssetQuantity::new(Decimal::from(10))?,
                        locked: AssetQuantity::new(Decimal::ZERO)?,
                        valuation_basis:
                            backcraft_contracts::AutomationAssetValuationBasis::FinalizedCandleClose,
                        mark_price_krw: None,
                    },
                    backcraft_contracts::AutomationBaselineAssetInput {
                        currency: "KRW".into(),
                        free: AssetQuantity::new(Decimal::from(100_000))?,
                        locked: AssetQuantity::new(Decimal::ZERO)?,
                        valuation_basis:
                            backcraft_contracts::AutomationAssetValuationBasis::QuoteCurrencyParity,
                        mark_price_krw: None,
                    },
                ],
                operator_note: None,
            },
        },
        None,
        None,
        at(1, 0),
    )?;
    let reasons = desk.block_reasons(at(1, 0))?;
    assert!(
        reasons
            .iter()
            .any(|reason| reason == "DAILY_START_BASELINE_BLOCKED")
            && reasons.iter().any(|reason| reason.starts_with("BASELINE:")),
        "{reasons:?}"
    );
    desk.entry_refused_then_exit_claimed(2, 1_000)
}

#[test]
fn live_activation_loss_limit_reached_completes_restart_recovery_refuses_buy_and_admits_exit()
-> Result<(), LabError> {
    let mut desk = LiveDesk::open("live-loss-restart-recovery", Some(1_000), LIVE)?;
    // Reference at 01:00: 10 BTC at 1,000 plus 100,000 KRW = 110,000 KRW.
    desk.candle(1, 1_000)?;
    desk.snapshot(at(1, 0))?;
    assert!(desk.block_reasons(at(1, 0))?.is_empty());

    // Price drops to 900 -> 109,000 KRW (-1,000 KRW) hits LIVE_ACTIVATION_LOSS_LIMIT_REACHED.
    desk.candle(2, 900)?;
    desk.snapshot(at(2, 0))?;
    assert_eq!(
        desk.block_reasons(at(2, 0))?,
        vec!["LIVE_ACTIVATION_LOSS_LIMIT_REACHED".to_owned()]
    );

    // Process restart fences the holding LIVE session into NEEDS_RECONCILIATION.
    assert_eq!(
        desk.store
            .automation_require_restart_reconciliation(at(2, 1))?,
        1
    );
    desk.snapshot(at(2, 2))?;

    // Restart recovery must complete back to RUNNING even while the activation loss limit is tripped.
    let recovered = desk
        .store
        .automation_complete_restart_reconciliation_with_policy(&desk.session_id, at(2, 2), LIVE)?;
    assert_eq!(recovered.state, AutomationSessionState::Running);
    assert_eq!(recovered.recovery_reason, None);

    // After recovery, new BUY entries remain refused by the loss limit while a stop SELL is admitted and claimed.
    desk.entry_refused_then_exit_claimed(3, 900)
}

fn live_daily_loss_desk(label: &str) -> Result<(LiveDesk, UtcTimestamp), LabError> {
    let desk = LiveDesk::open(label, Some(10_000), LIVE)?;
    let t0 = UtcTimestamp::parse_rfc3339("2026-10-14T21:00:00Z")?;
    let mut risk: AutomationRiskPolicy = serde_json::from_str(
        &desk
            .store
            .connection
            .query_row(
                "SELECT risk_json FROM automation_sessions WHERE session_id=?1",
                [desk.session_id.as_str()],
                |row| row.get::<_, String>(0),
            )
            .map_err(sql_error)?,
    )
    .map_err(json_error)?;
    risk.max_daily_loss_krw = QuoteAmount::new(Decimal::from(2_000))?;
    desk.store
        .connection
        .execute(
            "UPDATE automation_sessions SET risk_json=?1, created_at_utc=?2, updated_at_utc=?2 WHERE session_id=?3",
            params![
                serde_json::to_string(&risk).map_err(json_error)?,
                t0.to_rfc3339(),
                desk.session_id.as_str()
            ],
        )
        .map_err(sql_error)?;
    desk.store
        .connection
        .execute(
            "UPDATE automation_strategy_capital_allocations SET valid_until_utc=?1 WHERE session_id=?2",
            params![
                UtcTimestamp(t0.0 + chrono::Duration::days(1)).to_rfc3339(),
                desk.session_id.as_str()
            ],
        )
        .map_err(sql_error)?;
    Ok((desk, t0))
}

fn record_live_decision(
    desk: &mut LiveDesk,
    open_rfc: &str,
    close_rfc: &str,
    price: i64,
    action: &str,
    seed: &str,
    received_at: UtcTimestamp,
) -> Result<(AutomationIntentId, CandleObservation), LabError> {
    let obs = completed_market_observation("KRW-BTC", open_rfc, close_rfc, Decimal::from(price))?;
    let intent_id = AutomationIntentId::from_seed(seed);
    assert!(desk.store.automation_record_decision(
        &desk.session_id,
        &obs,
        &format!(r#"{{"seed":"{seed}"}}"#),
        &intent_id,
        action,
        &serde_json::json!({"decision_time_utc": obs.candle.close_time_utc}),
        received_at,
    )?);
    Ok((intent_id, obs))
}

fn record_live_candle(
    desk: &mut LiveDesk,
    open_rfc: &str,
    close_rfc: &str,
    price: i64,
    received_at: UtcTimestamp,
) -> Result<(), LabError> {
    let obs = completed_market_observation("KRW-BTC", open_rfc, close_rfc, Decimal::from(price))?;
    assert!(
        desk.store
            .automation_record_candle(&desk.session_id, &obs, "{}", received_at)?
    );
    Ok(())
}

#[test]
fn live_daily_loss_limit_blocks_entry_today_and_resets_next_utc_day() -> Result<(), LabError> {
    let (mut desk, _t0) = live_daily_loss_desk("live-daily-loss-reset")?;
    let day1_open = UtcTimestamp::parse_rfc3339("2026-10-14T22:00:00Z")?;
    record_live_candle(
        &mut desk,
        "2026-10-14T21:00:00Z",
        "2026-10-14T22:00:00Z",
        1_000,
        day1_open,
    )?;
    desk.snapshot(day1_open)?;

    // Day 1 23:00 drops 1,000 -> 800: equity 108,000 (-2,000 KRW == max_daily_loss_krw < 10,000 activation limit).
    let d1_23_rec = UtcTimestamp::parse_rfc3339("2026-10-14T23:00:01Z")?;
    let d1_buy = record_live_decision(
        &mut desk,
        "2026-10-14T22:00:00Z",
        "2026-10-14T23:00:00Z",
        800,
        "BUY",
        "daily-loss-d1-buy",
        d1_23_rec,
    )?;
    desk.snapshot(d1_23_rec)?;
    let d1_risk = desk
        .store
        .automation_get_session_with_policy(&desk.session_id, d1_23_rec, LIVE)?
        .account_risk
        .expect("day 1 risk projection");
    assert!(d1_risk.effective_loss.admission_blocked);
    assert!(
        d1_risk
            .effective_loss
            .block_reasons
            .iter()
            .any(|r| r == "DAILY_LOSS_LIMIT_REACHED"),
        "{:?}",
        d1_risk.effective_loss.block_reasons
    );
    assert_eq!(
        d1_risk.risk.daily_loss_used_krw,
        Some(QuoteAmount::new(Decimal::from(2_000))?)
    );
    assert_eq!(
        d1_risk
            .day_baseline
            .as_ref()
            .and_then(|b| b.total_equity_krw),
        Some(QuoteAmount::new(Decimal::from(110_000))?),
        "day 1 baseline must remain immutable after later snapshots"
    );
    let d1_admit_at = UtcTimestamp::parse_rfc3339("2026-10-14T23:00:02Z")?;
    assert!(
        desk.admit(
            &d1_buy,
            backcraft_contracts::AutomationSide::Bid,
            d1_admit_at
        )
        .is_err(),
        "day 1 entry must be refused when daily loss limit is reached"
    );
    desk.store
        .automation_reject_intent(&d1_buy.0, "DAILY_LOSS_REFUSED", d1_admit_at)?;
    // Take a fresh Day 1 snapshot at 23:50Z so balance stays fresh at 00:00:01Z on Day 2
    // while Day 2 still has no opening snapshot of its own.
    desk.snapshot(UtcTimestamp::parse_rfc3339("2026-10-14T23:50:00Z")?)?;
    assert_day2_rollover_resets_daily_loss(&mut desk)
}

fn assert_day2_rollover_resets_daily_loss(desk: &mut LiveDesk) -> Result<(), LabError> {
    // UTC Day 2 rollover (2026-10-15T00:00:00Z): before a Day 2 snapshot, entry stays blocked.
    let d2_00_rec = UtcTimestamp::parse_rfc3339("2026-10-15T00:00:01Z")?;
    record_live_candle(
        desk,
        "2026-10-14T23:00:00Z",
        "2026-10-15T00:00:00Z",
        800,
        d2_00_rec,
    )?;
    assert!(
        desk.block_reasons(d2_00_rec)?
            .iter()
            .any(|r| r == "DAILY_START_BASELINE_MISSING")
    );
    // First fresh Day 2 snapshot records Day 2 starting equity (108,000 KRW) -> daily loss resets to 0.
    let d2_00_snap = UtcTimestamp::parse_rfc3339("2026-10-15T00:00:02Z")?;
    desk.snapshot(d2_00_snap)?;
    let d2_risk = desk
        .store
        .automation_get_session_with_policy(&desk.session_id, d2_00_snap, LIVE)?
        .account_risk
        .expect("day 2 risk projection");
    assert_eq!(
        d2_risk
            .day_baseline
            .as_ref()
            .and_then(|b| b.total_equity_krw),
        Some(QuoteAmount::new(Decimal::from(108_000))?)
    );
    assert_eq!(
        d2_risk.risk.daily_loss_used_krw,
        Some(QuoteAmount::new(Decimal::ZERO)?)
    );
    assert!(!d2_risk.effective_loss.admission_blocked);

    // Day 2 entry is permitted and claimable for send.
    let d2_01_rec = UtcTimestamp::parse_rfc3339("2026-10-15T01:00:01Z")?;
    let d2_buy = record_live_decision(
        desk,
        "2026-10-15T00:00:00Z",
        "2026-10-15T01:00:00Z",
        800,
        "BUY",
        "daily-loss-d2-buy",
        d2_01_rec,
    )?;
    desk.snapshot(d2_01_rec)?;
    let admitted = desk.admit(
        &d2_buy,
        backcraft_contracts::AutomationSide::Bid,
        UtcTimestamp::parse_rfc3339("2026-10-15T01:00:02Z")?,
    )?;
    assert_eq!(admitted.state, AutomationOrderState::Reserved);
    let claimed = desk.claim(
        &admitted,
        UtcTimestamp::parse_rfc3339("2026-10-15T01:00:03Z")?,
    )?;
    assert_eq!(
        claimed.request.client_identifier,
        admitted.client_identifier
    );
    Ok(())
}

#[test]
fn live_daily_loss_limit_reached_still_admits_and_claims_stop_exit() -> Result<(), LabError> {
    let (mut desk, _t0) = live_daily_loss_desk("live-daily-loss-exit")?;
    let day1_open = UtcTimestamp::parse_rfc3339("2026-10-14T22:00:00Z")?;
    let obs_d1_22 = completed_market_observation(
        "KRW-BTC",
        "2026-10-14T21:00:00Z",
        "2026-10-14T22:00:00Z",
        Decimal::from(1_000),
    )?;
    assert!(
        desk.store
            .automation_record_candle(&desk.session_id, &obs_d1_22, "{}", day1_open)?
    );
    desk.snapshot(day1_open)?;

    // Drop 1,000 -> 800 hits max_daily_loss_krw = 2,000 (while activation loss 2,000 < 10,000).
    let d1_23_rec = UtcTimestamp::parse_rfc3339("2026-10-14T23:00:01Z")?;
    let stop = record_live_decision(
        &mut desk,
        "2026-10-14T22:00:00Z",
        "2026-10-14T23:00:00Z",
        800,
        "SELL",
        "daily-loss-stop-exit",
        d1_23_rec,
    )?;
    desk.snapshot(d1_23_rec)?;
    let reasons = desk.block_reasons(d1_23_rec)?;
    assert!(
        reasons.iter().any(|r| r == "DAILY_LOSS_LIMIT_REACHED"),
        "expected DAILY_LOSS_LIMIT_REACHED, got {reasons:?}"
    );

    // Restart recovery must also complete back to RUNNING under DAILY_LOSS_LIMIT_REACHED.
    let restart_at = UtcTimestamp::parse_rfc3339("2026-10-14T23:00:02Z")?;
    assert_eq!(
        desk.store
            .automation_require_restart_reconciliation(restart_at)?,
        1
    );
    desk.snapshot(restart_at)?;
    let recovered = desk
        .store
        .automation_complete_restart_reconciliation_with_policy(
            &desk.session_id,
            restart_at,
            LIVE,
        )?;
    assert_eq!(recovered.state, AutomationSessionState::Running);

    // Stop-loss risk-reducing Ask passes both admission and send claim.
    let exit = desk.admit(
        &stop,
        backcraft_contracts::AutomationSide::Ask,
        UtcTimestamp::parse_rfc3339("2026-10-14T23:00:03Z")?,
    )?;
    assert_eq!(exit.state, AutomationOrderState::Reserved);
    let dispatch = desk.claim(&exit, UtcTimestamp::parse_rfc3339("2026-10-14T23:00:04Z")?)?;
    assert_eq!(dispatch.request.client_identifier, exit.client_identifier);
    Ok(())
}

fn balances_with_unmarked_eth() -> Vec<UpbitAccountBalance> {
    let mut balances = LiveDesk::balances();
    balances.push(UpbitAccountBalance {
        currency: "ETH".into(),
        balance: Decimal::ONE,
        locked: Decimal::ZERO,
        avg_buy_price: Decimal::from(3_000_000),
        avg_buy_price_modified: false,
        unit_currency: "KRW".into(),
    });
    balances
}

fn setup_live_desk_with_unmarked_eth(label: &str) -> Result<LiveDesk, LabError> {
    let mut desk = LiveDesk::open(label, Some(10_000), LIVE)?;
    let balances = balances_with_unmarked_eth();
    desk.candle(1, 1_000)?;
    desk.store.automation_record_account_snapshot_with_policy(
        &desk.identity,
        AutomationSessionMode::Live,
        at(1, 0),
        at(1, 0),
        &balances,
        LIVE,
    )?;
    Ok(desk)
}

fn assert_sell_admitted_and_buy_refused_with_unmarked_eth(
    desk: &mut LiveDesk,
    hour: u32,
) -> Result<(), LabError> {
    let balances = balances_with_unmarked_eth();
    let buy_obs = completed_market_observation(
        "KRW-BTC",
        &at(hour - 1, 0).to_rfc3339(),
        &at(hour, 0).to_rfc3339(),
        Decimal::from(950),
    )?;
    let buy_intent = AutomationIntentId::from_seed(&format!(
        "{}:unmarked-eth-buy:{hour}",
        desk.session_id.as_str()
    ));
    assert!(desk.store.automation_record_decision(
        &desk.session_id,
        &buy_obs,
        &format!(r#"{{"cursor":{hour}}}"#),
        &buy_intent,
        "BUY",
        &serde_json::json!({"decision_time_utc": at(hour, 0)}),
        at(hour, 1),
    )?);
    desk.store.automation_record_account_snapshot_with_policy(
        &desk.identity,
        AutomationSessionMode::Live,
        at(hour, 1),
        at(hour, 1),
        &balances,
        LIVE,
    )?;
    let refused = desk.admit(
        &(buy_intent.clone(), buy_obs),
        backcraft_contracts::AutomationSide::Bid,
        at(hour, 2),
    );
    assert!(
        refused.is_err(),
        "new BUY must be refused when another account coin has no fresh mark: {refused:?}"
    );
    desk.store
        .automation_reject_intent(&buy_intent, "UNMARKED_OTHER_COIN_REFUSAL", at(hour, 2))?;

    let sell_obs = completed_market_observation(
        "KRW-BTC",
        &at(hour, 0).to_rfc3339(),
        &at(hour + 1, 0).to_rfc3339(),
        Decimal::from(940),
    )?;
    let sell_intent = AutomationIntentId::from_seed(&format!(
        "{}:unmarked-eth-sell:{}",
        desk.session_id.as_str(),
        hour + 1
    ));
    assert!(desk.store.automation_record_decision(
        &desk.session_id,
        &sell_obs,
        &format!(r#"{{"cursor":{}}}"#, hour + 1),
        &sell_intent,
        "SELL",
        &serde_json::json!({"decision_time_utc": at(hour + 1, 0)}),
        at(hour + 1, 1),
    )?);
    desk.store.automation_record_account_snapshot_with_policy(
        &desk.identity,
        AutomationSessionMode::Live,
        at(hour + 1, 1),
        at(hour + 1, 1),
        &balances,
        LIVE,
    )?;
    let exit = desk.admit(
        &(sell_intent, sell_obs),
        backcraft_contracts::AutomationSide::Ask,
        at(hour + 1, 2),
    )?;
    assert_eq!(exit.state, AutomationOrderState::Reserved);
    let dispatch = desk.claim(&exit, at(hour + 1, 3))?;
    assert_eq!(dispatch.request.client_identifier, exit.client_identifier);
    Ok(())
}

#[test]
fn live_restart_recovery_with_unmarked_other_coin_recovers_admits_sell_and_refuses_buy()
-> Result<(), LabError> {
    let mut desk = setup_live_desk_with_unmarked_eth("live-restart-unmarked-eth")?;
    let balances = balances_with_unmarked_eth();
    assert_eq!(
        desk.store
            .automation_require_restart_reconciliation(at(1, 5))?,
        1
    );
    desk.store.automation_record_account_snapshot_with_policy(
        &desk.identity,
        AutomationSessionMode::Live,
        at(1, 10),
        at(1, 10),
        &balances,
        LIVE,
    )?;
    let recovered = desk
        .store
        .automation_complete_restart_reconciliation_with_policy(
            &desk.session_id,
            at(1, 10),
            LIVE,
        )?;
    assert_eq!(recovered.state, AutomationSessionState::Running);
    assert_sell_admitted_and_buy_refused_with_unmarked_eth(&mut desk, 2)
}

#[test]
fn live_order_recovery_with_unmarked_other_coin_recovers_admits_sell_and_refuses_buy()
-> Result<(), LabError> {
    let mut desk = setup_live_desk_with_unmarked_eth("live-order-rec-unmarked-eth")?;
    let balances = balances_with_unmarked_eth();
    desk.store
        .connection
        .execute(
            "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION',\
             recovery_reason='ORDER_READBACK_REQUIRED' WHERE session_id=?1",
            params![desk.session_id.as_str()],
        )
        .map_err(sql_error)?;
    desk.store.automation_record_account_snapshot_with_policy(
        &desk.identity,
        AutomationSessionMode::Live,
        at(1, 10),
        at(1, 10),
        &balances,
        LIVE,
    )?;
    let recovered = desk
        .store
        .automation_complete_order_reconciliation_with_policy(
            &desk.session_id,
            1,
            at(1, 10),
            LIVE,
        )?;
    assert_eq!(recovered.state, AutomationSessionState::Running);
    assert_sell_admitted_and_buy_refused_with_unmarked_eth(&mut desk, 2)
}
