//! The hard stop's scope (owner decisions 2026-12-16): an unreasoned pause
//! keeps it, an order-readback recovery does not, a base-coin surplus never
//! blocks it while a shortfall does, a stale mark on an owner coin does not
//! block it, and a LIVE start needs a stop and the entry book guard. A LIVE
//! session with no capital allocation bound never buys and sells only its
//! own coins.

use super::capital_allocation_tests::before_allocation_was_required;
use super::tests::{
    baseline_test_risk_policy, completed_market_observation, insert_test_candle,
    seed_live_automation_session,
};
use super::*;
use backcraft_contracts::AutomationSessionId;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static ROOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const POLICY: LiveExecutionPolicy = LiveExecutionPolicy::OperatorEnabled;
/// The stop bar closes at 13:00, one hour after the fixture start.
const STOP_BAR: i64 = 3_600;

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn coin(currency: &str, amount: i64) -> UpbitAccountBalance {
    UpbitAccountBalance {
        currency: currency.into(),
        balance: Decimal::from(amount),
        locked: Decimal::ZERO,
        avg_buy_price: Decimal::ZERO,
        avg_buy_price_modified: false,
        unit_currency: "KRW".into(),
    }
}

fn rules(now: UtcTimestamp) -> VerifiedMarketRules {
    VerifiedMarketRules {
        market: "KRW-BTC".into(),
        source_mode: AutomationSessionMode::Live,
        observed_at_utc: now,
        state: "active".into(),
        bid_types: vec!["price".into()],
        ask_types: vec!["market".into()],
        bid_fee: Decimal::new(5, 4),
        ask_fee: Decimal::new(5, 4),
        bid_min_total: Decimal::from(5_000),
        ask_min_total: Decimal::from(5_000),
        max_total: Decimal::from(1_000_000),
        bid_price_unit: None,
        ask_price_unit: None,
    }
}

/// The guarded LIVE risk of every session here: a 5% hard stop and the
/// approved entry book guard.
fn desk_risk() -> Result<AutomationRiskPolicy, LabError> {
    let mut risk = baseline_test_risk_policy()?;
    risk.activation_loss_limit_krw = Some(QuoteAmount::new(Decimal::from(50_000))?);
    risk.hard_stop_loss_bps = Some(500);
    risk.max_orderbook_age_seconds = Some(5);
    risk.max_spread_bps = Some(30);
    risk.max_estimated_slippage_bps = Some(30);
    Ok(risk)
}

/// A RUNNING LIVE session with no capital allocation bound, holding 1,000
/// BTC bought at 10 KRW before an allocation was required, with a 5% hard
/// stop, on an account whose reads agree with the ledger.
struct Desk {
    store: Store,
    account: String,
    session: AutomationSessionId,
    start: UtcTimestamp,
    /// Coins the owner holds beside the session, in every read.
    owner: Vec<UpbitAccountBalance>,
    _root: TempRoot,
}

impl Desk {
    fn holding(name: &str) -> Result<Self, LabError> {
        Self::holding_beside(name, &[])
    }

    /// Each `owner` coin is marked once, at the activation read, by a STOPPED
    /// session of its market; no later mark arrives.
    fn holding_beside(name: &str, owner: &[UpbitAccountBalance]) -> Result<Self, LabError> {
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-protective-exit-{name}-{}-{}",
            std::process::id(),
            ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).map_err(|error| LabError::Internal(error.to_string()))?;
        let root = TempRoot(root);
        let mut store = Store::open(&root.0)?;
        let account = format!("live:upbit:{}", "a".repeat(64));
        let start = UtcTimestamp::parse_rfc3339("2026-10-15T12:00:00Z")?;
        store.apply_trading_control(
            backcraft_upbit::upbit::control::TradingControlAction::Start,
            "protective-exit-control-start",
            0,
            backcraft_upbit::upbit::control::ControlDecisionContext {
                live_trading_enabled: true,
                approval_valid: true,
            },
            &start.to_rfc3339(),
        )?;
        let risk = desk_risk()?;
        let session =
            seed_live_automation_session(&mut store, "protective-session", &account, &risk, start)?;
        for held in owner {
            let marking = seed_live_automation_session(
                &mut store,
                &format!("owner-{}-marks", held.currency),
                &account,
                &risk,
                start,
            )?;
            let coin_market = format!("KRW-{}", held.currency);
            store
                .connection
                .execute(
                    "UPDATE automation_sessions SET market=?1,state='STOPPED' WHERE session_id=?2",
                    params![coin_market, marking.as_str()],
                )
                .map_err(sql_error)?;
            let mark = completed_market_observation(
                &coin_market,
                "2026-10-15T11:00:00Z",
                "2026-10-15T12:00:00Z",
                Decimal::from(1_000),
            )?;
            insert_test_candle(&mut store, &marking, &mark)?;
        }
        let mut desk = Self {
            store,
            account,
            session,
            start,
            owner: owner.to_vec(),
            _root: root,
        };
        desk.record(0, &[coin("KRW", 100_000)])?;
        desk.fill_entry()?;
        desk.record(10, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
        Ok(desk)
    }

