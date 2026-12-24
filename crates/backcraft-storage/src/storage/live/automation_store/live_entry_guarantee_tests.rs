//! A LIVE session without the exit guarantee is exit-only (every BUY is
//! refused at admission and at its send claim, its SELL and hard stop still
//! admitted and claimed), and a LIVE Start under an inactive trading-control
//! grant creates no session at all.

use super::protective_exit::PROTECTIVE_EXIT_MARKER;
use super::tests::{
    baseline_test_risk_policy, bind_test_allocation, completed_market_observation,
    seed_live_automation_session, test_frozen_policy,
};
use super::*;
use crate::storage::test_support::TempRoot;
use backcraft_contracts::{AutomationRequestReadbackState, AutomationSessionId};

const POLICY: LiveExecutionPolicy = LiveExecutionPolicy::OperatorEnabled;

fn open(name: &str) -> Result<(Store, TempRoot), LabError> {
    let root = TempRoot::new(&format!("live-entry-guarantee-{name}"));
    Ok((Store::open(&root.0)?, root))
}

fn start_trading_control(store: &mut Store, at: UtcTimestamp) -> Result<(), LabError> {
    store
        .apply_trading_control(
            backcraft_upbit::upbit::control::TradingControlAction::Start,
            "live-entry-guarantee-control-start",
            0,
            backcraft_upbit::upbit::control::ControlDecisionContext {
                live_trading_enabled: true,
                approval_valid: true,
            },
            &at.to_rfc3339(),
        )
        .map(|_| ())
}

fn account() -> String {
    format!("live:upbit:{}", "a".repeat(64))
}

fn at(seconds: i64) -> Result<UtcTimestamp, LabError> {
    let start = UtcTimestamp::parse_rfc3339("2026-10-15T12:00:00Z")?;
    Ok(UtcTimestamp(start.0 + chrono::Duration::seconds(seconds)))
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

fn guarded_risk() -> Result<AutomationRiskPolicy, LabError> {
    let mut risk = baseline_test_risk_policy()?;
    risk.activation_loss_limit_krw = Some(QuoteAmount::new(Decimal::from(50_000))?);
    risk.hard_stop_loss_bps = Some(500);
    risk.max_orderbook_age_seconds = Some(5);
    risk.max_spread_bps = Some(30);
    risk.max_estimated_slippage_bps = Some(30);
    Ok(risk)
}

fn record(
    store: &mut Store,
    seconds: i64,
    balances: &[UpbitAccountBalance],
) -> Result<(), LabError> {
    let now = at(seconds)?;
    store.automation_record_account_snapshot_with_policy(
        &account(),
        AutomationSessionMode::Live,
        now,
        now,
        balances,
        POLICY,
    )
}

fn market_buy(
    session: &AutomationSessionId,
    intent_id: &AutomationIntentId,
    observation: &CandleObservation,
    now: UtcTimestamp,
) -> Result<AutomationOrderAdmission, LabError> {
    let evaluation = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc.to_rfc3339(),
    });
    Ok(AutomationOrderAdmission {
        session_id: session.clone(),
        intent_id: intent_id.clone(),
        request: AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(intent_id),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy {
                budget: QuoteAmount::new(Decimal::from(10_000))?,
            },
        },
        decision_mark: observation.candle.close,
        decision_time: observation.candle.close_time_utc,
        requested_notional: QuoteAmount::new(Decimal::from(10_000))?,
        quote_reserve: QuoteAmount::new(Decimal::from(10_005))?,
        asset_currency: "BTC".into(),
        asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
        fee_reserve: QuoteAmount::new(Decimal::from(5))?,
        rules: rules(now),
        evaluation_json: evaluation,
    })
}

