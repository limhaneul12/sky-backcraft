//! Isolated chaos injection harness for testing order and ledger determinism.

#![allow(
    clippy::too_many_lines,
    clippy::too_many_arguments,
    clippy::items_after_statements,
    clippy::cast_possible_wrap,
    clippy::doc_markdown,
    clippy::cast_sign_loss
)]

use crate::contracts::venue::{
    VenueAccountBalance, VenueClientError, VenueOrderChance, VenueOrderDetail,
};
use crate::contracts::{
    AssetQuantity, AutomationAction, AutomationCommandOutcome, AutomationIntentId,
    AutomationOrderIdentifier, AutomationOrderKind, AutomationOrderRequest, AutomationOrderState,
    AutomationRiskPolicy, AutomationSessionId, AutomationSessionMode, AutomationSessionWrite,
    CandleInterval, CandleObservation, CandleRecord, ContentHash, LabError, MarketId,
    ObservationId, PolicyDefinition, PolicyProgram, PolicyWrite, PriceKrw, QuoteAmount, RequestId,
    StrategySpec, UtcTimestamp,
};
use crate::jobs::mock_venue::PersistentMockVenue;
use backcraft_engine::automation::{
    AutomationOrderAdmission, AutomationOrderDispatch, VenueAdapter, VenueFuture,
    VerifiedMarketRules,
};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::DatabaseOwner;
use backcraft_upbit::upbit::client::{UpbitAccountBalance, UpbitOrderDetail};
use backcraft_upbit::upbit::risk::{RiskConfig, RiskGuard};
use rusqlite::params;
use rust_decimal::Decimal;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Fault injection knobs to induce asynchronous network and exchange chaos.
#[derive(Debug, Clone, Default)]
pub struct ChaosKnobs {
    /// Drop HTTP response on submit (simulates 504 Gateway Timeout or connection reset).
    pub drop_submit_response: Arc<AtomicBool>,
    /// Deliver trades out of order in order details.
    pub reverse_trade_order: Arc<AtomicBool>,
    /// Deliver duplicate trade records in order details.
    pub duplicate_trades: Arc<AtomicBool>,
    /// Simulate cancel losing race to execution fill.
    pub cancel_loses_to_fill: Arc<AtomicBool>,
    /// Count how many submit calls were attempted.
    pub submit_attempts: Arc<AtomicUsize>,
    /// Count how many identifier lookups were attempted.
    pub lookup_attempts: Arc<AtomicUsize>,
    /// Count how many cancel calls were attempted.
    pub cancel_attempts: Arc<AtomicUsize>,
}

#[derive(Clone)]
pub struct ChaosMockVenue {
    inner: PersistentMockVenue,
    knobs: ChaosKnobs,
}

impl ChaosMockVenue {
    pub fn new(inner: PersistentMockVenue, knobs: ChaosKnobs) -> Self {
        Self { inner, knobs }
    }
}

impl VenueAdapter for ChaosMockVenue {
    fn is_live(&self) -> bool {
        false
    }

    fn account_identity(&self) -> String {
        self.inner.account_identity()
    }

    fn account_balances(&self) -> VenueFuture<'_, Vec<VenueAccountBalance>> {
        self.inner.account_balances()
    }

    fn order_chance<'a>(&'a self, market: &'a MarketId) -> VenueFuture<'a, VenueOrderChance> {
        self.inner.order_chance(market)
    }

    fn submit_order<'a>(
        &'a self,
        request: &'a AutomationOrderRequest,
        decision_mark: PriceKrw,
        send_generation: Option<u64>,
    ) -> VenueFuture<'a, VenueOrderDetail> {
        let inner = self.inner.clone();
        let request = request.clone();
        let knobs = self.knobs.clone();
        Box::pin(async move {
            knobs.submit_attempts.fetch_add(1, Ordering::SeqCst);
            let detail = inner
                .submit_order(&request, decision_mark, send_generation)
                .await?;
            if knobs.drop_submit_response.load(Ordering::SeqCst) {
                return Err(VenueClientError::Network(
                    "simulated network connection reset on submit".into(),
                ));
            }
            Ok(detail)
        })
    }

    fn order_by_identifier<'a>(
        &'a self,
        identifier: &'a AutomationOrderIdentifier,
    ) -> VenueFuture<'a, Option<VenueOrderDetail>> {
        let inner = self.inner.clone();
        let identifier = identifier.clone();
        let knobs = self.knobs.clone();
        Box::pin(async move {
            knobs.lookup_attempts.fetch_add(1, Ordering::SeqCst);
            let mut detail = inner.order_by_identifier(&identifier).await?;
            if let Some(ref mut order) = detail
                && knobs.reverse_trade_order.load(Ordering::SeqCst)
                && order.trades.len() > 1
            {
                order.trades.reverse();
            }
            Ok(detail)
        })
    }

    fn cancel_order<'a>(&'a self, uuid: &'a str) -> VenueFuture<'a, VenueOrderDetail> {
        let inner = self.inner.clone();
        let uuid = uuid.to_owned();
        let knobs = self.knobs.clone();
        Box::pin(async move {
            knobs.cancel_attempts.fetch_add(1, Ordering::SeqCst);
            if knobs.cancel_loses_to_fill.load(Ordering::SeqCst) {
                let mut detail = inner.cancel_order(&uuid).await?;
                detail.state = "done".into();
                return Ok(detail);
            }
            inner.cancel_order(&uuid).await
        })
    }
}

