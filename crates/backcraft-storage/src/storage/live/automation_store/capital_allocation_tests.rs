//! Deterministic acceptance tests for Stage D Item `05` (Account Shared Caps &
//! Strategy Capital Allocation Ledger).
//!
//! Proves:
//! 1. Account capital cap is the hard upper bound over active strategy allocations +
//!    account held funds and over all per-strategy risk limits; allocations require a
//!    verified Item `08` `approval_id`, enforce monotonic CAS `version`, idempotent
//!    `request_id`, and append-only SQLite event triggers.
//! 2. Concurrent double-reservation prevention across two strategies (`KRW-BTC` and
//!    `KRW-ETH`) sharing one account, tested BOTH through `DatabaseOwner` handles AND
//!    through two concurrent `Store` connections (`TransactionBehavior::Immediate`),
//!    including upfront fee accuracy to the exact Won.
//! 3. Partial fill -> cancel -> restart (`Store` & `DatabaseOwner` reopen) reconciles
//!    allocated capital, spent notional + paid fees, released remainder, unreserved
//!    strategy cash, `automation_account_position.unreserved_krw`, and account balance
//!    to the exact Decimal Won; recall cannot touch deployed inventory or active orders.
//! 4. Strategy-specific loss limit blocks new `Bid` risk while permitting risk-reducing
//!    `Ask` exits under existing `exit_risk` safety conditions (never bypassing
//!    `LiveOrderControl` send OFF, `TradingControl` emergency stop, or unresolved orders),
//!    and mid-run expiry/recall releases reserved `Bid` entries before send.
//! 5. Independent 5-way segregation of manual holdings (`UserHeld`), external flows,
//!    unresolved orders, held funds, and strategy cash — plus zero historical backfill
//!    (`capital_allocation: None`, `unattributed_legacy_session: true`) on legacy sessions.

use super::tests::{completed_market_observation, insert_test_candle};
use super::*;
use crate::storage::owner::DatabaseOwner;
use crate::storage::test_support::TempRoot;
use backcraft_contracts::{
    ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION, AssetQuantity,
    AutomationAccountCapitalSummaryView, AutomationAdoptionApprovalInput, AutomationAdoptionWrite,
    AutomationApprovalId, AutomationCapitalAllocationId, AutomationCapitalAllocationPage,
    AutomationCapitalAllocationState, AutomationCapitalEventKind, AutomationCapitalEventPage,
    AutomationCapitalWrite, AutomationCapitalWriteOutcome, AutomationIntentId,
    AutomationOrderIdentifier, AutomationOrderKind, AutomationOrderRequest, AutomationRiskPolicy,
    AutomationSessionCapitalStatusView, AutomationSessionId, AutomationSessionMode,
    AutomationSessionQuery, AutomationSessionWrite, AutomationSide, AutomationStrategyRiskLimits,
    BoolExpr, CandleInterval, CompareOp, ContentHash, DatasetId, FrozenPolicyRevision, LabError,
    MarketId, NumericExpr, PolicyDefinition, PolicyIndicator, PolicyIndicatorKind, PolicyProgram,
    PolicyRule, PolicySignalExpiry, PolicyTarget, PolicyWrite, PriceKrw, QuoteAmount, RequestId,
    RulesProgram, RunId, SignedAmount, UtcTimestamp,
};
use backcraft_engine::automation::{AutomationOrderAdmission, VerifiedMarketRules};
use backcraft_upbit::upbit::client::{UpbitAccountBalance, UpbitOrderDetail};
use backcraft_upbit::upbit::control::{ControlDecisionContext, TradingControlAction};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use backcraft_upbit::upbit::live_order_control::LiveOrderControlAction;
use rust_decimal::Decimal;
use std::sync::{Arc, Barrier};

fn ts(rfc3339: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(rfc3339).expect("valid fixture timestamp")
}

fn krw(amount: i64) -> QuoteAmount {
    QuoteAmount::new(Decimal::from(amount)).expect("valid KRW quote amount")
}

fn krw_dec(raw: &str) -> QuoteAmount {
    QuoteAmount::new(Decimal::from_str_exact(raw).expect("decimal")).expect("valid KRW")
}

fn qty_dec(raw: &str) -> AssetQuantity {
    AssetQuantity::new(Decimal::from_str_exact(raw).expect("decimal")).expect("valid qty")
}

fn price(amount: i64) -> PriceKrw {
    PriceKrw::new(Decimal::from(amount)).expect("valid price")
}

fn live_account(seed: &str) -> String {
    format!("live:upbit:{}", ContentHash::of_bytes(seed.as_bytes()))
}

fn bal(currency: &str, free: &str, locked: &str) -> UpbitAccountBalance {
    UpbitAccountBalance {
        currency: currency.into(),
        balance: Decimal::from_str_exact(free).expect("free decimal"),
        locked: Decimal::from_str_exact(locked).expect("locked decimal"),
        avg_buy_price: Decimal::ZERO,
        avg_buy_price_modified: false,
        unit_currency: "KRW".into(),
    }
}

fn create_policy(
    store: &mut Store,
    req_id: &str,
    name: &str,
    now: UtcTimestamp,
) -> Result<FrozenPolicyRevision, LabError> {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: name.into(),
        description: "deterministic SMA(3) capital ledger test policy".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![PolicyIndicator {
                    id: "sma".into(),
                    indicator: PolicyIndicatorKind::Sma {
                        window: 3,
                        series: backcraft_contracts::PolicySeries::Close,
                    },
                    source_interval: None,
                    source_market: None,
                }],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "enter".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "sma".into() },
                        right: NumericExpr::Constant { value: 0.0 },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 0.5 },
                    },
                }],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    };
    let revision = store.write_policy(
        &PolicyWrite::Create {
            request_id: RequestId::new(req_id)?,
            definition,
        },
        now,
    )?;
    Ok(revision.snapshot)
}

fn shared_live_risk() -> AutomationRiskPolicy {
    AutomationRiskPolicy {
        max_order_notional_krw: krw(500_000),
        max_daily_notional_krw: krw(2_000_000),
        max_asset_exposure_krw: krw(1_000_000),
        max_daily_loss_krw: krw(100_000),
        activation_loss_limit_krw: Some(krw(100_000)),
        hard_stop_loss_bps: Some(300),
        reentry_cooldown_bars: Some(2),
        max_open_orders: 5,
        max_orders_per_interval: 5,
        max_balance_age_seconds: 600,
        max_feed_age_seconds: 3_600,
        max_spread_bps: Some(30),
        max_estimated_slippage_bps: Some(30),
        max_orderbook_age_seconds: Some(5),
        block_warning_market_entries: false,
        trailing_stop_bps: None,
        breakeven_trigger_bps: None,
        breakeven_offset_bps: None,
    }
}

fn set_live_send_gate(
    store: &mut Store,
    boot_epoch: &str,
    request_id: &str,
    enable: bool,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let snap = store.live_order_control_snapshot()?;
    let action = if enable {
        LiveOrderControlAction::Enable
    } else {
        LiveOrderControlAction::Disable
    };
    let _begin = store.live_order_control_begin(
        action,
        request_id,
        snap.sequence,
        boot_epoch,
        None,
        false,
        snap.live_trading_enabled,
        &now.to_rfc3339(),
    )?;
    store.live_order_control_finish(request_id, true, None, &now.to_rfc3339())?;
    assert_eq!(
        store.live_order_control_snapshot()?.live_trading_enabled,
        enable
    );
    Ok(())
}

fn enable_live_controls(store: &mut Store, now: UtcTimestamp) -> Result<(), LabError> {
    store.apply_trading_control(
        TradingControlAction::Start,
        "capital-grant",
        0,
        ControlDecisionContext {
            live_trading_enabled: true,
            approval_valid: true,
        },
        &now.to_rfc3339(),
    )?;
    store.initialize_live_order_control("capital-boot", true, &now.to_rfc3339())?;
    set_live_send_gate(store, "capital-boot", "capital-enable-send", true, now)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn register_approval(
    store: &mut Store,
    req_id: &str,
    approval_id: &str,
    account_identity: &str,
    market: &str,
    policy: &FrozenPolicyRevision,
    approved_capital_krw: QuoteAmount,
    risk: AutomationRiskPolicy,
    valid_from_utc: UtcTimestamp,
    valid_until_utc: UtcTimestamp,
    now: UtcTimestamp,
) -> Result<AutomationApprovalId, LabError> {
    let id = AutomationApprovalId::new(approval_id)?;
    let market_id = MarketId::parse_upbit(market)?;
    let warmup_bars =
        backcraft_contracts::frozen_policy_warmup_bars(policy, &market_id, CandleInterval::H1)?;
    let input = AutomationAdoptionApprovalInput {
        approval_id: id.clone(),
        account_identity: account_identity.to_owned(),
        mode: AutomationSessionMode::Live,
        policy_ref: policy.reference.clone(),
        dataset_id: DatasetId::new("dataset-capital-study")?,
        dataset_semantic_digest: ContentHash::of_bytes(b"capital-study-dataset"),
        market: market_id,
        decision_interval: CandleInterval::H1,
        cost_assumptions_digest: ContentHash::of_bytes(b"upbit-5bps-fee"),
        fee_bps: 5,
        slippage_bps: 0,
        approved_capital_krw,
        warmup_bars,
        approved_active_from: None,
        approved_active_until: None,
        hard_stop_loss_bps: risk.hard_stop_loss_bps,
        reentry_cooldown_bars: risk.reentry_cooldown_bars,
        approved_risk: risk,
        acceptance_criteria_digest: ContentHash::of_bytes(b"pre-registered-criteria"),
        criteria_frozen_at_utc: ts("2026-11-01T00:00:00Z"),
        evaluation_completed_at_utc: ts("2026-11-05T00:00:00Z"),
        in_sample_run_id: RunId::new("run-is-capital")?,
        out_of_sample_run_id: Some(RunId::new("run-oos-capital")?),
        research_suite_id: None,
        paper_session_id: None,
        valid_from_utc,
        valid_until_utc,
        review_note: Some("capital ledger acceptance fixture".into()),
    };
    store.automation_adoption_write_with_policy(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new(req_id)?,
            approval: Box::new(input),
            require_local_evidence: false,
        },
        now,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    Ok(id)
}

#[allow(clippy::too_many_arguments)]
fn start_live_session(
    store: &mut Store,
    req_id: &str,
    account_identity: &str,
    market: &str,
    policy: &FrozenPolicyRevision,
    risk: AutomationRiskPolicy,
    approval_id: Option<AutomationApprovalId>,
    now: UtcTimestamp,
) -> Result<AutomationSessionId, LabError> {
    let write = AutomationSessionWrite::Start {
        request_id: RequestId::new(req_id)?,
        policy_ref: policy.reference.clone(),
        market: MarketId::parse_upbit(market)?,
        decision_interval: CandleInterval::H1,
        mode: AutomationSessionMode::Live,
        risk,
        active_from: None,
        active_until: None,
        approval_id,
    };
    let response = store.automation_write_with_policy(
        &write,
        Some(policy.clone()),
        Some(account_identity.to_owned()),
        now,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    Ok(response.session.session_id)
}

/// Run `history` for a LIVE session with no allocation bound, as its orders were
/// made before a LIVE BUY needed one (`CAPITAL_ALLOCATION_REQUIRED`): under a bare
/// ACTIVE allocation row (its approval not seeded, so foreign keys are off for the
/// insert) that is dropped again, so the session ends with the order and no allocation.
pub(super) fn before_allocation_was_required<T>(
    store: &mut Store,
    account_identity: &str,
    session: &AutomationSessionId,
    at: UtcTimestamp,
    history: impl FnOnce(&mut Store) -> Result<T, LabError>,
) -> Result<T, LabError> {
    let day = chrono::Duration::days(1);
    let digest = ContentHash::of_bytes(b"legacy-allocation").to_string();
    let allocation_id = format!("legacy-allocation-{}", session.as_str());
    store
        .connection
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .map_err(sql_error)?;
    let inserted = store.connection.execute(
        "INSERT INTO automation_strategy_capital_allocations(allocation_id,account_identity,\
             mode,policy_id,revision_id,definition_digest,session_id,approval_id,\
             approval_digest,allocated_amount_krw,strategy_held_funds_krw,\
             max_order_notional_krw,max_asset_exposure_krw,max_loss_krw,hard_stop_loss_bps,\
             valid_from_utc,valid_until_utc,version,state,created_at_utc,updated_at_utc,\
             last_request_id,note) \
         VALUES (?1,?2,'LIVE','legacy-policy','legacy-revision',?3,?4,'legacy-approval',?3,\
             '100000000','0','100000000','100000000','100000000',NULL,?5,?6,1,'ACTIVE',?5,?5,\
             'legacy-allocation-request',NULL)",
        params![
            allocation_id,
            account_identity,
            digest,
            session.as_str(),
            UtcTimestamp(at.0 - day).to_rfc3339(),
            UtcTimestamp(at.0 + day).to_rfc3339(),
        ],
    );
    store
        .connection
        .execute_batch("PRAGMA foreign_keys=ON;")
        .map_err(sql_error)?;
    inserted.map_err(sql_error)?;
    let result = history(store);
    store
        .connection
        .execute(
            "DELETE FROM automation_strategy_capital_allocations WHERE allocation_id=?1",
            [allocation_id.as_str()],
        )
        .map_err(sql_error)?;
    result
}

fn live_rules(market: &str, now: UtcTimestamp) -> VerifiedMarketRules {
    VerifiedMarketRules {
        market: market.into(),
        source_mode: AutomationSessionMode::Live,
        observed_at_utc: now,
        state: "active".into(),
        bid_types: vec!["price".into(), "limit".into()],
        ask_types: vec!["market".into(), "limit".into()],
        bid_fee: Decimal::new(5, 4), // 5 bps = 0.0005
        ask_fee: Decimal::new(5, 4), // 5 bps = 0.0005
        bid_min_total: Decimal::from(5_000),
        ask_min_total: Decimal::from(5_000),
        max_total: Decimal::from(5_000_000),
        bid_price_unit: Some(Decimal::from(1_000)),
        ask_price_unit: Some(Decimal::from(1_000)),
    }
}

#[allow(clippy::too_many_arguments)]
fn record_buy_intent_and_make_admission(
    store: &mut Store,
    session_id: &AutomationSessionId,
    market: &str,
    candle_open: &str,
    candle_close: &str,
    mark_krw: i64,
    intent_seed: &str,
    order: AutomationOrderKind,
    requested_notional: QuoteAmount,
    now: UtcTimestamp,
) -> Result<AutomationOrderAdmission, LabError> {
    let observation =
        completed_market_observation(market, candle_open, candle_close, Decimal::from(mark_krw))?;
    let intent_id = AutomationIntentId::from_seed(intent_seed);
    let evaluation = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc.to_rfc3339(),
        "constrained_target_weight": 0.5,
        "intent_seed": intent_seed,
    });
    let recorded = store.automation_record_decision(
        session_id,
        &observation,
        r#"{"cursor":1}"#,
        &intent_id,
        "BUY",
        &evaluation,
        now,
    )?;
    assert!(recorded, "expected BUY decision {intent_seed} to record");
    let rules = live_rules(market, now);
    let fee_reserve_dec = requested_notional.get() * rules.bid_fee;
    let quote_reserve_dec = requested_notional.get() + fee_reserve_dec;
    let market_id = MarketId::parse_upbit(market)?;
    let base_currency = market_id.base.code().to_owned();
    Ok(AutomationOrderAdmission {
        session_id: session_id.clone(),
        intent_id: intent_id.clone(),
        request: AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&intent_id),
            market: market_id,
            side: AutomationSide::Bid,
            order,
        },
        decision_mark: price(mark_krw),
        decision_time: observation.candle.close_time_utc,
        requested_notional,
        quote_reserve: QuoteAmount::new(quote_reserve_dec)?,
        asset_currency: base_currency,
        asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
        fee_reserve: QuoteAmount::new(fee_reserve_dec)?,
        rules,
        evaluation_json: evaluation,
    })
}