    fn at(&self, seconds: i64) -> UtcTimestamp {
        UtcTimestamp(self.start.0 + chrono::Duration::seconds(seconds))
    }

    fn record(&mut self, seconds: i64, balances: &[UpbitAccountBalance]) -> Result<(), LabError> {
        let at = self.at(seconds);
        let account = self.account.clone();
        let balances = [balances, &self.owner].concat();
        self.store.automation_record_account_snapshot_with_policy(
            &account,
            AutomationSessionMode::Live,
            at,
            at,
            &balances,
            POLICY,
        )
    }

    fn set_state(&self, state: &str, reason: Option<&str>) -> Result<(), LabError> {
        self.store
            .connection
            .execute(
                "UPDATE automation_sessions SET state=?1,recovery_reason=?2 WHERE session_id=?3",
                params![state, reason, self.session.as_str()],
            )
            .map_err(sql_error)?;
        Ok(())
    }

    /// An explicit Pause, as the owner or the AI sends it.
    fn pause(&mut self, seconds: i64) -> Result<(), LabError> {
        let view = self.store.automation_get_session_with_policy(
            &self.session,
            self.at(seconds),
            POLICY,
        )?;
        let paused = self.store.automation_write_with_policy(
            &AutomationSessionWrite::Pause {
                request_id: RequestId::new(format!("protective-pause-{seconds}"))?,
                session_id: self.session.clone(),
                expected_sequence: view.sequence,
            },
            None,
            None,
            self.at(seconds),
            POLICY,
        )?;
        assert_eq!(paused.session.state, AutomationSessionState::Paused);
        Ok(())
    }

    fn claim(&mut self, order: &AutomationOrderView, seconds: i64) -> Result<(), LabError> {
        let dispatch = self.store.automation_claim_order_for_send_with_policy(
            &order.client_identifier,
            &rules(self.at(seconds)),
            self.at(seconds),
            POLICY,
        )?;
        assert_eq!(
            dispatch.request.side,
            backcraft_contracts::AutomationSide::Ask
        );
        Ok(())
    }

    /// What the session view reports: the stop armed, the dashboard's loss
    /// waiver for it, and whether entries stay refused.
    fn reading(&self, seconds: i64) -> Result<(bool, bool, bool), LabError> {
        let view = self.store.automation_get_session_with_policy(
            &self.session,
            self.at(seconds),
            POLICY,
        )?;
        let armed = view
            .protection
            .is_some_and(|protection| protection.protection_active);
        let (_, waiver) = self.store.automation_protection_evidence(&view)?;
        let entries_refused = view.account_risk.as_ref().is_some_and(|risk| {
            risk.admission_block_reasons
                .iter()
                .any(|reason| reason == "SESSION_NOT_RUNNING")
                && !risk.capabilities.can_submit_orders
        });
        Ok((armed, waiver, entries_refused))
    }