/// Claim `order` for send at `seconds`: it must be a SELL.
fn claim_sell(
    store: &mut Store,
    order: &AutomationOrderView,
    seconds: i64,
) -> Result<(), LabError> {
    let now = at(seconds)?;
    let dispatch = store.automation_claim_order_for_send_with_policy(
        &order.client_identifier,
        &rules(now),
        now,
        POLICY,
    )?;
    assert_eq!(
        dispatch.request.side,
        backcraft_contracts::AutomationSide::Ask
    );
    Ok(())
}

/// A market sell of the 1,000 BTC the legacy session holds.
fn market_sell(
    session: &AutomationSessionId,
    intent_id: &AutomationIntentId,
    observation: &CandleObservation,
    evaluation_json: serde_json::Value,
    now: UtcTimestamp,
) -> Result<AutomationOrderAdmission, LabError> {
    let notional = Decimal::from(11_000);
    Ok(AutomationOrderAdmission {
        session_id: session.clone(),
        intent_id: intent_id.clone(),
        request: AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(intent_id),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side: backcraft_contracts::AutomationSide::Ask,
            order: AutomationOrderKind::MarketSell {
                volume: AssetQuantity::new(Decimal::from(1_000))?,
            },
        },
        decision_mark: observation.candle.close,
        decision_time: observation.candle.close_time_utc,
        requested_notional: QuoteAmount::new(notional)?,
        quote_reserve: QuoteAmount::new(Decimal::ZERO)?,
        asset_currency: "BTC".into(),
        asset_reserve: AssetQuantity::new(Decimal::from(1_000))?,
        fee_reserve: QuoteAmount::new(notional * Decimal::new(5, 4))?,
        rules: rules(now),
        evaluation_json,
    })
}

/// A guarded, allocated LIVE session whose 1,000 KRW-BTC BUY at 10 KRW is
/// RESERVED (decided on the 11:00-12:00 bar).
fn reserved_entry(
    store: &mut Store,
) -> Result<(AutomationSessionId, AutomationOrderView), LabError> {
    start_trading_control(store, at(0)?)?;
    let session = seed_live_automation_session(
        store,
        "legacy-session",
        &account(),
        &guarded_risk()?,
        at(0)?,
    )?;
    bind_test_allocation(store, &account(), &session, at(0)?)?;
    store
        .connection
        .execute(
            "UPDATE automation_sessions SET last_finalized_candle_at_utc='2026-10-15T11:00:00Z',\
             last_feed_received_at_utc=?1 WHERE session_id=?2",
            params![at(5)?.to_rfc3339(), session.as_str()],
        )
        .map_err(sql_error)?;
    record(store, 0, &[coin("KRW", 100_000)])?;
    let observation = completed_market_observation(
        "KRW-BTC",
        "2026-10-15T11:00:00Z",
        "2026-10-15T12:00:00Z",
        Decimal::from(10),
    )?;
    let intent = AutomationIntentId::from_seed("legacy-entry");
    let admission = market_buy(&session, &intent, &observation, at(5)?)?;
    store.automation_record_decision(
        &session,
        &observation,
        r#"{"cursor":1}"#,
        &intent,
        "BUY",
        &admission.evaluation_json,
        at(5)?,
    )?;
    let order = store.automation_admit_order_with_policy(admission, at(5)?, POLICY)?;
    assert_eq!(order.state, AutomationOrderState::Reserved);
    Ok((session, order))
}