#[allow(clippy::too_many_arguments)]
fn record_sell_intent_and_make_admission(
    store: &mut Store,
    session_id: &AutomationSessionId,
    market: &str,
    candle_open: &str,
    candle_close: &str,
    mark_krw: i64,
    intent_seed: &str,
    sell_volume: AssetQuantity,
    now: UtcTimestamp,
) -> Result<AutomationOrderAdmission, LabError> {
    let observation =
        completed_market_observation(market, candle_open, candle_close, Decimal::from(mark_krw))?;
    let intent_id = AutomationIntentId::from_seed(intent_seed);
    let evaluation = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc.to_rfc3339(),
        "constrained_target_weight": 0.0,
        "intent_seed": intent_seed,
    });
    let recorded = store.automation_record_decision(
        session_id,
        &observation,
        r#"{"cursor":2}"#,
        &intent_id,
        "SELL",
        &evaluation,
        now,
    )?;
    assert!(recorded, "expected SELL decision {intent_seed} to record");
    let rules = live_rules(market, now);
    let notional_dec = sell_volume.get() * Decimal::from(mark_krw);
    let fee_reserve_dec = notional_dec * rules.ask_fee;
    let market_id = MarketId::parse_upbit(market)?;
    let base_currency = market_id.base.code().to_owned();
    Ok(AutomationOrderAdmission {
        session_id: session_id.clone(),
        intent_id: intent_id.clone(),
        request: AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&intent_id),
            market: market_id,
            side: AutomationSide::Ask,
            order: AutomationOrderKind::MarketSell {
                volume: sell_volume,
            },
        },
        decision_mark: price(mark_krw),
        decision_time: observation.candle.close_time_utc,
        requested_notional: QuoteAmount::new(notional_dec)?,
        quote_reserve: krw(0),
        asset_currency: base_currency,
        asset_reserve: sell_volume,
        fee_reserve: QuoteAmount::new(fee_reserve_dec)?,
        rules,
        evaluation_json: evaluation,
    })
}

#[test]
#[allow(clippy::too_many_lines)]
fn account_cap_is_hard_upper_bound_and_validates_approval_id_cas_and_idempotency()
-> Result<(), LabError> {
    let root = TempRoot::new("cap-upper-bound");
    let mut store = Store::open(&root.0)?;
    let now = ts("2026-12-01T10:00:00Z");
    let valid_from = ts("2026-12-01T00:00:00Z");
    let valid_until = ts("2027-01-01T00:00:00Z");
    let account = live_account("cap-upper-bound");
    enable_live_controls(&mut store, now)?;
    let policy_btc = create_policy(&mut store, "pol-btc", "btc-strat", now)?;
    let policy_eth = create_policy(&mut store, "pol-eth", "eth-strat", now)?;
    let risk = shared_live_risk();
    let approval_btc = register_approval(
        &mut store,
        "reg-app-btc",
        "approval-btc-cap",
        &account,
        "KRW-BTC",
        &policy_btc,
        krw(600_000),
        risk.clone(),
        valid_from,
        valid_until,
        now,
    )?;
    let approval_eth = register_approval(
        &mut store,
        "reg-app-eth",
        "approval-eth-cap",
        &account,
        "KRW-ETH",
        &policy_eth,
        krw(600_000),
        risk,
        valid_from,
        valid_until,
        now,
    )?;

    // 1. Allocating before configuring account cap fails closed.
    let before_cap = store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("alloc-before-cap")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-btc-0")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy_btc.reference.clone(),
            session_id: None,
            approval_id: approval_btc.clone(),
            allocated_amount_krw: krw(300_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(100_000),
                max_asset_exposure_krw: krw(250_000),
                max_loss_krw: krw(25_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: None,
        },
        now,
    );
    assert!(matches!(
        &before_cap,
        Err(error)
            if error.refusal().is_some_and(|refusal| {
                refusal.code()
                    == backcraft_contracts::RefusalReasonCode::AccountCapitalCapNotConfigured
            })
    ));

    // 2. Configure account cap: 1,000,000 KRW cap with 100,000 held funds -> max 900,000 allocatable.
    let set_cap = AutomationCapitalWrite::SetAccountCap {
        request_id: RequestId::new("set-cap-v1")?,
        account_identity: account.clone(),
        mode: AutomationSessionMode::Live,
        expected_version: 0,
        max_account_capital_krw: krw(1_000_000),
        max_account_order_notional_krw: krw(300_000),
        max_account_daily_notional_krw: krw(1_000_000),
        max_account_asset_exposure_krw: krw(500_000),
        max_account_daily_loss_krw: krw(60_000),
        account_held_funds_krw: krw(100_000),
        operator_note: Some("initial cap".into()),
    };
    let cap_applied = store.automation_capital_write(&set_cap, now)?;
    assert_eq!(
        cap_applied.receipt.outcome,
        AutomationCapitalWriteOutcome::Applied
    );
    assert_eq!(cap_applied.receipt.version, 1);

    // Exact idempotent replay returns Replayed without incrementing version.
    let cap_replayed = store.automation_capital_write(&set_cap, now)?;
    assert_eq!(
        cap_replayed.receipt.outcome,
        AutomationCapitalWriteOutcome::Replayed
    );
    assert_eq!(cap_replayed.receipt.version, 1);

    // Reusing request_id with a different payload conflicts.
    let mut mutated_cap = set_cap.clone();
    if let AutomationCapitalWrite::SetAccountCap {
        ref mut account_held_funds_krw,
        ..
    } = mutated_cap
    {
        *account_held_funds_krw = krw(50_000);
    }
    assert!(matches!(
        store.automation_capital_write(&mutated_cap, now),
        Err(LabError::Conflict(_))
    ));

    // Stale expected_version CAS fails.
    let stale_cap = AutomationCapitalWrite::SetAccountCap {
        request_id: RequestId::new("set-cap-stale")?,
        account_identity: account.clone(),
        mode: AutomationSessionMode::Live,
        expected_version: 0,
        max_account_capital_krw: krw(1_000_000),
        max_account_order_notional_krw: krw(300_000),
        max_account_daily_notional_krw: krw(1_000_000),
        max_account_asset_exposure_krw: krw(500_000),
        max_account_daily_loss_krw: krw(60_000),
        account_held_funds_krw: krw(100_000),
        operator_note: None,
    };
    assert!(matches!(
        store.automation_capital_write(&stale_cap, now),
        Err(LabError::Conflict(_))
    ));

    // 3. Strategy risk limits exceeding account cap are refused fail-closed.
    let exceeds_order_cap = store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("alloc-bad-order-limit")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-bad-1")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy_btc.reference.clone(),
            session_id: None,
            approval_id: approval_btc.clone(),
            allocated_amount_krw: krw(400_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(300_001), // > account cap 300,000
                max_asset_exposure_krw: krw(400_000),
                max_loss_krw: krw(40_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: None,
        },
        now,
    );
    assert!(
        matches!(&exceeds_order_cap, Err(LabError::Conflict(msg)) if msg.contains("STRATEGY_LIMIT_EXCEEDS_ACCOUNT_CAP")),
        "expected STRATEGY_LIMIT_EXCEEDS_ACCOUNT_CAP, got {exceeds_order_cap:?}"
    );

    // Unknown approval_id is refused.
    let unknown_approval = store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("alloc-unknown-approval")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-bad-2")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy_btc.reference.clone(),
            session_id: None,
            approval_id: AutomationApprovalId::new("approval-missing")?,
            allocated_amount_krw: krw(400_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(200_000),
                max_asset_exposure_krw: krw(400_000),
                max_loss_krw: krw(40_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: None,
        },
        now,
    );
    assert!(matches!(unknown_approval, Err(LabError::InvalidConfig(_))));

    // 4. Allocate 500,000 to BTC -> succeeds (500k + 100k held = 600k <= 1,000k).
    let btc_alloc = store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("alloc-btc-ok")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-btc")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy_btc.reference,
            session_id: None,
            approval_id: approval_btc,
            allocated_amount_krw: krw(500_000),
            strategy_held_funds_krw: krw(50_000),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(250_000),
                max_asset_exposure_krw: krw(450_000),
                max_loss_krw: krw(40_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: Some("BTC sleeve".into()),
        },
        now,
    )?;
    assert_eq!(btc_alloc.receipt.version, 1);

    // 5. Allocating 400,001 to ETH exceeds account cap (500k + 400,001 + 100k held = 1,000,001 > 1,000,000).
    let eth_over = store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("alloc-eth-over")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-eth-over")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy_eth.reference.clone(),
            session_id: None,
            approval_id: approval_eth.clone(),
            allocated_amount_krw: krw(400_001),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(200_000),
                max_asset_exposure_krw: krw(400_000),
                max_loss_krw: krw(40_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: None,
        },
        now,
    );
    assert!(
        matches!(&eth_over, Err(LabError::Conflict(msg)) if msg.contains("ACCOUNT_CAPITAL_CAP_EXCEEDED")),
        "expected ACCOUNT_CAPITAL_CAP_EXCEEDED, got {eth_over:?}"
    );

    // Allocating exactly 400,000 to ETH fills the cap cleanly (500k + 400k + 100k held = 1,000k).
    store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("alloc-eth-exact")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-eth")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy_eth.reference,
            session_id: None,
            approval_id: approval_eth,
            allocated_amount_krw: krw(400_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(200_000),
                max_asset_exposure_krw: krw(400_000),
                max_loss_krw: krw(40_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: Some("ETH sleeve".into()),
        },
        now,
    )?;

    // Lowering account cap below active commitments (900k allocated + 100k held) is refused.
    let shrink_cap = store.automation_capital_write(
        &AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new("set-cap-shrink-fail")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            expected_version: 1,
            max_account_capital_krw: krw(999_999),
            max_account_order_notional_krw: krw(300_000),
            max_account_daily_notional_krw: krw(1_000_000),
            max_account_asset_exposure_krw: krw(500_000),
            max_account_daily_loss_krw: krw(60_000),
            account_held_funds_krw: krw(100_000),
            operator_note: None,
        },
        now,
    );
    assert!(matches!(shrink_cap, Err(LabError::Conflict(_))));

    // Append-only triggers forbid UPDATE and DELETE on automation_strategy_capital_events.
    assert!(
        store
            .connection
            .execute(
                "UPDATE automation_strategy_capital_events SET delta_allocated_krw='0' WHERE event_sequence=1",
                []
            )
            .is_err()
    );
    assert!(
        store
            .connection
            .execute(
                "DELETE FROM automation_strategy_capital_events WHERE event_sequence=1",
                []
            )
            .is_err()
    );

    // Summary query reconciles remaining_allocatable_cap_krw == 0.
    let summary =
        store.automation_account_capital_summary(&account, AutomationSessionMode::Live, now)?;
    assert_eq!(summary.total_active_allocated_krw, krw(900_000));
    assert_eq!(summary.total_active_strategy_held_funds_krw, krw(50_000));
    assert_eq!(summary.remaining_allocatable_cap_krw, Some(krw(0)));
    assert_eq!(summary.active_allocations.len(), 2);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn concurrent_double_reservation_is_impossible_across_two_strategies_on_shared_account()