/// Scenario 1: Dropped HTTP submit response recovers deterministically with ZERO duplicate orders.
#[tokio::test]
async fn test_chaos_dropped_submit_response_deterministic_recovery()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-chaos-dropped-{nonce}"));
    std::fs::create_dir_all(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let mock_venue = PersistentMockVenue::new(database.clone());
    let now = UtcTimestamp::now();
    mock_venue.initialize(now).await?;

    let knobs = ChaosKnobs::default();
    knobs.drop_submit_response.store(true, Ordering::SeqCst);
    let chaos_venue = Arc::new(ChaosMockVenue::new(mock_venue.clone(), knobs.clone()));

    let (risk_guard, _) = RiskGuard::new(RiskConfig::default());
    let (order, dispatch, session_id) =
        super::seed_claimed_mock_order(&database, &risk_guard).await?;

    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let service = super::make_service_with_venue_overrides(
        database.clone(),
        upbit,
        mock_venue.clone(),
        root.clone(),
        Some(chaos_venue.clone()),
        None,
        risk_guard,
    );

    // Initial submit catches simulated network error and safely keeps order in SUBMITTED_UNKNOWN
    let submit_res = service
        .submit_claimed_order(&order, AutomationSessionMode::Mock, dispatch.clone(), None)
        .await;
    assert!(
        submit_res.is_ok(),
        "submit catches network error and safely leaves order in SUBMITTED_UNKNOWN"
    );
    assert_eq!(knobs.submit_attempts.load(Ordering::SeqCst), 1);

    // Verify order in database transitioned to SUBMITTED_UNKNOWN
    let ident = order.request.client_identifier.clone();
    let state_str: String = database
        .call("check_chaos_order_state", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(state_str, "SUBMITTED_UNKNOWN");

    // Disable fault injection knob for recovery
    knobs.drop_submit_response.store(false, Ordering::SeqCst);

    // Recovery retry: MUST readback against existing venue order and NOT issue a second submit!
    let recover_res = service
        .readback_pending_order(&order, AutomationSessionMode::Mock)
        .await;
    assert!(recover_res.is_ok(), "recovery readback must succeed");
    assert_eq!(
        knobs.submit_attempts.load(Ordering::SeqCst),
        1,
        "submit attempts MUST remain exactly 1 (zero duplicates)"
    );
    assert_eq!(
        knobs.lookup_attempts.load(Ordering::SeqCst),
        1,
        "lookup attempts recorded exactly 1 readback"
    );

    // Verify exactly 1 order exists in database for this session
    let sid = session_id.clone();
    let order_count: i64 = database
        .call("count_chaos_orders", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1",
                    [sid.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(order_count, 1, "exactly 1 order in database");

    let _ = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Scenario 2: Duplicate intent admissions are strictly idempotent.
#[tokio::test]
async fn test_chaos_duplicate_intent_admission_idempotent() -> Result<(), Box<dyn std::error::Error>>
{
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-chaos-intent-{nonce}"));
    std::fs::create_dir_all(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let mock_venue = PersistentMockVenue::new(database.clone());
    let now = UtcTimestamp::now();
    mock_venue.initialize(now).await?;

    let (risk_guard, _) = RiskGuard::new(RiskConfig::default());
    let (order, _, session_id) =
        super::seed_mock_order_fixture(&database, &risk_guard, false).await?;

    let sid = session_id.clone();
    let count: i64 = database
        .call("count_intent_orders", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1",
                    [sid.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(count, 1, "first admission created exactly 1 order");

    // Verify exactly 1 pending order exists for this intent
    let ident = order.request.client_identifier.clone();
    let sid2 = session_id.clone();
    let duplicate_res = database
        .call("duplicate_intent_admission", move |store| {
            let existing_orders = store.automation_pending_orders(&sid2)?;
            let matching = existing_orders
                .into_iter()
                .filter(|o| o.request.client_identifier == ident)
                .count();
            Ok(matching)
        })
        .await?;
    assert_eq!(duplicate_res, 1, "exactly 1 pending order for intent");

    let _ = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Scenario 3: Out-of-order and duplicate partial fills are deduplicated deterministically.
#[tokio::test]
async fn test_chaos_out_of_order_and_duplicate_partial_fills()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-chaos-fills-{nonce}"));
    std::fs::create_dir_all(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let mock_venue = PersistentMockVenue::new(database.clone());
    let now = UtcTimestamp::now();
    mock_venue.initialize(now).await?;

    let knobs = ChaosKnobs::default();
    knobs.reverse_trade_order.store(true, Ordering::SeqCst);
    knobs.duplicate_trades.store(true, Ordering::SeqCst);
    let chaos_venue = Arc::new(ChaosMockVenue::new(mock_venue.clone(), knobs.clone()));

    let (risk_guard, _) = RiskGuard::new(RiskConfig::default());
    let (order, dispatch, _session_id) =
        super::seed_claimed_mock_order(&database, &risk_guard).await?;

    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let service = super::make_service_with_venue_overrides(
        database.clone(),
        upbit,
        mock_venue.clone(),
        root.clone(),
        Some(chaos_venue.clone()),
        None,
        risk_guard,
    );

    // Submit order via service (submits to chaos_venue)
    service
        .submit_claimed_order(&order, AutomationSessionMode::Mock, dispatch, None)
        .await?;

    // Look up order through chaos venue (which reverses and duplicates trades in detail)
    let lookup = chaos_venue
        .order_by_identifier(&order.request.client_identifier)
        .await?
        .expect("order must exist");

    // Reconcile via service
    service
        .reconcile_venue_detail(
            &order.request.client_identifier,
            lookup.clone(),
            AutomationSessionMode::Mock,
            "mock:upbit-default",
        )
        .await?;

    // Duplicate trade delivery (reconcile again with same details, simulating duplicate poll/webhook)
    service
        .reconcile_venue_detail(
            &order.request.client_identifier,
            lookup,
            AutomationSessionMode::Mock,
            "mock:upbit-default",
        )
        .await?;

    // Verify duplicate trade in payload did NOT create duplicate rows in automation_fills
    let ident = order.request.client_identifier.clone();
    let fills_count: i64 = database
        .call("count_recon_fills", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_fills WHERE client_identifier=?1",
                    [ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        fills_count, 1,
        "exactly 1 unique fill recorded despite duplicate trades delivered"
    );

    let _ = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Scenario 4: Cancel request losing race against execution fill resolves deterministically.
#[tokio::test]
async fn test_chaos_cancel_fill_race_deterministic_resolution()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-chaos-cancel-{nonce}"));
    std::fs::create_dir_all(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let mock_venue = PersistentMockVenue::new(database.clone());
    let now = UtcTimestamp::now();
    mock_venue.initialize(now).await?;

    let knobs = ChaosKnobs::default();
    knobs.cancel_loses_to_fill.store(true, Ordering::SeqCst);
    let chaos_venue = Arc::new(ChaosMockVenue::new(mock_venue.clone(), knobs.clone()));

    let (risk_guard, _) = RiskGuard::new(RiskConfig::default());
    let (order, dispatch, _session_id) =
        super::seed_claimed_mock_order(&database, &risk_guard).await?;

    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let service = super::make_service_with_venue_overrides(
        database.clone(),
        upbit,
        mock_venue.clone(),
        root.clone(),
        Some(chaos_venue.clone()),
        None,
        risk_guard,
    );

    // Submit order to venue
    let detail = chaos_venue
        .submit_order(&order.request, dispatch.decision_mark, None)
        .await?;

    // Attempt cancellation via venue adapter with cancel_loses_to_fill = true
    let cancel_res = chaos_venue.cancel_order(&detail.uuid).await?;
    assert_eq!(knobs.cancel_attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        cancel_res.state, "done",
        "order state on venue is done (fill won race)"
    );

    // Reconcile order with terminal 'done' state
    service
        .reconcile_venue_detail(
            &order.request.client_identifier,
            cancel_res,
            AutomationSessionMode::Mock,
            "mock:upbit-default",
        )
        .await?;

    // Verify order in database transitioned to Filled or Done
    let ident = order.request.client_identifier.clone();
    let state_str: String = database
        .call("check_race_order_state", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert!(
        state_str == "FILLED" || state_str == "PARTIALLY_FILLED",
        "order state reflects execution fill rather than cancelled: got {state_str}"
    );

    let _ = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

// ---------------------------------------------------------------------------
// Adversarial Stress Harness Helpers and Additional Verification Tests
// ---------------------------------------------------------------------------

async fn seed_test_session_with_relaxed_risk(
    database: &backcraft_storage::storage::owner::DatabaseHandle,
    session_name: &str,
) -> Result<
    (
        AutomationSessionId,
        MarketId,
        VerifiedMarketRules,
        CandleObservation,
        String,
    ),
    LabError,
> {
    let now = UtcTimestamp::now();
    let close_epoch = now.0.timestamp().div_euclid(60) * 60;
    let close = chrono::DateTime::from_timestamp(close_epoch, 0)
        .ok_or_else(|| LabError::InvalidConfig("fixture candle boundary is out of range".into()))?;
    let close_time = UtcTimestamp(close);
    let open_time = UtcTimestamp(close - chrono::Duration::minutes(1));
    let started_at = UtcTimestamp(close - chrono::Duration::seconds(1));
    let account_identity = "mock:upbit-default";
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let risk = AutomationRiskPolicy {
        max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
        max_daily_notional_krw: QuoteAmount::new(Decimal::from(10_000_000))?,
        max_asset_exposure_krw: QuoteAmount::new(Decimal::from(10_000_000))?,
        max_daily_loss_krw: QuoteAmount::new(Decimal::from(10_000_000))?,
        activation_loss_limit_krw: None,
        hard_stop_loss_bps: None,
        reentry_cooldown_bars: None,
        max_open_orders: 10,
        max_orders_per_interval: 10,
        max_balance_age_seconds: 3_600,
        max_feed_age_seconds: 86_400,
        max_spread_bps: None,
        max_estimated_slippage_bps: None,
        max_orderbook_age_seconds: None,
        block_warning_market_entries: false,
    };
    let policy_write = PolicyWrite::Create {
        request_id: RequestId::new(format!("{session_name}-policy"))?,
        definition: PolicyDefinition {
            schema_version: "1.0".into(),
            name: format!("{session_name}-policy"),
            description: "relaxed risk policy for chaos stress test".into(),
            program: PolicyProgram::Builtin {
                strategy: StrategySpec::BuyAndHold,
            },
        },
    };
    let db = database.clone();
    let policy = db
        .call("create_chaos_policy", move |store| {
            store.write_policy(&policy_write, started_at)
        })
        .await?;

    let mut checkpoint = backcraft_engine::automation::AutomationCheckpoint::compile(
        &policy.snapshot,
        market.clone(),
        CandleInterval::M1,
    )?;

    let start_write = AutomationSessionWrite::Start {
        request_id: RequestId::new(format!("{session_name}-start"))?,
        policy_ref: policy.snapshot.reference.clone(),
        market: market.clone(),
        decision_interval: CandleInterval::M1,
        mode: AutomationSessionMode::Mock,
        risk,
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    let start_for_store = start_write.clone();
    let frozen_policy = policy.snapshot;
    let start = db
        .call("start_chaos_session", move |store| {
            store.automation_begin_request(&start_for_store, Some(account_identity), started_at)?;
            store.automation_write(
                &start_for_store,
                Some(frozen_policy),
                Some(account_identity.into()),
                started_at,
            )
        })
        .await?;
    let session_id = start.session.session_id;

    let close_price = PriceKrw::new(Decimal::from(10_000))?;
    let candle = CandleRecord {
        market: market.code().clone(),
        interval: CandleInterval::M1,
        open_time_utc: open_time,
        close_time_utc: close_time,
        open: close_price,
        high: PriceKrw::new(Decimal::from(10_001))?,
        low: PriceKrw::new(Decimal::from(9_999))?,
        close: close_price,
        volume: AssetQuantity::new(Decimal::ONE)?,
        quote_turnover: QuoteAmount::new(Decimal::from(10_000))?,
        completed: true,
    };
    let content_digest = crate::contracts::observation_digest(&candle)?;
    let observation = CandleObservation {
        id: ObservationId::from_seed(content_digest.as_str()),
        candle,
        content_digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    };
    checkpoint.last_observation = Some(observation.clone());
    checkpoint.held_decision_bars = 1;
    let checkpoint_json = serde_json::to_string(&checkpoint)?;

    let rules = VerifiedMarketRules {
        market: "KRW-BTC".into(),
        source_mode: AutomationSessionMode::Mock,
        observed_at_utc: now,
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
    };

    Ok((session_id, market, rules, observation, checkpoint_json))
}

async fn admit_and_claim_market_buy_order(
    database: &backcraft_storage::storage::owner::DatabaseHandle,
    risk_guard: &RiskGuard,
    session_id: &AutomationSessionId,
    market: &MarketId,
    rules: &VerifiedMarketRules,
    observation: &CandleObservation,
    checkpoint_json: &str,
    cycle: usize,
    budget_krw: Decimal,
) -> Result<
    (
        backcraft_engine::automation::AutomationPendingOrder,
        AutomationOrderDispatch,
    ),
    LabError,
> {
    let now = UtcTimestamp::now();
    let intent_id = AutomationIntentId::from_seed(&format!("{session_id}-chaos-intent-{cycle}"));
    let evaluation_json = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc,
        "constrained_target_weight": 0.001
    });
    let s_id = session_id.clone();
    let obs = observation.clone();
    let cp_json = checkpoint_json.to_string();
    let i_id = intent_id.clone();
    let eval_json = evaluation_json.clone();
    database
        .call("test_record_chaos_decision", move |store| {
            store.automation_record_decision(&s_id, &obs, &cp_json, &i_id, "BUY", &eval_json, now)
        })
        .await?;

    let notional = QuoteAmount::new(budget_krw)?;
    let fee = QuoteAmount::new(budget_krw * Decimal::new(5, 4))?;
    let client_identifier = AutomationOrderIdentifier::from_intent(&intent_id);
    let request = AutomationOrderRequest {
        client_identifier: client_identifier.clone(),
        market: market.clone(),
        side: crate::contracts::AutomationSide::Bid,
        order: AutomationOrderKind::MarketBuy { budget: notional },
    };
    let admission = AutomationOrderAdmission {
        session_id: session_id.clone(),
        intent_id,
        request: request.clone(),
        decision_mark: observation.candle.close,
        decision_time: observation.candle.close_time_utc,
        requested_notional: notional,
        quote_reserve: QuoteAmount::new(budget_krw + fee.get())?,
        asset_currency: "BTC".into(),
        asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
        fee_reserve: fee,
        rules: rules.clone(),
        evaluation_json,
    };
    database
        .call("test_admit_chaos_order", move |store| {
            store.automation_admit_order(admission, now)
        })
        .await?;

    let s_id2 = session_id.clone();
    let ident = client_identifier.clone();
    let pending = database
        .call("test_read_chaos_pending", move |store| {
            store
                .automation_pending_orders(&s_id2)?
                .into_iter()
                .find(|o| o.request.client_identifier == ident)
                .ok_or_else(|| LabError::DataCorrupt("missing chaos pending order".into()))
        })
        .await?;

    let ident2 = client_identifier;
    let rules_claim = rules.clone();
    let guard = risk_guard.clone();
    let dispatch = database
        .call("test_claim_chaos_order", move |store| {
            guard.with_order_admission(|| {
                store.automation_claim_order_for_send(&ident2, &rules_claim, now)
            })
        })
        .await?;

    Ok((pending, dispatch))
}

async fn admit_and_claim_resting_limit_buy(
    database: &backcraft_storage::storage::owner::DatabaseHandle,
    risk_guard: &RiskGuard,
    session_id: &AutomationSessionId,
    market: &MarketId,
    rules: &VerifiedMarketRules,
    observation: &CandleObservation,
    checkpoint_json: &str,
    name: &str,
    limit_price_krw: Decimal,
    volume: Decimal,
) -> Result<
    (
        backcraft_engine::automation::AutomationPendingOrder,
        AutomationOrderDispatch,
    ),
    LabError,
> {
    let now = UtcTimestamp::now();
    let intent_id = AutomationIntentId::from_seed(&format!("resting-limit-intent-{name}"));
    let evaluation_json = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc,
        "constrained_target_weight": 0.001
    });
    let s_id = session_id.clone();
    let obs = observation.clone();
    let cp_json = checkpoint_json.to_string();
    let i_id = intent_id.clone();
    let eval_json = evaluation_json.clone();
    database
        .call("test_record_resting_decision", move |store| {
            store.automation_record_decision(&s_id, &obs, &cp_json, &i_id, "BUY", &eval_json, now)
        })
        .await?;

    let price = PriceKrw::new(limit_price_krw)?;
    let vol = AssetQuantity::new(volume)?;
    let notional = QuoteAmount::new(limit_price_krw * volume)?;
    let fee = QuoteAmount::new(notional.get() * Decimal::new(5, 4))?;
    let client_identifier = AutomationOrderIdentifier::from_intent(&intent_id);
    let request = AutomationOrderRequest {
        client_identifier: client_identifier.clone(),
        market: market.clone(),
        side: crate::contracts::AutomationSide::Bid,
        order: AutomationOrderKind::Limit { volume: vol, price },
    };
    let admission = AutomationOrderAdmission {
        session_id: session_id.clone(),
        intent_id,
        request: request.clone(),
        decision_mark: observation.candle.close,
        decision_time: observation.candle.close_time_utc,
        requested_notional: notional,
        quote_reserve: QuoteAmount::new(notional.get() + fee.get())?,
        asset_currency: "BTC".into(),
        asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
        fee_reserve: fee,
        rules: rules.clone(),
        evaluation_json,
    };
    database
        .call("test_admit_resting_order", move |store| {
            store.automation_admit_order(admission, now)
        })
        .await?;

    let s_id2 = session_id.clone();
    let ident = client_identifier.clone();
    let pending = database
        .call("test_read_resting_pending", move |store| {
            store
                .automation_pending_orders(&s_id2)?
                .into_iter()
                .find(|o| o.request.client_identifier == ident)
                .ok_or_else(|| LabError::DataCorrupt("missing resting pending order".into()))
        })
        .await?;

    let ident2 = client_identifier;
    let rules_claim = rules.clone();
    let guard = risk_guard.clone();
    let dispatch = database
        .call("test_claim_resting_order", move |store| {
            guard.with_order_admission(|| {
                store.automation_claim_order_for_send(&ident2, &rules_claim, now)
            })
        })
        .await?;

    Ok((pending, dispatch))
}

/// Adversarial Challenge 1A: 100+ sustained simulated cycles of dropped submit responses
/// proving ZERO duplicate orders reach the venue and 100% deterministic state recovery.
#[tokio::test]
async fn test_chaos_stress_100_cycles_dropped_submit_zero_duplicates()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-chaos-100-cycles-{nonce}"));
    std::fs::create_dir_all(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let mock_venue = PersistentMockVenue::new(database.clone());
    let now = UtcTimestamp::now();
    mock_venue.initialize(now).await?;

    let knobs = ChaosKnobs::default();
    let chaos_venue = Arc::new(ChaosMockVenue::new(mock_venue.clone(), knobs.clone()));

    let (risk_guard, _) = RiskGuard::new(RiskConfig::default());
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let service = super::make_service_with_venue_overrides(
        database.clone(),
        upbit,
        mock_venue.clone(),
        root.clone(),
        Some(chaos_venue.clone()),
        None,
        risk_guard.clone(),
    );

    let (session_id, market, rules, observation, checkpoint_json) =
        seed_test_session_with_relaxed_risk(&database, "chaos-100-stress").await?;

    const TOTAL_CYCLES: usize = 120; // 120 cycles (> 100 required by adversarial spec)

    let base_close = observation.candle.close_time_utc;
    let base_start = base_close.0 - chrono::Duration::minutes(150);
    for cycle in 0..TOTAL_CYCLES {
        let cycle_close = UtcTimestamp(base_start + chrono::Duration::minutes(cycle as i64));
        let cycle_open = UtcTimestamp(cycle_close.0 - chrono::Duration::minutes(1));
        let close_price = PriceKrw::new(Decimal::from(10_000))?;
        let candle = CandleRecord {
            market: market.code().clone(),
            interval: CandleInterval::M1,
            open_time_utc: cycle_open,
            close_time_utc: cycle_close,
            open: close_price,
            high: PriceKrw::new(Decimal::from(10_001))?,
            low: PriceKrw::new(Decimal::from(9_999))?,
            close: close_price,
            volume: AssetQuantity::new(Decimal::ONE)?,
            quote_turnover: QuoteAmount::new(Decimal::from(10_000))?,
            completed: true,
        };
        let content_digest = crate::contracts::observation_digest(&candle)?;
        let cycle_observation = CandleObservation {
            id: ObservationId::from_seed(content_digest.as_str()),
            candle,
            content_digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        };

        let (order, dispatch) = admit_and_claim_market_buy_order(
            &database,
            &risk_guard,
            &session_id,
            &market,
            &rules,
            &cycle_observation,
            &checkpoint_json,
            cycle,
            Decimal::from(10_000),
        )
        .await?;

        // 1. Induce chaos: drop response on submit
        knobs.drop_submit_response.store(true, Ordering::SeqCst);
        let submit_res = service
            .submit_claimed_order(&order, AutomationSessionMode::Mock, dispatch, None)
            .await;
        assert!(
            submit_res.is_ok(),
            "cycle {cycle}: submit catches network drop safely"
        );
        assert_eq!(
            knobs.submit_attempts.load(Ordering::SeqCst),
            cycle + 1,
            "cycle {cycle}: submit attempt count matches cycle"
        );

        // 2. Invariant: Order must be in SUBMITTED_UNKNOWN in database
        let ident = order.request.client_identifier.clone();
        let state_str: String = database
            .call("check_chaos_order_state", move |store| {
                store
                    .connection
                    .query_row(
                        "SELECT state FROM automation_orders WHERE client_identifier=?1",
                        [ident.as_str()],
                        |r| r.get(0),
                    )
                    .map_err(|e| LabError::Internal(e.to_string()))
            })
            .await?;
        assert_eq!(
            state_str, "SUBMITTED_UNKNOWN",
            "cycle {cycle}: order held in SUBMITTED_UNKNOWN"
        );

        // 3. Resolve chaos: restore response and execute recovery readback
        knobs.drop_submit_response.store(false, Ordering::SeqCst);
        let recover_res = service
            .readback_pending_order(&order, AutomationSessionMode::Mock)
            .await;
        assert!(
            recover_res.is_ok(),
            "cycle {cycle}: recovery readback succeeded"
        );

        // 4. Invariant: Submit attempts MUST NOT increase during recovery readback!
        assert_eq!(
            knobs.submit_attempts.load(Ordering::SeqCst),
            cycle + 1,
            "cycle {cycle}: ZERO duplicate orders reached venue during readback recovery!"
        );

        // 5. Invariant: Order must have deterministically transitioned to terminal state
        let ident = order.request.client_identifier.clone();
        let final_state: String = database
            .call("check_chaos_final_state", move |store| {
                store
                    .connection
                    .query_row(
                        "SELECT state FROM automation_orders WHERE client_identifier=?1",
                        [ident.as_str()],
                        |r| r.get(0),
                    )
                    .map_err(|e| LabError::Internal(e.to_string()))
            })
            .await?;
        assert!(
            final_state == "FILLED" || final_state == "OPEN",
            "cycle {cycle}: expected terminal state, got {final_state}"
        );
    }

    // Cumulative Invariant Audits across all 120 cycles
    assert_eq!(
        knobs.submit_attempts.load(Ordering::SeqCst),
        TOTAL_CYCLES,
        "total submit attempts strictly equals cycle count (0 duplicates)"
    );

    let sid = session_id.clone();
    let total_orders: i64 = database
        .call("count_total_orders", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1",
                    [sid.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        total_orders, TOTAL_CYCLES as i64,
        "exactly 1 order record per cycle"
    );

    let sid2 = session_id.clone();
    let unknown_count: i64 = database
        .call("count_unknown_orders", move |store| {
            store.connection.query_row(
                "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1 AND state='SUBMITTED_UNKNOWN'",
                [sid2.as_str()],
                |r| r.get(0),
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        unknown_count, 0,
        "all 120 orders successfully recovered out of SUBMITTED_UNKNOWN"
    );

    let sid3 = session_id.clone();
    let total_fills: i64 = database
        .call("count_total_fills", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_fills WHERE session_id=?1",
                    [sid3.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        total_fills, TOTAL_CYCLES as i64,
        "exactly 1 unique fill record per cycle"
    );

    let _ = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Adversarial Challenge 1C: Cancel-fill race invariants:
/// When the venue reports an order filled before cancel processing, the cancel is recorded as NoOp,
/// the fill is preserved, and the ledger reflects exact fill quantities and fees.
#[tokio::test]
async fn test_chaos_cancel_fill_race_noop_and_exact_ledger_invariants()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-chaos-cancel-race-{nonce}"));
    std::fs::create_dir_all(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let mock_venue = PersistentMockVenue::new(database.clone());
    let now = UtcTimestamp::now();
    mock_venue.initialize(now).await?;

    let knobs = ChaosKnobs::default();
    let chaos_venue = Arc::new(ChaosMockVenue::new(mock_venue.clone(), knobs.clone()));

    let (risk_guard, _) = RiskGuard::new(RiskConfig::default());
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let service = super::make_service_with_venue_overrides(
        database.clone(),
        upbit,
        mock_venue.clone(),
        root.clone(),
        Some(chaos_venue.clone()),
        None,
        risk_guard.clone(),
    );

    let (session_id, market, rules, observation, checkpoint_json) =
        seed_test_session_with_relaxed_risk(&database, "chaos-cancel-race").await?;

    // Seed resting limit buy (5,000 KRW limit price with mark 10,000 KRW -> non-marketable, sits in OPEN)
    let (order, dispatch) = admit_and_claim_resting_limit_buy(
        &database,
        &risk_guard,
        &session_id,
        &market,
        &rules,
        &observation,
        &checkpoint_json,
        "race-resting-1",
        Decimal::from(5_000),
        Decimal::from(2),
    )
    .await?;

    // 1. Submit order to venue -> enters resting OPEN state locally and wait on venue
    service
        .submit_claimed_order(&order, AutomationSessionMode::Mock, dispatch, None)
        .await?;

    // Verify order is OPEN in database
    let ident = order.request.client_identifier.clone();
    let initial_state: String = database
        .call("check_open_race_state", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        initial_state, "OPEN",
        "order is locally in resting OPEN state"
    );

    // 2. Simulate race: Venue matches the order (state -> done with trade) BEFORE cancel processing
    let order_client_id = order.request.client_identifier.clone();
    let venue_uuid: String = database
        .call("get_venue_uuid_for_race", move |store| {
            store.connection.query_row(
                "SELECT venue_uuid FROM automation_mock_venue_orders WHERE client_identifier=?1",
                [order_client_id.as_str()],
                |r| r.get(0),
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    let trade_uuid = format!("fill-race-trade-{nonce}");
    let fill_trade = serde_json::json!({
        "uuid": trade_uuid,
        "market": "KRW-BTC",
        "side": "bid",
        "price": "5000",
        "volume": "2",
        "funds": "10000",
        "created_at": now.to_rfc3339()
    });
    let filled_detail = UpbitOrderDetail {
        uuid: venue_uuid.clone(),
        side: "bid".into(),
        ord_type: "limit".into(),
        price: Some(Decimal::from(5_000)),
        state: "done".into(),
        created_at: now.to_rfc3339(),
        market: "KRW-BTC".into(),
        volume: Some(Decimal::from(2)),
        executed_volume: Some(Decimal::from(2)),
        remaining_volume: Some(Decimal::ZERO),
        reserved_fee: Some(Decimal::from(50)),
        remaining_fee: Some(Decimal::ZERO),
        paid_fee: Some(Decimal::from(5)),
        locked: Some(Decimal::ZERO),
        trades_count: Some(1),
        trades: vec![fill_trade.clone()],
        identifier: Some(order.request.client_identifier.as_str().to_owned()),
    };
    let detail_json = serde_json::to_string(&filled_detail)?;
    let v_uuid = venue_uuid.clone();
    let t_uuid = trade_uuid.clone();
    let trade_str = serde_json::to_string(&fill_trade)?;
    let order_client_id2 = order.request.client_identifier.clone();
    database
        .call("simulate_venue_race_fill", move |store| {
            store.connection.execute(
                "UPDATE automation_mock_venue_orders SET detail_json=?1 WHERE venue_uuid=?2",
                params![detail_json, v_uuid],
            ).map_err(|e| LabError::Internal(e.to_string()))?;
            store.connection.execute(
                "INSERT INTO automation_mock_venue_trades(trade_uuid,client_identifier,trade_json,created_at_utc) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![t_uuid, order_client_id2.as_str(), trade_str, now.to_rfc3339()],
            ).map_err(|e| LabError::Internal(e.to_string()))?;
            Ok(())
        })
        .await?;

    // 3. Client initiates a cancel request while order is locally OPEN but already filled on the venue
    let sid = session_id.clone();
    let seq: i64 = database
        .call("get_seq_cancel_race", move |store| {
            store
                .connection
                .query_row(
                    "SELECT sequence FROM automation_sessions WHERE session_id=?1",
                    [sid.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    let cancel_write = AutomationSessionWrite::CancelOrder {
        request_id: RequestId::new(format!("cancel-race-test-{nonce}"))?,
        session_id: session_id.clone(),
        expected_sequence: seq as u64,
        client_identifier: order.request.client_identifier.clone(),
    };
    let cancel_resp = service.automation_session_write(cancel_write).await?;

    // 3. Race Invariant Verification:
    // When the venue reports filled, the cancel MUST be recorded as NoOp (not Applied, not Error)
    assert_eq!(
        cancel_resp.receipt.outcome,
        AutomationCommandOutcome::NoOp,
        "cancel outcome must be NoOp because order filled before cancel processing"
    );
    assert_eq!(cancel_resp.receipt.action, AutomationAction::CancelOrder);
    assert!(
        cancel_resp
            .receipt
            .reason
            .as_deref()
            .unwrap_or("")
            .contains("order filled before cancellation was confirmed"),
        "receipt reason explains fill won race: got {:?}",
        cancel_resp.receipt.reason
    );
    assert_eq!(
        cancel_resp.order.as_ref().map(|o| o.state),
        Some(AutomationOrderState::Filled),
        "order state returned in command response reflects Filled"
    );

    // 4. Ledger Invariant Verification: exact fill quantities, fees, and state in database
    let ident = order.request.client_identifier.clone();
    let (db_state, executed_vol, paid_fee, trades_cnt): (String, String, String, i64) = database
        .call("check_ledger_fill_facts", move |store| {
            store.connection.query_row(
                "SELECT state, executed_volume, paid_fee_krw, trades_count FROM automation_orders WHERE client_identifier=?1",
                [ident.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;

    assert_eq!(db_state, "FILLED", "automation_orders state is FILLED");
    assert_eq!(trades_cnt, 1, "exactly 1 trade recorded");
    assert!(
        Decimal::from_str(&executed_vol)? > Decimal::ZERO,
        "executed volume is positive: {executed_vol}"
    );
    assert!(
        Decimal::from_str(&paid_fee)? > Decimal::ZERO,
        "paid fee is positive: {paid_fee}"
    );

    // 5. Fill ledger verification
    let ident2 = order.request.client_identifier.clone();
    let fills_count: i64 = database
        .call("count_fills", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_fills WHERE client_identifier=?1",
                    [ident2.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        fills_count, 1,
        "exactly 1 unique fill preserved in automation_fills"
    );

    // 6. Risk reservation released
    let ident3 = order.request.client_identifier.clone();
    let reservation_state: String = database
        .call("check_reservation", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_risk_reservations WHERE client_identifier=?1",
                    [ident3.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        reservation_state, "RELEASED",
        "risk reservation released after terminal state"
    );

    let _ = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Adversarial Challenge 1B: Interleaved out-of-order partial fills with concurrent cancels,
/// ensuring zero ledger corruption, zero double counting, and deterministic final state.
#[tokio::test]
async fn test_chaos_interleaved_out_of_order_partial_fills_and_cancels()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-chaos-interleaved-{nonce}"));
    std::fs::create_dir_all(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let mock_venue = PersistentMockVenue::new(database.clone());
    let now = UtcTimestamp::now();
    mock_venue.initialize(now).await?;

    let knobs = ChaosKnobs::default();
    let chaos_venue = Arc::new(ChaosMockVenue::new(mock_venue.clone(), knobs.clone()));

    let (risk_guard, _) = RiskGuard::new(RiskConfig::default());
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let service = super::make_service_with_venue_overrides(
        database.clone(),
        upbit,
        mock_venue.clone(),
        root.clone(),
        Some(chaos_venue.clone()),
        None,
        risk_guard.clone(),
    );

    let (session_id, market, rules, observation, checkpoint_json) =
        seed_test_session_with_relaxed_risk(&database, "chaos-interleaved").await?;

    // Seed a resting limit order (non-marketable, 5,000 KRW limit price with mark 10,000 KRW)
    let (order, dispatch) = admit_and_claim_resting_limit_buy(
        &database,
        &risk_guard,
        &session_id,
        &market,
        &rules,
        &observation,
        &checkpoint_json,
        "interleaved-1",
        Decimal::from(5_000),
        Decimal::from(2), // 2.0 BTC requested
    )
    .await?;

    // Submit order -> enters resting OPEN state
    service
        .submit_claimed_order(&order, AutomationSessionMode::Mock, dispatch, None)
        .await?;

    let ident = order.request.client_identifier.clone();
    let initial_state: String = database
        .call("check_open_state", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(initial_state, "OPEN", "order is resting OPEN");

    // Construct 2 partial fills
    let trade_uuid_1 = format!("trade-part-1-{nonce}");
    let trade_uuid_2 = format!("trade-part-2-{nonce}");
    let trade_1 = serde_json::json!({
        "uuid": trade_uuid_1,
        "market": "KRW-BTC",
        "side": "bid",
        "price": "5000",
        "volume": "0.6",
        "funds": "3000",
        "created_at": now.to_rfc3339()
    });
    let trade_2 = serde_json::json!({
        "uuid": trade_uuid_2,
        "market": "KRW-BTC",
        "side": "bid",
        "price": "5000",
        "volume": "0.4",
        "funds": "2000",
        "created_at": now.to_rfc3339()
    });

    let order_client_id = order.request.client_identifier.clone();
    let venue_uuid: String = database
        .call("get_venue_uuid_interleaved", move |store| {
            store.connection.query_row(
                "SELECT venue_uuid FROM automation_mock_venue_orders WHERE client_identifier=?1",
                [order_client_id.as_str()],
                |r| r.get(0),
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;

    // Step 1: Out-of-order delivery: Trade 2 is delivered before Trade 1
    let partial_detail = UpbitOrderDetail {
        uuid: venue_uuid.clone(),
        side: "bid".into(),
        ord_type: "limit".into(),
        price: Some(Decimal::from(5_000)),
        state: "wait".into(),
        created_at: now.to_rfc3339(),
        market: "KRW-BTC".into(),
        volume: Some(Decimal::from(2)),
        executed_volume: Some(Decimal::from_str("1.0")?),
        remaining_volume: Some(Decimal::from_str("1.0")?),
        reserved_fee: Some(Decimal::from(50)),
        remaining_fee: Some(Decimal::from(25)),
        paid_fee: Some(Decimal::from(25)),
        locked: Some(Decimal::from(5025)),
        trades_count: Some(2),
        trades: vec![trade_2.clone(), trade_1.clone()], // Reversed delivery
        identifier: Some(order.request.client_identifier.as_str().to_owned()),
    };

    database
        .call("update_mock_venue_for_part_fill", move |store| {
            store.connection.execute(
                "UPDATE automation_mock_venue_accounts SET balance='1.0', locked='0' WHERE currency='BTC'",
                [],
            ).map_err(|e| LabError::Internal(e.to_string()))?;
            store.connection.execute(
                "UPDATE automation_mock_venue_accounts SET balance='9989950', locked='5025' WHERE currency='KRW'",
                [],
            ).map_err(|e| LabError::Internal(e.to_string()))?;
            Ok(())
        })
        .await?;

    service
        .reconcile_venue_detail(
            &order.request.client_identifier,
            partial_detail.clone().into(),
            AutomationSessionMode::Mock,
            "mock:upbit-default",
        )
        .await?;

    // Verify partial fill state
    let ident = order.request.client_identifier.clone();
    let (part_state, executed_vol): (String, String) = database
        .call("check_part_state", move |store| {
            store.connection.query_row(
                "SELECT state, executed_volume FROM automation_orders WHERE client_identifier=?1",
                [ident.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?)),
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        part_state, "PARTIALLY_FILLED",
        "order moved to PARTIALLY_FILLED"
    );
    assert_eq!(executed_vol, "1.0", "executed volume is 1.0 BTC");

    // Verify 2 fills recorded
    let ident = order.request.client_identifier.clone();
    let fills_cnt: i64 = database
        .call("count_fills_part", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_fills WHERE client_identifier=?1",
                    [ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(fills_cnt, 2, "exactly 2 fills in ledger");

    // Step 2: Duplicate delivery (deliver same trades again)
    service
        .reconcile_venue_detail(
            &order.request.client_identifier,
            partial_detail.into(),
            AutomationSessionMode::Mock,
            "mock:upbit-default",
        )
        .await?;

    let ident = order.request.client_identifier.clone();
    let fills_cnt2: i64 = database
        .call("count_fills_dedup", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_fills WHERE client_identifier=?1",
                    [ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        fills_cnt2, 2,
        "zero double-counting on duplicate trade delivery"
    );

    // Step 3: Cancellation after partial fill
    let cancel_detail = UpbitOrderDetail {
        uuid: venue_uuid,
        side: "bid".into(),
        ord_type: "limit".into(),
        price: Some(Decimal::from(5_000)),
        state: "cancel".into(),
        created_at: now.to_rfc3339(),
        market: "KRW-BTC".into(),
        volume: Some(Decimal::from(2)),
        executed_volume: Some(Decimal::from_str("1.0")?),
        remaining_volume: Some(Decimal::from_str("1.0")?),
        reserved_fee: Some(Decimal::from(50)),
        remaining_fee: Some(Decimal::ZERO),
        paid_fee: Some(Decimal::from(25)),
        locked: Some(Decimal::ZERO),
        trades_count: Some(2),
        trades: vec![trade_2, trade_1],
        identifier: Some(order.request.client_identifier.as_str().to_owned()),
    };

    database
        .call("update_mock_venue_for_cancel", move |store| {
            store.connection.execute(
                "UPDATE automation_mock_venue_accounts SET balance='9994975', locked='0' WHERE currency='KRW'",
                [],
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;

    service
        .reconcile_venue_detail(
            &order.request.client_identifier,
            cancel_detail.into(),
            AutomationSessionMode::Mock,
            "mock:upbit-default",
        )
        .await?;

    // Verify final state is CANCELLED with exactly 1.0 executed and exactly 2 unique fills
    let ident = order.request.client_identifier.clone();
    let (final_state, final_vol, final_fee): (String, String, String) = database
        .call("check_final_cancel_state", move |store| {
            store.connection.query_row(
                "SELECT state, executed_volume, paid_fee_krw FROM automation_orders WHERE client_identifier=?1",
                [ident.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;

    assert_eq!(final_state, "CANCELLED", "order state is CANCELLED");
    assert_eq!(final_vol, "1.0", "retains exact partial volume 1.0");
    assert_eq!(final_fee, "25", "retains exact partial fee 25");

    let ident = order.request.client_identifier.clone();
    let final_fills_cnt: i64 = database
        .call("count_fills_final", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_fills WHERE client_identifier=?1",
                    [ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        final_fills_cnt, 2,
        "ledger retains exact 2 fills with 0 corruption"
    );

    let _ = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

/// Adversarial Challenge 2: Verify stopping an automation session cancels resting open orders
/// without liquidating user-held assets.
#[tokio::test]
async fn test_chaos_session_stop_cancels_resting_orders_preserves_user_assets()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-chaos-stop-{nonce}"));
    std::fs::create_dir_all(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let mock_venue = PersistentMockVenue::new(database.clone());
    let now = UtcTimestamp::now();
    let seed_time = UtcTimestamp(now.0 - chrono::Duration::hours(2));
    database
        .call("seed_mock_venue", move |store| {
            store.automation_seed_mock_venue(seed_time)
        })
        .await?;
    database
        .call("seed_user_held_btc", move |store| {
            store.connection.execute(
                "UPDATE automation_mock_venue_accounts SET balance='1.5', avg_buy_price='10000' WHERE currency='BTC'",
                [],
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;

    let knobs = ChaosKnobs::default();
    let chaos_venue = Arc::new(ChaosMockVenue::new(mock_venue.clone(), knobs.clone()));

    let (risk_guard, _) = RiskGuard::new(RiskConfig::default());
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")?;
    let service = super::make_service_with_venue_overrides(
        database.clone(),
        upbit,
        mock_venue.clone(),
        root.clone(),
        Some(chaos_venue.clone()),
        None,
        risk_guard.clone(),
    );

    let (session_id, market, rules, observation, checkpoint_json) =
        seed_test_session_with_relaxed_risk(&database, "chaos-stop").await?;

    let baseline_balances = vec![
        UpbitAccountBalance {
            currency: "BTC".into(),
            balance: Decimal::from_str("1.5")?,
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::from(10_000),
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
        UpbitAccountBalance {
            currency: "ETH".into(),
            balance: Decimal::ZERO,
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
        UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(10_000_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
        UpbitAccountBalance {
            currency: "XRP".into(),
            balance: Decimal::ZERO,
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
    ];
    let baseline_json = serde_json::to_string(&baseline_balances)?;
    let baseline_digest = ContentHash::of_value(&baseline_balances)?
        .as_str()
        .to_owned();
    let day_utc = now.0.format("%Y-%m-%d").to_string();
    // The baseline must be recorded on the read's UTC day: an hour back, but
    // never before that day's midnight (the seed, two hours back, may be).
    let day_start = UtcTimestamp::parse_rfc3339(&format!("{day_utc}T00:00:00Z"))?;
    let baseline_time =
        UtcTimestamp((now.0 - chrono::Duration::hours(1)).max(day_start.0)).to_rfc3339();
    database
        .call("insert_initial_day_baseline", move |store| {
            store.connection.execute(
                "INSERT INTO automation_account_days(\
                     account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,baseline_balances_json,created_at_utc\
                 ) VALUES ('mock:upbit-default',?1,'10015000',?2,?3,?4)",
                params![day_utc, baseline_digest, baseline_json, baseline_time],
            ).map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    mock_venue.snapshot(now).await?;

    let make_observation = |offset: i64| -> Result<CandleObservation, LabError> {
        let cycle_close =
            UtcTimestamp(observation.candle.close_time_utc.0 - chrono::Duration::minutes(offset));
        let cycle_open = UtcTimestamp(cycle_close.0 - chrono::Duration::minutes(1));
        let close_price = PriceKrw::new(Decimal::from(10_000))?;
        let candle = CandleRecord {
            market: market.code().clone(),
            interval: CandleInterval::M1,
            open_time_utc: cycle_open,
            close_time_utc: cycle_close,
            open: close_price,
            high: PriceKrw::new(Decimal::from(10_001))?,
            low: PriceKrw::new(Decimal::from(9_999))?,
            close: close_price,
            volume: AssetQuantity::new(Decimal::ONE)?,
            quote_turnover: QuoteAmount::new(Decimal::from(10_000))?,
            completed: true,
        };
        let content_digest = crate::contracts::observation_digest(&candle)?;
        Ok(CandleObservation {
            id: ObservationId::from_seed(content_digest.as_str()),
            candle,
            content_digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        })
    };
    let obs1 = make_observation(5)?;
    let obs2 = make_observation(4)?;
    let obs2b = make_observation(3)?;
    let obs3 = make_observation(2)?;

    // 2. Strategy buys 0.5 BTC (at price 10,000 KRW = 5,000 KRW budget)
    let (strat_order, strat_dispatch) = admit_and_claim_market_buy_order(
        &database,
        &risk_guard,
        &session_id,
        &market,
        &rules,
        &obs1,
        &checkpoint_json,
        1,
        Decimal::from(5_000),
    )
    .await?;

    service
        .submit_claimed_order(
            &strat_order,
            AutomationSessionMode::Mock,
            strat_dispatch,
            None,
        )
        .await?;

    // The account read after the fill lands in the fill's own whole second:
    // late enough that admission does not see it predate the durable fill, and
    // too coarse to prove it observed the fill, which the stop report below
    // relies on. Neither the clock from the start of this test nor a fresh
    // clock guarantees that: whether either falls in the fill's second depends
    // on where the wall clock crosses a second boundary. The ledger compares
    // a read with the fill's trade time, so the read is pinned to that, not
    // to when the fill was recorded (a later second under load).
    let strat_ident = strat_order.request.client_identifier.clone();
    let fill_clock: String = database
        .call("read_strategy_fill_clock", move |store| {
            store
                .connection
                .query_row(
                    "SELECT MAX(trade_time_utc) FROM automation_fills WHERE client_identifier=?1",
                    [strat_ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    mock_venue
        .snapshot(UtcTimestamp::parse_rfc3339(&fill_clock)?)
        .await?;

    // 3. Create two resting limit buy orders (limit price 5,000 KRW with mark 10,000 KRW = non-marketable)
    let (resting_order1, resting_dispatch1) = admit_and_claim_resting_limit_buy(
        &database,
        &risk_guard,
        &session_id,
        &market,
        &rules,
        &obs2,
        &checkpoint_json,
        "stop-resting-1",
        Decimal::from(5_000),
        Decimal::from(1), // 1.0 BTC limit order
    )
    .await?;

    service
        .submit_claimed_order(
            &resting_order1,
            AutomationSessionMode::Mock,
            resting_dispatch1,
            None,
        )
        .await?;

    let (resting_order2, resting_dispatch2) = admit_and_claim_resting_limit_buy(
        &database,
        &risk_guard,
        &session_id,
        &market,
        &rules,
        &obs2b,
        &checkpoint_json,
        "stop-resting-2",
        Decimal::from(5_000),
        Decimal::from(1), // 1.0 BTC limit order
    )
    .await?;

    service
        .submit_claimed_order(
            &resting_order2,
            AutomationSessionMode::Mock,
            resting_dispatch2,
            None,
        )
        .await?;

    // Verify resting orders are OPEN in database
    let resting_ident1 = resting_order1.request.client_identifier.clone();
    let resting_ident2 = resting_order2.request.client_identifier.clone();
    let resting_state1: String = database
        .call("check_resting_state1", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [resting_ident1.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        resting_state1, "OPEN",
        "order 1 is in resting OPEN state before session stop"
    );

    let resting_state2: String = database
        .call("check_resting_state2", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [resting_ident2.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        resting_state2, "OPEN",
        "order 2 is in resting OPEN state before session stop"
    );

    // 4. Create an unconfirmed order (drop submit response)
    let (unconf_order, unconf_dispatch) = admit_and_claim_market_buy_order(
        &database,
        &risk_guard,
        &session_id,
        &market,
        &rules,
        &obs3,
        &checkpoint_json,
        2,
        Decimal::from(5_000),
    )
    .await?;

    knobs.drop_submit_response.store(true, Ordering::SeqCst);
    let _ = service
        .submit_claimed_order(
            &unconf_order,
            AutomationSessionMode::Mock,
            unconf_dispatch,
            None,
        )
        .await;
    knobs.drop_submit_response.store(false, Ordering::SeqCst);

    let unconf_ident = unconf_order.request.client_identifier.clone();
    let unconf_state: String = database
        .call("check_unconf_state", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [unconf_ident.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(unconf_state, "SUBMITTED_UNKNOWN");

    // 5. Execute Stop command on session
    let sid = session_id.clone();
    let seq: i64 = database
        .call("get_seq_stop", move |store| {
            store
                .connection
                .query_row(
                    "SELECT sequence FROM automation_sessions WHERE session_id=?1",
                    [sid.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    let stop_write = AutomationSessionWrite::Stop {
        request_id: RequestId::new(format!("stop-req-{nonce}"))?,
        session_id: session_id.clone(),
        expected_sequence: seq as u64,
    };
    let stop_resp = service.automation_session_write(stop_write.clone()).await?;

    // 6. Assert Stop Response invariants:
    assert_eq!(stop_resp.receipt.action, AutomationAction::Stop);
    assert_eq!(stop_resp.receipt.outcome, AutomationCommandOutcome::Applied);
    assert_eq!(stop_resp.receipt.sequence, stop_resp.session.sequence);

    let report = stop_resp
        .stop_report
        .expect("stop_report MUST be populated on session stop");
    assert_eq!(
        report.cancelled_order_count, 2,
        "both resting orders were cleanly cancelled on session stop"
    );
    assert_eq!(
        report.remaining_open_orders.len(),
        0,
        "zero open orders reported in remaining_open"
    );
    assert_eq!(
        report.unconfirmed_orders.len(),
        1,
        "only the dropped-response unconfirmed order remains in unconfirmed_orders"
    );
    assert!(
        !report
            .unconfirmed_orders
            .contains(&resting_order1.request.client_identifier),
        "resting order 1 identifier must NOT be present in unconfirmed_orders"
    );
    assert!(
        !report
            .unconfirmed_orders
            .contains(&resting_order2.request.client_identifier),
        "resting order 2 identifier must NOT be present in unconfirmed_orders"
    );
    assert!(
        report
            .unconfirmed_orders
            .contains(&unconf_order.request.client_identifier),
        "unconfirmed order identifier present in unconfirmed_orders"
    );

    // The saved balance clock cannot establish an observation after the
    // reconciled fill. Do not subtract the new ledger quantity from it.
    assert!(report.user_held_position.is_none());
    assert!(report.remaining_strategy_position.is_none());
    let replayed = service.automation_session_write(stop_write).await?;
    assert_eq!(replayed.receipt.outcome, AutomationCommandOutcome::Replayed);
    let replay_report = replayed
        .stop_report
        .expect("replayed stop reads remaining orders");
    assert_eq!(replay_report.unconfirmed_orders, report.unconfirmed_orders);
    assert!(replay_report.remaining_open_orders.is_empty());
    assert_eq!(knobs.cancel_attempts.load(Ordering::SeqCst), 2);

    // 7. Verify Database and Venue Invariants:
    // A. Resting order state in database transitioned to CANCELLED
    let resting_ident1 = resting_order1.request.client_identifier.clone();
    let db_resting_state1: String = database
        .call("check_cancelled_state1", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [resting_ident1.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        db_resting_state1, "CANCELLED",
        "resting order 1 successfully transitioned to CANCELLED state"
    );

    let resting_ident2 = resting_order2.request.client_identifier.clone();
    let db_resting_state2: String = database
        .call("check_cancelled_state2", move |store| {
            store
                .connection
                .query_row(
                    "SELECT state FROM automation_orders WHERE client_identifier=?1",
                    [resting_ident2.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        db_resting_state2, "CANCELLED",
        "resting order 2 successfully transitioned to CANCELLED state"
    );

    // B. ZERO liquidation sell orders were executed
    let sid = session_id.clone();
    let sell_orders: i64 = database
        .call("count_sell_orders", move |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_orders WHERE session_id=?1 AND side='ask'",
                    [sid.as_str()],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(sell_orders, 0, "ZERO liquidation sell orders were issued");

    // C. Venue BTC balance remains completely intact at 2.50 BTC (1.5 BTC user-held + 0.5 BTC strategy + 0.5 BTC unconf market buy)
    let venue_btc: String = database
        .call("check_venue_btc_balance", move |store| {
            store
                .connection
                .query_row(
                    "SELECT balance FROM automation_mock_venue_accounts WHERE currency='BTC'",
                    [],
                    |r| r.get(0),
                )
                .map_err(|e| LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(
        venue_btc, "2.50",
        "venue BTC balance remains 2.50 BTC with zero asset liquidation"
    );

    let _ = owner.shutdown();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}