/// Rewrite the session to a legacy frozen risk with no entry book guard, and
/// with no hard stop unless `keep_stop`.
fn strip_guards(
    store: &mut Store,
    session: &AutomationSessionId,
    keep_stop: bool,
) -> Result<(), LabError> {
    let mut legacy = guarded_risk()?;
    if !keep_stop {
        legacy.hard_stop_loss_bps = None;
    }
    legacy.max_orderbook_age_seconds = None;
    legacy.max_spread_bps = None;
    legacy.max_estimated_slippage_bps = None;
    store
        .connection
        .execute(
            "UPDATE automation_sessions SET risk_json=?1 WHERE session_id=?2",
            params![
                serde_json::to_string(&legacy).map_err(json_error)?,
                session.as_str()
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

/// A LIVE session that bought 1,000 BTC at 10 KRW and was then rewritten to a
/// legacy frozen risk (see [`strip_guards`]).
fn legacy_holding(store: &mut Store, keep_stop: bool) -> Result<AutomationSessionId, LabError> {
    let (session, order) = reserved_entry(store)?;
    let identifier = order.client_identifier.as_str().to_owned();
    let recorded = at(9)?.to_rfc3339();
    store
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
               VALUES ('legacy-entry-fill','{identifier}','{session}','KRW-BTC','BID','10','1000',\
                       '10000','{recorded}','fixture','{recorded}');",
            session = session.as_str(),
        ))
        .map_err(sql_error)?;
    strip_guards(store, &session, keep_stop)?;
    Ok(session)
}

/// L3: a legacy LIVE session keeps its way out but makes no new entry.
#[test]
fn a_legacy_live_session_is_exit_only() -> Result<(), LabError> {
    let (mut store, _root) = open("exit-only")?;
    let session = legacy_holding(&mut store, false)?;
    let bar = STOP_BAR_SECONDS;
    record(
        &mut store,
        bar + 4,
        &[coin("BTC", 1_000), coin("KRW", 90_000)],
    )?;
    let observation = completed_market_observation(
        "KRW-BTC",
        "2026-10-15T12:00:00Z",
        "2026-10-15T13:00:00Z",
        Decimal::from(11),
    )?;

    // The BUY on this bar is decided like any entry under a bound
    // allocation, so only the exit guarantee can refuse it.
    let buy_intent = AutomationIntentId::from_seed("legacy-second-entry");
    let buy = market_buy(&session, &buy_intent, &observation, at(bar + 6)?)?;
    store.automation_record_decision(
        &session,
        &observation,
        r#"{"cursor":2}"#,
        &buy_intent,
        "BUY",
        &buy.evaluation_json,
        at(bar + 5)?,
    )?;
    let refused = store.automation_admit_order_with_policy(buy, at(bar + 6)?, POLICY);
    assert!(
        matches!(&refused, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ENTRY_EXIT_GUARANTEE_MISSING: this LIVE session is exit-only; an entry requires risk hard_stop_loss_bps, max_orderbook_age_seconds, max_spread_bps, max_estimated_slippage_bps;")),
        "{refused:?}"
    );
    store.automation_reject_intent(&buy_intent, "exit-only", at(bar + 6)?)?;

    // The next bar's SELL is admitted.
    let bar = 2 * STOP_BAR_SECONDS;
    record(
        &mut store,
        bar + 4,
        &[coin("BTC", 1_000), coin("KRW", 90_000)],
    )?;
    let observation = completed_market_observation(
        "KRW-BTC",
        "2026-10-15T13:00:00Z",
        "2026-10-15T14:00:00Z",
        Decimal::from(11),
    )?;
    let sell_intent = AutomationIntentId::from_seed("legacy-exit");
    let evaluation = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc.to_rfc3339(),
    });
    store.automation_record_decision(
        &session,
        &observation,
        r#"{"cursor":3}"#,
        &sell_intent,
        "SELL",
        &evaluation,
        at(bar + 5)?,
    )?;
    let sell = store.automation_admit_order_with_policy(
        market_sell(
            &session,
            &sell_intent,
            &observation,
            evaluation,
            at(bar + 6)?,
        )?,
        at(bar + 6)?,
        POLICY,
    )?;
    assert_eq!(sell.state, AutomationOrderState::Reserved);
    claim_sell(&mut store, &sell, bar + 7)?;

    // Its profile blocks a guarded Start on the account, and says which session.
    let blocked = start_guarded_live_with_approval(
        &mut store,
        "guarded-start-beside-legacy",
        "KRW-ETH",
        bar + 7,
    );
    assert!(
        matches!(&blocked, Err(LabError::Conflict(reason)) if reason.contains(session.as_str())),
        "{blocked:?}"
    );
    Ok(())
}

