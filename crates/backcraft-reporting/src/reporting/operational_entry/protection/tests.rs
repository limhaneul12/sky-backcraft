use super::*;
use backcraft_contracts::{CandleInterval, ContentHash, MarketId};
use serde_json::json;

fn now() -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339("2026-12-12T10:00:00Z").expect("fixture time")
}

fn session() -> AutomationSessionView {
    serde_json::from_value(json!({
        "session_id":"session-stop", "account_identity":"fixture", "mode":"LIVE",
        "state":"RUNNING", "sequence":1, "market":MarketId::parse_upbit("KRW-BTC").unwrap(),
        "decision_interval":CandleInterval::M1, "created_at_utc":now(), "updated_at_utc":now(),
        "policy_ref":{"policy_id":"policy-stop", "revision_id":"rev-stop",
            "definition_digest":ContentHash::of_bytes(b"fixture")},
        "risk":{
            "max_order_notional_krw":"20000", "max_daily_notional_krw":"50000",
            "max_asset_exposure_krw":"50000", "max_daily_loss_krw":"1000",
            "hard_stop_loss_bps":500, "max_open_orders":1, "max_orders_per_interval":2,
            "max_balance_age_seconds":60, "max_feed_age_seconds":120
        },
        "last_finalized_candle_at":now(), "last_balance_observed_at":now(),
        "unresolved_order_count":0, "fill_count":1, "releasable_quantity":"1",
        "protection":{"strategy_reference_price":"10000", "stop_loss_trigger_price":"9500",
            "protection_active":true},
        "account_risk":{
            "balance":{"source":"UPBIT_LIVE_READ", "observed_at_utc":now(), "received_at_utc":now(),
                "freshness":"FRESH", "quote_currency":"KRW", "base_currency":"BTC",
                "base_total":"2", "base_free":"1", "base_local_reserved":"0"},
            "risk":{"daily_notional_limit_krw":"50000", "daily_loss_limit_krw":"1000",
                "asset_exposure_krw":"20000", "asset_exposure_limit_krw":"50000",
                "open_order_count":0, "open_order_limit":1, "orders_in_interval":0,
                "orders_per_interval_limit":2, "emergency_latched":false, "live_grant_active":true},
            "effective_loss":{"basis":"UTC_DAY_BASELINE", "admission_blocked":false},
            "feed":{"source":"UPBIT_PUBLIC_FEED", "observation_close_at_utc":now(),
                "received_at_utc":now(), "freshness":"FRESH"},
            "capabilities":{"can_pause":true, "can_resume":false, "can_stop":true,
                "can_cancel_order":false, "can_submit_orders":true,
                "live_effects_enabled":true, "explicit_approval_required":true}
        }
    }))
    .expect("session fixture")
}

fn controls() -> Controls {
    Controls {
        admission: Admission::Open,
        live_send_enabled: true,
        market_ready: true,
        private_ready: true,
    }
}

fn rules() -> VerifiedMarketRules {
    serde_json::from_value(json!({
        "market":"KRW-BTC", "source_mode":"LIVE", "observed_at_utc":now(), "state":"active",
        "bid_types":["price"], "ask_types":["market"], "bid_fee":"0.0005", "ask_fee":"0.0005",
        "bid_min_total":"5000", "ask_min_total":"5000", "max_total":"1000000"
    }))
    .expect("market rules")
}

fn check(session: &AutomationSessionView) -> AutomationProtectionAvailability {
    project(
        session,
        &controls(),
        now(),
        PriceKrw::new(Decimal::from(10000)).ok(),
        Some(&rules()),
        false,
    )
    .unwrap()
}

#[test]
fn protection_uses_own_quantity_even_after_window_and_without_review() {
    let mut live = session();
    live.active_until = Some(now());
    // At its limit of one, and still no gate for the stop.
    live.account_risk.as_mut().unwrap().risk.open_order_count = 1;
    let ready = check(&live);
    assert_eq!(ready.status, Status::Ready);
    assert_eq!(ready.strategy_quantity.unwrap().get(), Decimal::ONE);
    assert!(ready.blockers.is_empty());
    live.releasable_quantity = None;
    assert_eq!(check(&live).status, Status::Unknown);
    live.releasable_quantity = Some(AssetQuantity::new(Decimal::ZERO).unwrap());
    assert_eq!(check(&live).status, Status::NoPosition);
    live.unresolved_order_count = 1;
    assert_eq!(check(&live).status, Status::Unknown);
    live.mode = AutomationSessionMode::Mock;
    assert!(project(&live, &controls(), now(), None, None, false).is_none());
}