-> Result<(), LabError> {
    // Part A: Two concurrent OS threads dispatching through DatabaseOwner handles.
    let root = TempRoot::new("concurrent-owner");
    let now = ts("2026-12-01T12:00:00Z");
    let valid_from = ts("2026-12-01T00:00:00Z");
    let valid_until = ts("2027-01-01T00:00:00Z");
    let account = live_account("concurrent-shared-cash");

    let (btc_admission, eth_admission) = {
        let mut store = Store::open(&root.0)?;
        enable_live_controls(&mut store, now)?;
        let risk = shared_live_risk();
        let pol_btc = create_policy(&mut store, "conc-pol-btc", "conc-btc", now)?;
        let pol_eth = create_policy(&mut store, "conc-pol-eth", "conc-eth", now)?;
        let app_btc = register_approval(
            &mut store,
            "conc-app-btc",
            "approval-conc-btc",
            &account,
            "KRW-BTC",
            &pol_btc,
            krw(450_000),
            risk.clone(),
            valid_from,
            valid_until,
            now,
        )?;
        let app_eth = register_approval(
            &mut store,
            "conc-app-eth",
            "approval-conc-eth",
            &account,
            "KRW-ETH",
            &pol_eth,
            krw(450_000),
            risk.clone(),
            valid_from,
            valid_until,
            now,
        )?;
        let sess_btc = start_live_session(
            &mut store,
            "conc-start-btc",
            &account,
            "KRW-BTC",
            &pol_btc,
            risk.clone(),
            Some(app_btc.clone()),
            now,
        )?;
        let sess_eth = start_live_session(
            &mut store,
            "conc-start-eth",
            &account,
            "KRW-ETH",
            &pol_eth,
            risk,
            Some(app_eth.clone()),
            now,
        )?;

        // Account cap 1,000,000 with 100,000 held funds; actual exchange KRW = 600,000
        // => tradable free cash = 600,000 - 100,000 = 500,000 KRW!
        store.automation_capital_write(
            &AutomationCapitalWrite::SetAccountCap {
                request_id: RequestId::new("conc-cap")?,
                account_identity: account.clone(),
                mode: AutomationSessionMode::Live,
                expected_version: 0,
                max_account_capital_krw: krw(1_000_000),
                max_account_order_notional_krw: krw(500_000),
                max_account_daily_notional_krw: krw(2_000_000),
                max_account_asset_exposure_krw: krw(1_000_000),
                max_account_daily_loss_krw: krw(100_000),
                account_held_funds_krw: krw(100_000),
                operator_note: None,
            },
            now,
        )?;
        for (req, alloc_id, pol, sess, app) in [
            (
                "conc-alloc-btc",
                "alloc-conc-btc",
                pol_btc,
                &sess_btc,
                app_btc,
            ),
            (
                "conc-alloc-eth",
                "alloc-conc-eth",
                pol_eth,
                &sess_eth,
                app_eth,
            ),
        ] {
            store.automation_capital_write(
                &AutomationCapitalWrite::AllocateCapital {
                    request_id: RequestId::new(req)?,
                    allocation_id: AutomationCapitalAllocationId::new(alloc_id)?,
                    account_identity: account.clone(),
                    mode: AutomationSessionMode::Live,
                    policy_ref: pol.reference,
                    session_id: Some(sess.clone()),
                    approval_id: app,
                    allocated_amount_krw: krw(450_000),
                    strategy_held_funds_krw: krw(0),
                    risk_limits: AutomationStrategyRiskLimits {
                        max_order_notional_krw: krw(400_000),
                        max_asset_exposure_krw: krw(450_000),
                        max_loss_krw: krw(50_000),
                        hard_stop_loss_bps: Some(300),
                    },
                    valid_from_utc: valid_from,
                    valid_until_utc: valid_until,
                    note: None,
                },
                now,
            )?;
        }

        // Snapshot with 600,000 KRW free (500,000 tradable after 100,000 held funds).
        store.automation_record_account_snapshot_with_policy(
            &account,
            AutomationSessionMode::Live,
            now,
            now,
            &[bal("KRW", "600000", "0")],
            LiveExecutionPolicy::OperatorEnabled,
        )?;

        // Both strategies request 250,000 notional + 125 fee (5 bps) = 250,125 KRW each.
        // Sum = 500,250 > 500,000 tradable cash: ONLY ONE may succeed!
        let btc_adm = record_buy_intent_and_make_admission(
            &mut store,
            &sess_btc,
            "KRW-BTC",
            "2026-12-01T11:00:00Z",
            "2026-12-01T12:00:00Z",
            100_000,
            "conc-btc-buy-1",
            AutomationOrderKind::MarketBuy {
                budget: krw(250_000),
            },
            krw(250_000),
            now,
        )?;
        let eth_adm = record_buy_intent_and_make_admission(
            &mut store,
            &sess_eth,
            "KRW-ETH",
            "2026-12-01T11:00:00Z",
            "2026-12-01T12:00:00Z",
            100_000,
            "conc-eth-buy-1",
            AutomationOrderKind::MarketBuy {
                budget: krw(250_000),
            },
            krw(250_000),
            now,
        )?;
        (btc_adm, eth_adm)
    };

    // Fire both admissions simultaneously via two independent OS threads against DatabaseOwner.
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let handle = owner.handle();
    // Re-enable live send after boot epoch rotation on DatabaseOwner startup.
    handle.call_blocking("re-enable-send", move |store| {
        let snap = store.live_order_control_snapshot()?;
        set_live_send_gate(store, &snap.boot_epoch, "conc-enable-owner", true, now)
    })?;

    let barrier = Arc::new(Barrier::new(2));
    let h1 = handle.clone();
    let b1 = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        b1.wait();
        h1.call_blocking("admit-btc", move |store| {
            store.automation_admit_order_with_policy(
                btc_admission,
                now,
                LiveExecutionPolicy::OperatorEnabled,
            )
        })
    });
    let h2 = handle.clone();
    let b2 = Arc::clone(&barrier);
    let t2 = std::thread::spawn(move || {
        b2.wait();
        h2.call_blocking("admit-eth", move |store| {
            store.automation_admit_order_with_policy(
                eth_admission,
                now,
                LiveExecutionPolicy::OperatorEnabled,
            )
        })
    });

    let r1 = t1.join().expect("thread 1 panicked");
    let r2 = t2.join().expect("thread 2 panicked");
    let outcomes = [&r1, &r2];
    let ok_count = outcomes.iter().filter(|r| r.is_ok()).count();
    let conflict_count = outcomes
        .iter()
        .filter(|r| matches!(r, Err(LabError::Conflict(_))))
        .count();
    assert_eq!(
        ok_count, 1,
        "exactly one strategy may reserve; r1={r1:?}, r2={r2:?}"
    );
    assert_eq!(
        conflict_count, 1,
        "second strategy must fail with Conflict; r1={r1:?}, r2={r2:?}"
    );

    let summary = handle.call_blocking("verify-owner-summary", move |store| {
        store.automation_account_capital_summary(&account, AutomationSessionMode::Live, now)
    })?;
    assert_eq!(summary.account_local_reserved_quote_krw, krw_dec("250125"));
    owner.shutdown()?;

    // Part B: Direct two-connection SQLite concurrency test verifying TransactionBehavior::Immediate.
    let root2 = TempRoot::new("concurrent-direct-stores");
    let account2 = live_account("concurrent-direct-sqlite");
    let (adm_a, adm_b) = {
        let mut store = Store::open(&root2.0)?;
        enable_live_controls(&mut store, now)?;
        let risk = shared_live_risk();
        let pol_a = create_policy(&mut store, "dir-pol-a", "dir-btc", now)?;
        let pol_b = create_policy(&mut store, "dir-pol-b", "dir-eth", now)?;
        let app_a = register_approval(
            &mut store,
            "dir-app-a",
            "approval-dir-btc",
            &account2,
            "KRW-BTC",
            &pol_a,
            krw(450_000),
            risk.clone(),
            valid_from,
            valid_until,
            now,
        )?;
        let app_b = register_approval(
            &mut store,
            "dir-app-b",
            "approval-dir-eth",
            &account2,
            "KRW-ETH",
            &pol_b,
            krw(450_000),
            risk.clone(),
            valid_from,
            valid_until,
            now,
        )?;
        let sess_a = start_live_session(
            &mut store,
            "dir-start-a",
            &account2,
            "KRW-BTC",
            &pol_a,
            risk.clone(),
            Some(app_a.clone()),
            now,
        )?;
        let sess_b = start_live_session(
            &mut store,
            "dir-start-b",
            &account2,
            "KRW-ETH",
            &pol_b,
            risk,
            Some(app_b.clone()),
            now,
        )?;
        store.automation_capital_write(
            &AutomationCapitalWrite::SetAccountCap {
                request_id: RequestId::new("dir-cap")?,
                account_identity: account2.clone(),
                mode: AutomationSessionMode::Live,
                expected_version: 0,
                max_account_capital_krw: krw(1_000_000),
                max_account_order_notional_krw: krw(500_000),
                max_account_daily_notional_krw: krw(2_000_000),
                max_account_asset_exposure_krw: krw(1_000_000),
                max_account_daily_loss_krw: krw(100_000),
                account_held_funds_krw: krw(100_000),
                operator_note: None,
            },
            now,
        )?;
        for (req, alloc_id, pol, sess, app) in [
            ("dir-alloc-a", "alloc-dir-btc", pol_a, &sess_a, app_a),
            ("dir-alloc-b", "alloc-dir-eth", pol_b, &sess_b, app_b),
        ] {
            store.automation_capital_write(
                &AutomationCapitalWrite::AllocateCapital {
                    request_id: RequestId::new(req)?,
                    allocation_id: AutomationCapitalAllocationId::new(alloc_id)?,
                    account_identity: account2.clone(),
                    mode: AutomationSessionMode::Live,
                    policy_ref: pol.reference,
                    session_id: Some(sess.clone()),
                    approval_id: app,
                    allocated_amount_krw: krw(450_000),
                    strategy_held_funds_krw: krw(0),
                    risk_limits: AutomationStrategyRiskLimits {
                        max_order_notional_krw: krw(400_000),
                        max_asset_exposure_krw: krw(450_000),
                        max_loss_krw: krw(50_000),
                        hard_stop_loss_bps: Some(300),
                    },
                    valid_from_utc: valid_from,
                    valid_until_utc: valid_until,
                    note: None,
                },
                now,
            )?;
        }
        store.automation_record_account_snapshot_with_policy(
            &account2,
            AutomationSessionMode::Live,
            now,
            now,
            &[bal("KRW", "600000", "0")],
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        let a = record_buy_intent_and_make_admission(
            &mut store,
            &sess_a,
            "KRW-BTC",
            "2026-12-01T11:00:00Z",
            "2026-12-01T12:00:00Z",
            100_000,
            "dir-btc-buy-1",
            AutomationOrderKind::MarketBuy {
                budget: krw(250_000),
            },
            krw(250_000),
            now,
        )?;
        let b = record_buy_intent_and_make_admission(
            &mut store,
            &sess_b,
            "KRW-ETH",
            "2026-12-01T11:00:00Z",
            "2026-12-01T12:00:00Z",
            100_000,
            "dir-eth-buy-1",
            AutomationOrderKind::MarketBuy {
                budget: krw(250_000),
            },
            krw(250_000),
            now,
        )?;
        (a, b)
    };

    let barrier2 = Arc::new(Barrier::new(2));
    let path_a = root2.0.clone();
    let path_b = root2.0.clone();
    let b_a = Arc::clone(&barrier2);
    let b_b = Arc::clone(&barrier2);
    let ta = std::thread::spawn(move || {
        let mut s = Store::open(&path_a)?;
        b_a.wait();
        s.automation_admit_order_with_policy(adm_a, now, LiveExecutionPolicy::OperatorEnabled)
    });
    let tb = std::thread::spawn(move || {
        let mut s = Store::open(&path_b)?;
        b_b.wait();
        s.automation_admit_order_with_policy(adm_b, now, LiveExecutionPolicy::OperatorEnabled)
    });
    let ra = ta.join().expect("direct store thread A panicked");
    let rb = tb.join().expect("direct store thread B panicked");
    let direct_ok = [&ra, &rb].iter().filter(|r| r.is_ok()).count();
    let direct_conflict = [&ra, &rb]
        .iter()
        .filter(|r| matches!(r, Err(LabError::Conflict(_))))
        .count();
    assert_eq!(
        direct_ok, 1,
        "direct immediate tx must admit exactly one; ra={ra:?}, rb={rb:?}"
    );
    assert_eq!(
        direct_conflict, 1,
        "direct immediate tx must conflict second; ra={ra:?}, rb={rb:?}"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn partial_fill_cancel_and_restart_reconcile_allocated_spent_fee_and_balances_to_exact_won()
-> Result<(), LabError> {
    let root = TempRoot::new("partial-fill-cancel-restart");
    let t0 = ts("2026-12-01T12:00:00Z");
    let t1 = ts("2026-12-01T12:00:05Z");
    let t2 = ts("2026-12-01T12:00:10Z");
    let t3 = ts("2026-12-01T12:00:15Z");
    let valid_from = ts("2026-12-01T00:00:00Z");
    let valid_until = ts("2027-01-01T00:00:00Z");
    let account = live_account("partial-cancel-restart");
    let alloc_id = AutomationCapitalAllocationId::new("alloc-pcr-btc")?;

    let session_id = {
        let mut store = Store::open(&root.0)?;
        enable_live_controls(&mut store, t0)?;
        let risk = shared_live_risk();
        let policy = create_policy(&mut store, "pcr-pol", "pcr-btc", t0)?;
        let approval_id = register_approval(
            &mut store,
            "pcr-app",
            "approval-pcr-btc",
            &account,
            "KRW-BTC",
            &policy,
            krw(500_000),
            risk.clone(),
            valid_from,
            valid_until,
            t0,
        )?;
        let session_id = start_live_session(
            &mut store,
            "pcr-start",
            &account,
            "KRW-BTC",
            &policy,
            risk,
            Some(approval_id.clone()),
            t0,
        )?;

        store.automation_capital_write(
            &AutomationCapitalWrite::SetAccountCap {
                request_id: RequestId::new("pcr-cap")?,
                account_identity: account.clone(),
                mode: AutomationSessionMode::Live,
                expected_version: 0,
                max_account_capital_krw: krw(1_000_000),
                max_account_order_notional_krw: krw(500_000),
                max_account_daily_notional_krw: krw(2_000_000),
                max_account_asset_exposure_krw: krw(1_000_000),
                max_account_daily_loss_krw: krw(100_000),
                account_held_funds_krw: krw(100_000),
                operator_note: None,
            },
            t0,
        )?;
        store.automation_capital_write(
            &AutomationCapitalWrite::AllocateCapital {
                request_id: RequestId::new("pcr-alloc")?,
                allocation_id: alloc_id.clone(),
                account_identity: account.clone(),
                mode: AutomationSessionMode::Live,
                policy_ref: policy.reference,
                session_id: Some(session_id.clone()),
                approval_id,
                allocated_amount_krw: krw(500_000),
                strategy_held_funds_krw: krw(50_000),
                risk_limits: AutomationStrategyRiskLimits {
                    max_order_notional_krw: krw(400_000),
                    max_asset_exposure_krw: krw(500_000),
                    max_loss_krw: krw(50_000),
                    hard_stop_loss_bps: Some(300),
                },
                valid_from_utc: valid_from,
                valid_until_utc: valid_until,
                note: None,
            },
            t0,
        )?;

        // Initial snapshot: 1,000,000 KRW free.
        store.automation_record_account_snapshot_with_policy(
            &account,
            AutomationSessionMode::Live,
            t0,
            t0,
            &[bal("KRW", "1000000", "0")],
            LiveExecutionPolicy::OperatorEnabled,
        )?;

        // Step 1: Admit Limit Buy 3.0 BTC @ 100,000 KRW = 300,000 notional + 150 fee (5 bps) = 300,150.
        let admission = record_buy_intent_and_make_admission(
            &mut store,
            &session_id,
            "KRW-BTC",
            "2026-12-01T11:00:00Z",
            "2026-12-01T12:00:00Z",
            100_000,
            "pcr-limit-buy",
            AutomationOrderKind::Limit {
                volume: qty_dec("3"),
                price: price(100_000),
            },
            krw(300_000),
            t0,
        )?;
        let order_id = admission.request.client_identifier.clone();
        let rules = admission.rules.clone();
        store.automation_admit_order_with_policy(
            admission,
            t0,
            LiveExecutionPolicy::OperatorEnabled,
        )?;

        // Immediately after reservation: strategy_unreserved = 500,000 - 50,000 - 300,150 = 149,850.
        let after_reserve = store.automation_session_capital_status(&session_id, t0)?;
        let cash = after_reserve
            .capital_allocation
            .as_ref()
            .expect("allocated")
            .segregation
            .strategy_cash
            .as_ref()
            .expect("strategy cash");
        assert_eq!(cash.active_reserved_quote_krw, krw_dec("300150"));
        assert_eq!(
            cash.strategy_unreserved_krw,
            SignedAmount::new(Decimal::from(149_850))?
        );

        // Recall exceeding unreserved (150,000 > 149,850) must be refused.
        assert!(matches!(
            store.automation_capital_write(
                &AutomationCapitalWrite::RecallCapital {
                    request_id: RequestId::new("pcr-recall-too-much-reserved")?,
                    allocation_id: alloc_id.clone(),
                    expected_version: 1,
                    recall_amount_krw: krw(150_000),
                    note: None,
                },
                t0,
            ),
            Err(LabError::Conflict(msg)) if msg.contains("CAPITAL_RECALL_EXCEEDS_UNRESERVED_CASH")
        ));

        // Step 2: Claim send -> SUBMITTED_UNKNOWN (unresolved bucket locks 300,150 & blocks recall).
        store.automation_claim_order_for_send_with_policy(
            &order_id,
            &rules,
            t1,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        let during_unknown = store.automation_session_capital_status(&session_id, t1)?;
        assert_eq!(
            during_unknown
                .segregation
                .unresolved_orders
                .account_unresolved_count,
            1
        );
        assert_eq!(
            during_unknown
                .segregation
                .unresolved_orders
                .session_unresolved_count,
            Some(1)
        );
        assert_eq!(
            during_unknown
                .segregation
                .unresolved_orders
                .session_unresolved_reserved_quote_krw,
            Some(krw_dec("300150"))
        );
        assert!(
            during_unknown
                .segregation
                .unresolved_orders
                .blocking_new_risk
        );
        assert!(matches!(
            store.automation_capital_write(
                &AutomationCapitalWrite::RecallCapital {
                    request_id: RequestId::new("pcr-recall-unresolved")?,
                    allocation_id: alloc_id.clone(),
                    expected_version: 1,
                    recall_amount_krw: krw(1_000),
                    note: None,
                },
                t1,
            ),
            Err(LabError::Conflict(msg)) if msg.contains("CAPITAL_RECALL_BLOCKED_UNRESOLVED_ORDERS")
        ));

        // Step 3: Partial fill (1.2 BTC @ 100,000 = 120,000, paid_fee = 60, locked = 180,090).
        let trade_partial = serde_json::json!({
            "market": "KRW-BTC",
            "uuid": "trade-pcr-partial-1",
            "price": "100000",
            "volume": "1.2",
            "funds": "120000",
            "trend": "up",
            "created_at": t2.to_rfc3339(),
            "side": "bid"
        });
        let partial_detail = UpbitOrderDetail {
            uuid: "venue-pcr-1".into(),
            identifier: Some(order_id.as_str().to_owned()),
            side: "bid".into(),
            ord_type: "limit".into(),
            price: Some(Decimal::from(100_000)),
            state: "wait".into(),
            market: "KRW-BTC".into(),
            created_at: t1.to_rfc3339(),
            volume: Some(Decimal::from(3)),
            remaining_volume: Some(Decimal::from_str_exact("1.8").expect("1.8")),
            reserved_fee: Some(Decimal::from(150)),
            remaining_fee: Some(Decimal::from(90)),
            paid_fee: Some(Decimal::from(60)),
            locked: Some(Decimal::from(180_090)),
            executed_volume: Some(Decimal::from_str_exact("1.2").expect("1.2")),
            trades_count: Some(1),
            trades: vec![trade_partial.clone()],
        };
        let partial_view = store.automation_reconcile_order(&partial_detail, t2)?;
        assert_eq!(partial_view.state, AutomationOrderState::PartiallyFilled);

        // Verify partial-fill accounting: spent 120,060, still reserved 180,090 => unreserved stays 149,850!
        let during_partial = store.automation_session_capital_status(&session_id, t2)?;
        let partial_cash = during_partial
            .capital_allocation
            .as_ref()
            .expect("allocated")
            .segregation
            .strategy_cash
            .as_ref()
            .expect("cash");
        assert_eq!(partial_cash.settled_buy_funds_krw, krw(120_000));
        assert_eq!(partial_cash.settled_paid_fees_krw, krw(60));
        assert_eq!(
            partial_cash.settled_net_quote_cashflow_krw,
            SignedAmount::new(Decimal::from(-120_060))?
        );
        assert_eq!(partial_cash.active_reserved_quote_krw, krw(180_090));
        assert_eq!(
            partial_cash.strategy_unreserved_krw,
            SignedAmount::new(Decimal::from(149_850))?
        );

        // Step 4: Cancel remaining 1.8 BTC -> CANCELLED, locked=0, remaining_fee=0.
        let cancelled_detail = UpbitOrderDetail {
            uuid: "venue-pcr-1".into(),
            identifier: Some(order_id.as_str().to_owned()),
            side: "bid".into(),
            ord_type: "limit".into(),
            price: Some(Decimal::from(100_000)),
            state: "cancel".into(),
            market: "KRW-BTC".into(),
            created_at: t1.to_rfc3339(),
            volume: Some(Decimal::from(3)),
            remaining_volume: Some(Decimal::from_str_exact("1.8").expect("1.8")),
            reserved_fee: Some(Decimal::from(150)),
            remaining_fee: Some(Decimal::ZERO),
            paid_fee: Some(Decimal::from(60)),
            locked: Some(Decimal::ZERO),
            executed_volume: Some(Decimal::from_str_exact("1.2").expect("1.2")),
            trades_count: Some(1),
            trades: vec![trade_partial],
        };
        let cancelled_view = store.automation_reconcile_order(&cancelled_detail, t3)?;
        assert_eq!(cancelled_view.state, AutomationOrderState::Cancelled);

        // Record post-cancel reconciled snapshot (1,000,000 - 120,000 - 60 = 879,940 KRW free, 1.2 BTC).
        let t4 = ts("2026-12-01T12:00:20Z");
        store.automation_record_account_snapshot_with_policy(
            &account,
            AutomationSessionMode::Live,
            t4,
            t4,
            &[bal("KRW", "879940", "0"), bal("BTC", "1.2", "0")],
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        session_id
    };

    // Step 5: Close and reopen Store (restart simulation) and verify exact Decimal Won reconciliation!
    let t5 = ts("2026-12-01T12:00:25Z");
    let mut reopened = Store::open(&root.0)?;
    let status = reopened.automation_session_capital_status(&session_id, t5)?;
    assert!(!status.unattributed_legacy_session);
    let proj = status.capital_allocation.expect("allocated after restart");
    assert_eq!(proj.allocation.allocated_amount_krw, krw(500_000));
    assert_eq!(proj.allocation.strategy_held_funds_krw, krw(50_000));
    assert_eq!(proj.strategy_base_qty, qty_dec("1.2"));
    let cash = proj.segregation.strategy_cash.expect("strategy cash");
    assert_eq!(cash.settled_buy_funds_krw, krw(120_000));
    assert_eq!(cash.settled_sell_funds_krw, krw(0));
    assert_eq!(cash.settled_paid_fees_krw, krw(60));
    assert_eq!(
        cash.settled_net_quote_cashflow_krw,
        SignedAmount::new(Decimal::from(-120_060))?
    );
    assert_eq!(cash.active_reserved_quote_krw, krw(0));
    // Released remainder = 180,090 => unreserved = 149,850 + 180,090 = 329,940!
    assert_eq!(
        cash.strategy_unreserved_krw,
        SignedAmount::new(Decimal::from(329_940))?
    );
    // Account tradable free = 879,940 - 100,000 (account held) - 50,000 (strategy held) = 729,940.
    assert_eq!(cash.account_tradable_free_quote_krw, Some(krw(729_940)));
    assert_eq!(cash.effective_available_for_buy_krw, Some(krw(329_940)));

    // Single-authority check: automation_account_position.unreserved_krw == 329,940!
    let pos = reopened.automation_account_position(&session_id, price(100_000), t5)?;
    assert_eq!(pos.unreserved_krw, krw(329_940));

    // Recall > 329,940 (trying to recall deployed 120,060 or held 50,000) is refused!
    assert!(matches!(
        reopened.automation_capital_write(
            &AutomationCapitalWrite::RecallCapital {
                request_id: RequestId::new("pcr-recall-deployed-refused")?,
                allocation_id: alloc_id.clone(),
                expected_version: 1,
                recall_amount_krw: krw(329_941),
                note: None,
            },
            t5,
        ),
        Err(LabError::Conflict(msg)) if msg.contains("CAPITAL_RECALL_EXCEEDS_UNRESERVED_CASH")
    ));

    // Recalling 200,000 (<= 329,940) succeeds and increments version to 2.
    let recalled = reopened.automation_capital_write(
        &AutomationCapitalWrite::RecallCapital {
            request_id: RequestId::new("pcr-recall-200k")?,
            allocation_id: alloc_id,
            expected_version: 1,
            recall_amount_krw: krw(200_000),
            note: Some("partial recall after cancel".into()),
        },
        t5,
    )?;
    assert_eq!(recalled.receipt.version, 2);
    let recalled_alloc = recalled.allocation.expect("recalled allocation");
    assert_eq!(recalled_alloc.allocated_amount_krw, krw(300_000));
    assert_eq!(
        recalled_alloc.state,
        AutomationCapitalAllocationState::Active
    );
    drop(reopened);

    // Reopen through DatabaseOwner to verify durable survival across owner lifecycle.
    let owner = DatabaseOwner::open(root.0.clone())?;
    let sid_clone = session_id.clone();
    let after_owner = owner
        .handle()
        .call_blocking("read-after-owner-reopen", move |store| {
            store.automation_session_capital_status(&sid_clone, t5)
        })?;
    let final_cash = after_owner
        .capital_allocation
        .expect("allocated")
        .segregation
        .strategy_cash
        .expect("cash");
    assert_eq!(final_cash.allocated_amount_krw, krw(300_000));
    assert_eq!(
        final_cash.strategy_unreserved_krw,
        SignedAmount::new(Decimal::from(129_940))?
    );
    owner.shutdown()?;
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn strategy_loss_limit_blocks_new_bid_while_risk_reducing_ask_follows_exit_risk_safety()
-> Result<(), LabError> {
    let root = TempRoot::new("strategy-loss-limit");
    let mut store = Store::open(&root.0)?;
    let t0 = ts("2026-12-01T12:00:00Z");
    let t1 = ts("2026-12-01T12:00:05Z");
    let t2 = ts("2026-12-01T13:00:00Z");
    let valid_from = ts("2026-12-01T00:00:00Z");
    let valid_until = ts("2026-12-01T20:00:00Z");
    let account = live_account("strategy-loss-limit");
    enable_live_controls(&mut store, t0)?;
    let risk = shared_live_risk(); // account daily/activation loss limit = 100,000
    let policy = create_policy(&mut store, "loss-pol", "loss-btc", t0)?;
    let approval_id = register_approval(
        &mut store,
        "loss-app",
        "approval-loss-btc",
        &account,
        "KRW-BTC",
        &policy,
        krw(500_000),
        risk.clone(),
        valid_from,
        valid_until,
        t0,
    )?;
    let session_id = start_live_session(
        &mut store,
        "loss-start",
        &account,
        "KRW-BTC",
        &policy,
        risk,
        Some(approval_id.clone()),
        t0,
    )?;
    let alloc_id = AutomationCapitalAllocationId::new("alloc-loss-btc")?;
    store.automation_capital_write(
        &AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new("loss-cap")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            expected_version: 0,
            max_account_capital_krw: krw(1_000_000),
            max_account_order_notional_krw: krw(500_000),
            max_account_daily_notional_krw: krw(2_000_000),
            max_account_asset_exposure_krw: krw(1_000_000),
            max_account_daily_loss_krw: krw(100_000),
            account_held_funds_krw: krw(0),
            operator_note: None,
        },
        t0,
    )?;
    // Strategy-specific loss limit is tighter (25,000 KRW) than account cap (100,000 KRW).
    store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("loss-alloc")?,
            allocation_id: alloc_id.clone(),
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy.reference,
            session_id: Some(session_id.clone()),
            approval_id,
            allocated_amount_krw: krw(500_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(300_000),
                max_asset_exposure_krw: krw(400_000),
                max_loss_krw: krw(25_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: None,
        },
        t0,
    )?;
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t0,
        t0,
        &[bal("KRW", "1000000", "0")],
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // Buy 2.0 BTC @ 100,000 = 200,000 + 100 fee (total spent = 200,100).
    let entry_adm = record_buy_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T11:00:00Z",
        "2026-12-01T12:00:00Z",
        100_000,
        "loss-entry-buy",
        AutomationOrderKind::Limit {
            volume: qty_dec("2"),
            price: price(100_000),
        },
        krw(200_000),
        t0,
    )?;
    let entry_id = entry_adm.request.client_identifier.clone();
    let entry_rules = entry_adm.rules.clone();
    store.automation_admit_order_with_policy(
        entry_adm,
        t0,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    store.automation_claim_order_for_send_with_policy(
        &entry_id,
        &entry_rules,
        t1,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    store.automation_reconcile_order(
        &UpbitOrderDetail {
            uuid: "venue-loss-buy".into(),
            identifier: Some(entry_id.as_str().to_owned()),
            side: "bid".into(),
            ord_type: "limit".into(),
            price: Some(Decimal::from(100_000)),
            state: "done".into(),
            market: "KRW-BTC".into(),
            created_at: t1.to_rfc3339(),
            volume: Some(Decimal::from(2)),
            remaining_volume: Some(Decimal::ZERO),
            reserved_fee: Some(Decimal::from(100)),
            remaining_fee: Some(Decimal::ZERO),
            paid_fee: Some(Decimal::from(100)),
            locked: Some(Decimal::ZERO),
            executed_volume: Some(Decimal::from(2)),
            trades_count: Some(1),
            trades: vec![serde_json::json!({
                "market": "KRW-BTC",
                "uuid": "trade-loss-buy-1",
                "price": "100000",
                "volume": "2",
                "funds": "200000",
                "trend": "up",
                "created_at": t1.to_rfc3339(),
                "side": "bid"
            })],
        },
        t1,
    )?;

    // Price drops to 85,000: 2.0 * 85,000 = 170,000 => strategy_pnl = -200,100 + 170,000 = -30,100!
    // Strategy loss 30,100 >= 25,000 limit, while account loss 30,100 < 100,000 limit!
    let t2_snap = ts("2026-12-01T13:00:00Z");
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t2_snap,
        t2_snap,
        &[bal("KRW", "799900", "0"), bal("BTC", "2", "0")],
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // New Bid at mark 85,000 MUST be blocked by STRATEGY_LOSS_LIMIT_REACHED.
    let blocked_bid = record_buy_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T12:00:00Z",
        "2026-12-01T13:00:00Z",
        85_000,
        "loss-blocked-bid",
        AutomationOrderKind::MarketBuy {
            budget: krw(50_000),
        },
        krw(50_000),
        t2,
    )?;
    let blocked_bid_intent = blocked_bid.intent_id.clone();
    let bid_res = store.automation_admit_order_with_policy(
        blocked_bid,
        t2,
        LiveExecutionPolicy::OperatorEnabled,
    );
    assert!(
        matches!(&bid_res, Err(LabError::Conflict(msg)) if msg.contains("STRATEGY_LOSS_LIMIT_REACHED")),
        "expected STRATEGY_LOSS_LIMIT_REACHED, got {bid_res:?}"
    );
    store.automation_reject_intent(&blocked_bid_intent, "STRATEGY_LOSS_LIMIT_REACHED", t2)?;

    // Projection reflects strategy_loss_used_krw = 30,100 and strategy_loss_limit_reached = true.
    let view = store.automation_get_session_with_policy(
        &session_id,
        t2,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let cap_proj = view
        .account_risk
        .as_ref()
        .expect("risk")
        .capital_allocation
        .as_ref()
        .expect("capital allocation");
    assert_eq!(cap_proj.strategy_loss_used_krw, Some(krw(30_100)));
    assert!(cap_proj.strategy_loss_limit_reached);
    assert!(
        view.account_risk
            .as_ref()
            .expect("risk")
            .admission_block_reasons
            .iter()
            .any(|r| r == "STRATEGY_LOSS_LIMIT_REACHED")
    );

    // Risk-reducing Ask (1.0 BTC <= 2.0 BTC strategy inventory) IS PERMITTED when healthy!
    let t3 = ts("2026-12-01T14:00:00Z");
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t3,
        t3,
        &[bal("KRW", "799900", "0"), bal("BTC", "2", "0")],
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let exit_adm = record_sell_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T13:00:00Z",
        "2026-12-01T14:00:00Z",
        85_000,
        "loss-reducing-ask",
        qty_dec("1"),
        t3,
    )?;
    let exit_order = store.automation_admit_order_with_policy(
        exit_adm,
        t3,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(exit_order.state, AutomationOrderState::Reserved);

    // Release the reserved exit so we can verify safety gates NEVER get bypassed.
    store.automation_reject_reserved_order(&exit_order.client_identifier, "test cleanup", t3)?;

    // Safety Gate 1: LiveOrderControl send OFF MUST block even risk-reducing Ask!
    set_live_send_gate(&mut store, "capital-boot", "loss-disable-send", false, t3)?;
    let t4 = ts("2026-12-01T15:00:00Z");
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t4,
        t4,
        &[bal("KRW", "799900", "0"), bal("BTC", "2", "0")],
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let ask_when_send_off = record_sell_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T14:00:00Z",
        "2026-12-01T15:00:00Z",
        85_000,
        "loss-ask-send-off",
        qty_dec("1"),
        t4,
    )?;
    let send_off_intent = ask_when_send_off.intent_id.clone();
    assert!(matches!(
        store.automation_admit_order_with_policy(
            ask_when_send_off,
            t4,
            LiveExecutionPolicy::OperatorEnabled,
        ),
        Err(LabError::BlockedEvidence(_))
    ));
    store.automation_reject_intent(&send_off_intent, "LIVE_ORDER_SENDING_DISABLED", t4)?;

    // Re-enable send, latch Emergency Stop -> MUST ALSO block risk-reducing Ask!
    set_live_send_gate(&mut store, "capital-boot", "loss-reenable-send", true, t4)?;
    let tc = store.trading_control_snapshot()?;
    store.apply_trading_control(
        TradingControlAction::EmergencyStop,
        "loss-emergency",
        tc.sequence,
        ControlDecisionContext {
            live_trading_enabled: true,
            approval_valid: true,
        },
        &t4.to_rfc3339(),
    )?;
    let t5 = ts("2026-12-01T16:00:00Z");
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t5,
        t5,
        &[bal("KRW", "799900", "0"), bal("BTC", "2", "0")],
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let ask_when_emergency = record_sell_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T15:00:00Z",
        "2026-12-01T16:00:00Z",
        85_000,
        "loss-ask-emergency",
        qty_dec("1"),
        t5,
    )?;
    assert!(matches!(
        store.automation_admit_order_with_policy(
            ask_when_emergency,
            t5,
            LiveExecutionPolicy::OperatorEnabled,
        ),
        Err(LabError::BlockedEvidence(_))
    ));
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn five_way_segregation_buckets_and_zero_historical_backfill_for_legacy_sessions()
-> Result<(), LabError> {
    let root = TempRoot::new("segregation-and-legacy");
    let mut store = Store::open(&root.0)?;
    let t0 = ts("2026-12-01T10:00:00Z");
    let t1 = ts("2026-12-01T10:00:05Z");
    let t2 = ts("2026-12-01T11:00:00Z");
    let t3 = ts("2026-12-01T12:00:00Z");
    let t4 = ts("2026-12-01T12:00:10Z");
    let valid_from = ts("2026-12-01T00:00:00Z");
    let valid_until = ts("2027-01-01T00:00:00Z");
    let account = live_account("segregation-five-buckets");
    enable_live_controls(&mut store, t0)?;
    let risk = shared_live_risk();
    let pol_legacy = create_policy(&mut store, "seg-pol-legacy", "legacy-btc", t0)?;
    let pol_eth = create_policy(&mut store, "seg-pol-eth", "alloc-eth", t0)?;

    // 1. Legacy session WITHOUT capital allocation (and with a historical order/fill).
    store.automation_adoption_write(
        &AutomationAdoptionWrite::SetAdoptionPolicy {
            request_id: RequestId::new("seg-observe-legacy-for-fixture")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            enforcement: backcraft_contracts::AutomationAdoptionEnforcementMode::ObserveLegacy,
            operator_note: Some("enable observe legacy to seed legacy unbound fixture".into()),
        },
        t0,
    )?;
    let legacy_session = start_live_session(
        &mut store,
        "seg-start-legacy",
        &account,
        "KRW-BTC",
        &pol_legacy,
        risk.clone(),
        None,
        t0,
    )?;
    // Also register approval & start ETH session now so ETH has a verified candle mark for
    // the account's activation reference (holding UserHeld 2.5 ETH).
    let approval_eth = register_approval(
        &mut store,
        "seg-app-eth",
        "approval-seg-eth",
        &account,
        "KRW-ETH",
        &pol_eth,
        krw(400_000),
        risk.clone(),
        valid_from,
        valid_until,
        t0,
    )?;
    let eth_session = start_live_session(
        &mut store,
        "seg-start-eth",
        &account,
        "KRW-ETH",
        &pol_eth,
        risk.clone(),
        Some(approval_eth.clone()),
        t0,
    )?;
    let eth_seed_obs = completed_market_observation(
        "KRW-ETH",
        "2026-12-01T08:00:00Z",
        "2026-12-01T09:00:00Z",
        Decimal::from(100_000),
    )?;
    insert_test_candle(&mut store, &eth_session, &eth_seed_obs)?;
    let eth_seed_obs2 = completed_market_observation(
        "KRW-ETH",
        "2026-12-01T09:00:00Z",
        "2026-12-01T10:00:00Z",
        Decimal::from(100_000),
    )?;
    insert_test_candle(&mut store, &eth_session, &eth_seed_obs2)?;
    let btc_seed_obs = completed_market_observation(
        "KRW-BTC",
        "2026-12-01T08:00:00Z",
        "2026-12-01T09:00:00Z",
        Decimal::from(100_000),
    )?;
    insert_test_candle(&mut store, &legacy_session, &btc_seed_obs)?;

    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t0,
        t0,
        &[bal("KRW", "1000000", "0"), bal("ETH", "2.5", "0")],
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // Execute one historical buy on the legacy session (0.5 BTC @ 100,000 = 50,000 + 25 fee).
    let legacy_adm = record_buy_intent_and_make_admission(
        &mut store,
        &legacy_session,
        "KRW-BTC",
        "2026-12-01T09:00:00Z",
        "2026-12-01T10:00:00Z",
        100_000,
        "legacy-btc-buy",
        AutomationOrderKind::Limit {
            volume: qty_dec("0.5"),
            price: price(100_000),
        },
        krw(50_000),
        t0,
    )?;
    let legacy_order_id = legacy_adm.request.client_identifier.clone();
    let legacy_rules = legacy_adm.rules.clone();
    before_allocation_was_required(&mut store, &account, &legacy_session, t0, |store| {
        store.automation_admit_order_with_policy(
            legacy_adm,
            t0,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        store.automation_claim_order_for_send_with_policy(
            &legacy_order_id,
            &legacy_rules,
            t1,
            LiveExecutionPolicy::OperatorEnabled,
        )
    })?;
    store.automation_reconcile_order(
        &UpbitOrderDetail {
            uuid: "venue-legacy-1".into(),
            identifier: Some(legacy_order_id.as_str().to_owned()),
            side: "bid".into(),
            ord_type: "limit".into(),
            price: Some(Decimal::from(100_000)),
            state: "done".into(),
            market: "KRW-BTC".into(),
            created_at: t1.to_rfc3339(),
            volume: Some(Decimal::from_str_exact("0.5").expect("0.5")),
            remaining_volume: Some(Decimal::ZERO),
            reserved_fee: Some(Decimal::from(25)),
            remaining_fee: Some(Decimal::ZERO),
            paid_fee: Some(Decimal::from(25)),
            locked: Some(Decimal::ZERO),
            executed_volume: Some(Decimal::from_str_exact("0.5").expect("0.5")),
            trades_count: Some(1),
            trades: vec![serde_json::json!({
                "market": "KRW-BTC",
                "uuid": "trade-legacy-1",
                "price": "100000",
                "volume": "0.5",
                "funds": "50000",
                "trend": "up",
                "created_at": t1.to_rfc3339(),
                "side": "bid"
            })],
        },
        t1,
    )?;

    // Verify ZERO historical guessing on legacy session!
    let legacy_view = store.automation_get_session_with_policy(
        &legacy_session,
        t1,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert!(
        legacy_view
            .account_risk
            .as_ref()
            .expect("risk")
            .capital_allocation
            .is_none(),
        "legacy session without allocation must report capital_allocation: None"
    );
    let legacy_status_json = store.automation_query_with_policy(
        AutomationSessionQuery::SessionCapital {
            session_id: legacy_session.clone(),
        },
        t1,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let legacy_status: AutomationSessionCapitalStatusView =
        serde_json::from_value(legacy_status_json)?;
    assert!(legacy_status.unattributed_legacy_session);
    assert!(legacy_status.capital_allocation.is_none());
    assert!(
        legacy_status
            .unattributed_reason
            .as_deref()
            .is_some_and(|r| r.contains("UNATTRIBUTED_LEGACY_SESSION"))
    );

    // Configure account cap (1,000,000 cap, 200,000 account held funds).
    store.automation_capital_write(
        &AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new("seg-cap")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            expected_version: 0,
            max_account_capital_krw: krw(1_000_000),
            max_account_order_notional_krw: krw(400_000),
            max_account_daily_notional_krw: krw(1_500_000),
            max_account_asset_exposure_krw: krw(800_000),
            max_account_daily_loss_krw: krw(100_000),
            account_held_funds_krw: krw(200_000),
            operator_note: None,
        },
        t1,
    )?;

    // Attempting to retroactively attach a capital allocation to legacy_session with prior fills fails closed!
    let approval_legacy = register_approval(
        &mut store,
        "seg-app-legacy",
        "approval-seg-legacy",
        &account,
        "KRW-BTC",
        &pol_legacy,
        krw(300_000),
        risk.clone(),
        valid_from,
        valid_until,
        t1,
    )?;
    let retroactive = store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("seg-alloc-retro")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-retro")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: pol_legacy.reference,
            session_id: Some(legacy_session.clone()),
            approval_id: approval_legacy,
            allocated_amount_krw: krw(300_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(100_000),
                max_asset_exposure_krw: krw(300_000),
                max_loss_krw: krw(30_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: None,
        },
        t1,
    );
    assert!(
        matches!(&retroactive, Err(LabError::Conflict(msg)) if msg.contains("LEGACY_SESSION_HAS_UNATTRIBUTED_HISTORY")),
        "expected LEGACY_SESSION_HAS_UNATTRIBUTED_HISTORY, got {retroactive:?}"
    );

    // 2. Allocate capital to the fresh ETH session (allocated = 400,000, strategy_held = 100,000).
    store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("seg-alloc-eth")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-seg-eth")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: pol_eth.reference,
            session_id: Some(eth_session.clone()),
            approval_id: approval_eth,
            allocated_amount_krw: krw(400_000),
            strategy_held_funds_krw: krw(100_000),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(350_000),
                max_asset_exposure_krw: krw(400_000),
                max_loss_krw: krw(50_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            note: None,
        },
        t1,
    )?;

    // Update account snapshot after legacy BTC buy: KRW = 949,975, BTC = 0.5, ETH = 2.5 (UserHeld).
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t2,
        t2,
        &[
            bal("KRW", "949975", "0"),
            bal("BTC", "0.5", "0"),
            bal("ETH", "2.5", "0"),
        ],
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // Bucket 4 (Held funds): ETH strategy has 400,000 - 100,000 held = 300,000 unreserved.
    // Trying to buy 300,000 + 150 fee = 300,150 (> 300,000) is refused!
    // Also advance legacy_session candle cursor so BTC mark remains fresh at t2.
    let btc_mark_t2 = completed_market_observation(
        "KRW-BTC",
        "2026-12-01T10:00:00Z",
        "2026-12-01T11:00:00Z",
        Decimal::from(100_000),
    )?;
    insert_test_candle(&mut store, &legacy_session, &btc_mark_t2)?;
    let too_big_held = record_buy_intent_and_make_admission(
        &mut store,
        &eth_session,
        "KRW-ETH",
        "2026-12-01T10:00:00Z",
        "2026-12-01T11:00:00Z",
        100_000,
        "seg-eth-over-held",
        AutomationOrderKind::MarketBuy {
            budget: krw(300_000),
        },
        krw(300_000),
        t2,
    )?;
    let too_big_intent = too_big_held.intent_id.clone();
    assert!(matches!(
        store.automation_admit_order_with_policy(
            too_big_held,
            t2,
            LiveExecutionPolicy::OperatorEnabled,
        ),
        Err(LabError::Conflict(msg)) if msg.contains("STRATEGY_CAPITAL_INSUFFICIENT")
    ));
    store.automation_reject_intent(&too_big_intent, "STRATEGY_CAPITAL_INSUFFICIENT", t2)?;

    // Buy 1.0 ETH @ 100,000 = 100,000 + 50 fee (fits inside 300,000 unreserved) on next H1 bar.
    let t2_buy = ts("2026-12-01T12:00:00Z");
    let btc_mark_t2_buy = completed_market_observation(
        "KRW-BTC",
        "2026-12-01T11:00:00Z",
        "2026-12-01T12:00:00Z",
        Decimal::from(100_000),
    )?;
    insert_test_candle(&mut store, &legacy_session, &btc_mark_t2_buy)?;
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t2_buy,
        t2_buy,
        &[
            bal("KRW", "949975", "0"),
            bal("BTC", "0.5", "0"),
            bal("ETH", "2.5", "0"),
        ],
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let eth_buy = record_buy_intent_and_make_admission(
        &mut store,
        &eth_session,
        "KRW-ETH",
        "2026-12-01T11:00:00Z",
        "2026-12-01T12:00:00Z",
        100_000,
        "seg-eth-buy-1",
        AutomationOrderKind::Limit {
            volume: qty_dec("1"),
            price: price(100_000),
        },
        krw(100_000),
        t2_buy,
    )?;
    let eth_buy_id = eth_buy.request.client_identifier.clone();
    let eth_rules = eth_buy.rules.clone();
    store.automation_admit_order_with_policy(
        eth_buy,
        t2_buy,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    store.automation_claim_order_for_send_with_policy(
        &eth_buy_id,
        &eth_rules,
        t2_buy,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    store.automation_reconcile_order(
        &UpbitOrderDetail {
            uuid: "venue-seg-eth-1".into(),
            identifier: Some(eth_buy_id.as_str().to_owned()),
            side: "bid".into(),
            ord_type: "limit".into(),
            price: Some(Decimal::from(100_000)),
            state: "done".into(),
            market: "KRW-ETH".into(),
            created_at: t2_buy.to_rfc3339(),
            volume: Some(Decimal::ONE),
            remaining_volume: Some(Decimal::ZERO),
            reserved_fee: Some(Decimal::from(50)),
            remaining_fee: Some(Decimal::ZERO),
            paid_fee: Some(Decimal::from(50)),
            locked: Some(Decimal::ZERO),
            executed_volume: Some(Decimal::ONE),
            trades_count: Some(1),
            trades: vec![serde_json::json!({
                "market": "KRW-ETH",
                "uuid": "trade-seg-eth-1",
                "price": "100000",
                "volume": "1",
                "funds": "100000",
                "trend": "up",
                "created_at": t2_buy.to_rfc3339(),
                "side": "bid"
            })],
        },
        t2_buy,
    )?;

    // Record snapshot after ETH buy: KRW = 849,925, BTC = 0.5, ETH = 3.5 (1.0 strategy + 2.5 UserHeld).
    let t3_after = ts("2026-12-01T13:00:00Z");
    let btc_mark_t3 = completed_market_observation(
        "KRW-BTC",
        "2026-12-01T12:00:00Z",
        "2026-12-01T13:00:00Z",
        Decimal::from(100_000),
    )?;
    insert_test_candle(&mut store, &legacy_session, &btc_mark_t3)?;
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t3_after,
        t3_after,
        &[
            bal("KRW", "849925", "0"),
            bal("BTC", "0.5", "0"),
            bal("ETH", "3.5", "0"),
        ],
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // Bucket 1 (Manual holdings): selling 1.5 ETH (> 1.0 strategy-owned, dipping into 2.5 UserHeld) MUST fail!
    let sell_manual = record_sell_intent_and_make_admission(
        &mut store,
        &eth_session,
        "KRW-ETH",
        "2026-12-01T12:00:00Z",
        "2026-12-01T13:00:00Z",
        100_000,
        "seg-eth-sell-manual",
        qty_dec("1.5"),
        t3_after,
    )?;
    let sell_manual_intent = sell_manual.intent_id.clone();
    assert!(matches!(
        store.automation_admit_order_with_policy(
            sell_manual,
            t3_after,
            LiveExecutionPolicy::OperatorEnabled,
        ),
        Err(LabError::Conflict(msg)) if msg.contains("MANUAL_HOLDING_PROTECTED")
    ));
    store.automation_reject_intent(&sell_manual_intent, "MANUAL_HOLDING_PROTECTED", t3_after)?;

    // Bucket 2 (External deposits): simulate an unacknowledged +200,000 KRW deposit!
    // Snapshot shows KRW = 1,049,925 (expected 849,925 => +200,000 unexplained).
    let t4_div = ts("2026-12-01T13:00:10Z");
    let _ = (t3, t4);
    let ext_snap = store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t4_div,
        t4_div,
        &[
            bal("KRW", "1049925", "0"),
            bal("BTC", "0.5", "0"),
            bal("ETH", "3.5", "0"),
        ],
        LiveExecutionPolicy::OperatorEnabled,
    );
    assert!(matches!(ext_snap, Err(LabError::BlockedEvidence(_))));

    let status_diverged = store.automation_session_capital_status(&eth_session, t4_div)?;
    assert!(
        status_diverged
            .segregation
            .external_flows
            .has_unexplained_divergence
    );
    assert_eq!(
        status_diverged
            .segregation
            .external_flows
            .unexplained_delta_krw,
        Some(SignedAmount::new(Decimal::from(200_000))?)
    );
    // Manual holdings bucket separates ETH (1.0 strategy / 2.5 user_held) and BTC (0.5 strategy / 0 user_held).
    let eth_holding = status_diverged
        .segregation
        .manual_holdings
        .iter()
        .find(|h| h.currency == "ETH")
        .expect("ETH holding");
    assert_eq!(eth_holding.observed_total_quantity, qty_dec("3.5"));
    assert_eq!(eth_holding.strategy_owned_quantity, qty_dec("1"));
    assert_eq!(eth_holding.user_held_quantity, qty_dec("2.5"));
    let btc_holding = status_diverged
        .segregation
        .manual_holdings
        .iter()
        .find(|h| h.currency == "BTC")
        .expect("BTC holding");
    assert_eq!(btc_holding.strategy_owned_quantity, qty_dec("0.5"));
    assert_eq!(btc_holding.user_held_quantity, qty_dec("0"));
    // Held funds bucket separates account held (200,000) and strategy held (100,000).
    assert_eq!(
        status_diverged
            .segregation
            .held_funds
            .account_held_funds_krw,
        krw(200_000)
    );
    assert_eq!(
        status_diverged
            .segregation
            .held_funds
            .strategy_held_funds_krw,
        krw(100_000)
    );
    assert_eq!(
        status_diverged.segregation.held_funds.total_held_funds_krw,
        krw(300_000)
    );

    // Acknowledge the exact +200,000 KRW deposit and verify external flow bucket reconciles cleanly.
    let eth_view_before_ack = store.automation_get_session_with_policy(
        &eth_session,
        t4_div,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let t5 = ts("2026-12-01T13:00:15Z");
    store.automation_acknowledge_account_flow_with_policy(
        &AutomationSessionWrite::AcknowledgeAccountFlow {
            request_id: RequestId::new("seg-ack-deposit")?,
            session_id: eth_session.clone(),
            expected_sequence: eth_view_before_ack.sequence,
            expected_delta_krw: SignedAmount::new(Decimal::from(200_000))?,
            confirmation: ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION.into(),
            expected_asset_deltas: Vec::new(),
        },
        t5,
        &[
            bal("KRW", "1049925", "0"),
            bal("BTC", "0.5", "0"),
            bal("ETH", "3.5", "0"),
        ],
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // Verify all 4 new AutomationSessionQuery variants return consistent typed projections.
    let acct_summary_json = store.automation_query_with_policy(
        AutomationSessionQuery::AccountCapitalCap {
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
        },
        t5,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let acct_summary: AutomationAccountCapitalSummaryView =
        serde_json::from_value(acct_summary_json)?;
    assert_eq!(
        acct_summary
            .segregation
            .external_flows
            .acknowledged_deposits_krw,
        krw(200_000)
    );
    assert_eq!(
        acct_summary
            .segregation
            .external_flows
            .acknowledgement_count,
        1
    );
    assert!(
        !acct_summary
            .segregation
            .external_flows
            .has_unexplained_divergence
    );
    assert_eq!(acct_summary.total_active_allocated_krw, krw(400_000));

    let allocs_json = store.automation_query_with_policy(
        AutomationSessionQuery::CapitalAllocations {
            cursor: None,
            account_identity: Some(account.clone()),
            mode: Some(AutomationSessionMode::Live),
            include_recalled: true,
            limit: 10,
        },
        t5,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let allocs: AutomationCapitalAllocationPage = serde_json::from_value(allocs_json)?;
    assert_eq!(allocs.total_count, 1);

    let events_json = store.automation_query_with_policy(
        AutomationSessionQuery::CapitalEvents {
            cursor: None,
            account_identity: Some(account),
            allocation_id: None,
            session_id: None,
            limit: 10,
        },
        t5,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let events: AutomationCapitalEventPage = serde_json::from_value(events_json)?;
    assert_eq!(events.total_count, 2);
    assert_eq!(
        events.items[0].event_kind,
        AutomationCapitalEventKind::CapitalAllocated
    );
    assert_eq!(
        events.items[1].event_kind,
        AutomationCapitalEventKind::AccountCapSet
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn bind_update_full_recall_and_mid_run_expiry_release_reserved_bid_before_send()
-> Result<(), LabError> {
    let root = TempRoot::new("bind-update-expiry");
    let mut store = Store::open(&root.0)?;
    let t0 = ts("2026-12-01T10:00:00Z");
    let valid_from = ts("2026-12-01T00:00:00Z");
    let valid_until_short = ts("2026-12-01T12:00:00Z");
    let valid_until_approval = ts("2027-01-01T00:00:00Z");
    let after_expiry = ts("2026-12-01T12:00:01Z");
    let account = live_account("bind-update-expiry");
    enable_live_controls(&mut store, t0)?;
    let risk = shared_live_risk();
    let policy = create_policy(&mut store, "bue-pol", "bue-btc", t0)?;
    let approval_id = register_approval(
        &mut store,
        "bue-app",
        "approval-bue-btc",
        &account,
        "KRW-BTC",
        &policy,
        krw(500_000),
        risk.clone(),
        valid_from,
        valid_until_approval,
        t0,
    )?;
    store.automation_capital_write(
        &AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new("bue-cap")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            expected_version: 0,
            max_account_capital_krw: krw(1_000_000),
            max_account_order_notional_krw: krw(500_000),
            max_account_daily_notional_krw: krw(2_000_000),
            max_account_asset_exposure_krw: krw(1_000_000),
            max_account_daily_loss_krw: krw(100_000),
            account_held_funds_krw: krw(0),
            operator_note: None,
        },
        t0,
    )?;

    // 1. Allocate unassigned (session_id = None), then bind to a fresh session via BindAllocationSession.
    let alloc_id = AutomationCapitalAllocationId::new("alloc-bue-btc")?;
    store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("bue-alloc")?,
            allocation_id: alloc_id.clone(),
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy.reference.clone(),
            session_id: None,
            approval_id: approval_id.clone(),
            allocated_amount_krw: krw(300_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(200_000),
                max_asset_exposure_krw: krw(300_000),
                max_loss_krw: krw(40_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until_short,
            note: None,
        },
        t0,
    )?;
    let session_id = start_live_session(
        &mut store,
        "bue-start",
        &account,
        "KRW-BTC",
        &policy,
        risk,
        Some(approval_id),
        t0,
    )?;
    let bound = store.automation_capital_write(
        &AutomationCapitalWrite::BindAllocationSession {
            request_id: RequestId::new("bue-bind")?,
            allocation_id: alloc_id.clone(),
            expected_version: 1,
            session_id: session_id.clone(),
        },
        t0,
    )?;
    assert_eq!(bound.receipt.version, 2);
    assert_eq!(
        bound.allocation.expect("bound").session_id,
        Some(session_id.clone())
    );

    // 2. UpdateAllocation under version CAS 2 -> 3 increases allocation to 400,000.
    let updated = store.automation_capital_write(
        &AutomationCapitalWrite::UpdateAllocation {
            request_id: RequestId::new("bue-update")?,
            allocation_id: alloc_id.clone(),
            expected_version: 2,
            allocated_amount_krw: krw(400_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(250_000),
                max_asset_exposure_krw: krw(400_000),
                max_loss_krw: krw(40_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: valid_from,
            valid_until_utc: valid_until_short,
            note: Some("bumped to 400k".into()),
        },
        t0,
    )?;
    assert_eq!(updated.receipt.version, 3);
    assert_eq!(
        updated.allocation.expect("updated").allocated_amount_krw,
        krw(400_000)
    );

    // 3. Admit a Bid while allocation is valid (t0 < valid_until_short), then attempt
    //    claim_order_for_send AFTER allocation expires -> releases reserved Bid before send!
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        t0,
        t0,
        &[bal("KRW", "1000000", "0")],
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let adm = record_buy_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T09:00:00Z",
        "2026-12-01T10:00:00Z",
        100_000,
        "bue-pre-expiry-buy",
        AutomationOrderKind::MarketBuy {
            budget: krw(100_000),
        },
        krw(100_000),
        t0,
    )?;
    let order_id = adm.request.client_identifier.clone();
    store.automation_admit_order_with_policy(adm, t0, LiveExecutionPolicy::OperatorEnabled)?;

    let fresh_rules_after = live_rules("KRW-BTC", after_expiry);
    let claim_after_expiry = store.automation_claim_order_for_send_with_policy(
        &order_id,
        &fresh_rules_after,
        after_expiry,
        LiveExecutionPolicy::OperatorEnabled,
    );
    assert!(
        matches!(&claim_after_expiry, Err(LabError::BlockedEvidence(msg)) if msg.contains("CAPITAL_ALLOCATION_EXPIRED")),
        "expected CAPITAL_ALLOCATION_EXPIRED, got {claim_after_expiry:?}"
    );
    let order_after = store
        .automation_order_readback(&order_id)?
        .expect("order exists");
    assert_eq!(order_after.state, AutomationOrderState::Rejected);

    // 4. Full RecallCapital (400,000 -> 0) on flat session with 0 active orders transitions to RECALLED.
    let full_recall = store.automation_capital_write(
        &AutomationCapitalWrite::RecallCapital {
            request_id: RequestId::new("bue-full-recall")?,
            allocation_id: alloc_id,
            expected_version: 3,
            recall_amount_krw: krw(400_000),
            note: Some("retire sleeve".into()),
        },
        after_expiry,
    )?;
    assert_eq!(full_recall.receipt.version, 4);
    let retired = full_recall.allocation.expect("retired allocation");
    assert_eq!(retired.allocated_amount_krw, krw(0));
    assert_eq!(retired.state, AutomationCapitalAllocationState::Recalled);
    Ok(())
}

/// One venue fill of `volume` BTC at `price_krw` for `identifier`, read back done.
fn filled_detail(
    identifier: &AutomationOrderIdentifier,
    side: &str,
    ord_type: &str,
    volume: i64,
    price_krw: i64,
    at: UtcTimestamp,
) -> UpbitOrderDetail {
    let funds = volume * price_krw;
    let fee = Decimal::from(funds) * Decimal::new(5, 4);
    UpbitOrderDetail {
        uuid: format!("venue-{}", identifier.as_str()),
        identifier: Some(identifier.as_str().to_owned()),
        side: side.into(),
        ord_type: ord_type.into(),
        price: (ord_type == "limit").then(|| Decimal::from(price_krw)),
        state: "done".into(),
        market: "KRW-BTC".into(),
        created_at: at.to_rfc3339(),
        volume: Some(Decimal::from(volume)),
        remaining_volume: Some(Decimal::ZERO),
        // A sell's fee comes out of its proceeds: Upbit reserves none.
        reserved_fee: Some(if side == "ask" { Decimal::ZERO } else { fee }),
        remaining_fee: Some(Decimal::ZERO),
        paid_fee: Some(fee),
        locked: Some(Decimal::ZERO),
        executed_volume: Some(Decimal::from(volume)),
        trades_count: Some(1),
        trades: vec![serde_json::json!({
            "market": "KRW-BTC",
            "uuid": format!("trade-{}", identifier.as_str()),
            "price": price_krw.to_string(),
            "volume": volume.to_string(),
            "funds": funds.to_string(),
            "trend": "up",
            "created_at": at.to_rfc3339(),
            "side": side,
        })],
    }
}

/// The only kind of LIVE session that can buy now, end to end through the
/// production writes (approval, account cap, allocation, Start, bind): a BUY
/// within the allocation is admitted, claimed and filled; once the allocation
/// has expired a BUY is refused while a strategy SELL is still admitted and
/// claimed; paused, the hard stop sells the rest. No row is seeded by SQL; the
/// helpers used (`enable_live_controls`, `create_policy`, `register_approval`,
/// `start_live_session`, `record_*_intent_and_make_admission`, `live_rules`,
/// `bal`, `completed_market_observation`) only call production functions or
/// build their inputs.
#[test]
#[allow(clippy::too_many_lines)]
fn an_approved_allocated_session_buys_then_keeps_its_exits_and_stop_after_its_allocation_expires()
-> Result<(), LabError> {
    let root = TempRoot::new("e2e-allocated-stop");
    let mut store = Store::open(&root.0)?;
    let live = LiveExecutionPolicy::OperatorEnabled;
    let t0 = ts("2026-12-01T10:00:00Z");
    let account = live_account("e2e-allocated-stop");
    enable_live_controls(&mut store, t0)?;
    let risk = shared_live_risk();
    let policy = create_policy(&mut store, "e2e-pol", "e2e-btc", t0)?;
    let approval_id = register_approval(
        &mut store,
        "e2e-app",
        "approval-e2e-btc",
        &account,
        "KRW-BTC",
        &policy,
        krw(500_000),
        risk.clone(),
        ts("2026-12-01T00:00:00Z"),
        ts("2027-01-01T00:00:00Z"),
        t0,
    )?;
    store.automation_capital_write(
        &AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new("e2e-cap")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            expected_version: 0,
            max_account_capital_krw: krw(1_000_000),
            max_account_order_notional_krw: krw(500_000),
            max_account_daily_notional_krw: krw(2_000_000),
            max_account_asset_exposure_krw: krw(1_000_000),
            max_account_daily_loss_krw: krw(100_000),
            account_held_funds_krw: krw(0),
            operator_note: None,
        },
        t0,
    )?;
    let allocation_id = AutomationCapitalAllocationId::new("alloc-e2e-btc")?;
    store.automation_capital_write(
        &AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new("e2e-alloc")?,
            allocation_id: allocation_id.clone(),
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: policy.reference.clone(),
            session_id: None,
            approval_id: approval_id.clone(),
            allocated_amount_krw: krw(300_000),
            strategy_held_funds_krw: krw(0),
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: krw(250_000),
                max_asset_exposure_krw: krw(300_000),
                max_loss_krw: krw(40_000),
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: ts("2026-12-01T00:00:00Z"),
            valid_until_utc: ts("2026-12-01T12:00:00Z"),
            note: None,
        },
        t0,
    )?;
    let session_id = start_live_session(
        &mut store,
        "e2e-start",
        &account,
        "KRW-BTC",
        &policy,
        risk,
        Some(approval_id),
        t0,
    )?;
    store.automation_capital_write(
        &AutomationCapitalWrite::BindAllocationSession {
            request_id: RequestId::new("e2e-bind")?,
            allocation_id,
            expected_version: 1,
            session_id: session_id.clone(),
        },
        t0,
    )?;
    let snapshot = |store: &mut Store, at: &str, balances: &[UpbitAccountBalance]| {
        store.automation_record_account_snapshot_with_policy(
            &account,
            AutomationSessionMode::Live,
            ts(at),
            ts(at),
            balances,
            live,
        )
    };

    // 1. Within the allocation: BUY 2 BTC at 100,000, admitted, claimed, filled.
    snapshot(
        &mut store,
        "2026-12-01T10:00:00Z",
        &[bal("KRW", "1000000", "0")],
    )?;
    let entry = record_buy_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T09:00:00Z",
        "2026-12-01T10:00:00Z",
        100_000,
        "e2e-entry",
        AutomationOrderKind::Limit {
            volume: qty_dec("2"),
            price: price(100_000),
        },
        krw(200_000),
        t0,
    )?;
    let entry_id = entry.request.client_identifier.clone();
    store.automation_admit_order_with_policy(entry, t0, live)?;
    let sent = store.automation_claim_order_for_send_with_policy(
        &entry_id,
        &live_rules("KRW-BTC", ts("2026-12-01T10:00:01Z")),
        ts("2026-12-01T10:00:01Z"),
        live,
    )?;
    assert_eq!(sent.request.side, AutomationSide::Bid);
    store.automation_reconcile_order(
        &filled_detail(
            &entry_id,
            "bid",
            "limit",
            2,
            100_000,
            ts("2026-12-01T10:00:02Z"),
        ),
        ts("2026-12-01T10:00:02Z"),
    )?;
    assert!(store.automation_record_candle(
        &session_id,
        &completed_market_observation(
            "KRW-BTC",
            "2026-12-01T10:00:00Z",
            "2026-12-01T11:00:00Z",
            Decimal::from(100_000),
        )?,
        "{}",
        ts("2026-12-01T11:00:01Z"),
    )?);

    // 2. The allocation expired at 12:00: a BUY is refused ...
    snapshot(
        &mut store,
        "2026-12-01T12:00:02Z",
        &[bal("KRW", "799900", "0"), bal("BTC", "2", "0")],
    )?;
    let refused_entry = record_buy_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T11:00:00Z",
        "2026-12-01T12:00:00Z",
        100_000,
        "e2e-expired-entry",
        AutomationOrderKind::MarketBuy {
            budget: krw(50_000),
        },
        krw(50_000),
        ts("2026-12-01T12:00:03Z"),
    )?;
    let refused_intent = refused_entry.intent_id.clone();
    let refused =
        store.automation_admit_order_with_policy(refused_entry, ts("2026-12-01T12:00:04Z"), live);
    assert!(
        matches!(&refused, Err(LabError::BlockedEvidence(message))
            if message.starts_with("CAPITAL_ALLOCATION_NOT_ACTIVE_OR_EXPIRED")),
        "{refused:?}"
    );
    store.automation_reject_intent(
        &refused_intent,
        "CAPITAL_ALLOCATION_NOT_ACTIVE_OR_EXPIRED",
        ts("2026-12-01T12:00:04Z"),
    )?;

    // ... while a strategy SELL of 1 BTC is admitted, claimed and filled.
    snapshot(
        &mut store,
        "2026-12-01T13:00:02Z",
        &[bal("KRW", "799900", "0"), bal("BTC", "2", "0")],
    )?;
    let exit = record_sell_intent_and_make_admission(
        &mut store,
        &session_id,
        "KRW-BTC",
        "2026-12-01T12:00:00Z",
        "2026-12-01T13:00:00Z",
        100_000,
        "e2e-strategy-exit",
        qty_dec("1"),
        ts("2026-12-01T13:00:03Z"),
    )?;
    let exit_id = exit.request.client_identifier.clone();
    store.automation_admit_order_with_policy(exit, ts("2026-12-01T13:00:04Z"), live)?;
    let sent = store.automation_claim_order_for_send_with_policy(
        &exit_id,
        &live_rules("KRW-BTC", ts("2026-12-01T13:00:05Z")),
        ts("2026-12-01T13:00:05Z"),
        live,
    )?;
    assert_eq!(sent.request.side, AutomationSide::Ask);
    store.automation_reconcile_order(
        &filled_detail(
            &exit_id,
            "ask",
            "market",
            1,
            100_000,
            ts("2026-12-01T13:00:06Z"),
        ),
        ts("2026-12-01T13:00:06Z"),
    )?;

    // 3. Paused, the hard stop (3%) sells the remaining 1 BTC at 90,000.
    let sequence = store
        .automation_get_session_with_policy(&session_id, ts("2026-12-01T13:00:07Z"), live)?
        .sequence;
    store.automation_write_with_policy(
        &AutomationSessionWrite::Pause {
            request_id: RequestId::new("e2e-pause")?,
            session_id: session_id.clone(),
            expected_sequence: sequence,
        },
        None,
        None,
        ts("2026-12-01T13:00:07Z"),
        live,
    )?;
    snapshot(
        &mut store,
        "2026-12-01T14:00:02Z",
        &[bal("KRW", "899850", "0"), bal("BTC", "1", "0")],
    )?;
    let stop_bar = completed_market_observation(
        "KRW-BTC",
        "2026-12-01T13:00:00Z",
        "2026-12-01T14:00:00Z",
        Decimal::from(90_000),
    )?;
    let stop_intent = AutomationIntentId::from_seed("e2e-stop");
    let stop_evaluation = serde_json::json!({
        "decision_time_utc": stop_bar.candle.close_time_utc.to_rfc3339(),
        super::protective_exit::PROTECTIVE_EXIT_MARKER: {"hard_stop_loss_bps": 300},
    });
    assert!(store.automation_record_decision(
        &session_id,
        &stop_bar,
        r#"{"cursor":3}"#,
        &stop_intent,
        "SELL",
        &stop_evaluation,
        ts("2026-12-01T14:00:03Z"),
    )?);
    let rules = live_rules("KRW-BTC", ts("2026-12-01T14:00:04Z"));
    let notional = Decimal::from(90_000);
    let stop = store.automation_admit_protective_exit_with_policy(
        AutomationOrderAdmission {
            session_id: session_id.clone(),
            intent_id: stop_intent.clone(),
            request: AutomationOrderRequest {
                client_identifier: AutomationOrderIdentifier::from_intent(&stop_intent),
                market: MarketId::parse_upbit("KRW-BTC")?,
                side: AutomationSide::Ask,
                order: AutomationOrderKind::MarketSell {
                    volume: qty_dec("1"),
                },
            },
            decision_mark: price(90_000),
            decision_time: stop_bar.candle.close_time_utc,
            requested_notional: QuoteAmount::new(notional)?,
            quote_reserve: krw(0),
            asset_currency: "BTC".into(),
            asset_reserve: qty_dec("1"),
            fee_reserve: QuoteAmount::new(notional * rules.ask_fee)?,
            rules,
            evaluation_json: stop_evaluation,
        },
        ts("2026-12-01T14:00:04Z"),
        live,
    )?;
    let sent = store.automation_claim_order_for_send_with_policy(
        &stop.client_identifier,
        &live_rules("KRW-BTC", ts("2026-12-01T14:00:05Z")),
        ts("2026-12-01T14:00:05Z"),
        live,
    )?;
    assert_eq!(sent.request.side, AutomationSide::Ask);
    Ok(())
}