fn start_guarded_live_with_approval(
    store: &mut Store,
    raw: &str,
    market: &str,
    seconds: i64,
) -> Result<backcraft_contracts::AutomationSessionCommandResponse, LabError> {
    let frozen = test_frozen_policy();
    let mut write = guarded_start(raw, market)?;
    let approval_id = crate::storage::test_support::register_matching_live_approval_for_test(
        store,
        &account(),
        &frozen,
        &write,
        at(seconds)?,
    )?;
    if let AutomationSessionWrite::Start {
        approval_id: slot, ..
    } = &mut write
    {
        *slot = Some(approval_id);
    }
    store.automation_write_with_policy(&write, Some(frozen), Some(account()), at(seconds)?, POLICY)
}

/// The bar after the fixture entry closes one hour after the fixture start.
const STOP_BAR_SECONDS: i64 = 3_600;

/// L6: a LIVE Start under an inactive grant leaves no session row, its
/// request reads back REJECTED and is never replayed; a new request once the
/// grant is active starts normally.
#[test]
fn a_live_start_under_an_inactive_grant_creates_no_session() -> Result<(), LabError> {
    let (mut store, _root) = open("inactive-grant")?;
    let frozen = test_frozen_policy();
    let start = |raw: &str| -> Result<AutomationSessionWrite, LabError> {
        Ok(AutomationSessionWrite::Start {
            request_id: RequestId::new(raw)?,
            policy_ref: frozen.reference.clone(),
            market: MarketId::parse_upbit("KRW-BTC")?,
            decision_interval: backcraft_contracts::CandleInterval::H1,
            mode: AutomationSessionMode::Live,
            risk: guarded_risk()?,
            active_from: None,
            active_until: None,
            approval_id: None,
        })
    };
    let denied = start("start-under-inactive-grant")?;
    let attempt = |store: &mut Store, write: &AutomationSessionWrite, seconds| {
        let mut start_write = write.clone();
        let approval_id = crate::storage::test_support::register_matching_live_approval_for_test(
            store,
            &account(),
            &frozen,
            &start_write,
            at(seconds)?,
        )?;
        if let AutomationSessionWrite::Start {
            approval_id: slot, ..
        } = &mut start_write
        {
            *slot = Some(approval_id);
        }
        store.automation_write_with_policy(
            &start_write,
            Some(frozen.clone()),
            Some(account()),
            at(seconds)?,
            POLICY,
        )
    };
    let refused = attempt(&mut store, &denied, 0);
    assert!(
        matches!(
            &refused,
            Err(error)
                if error.refusal().is_some_and(|refusal| {
                    refusal.code() == backcraft_contracts::RefusalReasonCode::LiveGrantInactive
                })
        ),
        "{refused:?}"
    );
    let sessions: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM automation_sessions", [], |row| {
            row.get(0)
        })
        .map_err(sql_error)?;
    assert_eq!(sessions, 0);
    let readback =
        store.automation_readback_request(&RequestId::new("start-under-inactive-grant")?)?;
    assert_eq!(readback.state, AutomationRequestReadbackState::Rejected);
    assert!(
        readback
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("LIVE_GRANT_INACTIVE")),
        "{readback:?}"
    );
    assert!(store.automation_pending_lifecycle_requests(10)?.is_empty());

    start_trading_control(&mut store, at(1)?)?;
    let replayed = attempt(&mut store, &denied, 2);
    assert!(
        matches!(&replayed, Err(LabError::Conflict(reason)) if reason.contains("LIVE_GRANT_INACTIVE")),
        "{replayed:?}"
    );
    let started = attempt(&mut store, &start("start-after-grant")?, 3)?;
    assert_eq!(started.session.state, AutomationSessionState::Running);
    Ok(())
}