#[test]
fn protection_configuration_does_not_imply_available_execution() {
    let mut live = session();
    live.state = AutomationSessionState::Stopped;
    live.protection.as_mut().unwrap().protection_active = false;
    let paused = check(&live);
    assert!(paused.hard_stop_configured);
    assert_eq!(paused.status, Status::Blocked);
    assert_eq!(paused.blockers, [Blocker::SessionNotRunning]);
    live.state = AutomationSessionState::Running;
    assert_eq!(check(&live).blockers, [Blocker::TriggerUnavailable]);
    live.risk.hard_stop_loss_bps = None;
    let result = check(&live);
    assert!(!result.hard_stop_configured);
    assert_eq!(result.blockers, [Blocker::HardStopNotConfigured]);
}

#[test]
fn protection_reports_independent_control_and_recovery_gates() {
    let mut live = session();
    live.unresolved_order_count = 1;
    live.recovery_reason = Some("ORDER_READBACK_REQUIRED".into());
    let account = live.account_risk.as_mut().unwrap();
    account.feed.freshness = AutomationFreshness::Delayed;
    account.balance.freshness = AutomationFreshness::Stale;
    account.risk.orders_in_interval = Some(2);
    account.risk.emergency_latched = true;
    let controls = Controls {
        admission: Admission::Blocked,
        live_send_enabled: false,
        market_ready: false,
        private_ready: false,
    };
    let result = project(&live, &controls, now(), None, None, false).unwrap();
    assert_eq!(result.status, Status::Blocked);
    for reason in [
        Blocker::UnresolvedOrders,
        Blocker::ReconciliationRequired,
        Blocker::BalanceNotFresh,
        Blocker::FeedNotFresh,
        Blocker::EmergencyStop,
        Blocker::MarketNotReady,
        Blocker::PrivateNotReady,
        Blocker::LiveSendDisabled,
        Blocker::AdmissionBlocked,
    ] {
        assert!(result.blockers.contains(&reason), "{reason:?}");
    }
}

#[test]
fn protection_respects_reserved_balance_dust_and_expired_rules() {
    let mut live = session();
    let mut expired = rules();
    expired.observed_at_utc.0 -= chrono::Duration::seconds(61);
    let uncertain = project(&live, &controls(), now(), None, Some(&expired), false).unwrap();
    assert_eq!(uncertain.status, Status::Unknown);
    assert_eq!(uncertain.blockers, [Blocker::OrderRulesUnknown]);
    live.releasable_quantity = Some(AssetQuantity::new(Decimal::new(5, 1)).unwrap());
    assert_eq!(check(&live).blockers, [Blocker::OrderBounds]);
    live.releasable_quantity = Some(AssetQuantity::new(Decimal::ONE).unwrap());
    live.account_risk
        .as_mut()
        .unwrap()
        .balance
        .base_local_reserved = live.releasable_quantity;
    assert_eq!(check(&live).blockers, [Blocker::InsufficientFreeBalance]);
    live.account_risk = None;
    assert_eq!(check(&live).status, Status::Unknown);
}

#[test]
fn protection_respects_the_specific_reducing_exit_waiver() {
    let mut live = session();
    let account = live.account_risk.as_mut().unwrap();
    account.capabilities.can_submit_orders = false;
    account.effective_loss.admission_blocked = true;
    account.effective_loss.block_reasons = vec!["DAILY_LOSS_LIMIT_REACHED".into()];
    account
        .admission_block_reasons
        .clone_from(&account.effective_loss.block_reasons);
    let mark = PriceKrw::new(Decimal::from(10000)).ok();
    let waived = project(&live, &controls(), now(), mark, Some(&rules()), true).unwrap();
    assert_eq!(waived.status, Status::Ready);
    assert_eq!(check(&live).blockers, [Blocker::AdmissionBlocked]);
}

#[test]
fn protection_rejects_mismatched_balance_and_missing_or_closed_market() {
    let mut live = session();
    let mut closed = rules();
    closed.state = "closed".into();
    let result = project(&live, &controls(), now(), None, Some(&closed), false).unwrap();
    assert_eq!(result.blockers, [Blocker::MarketNotReady]);
    assert_eq!(result.status, Status::Blocked);
    let account = live.account_risk.as_mut().unwrap();
    account.balance.source = AutomationDataSource::DurableMockVenue;
    account.feed.received_at_utc = None;
    let result = project(&live, &controls(), now(), None, Some(&rules()), false).unwrap();
    assert_eq!(
        result.blockers,
        [Blocker::FeedNotFresh, Blocker::BalanceNotFresh]
    );
    let wire = serde_json::to_value(&result).unwrap();
    assert_eq!(wire["status"], "BLOCKED");
    assert_eq!(wire["strategy_quantity"], "1");
    assert!(wire.get("account_identity").is_none());
}