    fn state(&self) -> Result<(String, Option<String>), LabError> {
        self.store
            .connection
            .query_row(
                "SELECT state,recovery_reason FROM automation_sessions WHERE session_id=?1",
                [self.session.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)
    }

    /// A 10,000 KRW market buy on the 11:00-12:00 bar at 10 KRW, filled.
    fn fill_entry(&mut self) -> Result<(), LabError> {
        let now = self.at(5);
        self.store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,\
                 last_feed_received_at_utc=?2 WHERE session_id=?3",
                params![
                    "2026-10-15T11:00:00Z",
                    now.to_rfc3339(),
                    self.session.as_str()
                ],
            )
            .map_err(sql_error)?;
        let observation = completed_market_observation(
            "KRW-BTC",
            "2026-10-15T11:00:00Z",
            "2026-10-15T12:00:00Z",
            Decimal::from(10),
        )?;
        let intent_id = AutomationIntentId::from_seed("protective-entry");
        let evaluation = strategy_evaluation(&observation);
        self.store.automation_record_decision(
            &self.session,
            &observation,
            r#"{"cursor":1}"#,
            &intent_id,
            "BUY",
            &evaluation,
            now,
        )?;
        let admission = market_order(
            &self.session,
            &intent_id,
            &observation,
            AutomationOrderKind::MarketBuy {
                budget: QuoteAmount::new(Decimal::from(10_000))?,
            },
            evaluation,
            now,
        )?;
        let (account, session) = (self.account.clone(), self.session.clone());
        let order =
            before_allocation_was_required(&mut self.store, &account, &session, now, |store| {
                store.automation_admit_order_with_policy(admission, now, POLICY)
            })?;
        let identifier = order.client_identifier.as_str().to_owned();
        let recorded = self.at(9).to_rfc3339();
        self.store
            .connection
            .execute_batch(&format!(
                "UPDATE automation_orders SET state='FILLED',executed_volume='1000',remaining_volume='0',\
                     paid_fee_krw='0',remaining_fee_krw='0',trades_count=1,updated_at_utc='{recorded}' \
                   WHERE client_identifier='{identifier}';
                 UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{recorded}' \
                   WHERE client_identifier='{identifier}';
                 UPDATE automation_intents SET state='ORDER_RECONCILED' \
                   WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
                 INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                     volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
                   VALUES ('protective-entry-fill','{identifier}','{session}','KRW-BTC','BID','10','1000',\
                           '10000','{recorded}','fixture','{recorded}');",
                session = self.session.as_str(),
            ))
            .map_err(sql_error)
    }

    /// Record `session`'s `action` on the H1 bar closing `close` seconds
    /// after the start at `price` KRW, as received 5 seconds later.
    fn decide(
        &mut self,
        session: &AutomationSessionId,
        seed: &str,
        action: &str,
        close: i64,
        price: i64,
        evaluation: fn(&CandleObservation) -> serde_json::Value,
    ) -> Result<(AutomationIntentId, CandleObservation), LabError> {
        let observation = completed_market_observation(
            "KRW-BTC",
            &self.at(close - 3_600).to_rfc3339(),
            &self.at(close).to_rfc3339(),
            Decimal::from(price),
        )?;
        let intent_id = AutomationIntentId::from_seed(seed);
        self.store.automation_record_decision(
            session,
            &observation,
            &format!(r#"{{"cursor":{}}}"#, close / 3_600 + 1),
            &intent_id,
            action,
            &evaluation(&observation),
            self.at(close + 5),
        )?;
        Ok((intent_id, observation))
    }

    /// Record the hard-stop SELL decision on the 12:00-13:00 bar closing at 9 KRW.
    fn decide_stop(&mut self) -> Result<(AutomationIntentId, CandleObservation), LabError> {
        let session = self.session.clone();
        self.decide(
            &session,
            "protective-stop",
            "SELL",
            STOP_BAR,
            9,
            stop_evaluation,
        )
    }

    fn admit_stop(
        &mut self,
        intent_id: &AutomationIntentId,
        observation: &CandleObservation,
        volume: i64,
    ) -> Result<AutomationOrderView, LabError> {
        let now = self.at(STOP_BAR + 7);
        let admission = market_order(
            &self.session,
            intent_id,
            observation,
            AutomationOrderKind::MarketSell {
                volume: AssetQuantity::new(Decimal::from(volume))?,
            },
            stop_evaluation(observation),
            now,
        )?;
        self.store
            .automation_admit_protective_exit_with_policy(admission, now, POLICY)
    }
}

/// A market order of `session` at the bar's close, with the venue's
/// 0.05% fee reserved.
fn market_order(
    session: &AutomationSessionId,
    intent_id: &AutomationIntentId,
    observation: &CandleObservation,
    order: AutomationOrderKind,
    evaluation_json: serde_json::Value,
    now: UtcTimestamp,
) -> Result<AutomationOrderAdmission, LabError> {
    let fee = Decimal::new(5, 4);
    let (side, notional, quote_reserve, asset_reserve) = match &order {
        AutomationOrderKind::MarketBuy { budget } => (
            backcraft_contracts::AutomationSide::Bid,
            budget.get(),
            budget.get() * (Decimal::ONE + fee),
            Decimal::ZERO,
        ),
        AutomationOrderKind::MarketSell { volume } => (
            backcraft_contracts::AutomationSide::Ask,
            volume.get() * observation.candle.close.get(),
            Decimal::ZERO,
            volume.get(),
        ),
        AutomationOrderKind::Limit { .. } => {
            return Err(LabError::Internal("the desk sends market orders".into()));
        }
    };
    Ok(AutomationOrderAdmission {
        session_id: session.clone(),
        intent_id: intent_id.clone(),
        request: AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(intent_id),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side,
            order,
        },
        decision_mark: observation.candle.close,
        decision_time: observation.candle.close_time_utc,
        requested_notional: QuoteAmount::new(notional)?,
        quote_reserve: QuoteAmount::new(quote_reserve)?,
        asset_currency: "BTC".into(),
        asset_reserve: AssetQuantity::new(asset_reserve)?,
        fee_reserve: QuoteAmount::new(notional * fee)?,
        rules: rules(now),
        evaluation_json,
    })
}