/// A BUY reserved while the session still had the guarantee is released at
/// its send claim once the frozen risk lacks it, never sent.
#[test]
fn a_buy_reserved_without_the_guarantee_is_released_at_its_send_claim() -> Result<(), LabError> {
    let (mut store, _root) = open("claim")?;
    let (session, order) = reserved_entry(&mut store)?;
    strip_guards(&mut store, &session, true)?;
    let claimed = store.automation_claim_order_for_send_with_policy(
        &order.client_identifier,
        &rules(at(6)?),
        at(6)?,
        POLICY,
    );
    assert!(
        matches!(&claimed, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ENTRY_EXIT_GUARANTEE_MISSING: this LIVE session is exit-only; an entry requires risk max_orderbook_age_seconds, max_spread_bps, max_estimated_slippage_bps;")),
        "{claimed:?}"
    );
    let released = store
        .automation_order_readback(&order.client_identifier)?
        .ok_or_else(|| LabError::DataCorrupt("reserved entry is missing".into()))?;
    assert_eq!(released.state, AutomationOrderState::Rejected);
    Ok(())
}

/// An unallocated LIVE session with a hard stop but no entry book guard keeps
/// its stop while explicitly PAUSED: admitted and claimed for send.
#[test]
fn a_paused_unallocated_guardless_session_keeps_its_hard_stop() -> Result<(), LabError> {
    let (mut store, _root) = open("paused-stop")?;
    let session = legacy_holding(&mut store, true)?;
    store
        .connection
        .execute(
            "DELETE FROM automation_strategy_capital_allocations WHERE session_id=?1",
            [session.as_str()],
        )
        .map_err(sql_error)?;
    let sequence = store
        .automation_get_session_with_policy(&session, at(20)?, POLICY)?
        .sequence;
    store.automation_write_with_policy(
        &AutomationSessionWrite::Pause {
            request_id: RequestId::new("legacy-pause")?,
            session_id: session.clone(),
            expected_sequence: sequence,
        },
        None,
        None,
        at(20)?,
        POLICY,
    )?;
    let bar = STOP_BAR_SECONDS;
    record(
        &mut store,
        bar + 4,
        &[coin("BTC", 1_000), coin("KRW", 90_000)],
    )?;
    // 10 -> 9 KRW is a 10% loss, past the 5% stop.
    let observation = completed_market_observation(
        "KRW-BTC",
        "2026-10-15T12:00:00Z",
        "2026-10-15T13:00:00Z",
        Decimal::from(9),
    )?;
    let evaluation = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc.to_rfc3339(),
        PROTECTIVE_EXIT_MARKER: {"hard_stop_loss_bps": 500},
    });
    let intent = AutomationIntentId::from_seed("legacy-stop");
    store.automation_record_decision(
        &session,
        &observation,
        r#"{"cursor":2}"#,
        &intent,
        "SELL",
        &evaluation,
        at(bar + 5)?,
    )?;
    let mut stop = market_sell(&session, &intent, &observation, evaluation, at(bar + 7)?)?;
    stop.requested_notional = QuoteAmount::new(Decimal::from(9_000))?;
    stop.fee_reserve = QuoteAmount::new(Decimal::new(45, 1))?;
    let order = store.automation_admit_protective_exit_with_policy(stop, at(bar + 7)?, POLICY)?;
    assert_eq!(order.state, AutomationOrderState::Reserved);
    claim_sell(&mut store, &order, bar + 9)?;
    Ok(())
}

fn guarded_start(raw: &str, market: &str) -> Result<AutomationSessionWrite, LabError> {
    Ok(AutomationSessionWrite::Start {
        request_id: RequestId::new(raw)?,
        policy_ref: test_frozen_policy().reference,
        market: MarketId::parse_upbit(market)?,
        decision_interval: backcraft_contracts::CandleInterval::H1,
        mode: AutomationSessionMode::Live,
        risk: guarded_risk()?,
        active_from: None,
        active_until: None,
        approval_id: None,
    })
}