/// Owner decision 2026-12-16: the hard stop keeps running while the session
/// is paused or held by the account-flow fence, so those shapes read ready
/// when the stop can sell, while a base-coin shortfall and an order-readback
/// hold still block it.
#[test]
fn a_held_session_whose_stop_still_runs_reads_protected() {
    let flow = |base_delta: &str| {
        serde_json::from_value(json!({
            "acknowledged_flow_krw":"0", "acknowledged_deposits_krw":"0",
            "acknowledged_withdrawals_krw":"0", "acknowledgement_count":0,
            "adjusted_reference_equity_krw":null,
            "unexplained":{"snapshot_sequence":2, "observed_at_utc":now(),
                "differing_currencies":["BTC"], "delta_krw":"0",
                "asset_deltas":[{"currency":"BTC", "delta":base_delta}],
                "acknowledgeable":true}
        }))
        .expect("flow fixture")
    };
    let held = |state, reason: Option<&str>| {
        let mut live = session();
        live.state = state;
        live.recovery_reason = reason.map(str::to_owned);
        let account = live.account_risk.as_mut().unwrap();
        account.capabilities.can_submit_orders = false;
        account.admission_block_reasons = vec!["SESSION_NOT_RUNNING".into()];
        if let Some(reason) = reason {
            account
                .admission_block_reasons
                .push(format!("RECOVERY:{reason}"));
        }
        live
    };
    let fence = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";

    let paused = held(AutomationSessionState::Paused, None);
    assert_eq!(check(&paused).blockers, []);
    assert_eq!(check(&paused).status, Status::Ready);

    for state in [
        AutomationSessionState::Paused,
        AutomationSessionState::NeedsReconciliation,
    ] {
        let mut fenced = held(state, Some(fence));
        let account = fenced.account_risk.as_mut().unwrap();
        account.effective_loss.admission_blocked = true;
        account.effective_loss.block_reasons = vec!["LIVE_ACCOUNT_FLOW_UNRECONCILED".into()];
        account
            .admission_block_reasons
            .push("LIVE_ACCOUNT_FLOW_UNRECONCILED".into());
        account.external_account_flow = Some(flow("1"));
        let surplus = project(
            &fenced,
            &controls(),
            now(),
            PriceKrw::new(Decimal::from(10000)).ok(),
            Some(&rules()),
            true,
        )
        .unwrap();
        assert_eq!(surplus.status, Status::Ready, "{state:?}");
        fenced.account_risk.as_mut().unwrap().external_account_flow = Some(flow("-1"));
        let shortfall = project(
            &fenced,
            &controls(),
            now(),
            PriceKrw::new(Decimal::from(10000)).ok(),
            Some(&rules()),
            true,
        )
        .unwrap();
        assert_eq!(
            shortfall.blockers,
            [Blocker::ReconciliationRequired],
            "{state:?}"
        );
    }

    let readback = held(
        AutomationSessionState::Paused,
        Some("ORDER_READBACK_REQUIRED"),
    );
    let blocked = check(&readback);
    assert!(blocked.blockers.contains(&Blocker::SessionNotRunning));
    assert!(blocked.blockers.contains(&Blocker::ReconciliationRequired));
}

/// An entry-only admission reason refuses a buy, never the stop's sell: a protected held
/// position reads ready, and a real stop blocker beside it still blocks.
#[test]
fn an_entry_only_reason_does_not_make_a_protected_stop_unknown() {
    for code in [
        "CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK",
        "STRATEGY_LOSS_LIMIT_REACHED",
        "CAPITAL_ALLOCATION_REQUIRED",
        "LIVE_ENTRY_EXIT_GUARANTEE_MISSING",
    ] {
        let mut live = session();
        let account = live.account_risk.as_mut().unwrap();
        // As storage reports it: the reason clears `can_submit_orders`.
        account.capabilities.can_submit_orders = false;
        account.admission_block_reasons = vec![code.into()];
        let result = check(&live);
        assert_eq!(
            result.status,
            Status::Ready,
            "{code}: {:?}",
            result.blockers
        );

        live.account_risk.as_mut().unwrap().risk.emergency_latched = true;
        let result = check(&live);
        assert_eq!(result.status, Status::Blocked, "{code}");
        assert_eq!(result.blockers, [Blocker::EmergencyStop], "{code}");
    }
}