fn strategy_evaluation(observation: &CandleObservation) -> serde_json::Value {
    serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc.to_rfc3339(),
    })
}

fn stop_evaluation(observation: &CandleObservation) -> serde_json::Value {
    serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc.to_rfc3339(),
        PROTECTIVE_EXIT_MARKER: {"hard_stop_loss_bps": 500},
    })
}

/// H1: a session paused with no recovery reason (an explicit Pause, or a
/// fence cleared to PAUSED) keeps its hard stop: the decision is recorded,
/// the sell admitted and claimed for send, and nothing strands it.
#[test]
fn a_paused_session_with_no_recovery_reason_keeps_its_hard_stop() -> Result<(), LabError> {
    let mut desk = Desk::holding("paused")?;
    desk.pause(20)?;
    desk.record(STOP_BAR + 4, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    assert_eq!(desk.state()?, ("PAUSED".to_owned(), None));

    let (intent, observation) = desk.decide_stop()?;
    let (armed, _, entries_refused) = desk.reading(STOP_BAR + 6)?;
    assert!(armed && entries_refused, "stop armed, entries refused");
    let facts = desk.store.automation_protective_exit_facts(
        &desk.session,
        backcraft_contracts::PriceKrw::new(Decimal::from(9))?,
        desk.at(STOP_BAR + 6),
    )?;
    assert_eq!(facts.sellable_quantity.get(), Decimal::from(1_000));
    let order = desk.admit_stop(&intent, &observation, 1_000)?;
    assert_eq!(
        desk.store
            .automation_release_stranded_protective_exits(&desk.session, desk.at(STOP_BAR + 8))?,
        0,
        "the live stop of a session still in scope is not stranded"
    );
    let dispatch = desk.store.automation_claim_order_for_send_with_policy(
        &order.client_identifier,
        &rules(desk.at(STOP_BAR + 9)),
        desk.at(STOP_BAR + 9),
        POLICY,
    )?;
    assert_eq!(
        dispatch.request.side,
        backcraft_contracts::AutomationSide::Ask
    );
    assert_eq!(desk.state()?, ("PAUSED".to_owned(), None));
    Ok(())
}

/// H1: a PAUSED session whose own order's venue state is unknown has no
/// stop, and what a stop left behind there is released.
#[test]
fn a_paused_session_awaiting_order_readback_gets_no_hard_stop() -> Result<(), LabError> {
    let mut desk = Desk::holding("readback")?;
    desk.record(STOP_BAR + 4, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    desk.set_state("PAUSED", Some("ORDER_READBACK_REQUIRED"))?;
    let refused = desk.store.automation_protective_exit_facts(
        &desk.session,
        backcraft_contracts::PriceKrw::new(Decimal::from(9))?,
        desk.at(STOP_BAR + 6),
    );
    assert!(matches!(refused, Err(LabError::Conflict(_))), "{refused:?}");
    assert!(!desk.reading(STOP_BAR + 6)?.0, "no stop is reported armed");

    // Decided in scope, then moved out of it before the admission.
    desk.set_state("PAUSED", None)?;
    let (intent, observation) = desk.decide_stop()?;
    desk.set_state("PAUSED", Some("ORDER_READBACK_REQUIRED"))?;
    let admission = desk.admit_stop(&intent, &observation, 1_000);
    assert!(
        matches!(admission, Err(LabError::Conflict(_))),
        "{admission:?}"
    );

    // Admitted in scope, then moved out of it before the send.
    desk.set_state("PAUSED", None)?;
    let order = desk.admit_stop(&intent, &observation, 1_000)?;
    desk.set_state("PAUSED", Some("ORDER_READBACK_REQUIRED"))?;
    let claim = desk.store.automation_claim_order_for_send_with_policy(
        &order.client_identifier,
        &rules(desk.at(STOP_BAR + 9)),
        desk.at(STOP_BAR + 9),
        POLICY,
    );
    assert!(matches!(claim, Err(LabError::Conflict(_))), "{claim:?}");
    assert_eq!(
        desk.store
            .automation_release_stranded_protective_exits(&desk.session, desk.at(STOP_BAR + 10))?,
        1
    );
    Ok(())
}

/// H3: under the account-flow fence, coins the owner added on the venue do
/// not block the stop, which sells only the session's own quantity; a venue
/// total below the ledger (perhaps a missed own sell fill) refuses.
#[test]
fn a_base_surplus_sells_only_the_session_quantity_and_a_shortfall_refuses() -> Result<(), LabError>
{
    let mut desk = Desk::holding("surplus")?;
    let surplus = desk.record(STOP_BAR + 4, &[coin("BTC", 1_300), coin("KRW", 90_000)]);
    assert!(surplus.is_err(), "an unexplained coin inflow fences");
    assert_eq!(
        desk.state()?,
        (
            "NEEDS_RECONCILIATION".to_owned(),
            Some(ACCOUNT_FLOW_RECONCILIATION_REASON.to_owned())
        )
    );
    let (intent, observation) = desk.decide_stop()?;
    let mark = backcraft_contracts::PriceKrw::new(Decimal::from(9))?;
    let facts =
        desk.store
            .automation_protective_exit_facts(&desk.session, mark, desk.at(STOP_BAR + 5))?;
    assert_eq!(facts.session_quantity.get(), Decimal::from(1_000));
    assert_eq!(facts.sellable_quantity.get(), Decimal::from(1_000));

    // A shortfall refuses both the facts and the admission.
    let shortfall = desk.record(STOP_BAR + 6, &[coin("BTC", 999), coin("KRW", 90_000)]);
    assert!(shortfall.is_err());
    let refused =
        desk.store
            .automation_protective_exit_facts(&desk.session, mark, desk.at(STOP_BAR + 6));
    assert!(
        matches!(&refused, Err(LabError::Conflict(reason)) if reason.contains("below the ledger")),
        "{refused:?}"
    );
    let refused = desk.admit_stop(&intent, &observation, 1_000);
    assert!(matches!(refused, Err(LabError::Conflict(_))), "{refused:?}");

    // Back to the surplus: exactly the session's quantity is admitted and claimed.
    let _ = desk.record(STOP_BAR + 7, &[coin("BTC", 1_300), coin("KRW", 90_000)]);
    let over = desk.admit_stop(&intent, &observation, 1_001);
    assert!(matches!(over, Err(LabError::Conflict(_))), "{over:?}");
    let order = desk.admit_stop(&intent, &observation, 1_000)?;
    let dispatch = desk.store.automation_claim_order_for_send_with_policy(
        &order.client_identifier,
        &rules(desk.at(STOP_BAR + 8)),
        desk.at(STOP_BAR + 8),
        POLICY,
    )?;
    assert_eq!(
        dispatch.request.order,
        AutomationOrderKind::MarketSell {
            volume: AssetQuantity::new(Decimal::from(1_000))?
        }
    );
    Ok(())
}

/// H2: a LIVE start names every missing exit guarantee, and a complete LIVE
/// risk passes this check.
#[test]
fn a_live_start_requires_a_hard_stop_and_the_entry_book_guard() -> Result<(), LabError> {
    let mut desk = Desk::holding("start")?;
    let policy_ref: PolicyRevisionRef = desk
        .store
        .connection
        .query_row(
            "SELECT policy_ref_json FROM automation_sessions WHERE session_id=?1",
            [desk.session.as_str()],
            |row| row.get::<_, String>(0),
        )
        .map_err(sql_error)
        .and_then(|json| serde_json::from_str(&json).map_err(json_error))?;
    let start =
        |raw: &str, risk: AutomationRiskPolicy| -> Result<AutomationSessionWrite, LabError> {
            Ok(AutomationSessionWrite::Start {
                request_id: RequestId::new(raw)?,
                policy_ref: policy_ref.clone(),
                market: MarketId::parse_upbit("KRW-BTC")?,
                decision_interval: backcraft_contracts::CandleInterval::H1,
                mode: AutomationSessionMode::Live,
                risk,
                active_from: None,
                active_until: None,
                approval_id: None,
            })
        };
    let bare = baseline_test_risk_policy()?;
    let account = Some(desk.account.clone());
    let refused = desk.store.automation_write_with_policy(
        &start("start-bare", bare.clone())?,
        None,
        account.clone(),
        desk.at(20),
        POLICY,
    );
    let message = refused
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(
        message.contains(
            "requires risk hard_stop_loss_bps, max_orderbook_age_seconds, max_spread_bps, max_estimated_slippage_bps;"
        ),
        "{message}"
    );

    let mut stop_only = bare;
    stop_only.hard_stop_loss_bps = Some(300);
    let refused = desk.store.automation_write_with_policy(
        &start("start-stop-only", stop_only.clone())?,
        None,
        account.clone(),
        desk.at(21),
        POLICY,
    );
    let message = refused
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(
        message.contains(
            "requires risk max_orderbook_age_seconds, max_spread_bps, max_estimated_slippage_bps;"
        ),
        "{message}"
    );

    let mut complete = stop_only;
    complete.max_orderbook_age_seconds = Some(5);
    complete.max_spread_bps = Some(30);
    complete.max_estimated_slippage_bps = Some(30);
    let past_the_gate = desk.store.automation_write_with_policy(
        &start("start-complete", complete)?,
        None,
        account,
        desk.at(22),
        POLICY,
    );
    let message = past_the_gate
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(message.contains("exact frozen policy"), "{message}");
    Ok(())
}

/// An explicit Pause under the account-flow fence keeps the flow reason and
/// keeps the stop: the session is due, records the bar and its stop, and is
/// admitted and claimed; a strategy BUY or SELL is never recorded.
#[test]
fn a_session_paused_under_the_fence_keeps_its_hard_stop_and_no_strategy_decision()
-> Result<(), LabError> {
    let mut desk = Desk::holding("paused-fenced")?;
    let surplus = desk.record(STOP_BAR + 3, &[coin("BTC", 1_300), coin("KRW", 90_000)]);
    assert!(surplus.is_err(), "an unexplained coin inflow fences");
    desk.pause(STOP_BAR + 4)?;
    let fenced_pause = (
        "PAUSED".to_owned(),
        Some(ACCOUNT_FLOW_RECONCILIATION_REASON.to_owned()),
    );
    assert_eq!(desk.state()?, fenced_pause);
    let due =
        desk.store
            .automation_due_sessions_with_policy(desk.at(STOP_BAR + 4), 10, None, POLICY)?;
    assert!(
        due.sessions
            .iter()
            .any(|record| record.view.session_id == desk.session)
    );

    let observation = completed_market_observation(
        "KRW-BTC",
        "2026-10-15T12:00:00Z",
        "2026-10-15T13:00:00Z",
        Decimal::from(9),
    )?;
    for (seed, action) in [("strategy-buy", "BUY"), ("strategy-sell", "SELL")] {
        let strategy = desk.store.automation_record_decision(
            &desk.session,
            &observation,
            r#"{"cursor":2}"#,
            &AutomationIntentId::from_seed(seed),
            action,
            &serde_json::json!({"decision_time_utc": observation.candle.close_time_utc.to_rfc3339()}),
            desk.at(STOP_BAR + 5),
        );
        assert!(
            matches!(&strategy, Err(LabError::Conflict(reason)) if reason.contains("no trade decision")),
            "{action}: {strategy:?}"
        );
    }

    let (intent, observation) = desk.decide_stop()?;
    assert_eq!(desk.reading(STOP_BAR + 6)?, (true, true, true));
    let facts = desk.store.automation_protective_exit_facts(
        &desk.session,
        backcraft_contracts::PriceKrw::new(Decimal::from(9))?,
        desk.at(STOP_BAR + 6),
    )?;
    assert_eq!(facts.sellable_quantity.get(), Decimal::from(1_000));
    let order = desk.admit_stop(&intent, &observation, 1_000)?;
    assert_eq!(
        desk.store
            .automation_release_stranded_protective_exits(&desk.session, desk.at(STOP_BAR + 8))?,
        0
    );
    desk.claim(&order, STOP_BAR + 8)?;
    assert_eq!(desk.state()?, fenced_pause);
    Ok(())
}

/// A paused session's stop is not refused for an unverified activation
/// reference: the same stop while RUNNING is an ordinary reducing exit that
/// waives it, so the pause must not take the stop away.
#[test]
fn a_paused_stop_is_not_refused_for_an_unverified_activation_reference() -> Result<(), LabError> {
    let mut desk = Desk::holding("paused-reference")?;
    desk.pause(20)?;
    desk.record(STOP_BAR + 4, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    let (intent, observation) = desk.decide_stop()?;
    // As captured while a held coin had no finalized mark yet.
    let pending = StoredLiveActivationValuation::PendingMarks {
        reason: "fixture: a held coin had no finalized mark".into(),
    };
    desk.store
        .connection
        .execute(
            "UPDATE automation_live_activation_references SET valuation_state='PENDING_MARKS',\
             valuation_json=?1,valuation_digest=?2,reference_equity_krw=NULL WHERE account_identity=?3",
            params![
                serde_json::to_string(&pending).map_err(json_error)?,
                ContentHash::of_value(&pending)?.as_str(),
                desk.account.as_str()
            ],
        )
        .map_err(sql_error)?;
    let blocks = desk
        .store
        .automation_get_session_with_policy(&desk.session, desk.at(STOP_BAR + 6), POLICY)?
        .account_risk
        .ok_or_else(|| LabError::DataCorrupt("LIVE risk projection missing".into()))?
        .effective_loss
        .block_reasons;
    assert_eq!(
        blocks,
        vec!["LIVE_ACTIVATION_REFERENCE_MARKS_PENDING".to_owned()]
    );
    let order = desk.admit_stop(&intent, &observation, 1_000)?;
    desk.claim(&order, STOP_BAR + 9)?;
    Ok(())
}

/// A paused stop is not refused for a stale current mark: a coin the owner
/// holds with no running session of its market gets no new mark, so the
/// activation loss check cannot value the account, while the stop's own bar,
/// feed and account read are fresh.
#[test]
fn a_paused_stop_is_not_refused_for_a_stale_mark_on_an_owner_coin() -> Result<(), LabError> {
    let mut desk = Desk::holding_beside("owner-coin", &[coin("XRP", 5)])?;
    desk.pause(20)?;
    desk.record(STOP_BAR + 4, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    let (intent, observation) = desk.decide_stop()?;
    let blocks = desk
        .store
        .automation_get_session_with_policy(&desk.session, desk.at(STOP_BAR + 6), POLICY)?
        .account_risk
        .ok_or_else(|| LabError::DataCorrupt("LIVE risk projection missing".into()))?
        .effective_loss
        .block_reasons;
    assert_eq!(
        blocks,
        vec!["LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH".to_owned()]
    );
    let order = desk.admit_stop(&intent, &observation, 1_000)?;
    desk.claim(&order, STOP_BAR + 9)?;
    Ok(())
}

/// A LIVE session with no capital allocation bound never buys
/// (`CAPITAL_ALLOCATION_REQUIRED`), and still sells its own coins.
#[test]
fn an_unallocated_live_session_never_buys_and_still_sells_its_own_coins() -> Result<(), LabError> {
    let mut desk = Desk::holding("unallocated")?;
    let session = desk.session.clone();
    desk.record(STOP_BAR + 4, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    let (buy, observation) = desk.decide(
        &session,
        "unallocated-buy",
        "BUY",
        STOP_BAR,
        9,
        strategy_evaluation,
    )?;
    let now = desk.at(STOP_BAR + 7);
    let admission = market_order(
        &session,
        &buy,
        &observation,
        AutomationOrderKind::MarketBuy {
            budget: QuoteAmount::new(Decimal::from(10_000))?,
        },
        strategy_evaluation(&observation),
        now,
    )?;
    let refused = desk
        .store
        .automation_admit_order_with_policy(admission, now, POLICY);
    assert!(
        matches!(&refused, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("CAPITAL_ALLOCATION_REQUIRED:")),
        "{refused:?}"
    );
    desk.store
        .automation_reject_intent(&buy, "CAPITAL_ALLOCATION_REQUIRED", now)?;

    let bar = STOP_BAR + 3_600;
    desk.record(bar + 4, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    let (sell, observation) = desk.decide(
        &session,
        "unallocated-sell",
        "SELL",
        bar,
        9,
        strategy_evaluation,
    )?;
    let now = desk.at(bar + 7);
    let admission = market_order(
        &session,
        &sell,
        &observation,
        AutomationOrderKind::MarketSell {
            volume: AssetQuantity::new(Decimal::from(1_000))?,
        },
        strategy_evaluation(&observation),
        now,
    )?;
    let order = desk
        .store
        .automation_admit_order_with_policy(admission, now, POLICY)?;
    assert_eq!(order.state, AutomationOrderState::Reserved);
    Ok(())
}

/// A LIVE session with no allocation bound sells only its own fills: the
/// coins a stopped session of the account still holds are not its to sell,
/// although the account read shows them free and agrees with the ledger.
#[test]
fn an_unallocated_live_session_cannot_sell_coins_a_stopped_session_holds() -> Result<(), LabError> {
    let mut desk = Desk::holding("stopped-holder")?;
    desk.set_state("STOPPED", None)?;
    let sibling = seed_live_automation_session(
        &mut desk.store,
        "unallocated-sibling",
        &desk.account.clone(),
        &desk_risk()?,
        desk.start,
    )?;
    desk.record(STOP_BAR + 4, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    let (sell, observation) = desk.decide(
        &sibling,
        "sibling-sell",
        "SELL",
        STOP_BAR,
        9,
        strategy_evaluation,
    )?;
    let now = desk.at(STOP_BAR + 7);
    let admission = market_order(
        &sibling,
        &sell,
        &observation,
        AutomationOrderKind::MarketSell {
            volume: AssetQuantity::new(Decimal::from(1_000))?,
        },
        strategy_evaluation(&observation),
        now,
    )?;
    let refused = desk
        .store
        .automation_admit_order_with_policy(admission, now, POLICY);
    assert!(
        matches!(&refused, Err(LabError::Conflict(reason))
            if reason.starts_with("MANUAL_HOLDING_PROTECTED:")),
        "{refused:?}"
    );
    Ok(())
}

/// A BUY reserved before a LIVE BUY needed an allocation is released at the
/// send claim, never sent.
#[test]
fn a_reserved_buy_of_an_unallocated_live_session_is_released_at_the_claim() -> Result<(), LabError>
{
    let mut desk = Desk::holding("unallocated-claim")?;
    let session = desk.session.clone();
    desk.record(STOP_BAR + 4, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    let (buy, observation) = desk.decide(
        &session,
        "reserved-buy",
        "BUY",
        STOP_BAR,
        9,
        strategy_evaluation,
    )?;
    let now = desk.at(STOP_BAR + 7);
    let admission = market_order(
        &session,
        &buy,
        &observation,
        AutomationOrderKind::MarketBuy {
            budget: QuoteAmount::new(Decimal::from(10_000))?,
        },
        strategy_evaluation(&observation),
        now,
    )?;
    let account = desk.account.clone();
    let order =
        before_allocation_was_required(&mut desk.store, &account, &session, now, |store| {
            store.automation_admit_order_with_policy(admission, now, POLICY)
        })?;
    let claim = desk.store.automation_claim_order_for_send_with_policy(
        &order.client_identifier,
        &rules(desk.at(STOP_BAR + 8)),
        desk.at(STOP_BAR + 8),
        POLICY,
    );
    assert!(
        matches!(&claim, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("CAPITAL_ALLOCATION_REQUIRED:")),
        "{claim:?}"
    );
    let state: String = desk
        .store
        .connection
        .query_row(
            "SELECT state FROM automation_orders WHERE client_identifier=?1",
            [order.client_identifier.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    assert_eq!(state, "REJECTED");
    Ok(())
}