fn control(
    store: &mut Store,
    action: backcraft_upbit::upbit::control::TradingControlAction,
    raw: &str,
    sequence: u64,
    seconds: i64,
) -> Result<(), LabError> {
    store
        .apply_trading_control(
            action,
            raw,
            sequence,
            backcraft_upbit::upbit::control::ControlDecisionContext {
                live_trading_enabled: true,
                approval_valid: true,
            },
            &at(seconds)?.to_rfc3339(),
        )
        .map(|_| ())
}

/// A stopped LIVE session still holding coins blocks a LIVE Start on its
/// market only (after the grant refusal), until its position record is
/// released; a holder with nothing left never blocks.
#[test]
fn a_stopped_holder_blocks_a_live_start_on_its_market_until_released() -> Result<(), LabError> {
    use backcraft_upbit::upbit::control::TradingControlAction;
    let (mut store, _root) = open("stopped-holder")?;
    let holder = legacy_holding(&mut store, true)?;
    let sequence = store
        .automation_get_session_with_policy(&holder, at(20)?, POLICY)?
        .sequence;
    store.automation_write_with_policy(
        &AutomationSessionWrite::Stop {
            request_id: RequestId::new("holder-stop")?,
            session_id: holder.clone(),
            expected_sequence: sequence,
        },
        None,
        None,
        at(20)?,
        POLICY,
    )?;
    let start = |store: &mut Store, raw: &str, market: &str, seconds| {
        let frozen = test_frozen_policy();
        let mut write = guarded_start(raw, market)?;
        let approval_id = crate::storage::test_support::register_matching_live_approval_for_test(
            store,
            &account(),
            &frozen,
            &write,
            at(seconds)?,
        )?;
        if let AutomationSessionWrite::Start {
            approval_id: slot, ..
        } = &mut write
        {
            *slot = Some(approval_id);
        }
        store.automation_write_with_policy(
            &write,
            Some(frozen),
            Some(account()),
            at(seconds)?,
            POLICY,
        )
    };

    // With the grant inactive, the grant refusal comes first.
    control(
        &mut store,
        TradingControlAction::Pause,
        "holder-control-pause",
        1,
        21,
    )?;
    let ungranted = start(&mut store, "start-ungranted", "KRW-BTC", 22);
    assert!(
        matches!(
            &ungranted,
            Err(error)
                if error.refusal().is_some_and(|refusal| {
                    refusal.code() == backcraft_contracts::RefusalReasonCode::LiveGrantInactive
                })
        ),
        "{ungranted:?}"
    );
    control(
        &mut store,
        TradingControlAction::Resume,
        "holder-control-resume",
        2,
        23,
    )?;

    let held = start(&mut store, "start-held-market", "KRW-BTC", 24);
    let expected = format!(
        "LIVE_MARKET_HELD_BY_STOPPED_SESSION: session {holder} still holds 1000 BTC on KRW-BTC; release the stopped session's position record (desktop, 보유 기록 해제) or sell the coins on Upbit first"
    );
    assert!(
        matches!(&held, Err(LabError::Conflict(reason)) if *reason == expected),
        "{held:?}"
    );
    let other = start(&mut store, "start-other-market", "KRW-ETH", 25)?;
    assert_eq!(other.session.state, AutomationSessionState::Running);

    record(&mut store, 26, &[coin("BTC", 1_000), coin("KRW", 90_000)])?;
    store.automation_release_session_position(
        &backcraft_contracts::AutomationPositionReleaseRequest {
            request_id: RequestId::new("holder-release")?,
            session_id: holder,
            expected_quantity: AssetQuantity::new(Decimal::from(1_000))?,
            reason: "sold on Upbit by the owner".into(),
        },
        "OPERATOR_APPROVAL",
        at(27)?,
    )?;
    let released = start(&mut store, "start-after-release", "KRW-BTC", 28)?;
    assert_eq!(released.session.state, AutomationSessionState::Running);
    Ok(())
}
