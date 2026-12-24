use super::*;

use super::chaos_mock::{ChaosKnobs, ChaosMockVenue};
use crate::contracts::venue::{
    VenueAccountBalance, VenueClientError, VenueOrderChance, VenueOrderDetail,
};
use crate::contracts::{
    AssetQuantity, AutomationAccountDayBaselineInput, AutomationActivationReferenceSource,
    AutomationActivationValuationState, AutomationBaselineAssetInput, AutomationBaselineSource,
    AutomationCommandOutcome, AutomationEffectiveLossProjection, AutomationLossReferenceBasis,
    AutomationSessionId, AutomationSessionMode, AutomationSessionQuery, AutomationSessionState,
    AutomationSessionView, AutomationSessionWrite, BoolExpr, CandleInterval, CandleObservation,
    CandleRecord, CompareOp, ContentHash, FrozenPolicyRevision, MarketId, NumericExpr,
    ObservationId, PolicyDefinition, PolicyIndicator, PolicyIndicatorKind, PolicyProgram,
    PolicyRule, PolicySignalExpiry, PolicyState, PolicyTarget, PriceKrw, QuoteAmount, RequestId,
    RulesProgram, UtcTimestamp, Weight,
};
use crate::control_services::LiveOrderControlService;
use crate::control_services::TradingControlService;
use crate::jobs::JobService;
use backcraft_engine::automation::{AutomationCheckpoint, VenueAdapter, VenueFuture};
use backcraft_storage::storage::owner::{DatabaseHandle, DatabaseOwner};
use backcraft_upbit::upbit::client::{UpbitAccountBalance, UpbitPrivateClient};
use backcraft_upbit::upbit::control::{
    ExchangeReadMode, TradingControlAction, TradingControlRequest,
};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use backcraft_upbit::upbit::live_order_control::{
    LiveOrderControlAction, LiveOrderControlRequest, LiveOrderSendGate,
};
use backcraft_upbit::upbit::realtime::{
    PrivateAccountEvent, PrivateOrderEventIdentity, PrivateOrderObservation, PrivateOrderSide,
    PrivateOrderState, SessionTiming, private_account_realtime_channels,
    run_private_account_stream_for_test,
};
use rust_decimal::Decimal;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

const LIVE_ACCOUNT_ID: &str =
    "live:upbit:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MARKET: &str = "KRW-BTC";
const INITIAL_KRW: i64 = 10_000_000;
const TARGET_WEIGHT: f64 = 0.001;
const LIVE_LOSS_LIMIT_KRW: i64 = 50_000;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct TestRoot(PathBuf);

static TEST_ROOT_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl TestRoot {
    fn new() -> Result<Self, std::io::Error> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(std::io::Error::other)?
            .as_nanos();
        // The clock alone repeats across tests started together in one process.
        let path = std::env::temp_dir().join(format!(
            "backcraft-live-service-{}-{}-{nonce}",
            std::process::id(),
            TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct SyntheticOrder {
    identifier: String,
    market: String,
    budget: Decimal,
    mark: Decimal,
    volume: Decimal,
    funds: Decimal,
    fee: Decimal,
    created_at: UtcTimestamp,
    /// When the venue traded the second half (the first trades at
    /// `created_at`).
    second_trade_at: UtcTimestamp,
    partial_applied: bool,
    full_applied: bool,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches of one synthetic venue"
)]
struct SyntheticVenueState {
    quote_free: Decimal,
    /// KRW the venue holds locked (a pending withdrawal, say).
    quote_locked: Decimal,
    base_free: Decimal,
    base_average_price: Decimal,
    submit_count: usize,
    lookup_count: usize,
    private_not_ready: bool,
    private_not_ready_count: usize,
    hide_order_readbacks: bool,
    failing_account_reads: usize,
    /// Account balance reads the venue answered or refused.
    account_reads: usize,
    /// Every order readback fails this way while set.
    failing_order_readbacks: Option<OrderReadbackFailure>,
    order: Option<SyntheticOrder>,
    held_account_read: Option<HeldAccountRead>,
    /// The adapter reports itself as a MOCK venue.
    reports_mock: bool,
    /// The venue's clock for a submitted order and its first trade; the
    /// second trade is then stamped when it is read back. Unset, both trades
    /// carry the local submit time.
    venue_order_at: Option<UtcTimestamp>,
    /// A market buy fills exactly this volume, whatever its budget buys.
    fixed_fill_volume: Option<Decimal>,
    /// Market state returned by `order_chance` (default `"active"`).
    market_state: &'static str,
    order_chance_calls: usize,
    /// The answer to a market buy the venue records is a refusal, not a lost
    /// reply.
    refuses_recorded_buy: bool,
    /// Every market-sell volume submitted; the venue loses each reply and
    /// never books the sell.
    sell_volumes: Vec<Decimal>,
}

#[derive(Clone, Copy)]
enum OrderReadbackFailure {
    /// The venue cannot be reached.
    Network,
    /// The venue answers with a body that does not parse.
    CorruptResponse,
}

/// One account read that computes its balances, reports that, and returns
/// them only once released: the response is still in flight meanwhile.
struct HeldAccountRead {
    computed: tokio::sync::oneshot::Sender<()>,
    release: tokio::sync::oneshot::Receiver<()>,
}

impl SyntheticVenueState {
    fn new() -> Self {
        Self {
            quote_free: Decimal::from(INITIAL_KRW),
            quote_locked: Decimal::ZERO,
            base_free: Decimal::ZERO,
            base_average_price: Decimal::ZERO,
            submit_count: 0,
            lookup_count: 0,
            private_not_ready: false,
            private_not_ready_count: 0,
            hide_order_readbacks: false,
            failing_account_reads: 0,
            account_reads: 0,
            failing_order_readbacks: None,
            order: None,
            held_account_read: None,
            reports_mock: false,
            venue_order_at: None,
            fixed_fill_volume: None,
            market_state: "active",
            order_chance_calls: 0,
            refuses_recorded_buy: false,
            sell_volumes: Vec::new(),
        }
    }
}

#[derive(Clone)]
struct SyntheticLiveVenue {
    state: Arc<Mutex<SyntheticVenueState>>,
    account_identity: String,
}

impl SyntheticLiveVenue {
    fn new(state: Arc<Mutex<SyntheticVenueState>>) -> Self {
        Self::for_account(state, LIVE_ACCOUNT_ID)
    }

    fn for_account(state: Arc<Mutex<SyntheticVenueState>>, account_identity: &str) -> Self {
        Self {
            state,
            account_identity: account_identity.to_owned(),
        }
    }
}

impl VenueAdapter for SyntheticLiveVenue {
    fn is_live(&self) -> bool {
        !self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reports_mock
    }

    fn account_identity(&self) -> String {
        self.account_identity.clone()
    }

    fn account_balances(&self) -> VenueFuture<'_, Vec<VenueAccountBalance>> {
        Box::pin(async move {
            let (balances, held) = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.account_reads += 1;
                if state.failing_account_reads > 0 {
                    state.failing_account_reads -= 1;
                    return Err(VenueClientError::PrivateAccountNotReady);
                }
                (synthetic_balances(&state), state.held_account_read.take())
            };
            if let Some(held) = held {
                let _ = held.computed.send(());
                let _ = held.release.await;
            }
            Ok(balances)
        })
    }

    fn order_chance<'a>(&'a self, market: &'a MarketId) -> VenueFuture<'a, VenueOrderChance> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let market_state = {
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.order_chance_calls += 1;
                guard.market_state
            };
            Ok(VenueOrderChance {
                bid_fee: Decimal::new(5, 4),
                ask_fee: Decimal::new(5, 4),
                maker_bid_fee: None,
                maker_ask_fee: None,
                market: serde_json::json!({
                    "id": market.code(),
                    "name": "BTC/KRW",
                    "tick_size_source": "UPBIT_ORDERBOOK_INSTRUMENTS",
                    "order_sides": ["bid", "ask"],
                    "bid_types": ["price"],
                    "ask_types": ["market"],
                    "bid": {"currency": "KRW", "min_total": "5000", "price_unit": null},
                    "ask": {"currency": "BTC", "min_total": "5000", "price_unit": null},
                    "max_total": "1000000000",
                    "state": market_state
                }),
                bid_account: None,
                ask_account: None,
            })
        })
    }

    fn submit_order<'a>(
        &'a self,
        request: &'a crate::contracts::AutomationOrderRequest,
        decision_mark: PriceKrw,
        _send_generation: Option<u64>,
    ) -> VenueFuture<'a, VenueOrderDetail> {
        let state = Arc::clone(&self.state);
        let request = request.clone();
        Box::pin(async move {
            let fixed_fill_volume = {
                let mut state = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.private_not_ready {
                    state.private_not_ready_count += 1;
                    return Err(VenueClientError::PrivateAccountNotReady);
                }
                if let crate::contracts::AutomationOrderKind::MarketSell { volume } = &request.order
                {
                    state.submit_count += 1;
                    state.sell_volumes.push(volume.get());
                    return Err(VenueClientError::Network(
                        "synthetic venue lost the market-sell reply".into(),
                    ));
                }
                state.fixed_fill_volume
            };
            let crate::contracts::AutomationOrderKind::MarketBuy { budget } = &request.order else {
                return Err(VenueClientError::InvalidParams(
                    "synthetic LIVE journey expects its bounded market-buy intent".into(),
                ));
            };
            let budget = budget.get();
            let mark = decision_mark.get();
            let volume = fixed_fill_volume.unwrap_or_else(|| {
                (budget / mark).round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero)
            });
            let funds = mark.checked_mul(volume).ok_or_else(|| {
                VenueClientError::InvalidParams("synthetic LIVE fill funds overflow".into())
            })?;
            let fee = funds
                .checked_mul(Decimal::new(5, 4))
                .ok_or_else(|| VenueClientError::InvalidParams("synthetic fee overflow".into()))?;
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.submit_count += 1;
            if state.order.is_some() {
                return Err(VenueClientError::InvalidParams(
                    "synthetic LIVE fixture received a duplicate submit".into(),
                ));
            }
            let created_at = state.venue_order_at.unwrap_or_else(UtcTimestamp::now);
            state.order = Some(SyntheticOrder {
                identifier: request.client_identifier.as_str().into(),
                market: request.market.code().clone(),
                budget,
                mark,
                volume,
                funds,
                fee,
                created_at,
                second_trade_at: created_at,
                partial_applied: false,
                full_applied: false,
            });
            if state.refuses_recorded_buy {
                return Err(VenueClientError::Api {
                    status: 400,
                    body: r#"{"error":{"name":"synthetic_refusal"}}"#.into(),
                });
            }
            Err(VenueClientError::Network(
                "synthetic venue accepted the order and lost the submit reply".into(),
            ))
        })
    }

    fn order_by_identifier<'a>(
        &'a self,
        identifier: &'a crate::contracts::AutomationOrderIdentifier,
    ) -> VenueFuture<'a, Option<VenueOrderDetail>> {
        let state = Arc::clone(&self.state);
        let identifier = identifier.clone();
        Box::pin(async move {
            let mut state = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match state.failing_order_readbacks {
                Some(OrderReadbackFailure::Network) => {
                    return Err(VenueClientError::Network(
                        "synthetic order readback unreachable".into(),
                    ));
                }
                Some(OrderReadbackFailure::CorruptResponse) => {
                    return Err(VenueClientError::Json(
                        "synthetic order readback body does not parse".into(),
                    ));
                }
                None => {}
            }
            if state.hide_order_readbacks {
                state.lookup_count += 1;
                return Ok(None);
            }
            let Some(mut order) = state.order.take() else {
                return Ok(None);
            };
            if order.identifier != identifier.as_str() {
                state.order = Some(order);
                return Ok(None);
            }
            state.lookup_count += 1;
            let result = if order.partial_applied {
                if !order.full_applied {
                    apply_synthetic_fill(&mut state, &order);
                    order.full_applied = true;
                    if state.venue_order_at.is_some() {
                        order.second_trade_at = UtcTimestamp::now();
                    }
                }
                synthetic_order_detail(&order, false)
            } else {
                apply_synthetic_fill(&mut state, &order);
                order.partial_applied = true;
                synthetic_order_detail(&order, true)
            };
            state.order = Some(order);
            Ok(Some(result))
        })
    }

    fn cancel_order<'a>(&'a self, _uuid: &'a str) -> VenueFuture<'a, VenueOrderDetail> {
        Box::pin(async { Err(VenueClientError::LiveTradingDisabled) })
    }
}

fn synthetic_balances(state: &SyntheticVenueState) -> Vec<VenueAccountBalance> {
    vec![
        VenueAccountBalance {
            currency: "KRW".into(),
            balance: state.quote_free,
            locked: state.quote_locked,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
        VenueAccountBalance {
            currency: "BTC".into(),
            balance: state.base_free,
            locked: Decimal::ZERO,
            avg_buy_price: state.base_average_price,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
    ]
}

fn apply_synthetic_fill(state: &mut SyntheticVenueState, order: &SyntheticOrder) {
    let divisor = Decimal::from(2);
    let volume = order.volume / divisor;
    let funds = order.funds / divisor;
    let fee = order.fee / divisor;
    state.quote_free -= funds + fee;
    state.base_free += volume;
    state.base_average_price = order.mark;
}

fn synthetic_trade(order: &SyntheticOrder, suffix: &str) -> serde_json::Value {
    let volume = order.volume / Decimal::from(2);
    let funds = order.funds / Decimal::from(2);
    let traded_at = if suffix == "1" {
        order.created_at
    } else {
        order.second_trade_at
    };
    serde_json::json!({
        "market": order.market,
        "uuid": format!("synthetic-live-trade-{suffix}"),
        "price": order.mark.to_string(),
        "volume": volume.to_string(),
        "funds": funds.to_string(),
        "trend": "even",
        "created_at": traded_at.to_rfc3339(),
        "side": "bid"
    })
}

fn synthetic_order_detail(order: &SyntheticOrder, partial: bool) -> VenueOrderDetail {
    let half_volume = order.volume / Decimal::from(2);
    let half_funds = order.funds / Decimal::from(2);
    let half_fee = order.fee / Decimal::from(2);
    if partial {
        VenueOrderDetail {
            uuid: "synthetic-live-order-1".into(),
            identifier: Some(order.identifier.clone()),
            side: "bid".into(),
            ord_type: "price".into(),
            price: Some(order.budget),
            state: "wait".into(),
            market: order.market.clone(),
            created_at: order.created_at.to_rfc3339(),
            volume: None,
            remaining_volume: None,
            reserved_fee: Some(order.fee),
            remaining_fee: Some(order.fee - half_fee),
            paid_fee: Some(half_fee),
            locked: Some(order.budget - half_funds + (order.fee - half_fee)),
            executed_volume: Some(half_volume),
            trades_count: Some(1),
            trades: vec![synthetic_trade(order, "1")],
        }
    } else {
        VenueOrderDetail {
            uuid: "synthetic-live-order-1".into(),
            identifier: Some(order.identifier.clone()),
            side: "bid".into(),
            ord_type: "price".into(),
            price: Some(order.budget),
            state: "done".into(),
            market: order.market.clone(),
            created_at: order.created_at.to_rfc3339(),
            volume: None,
            remaining_volume: None,
            reserved_fee: Some(order.fee),
            remaining_fee: Some(Decimal::ZERO),
            paid_fee: Some(order.fee),
            locked: Some(Decimal::ZERO),
            executed_volume: Some(order.volume),
            trades_count: Some(2),
            trades: vec![synthetic_trade(order, "1"), synthetic_trade(order, "2")],
        }
    }
}

/// A Live service over the synthetic venue `venue_state`; `upbit` serves public
/// candles (`None`: an unreachable loopback).
fn live_service(
    database: DatabaseHandle,
    root: PathBuf,
    venue_state: Arc<Mutex<SyntheticVenueState>>,
    risk_guard: backcraft_upbit::upbit::risk::RiskGuard,
    upbit: Option<backcraft_market::market_data::UpbitClient>,
) -> TestResult<JobService> {
    let private = UpbitPrivateClient::loopback_fixture(
        "http://127.0.0.1:1",
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let adapter = Arc::new(SyntheticLiveVenue::new(venue_state));
    live_service_over(database, root, upbit, adapter, private, risk_guard)
}

/// A Live service with `private` as its automation live venue, over the synthetic
/// venue `venue_state` reporting that client's account.
fn live_service_with_private_client(
    database: DatabaseHandle,
    root: PathBuf,
    venue_state: Arc<Mutex<SyntheticVenueState>>,
    risk_guard: backcraft_upbit::upbit::risk::RiskGuard,
    private: UpbitPrivateClient,
) -> TestResult<JobService> {
    let account_identity = private.account_identity();
    let adapter = Arc::new(SyntheticLiveVenue::for_account(
        venue_state,
        &account_identity,
    ));
    live_service_over(database, root, None, adapter, private, risk_guard)
}

/// A Live service over `adapter` whose mock private client shares `gate`.
fn live_service_with_gate(
    database: DatabaseHandle,
    root: PathBuf,
    upbit: Option<backcraft_market::market_data::UpbitClient>,
    adapter: Arc<dyn VenueAdapter>,
    risk_guard: backcraft_upbit::upbit::risk::RiskGuard,
    gate: LiveOrderSendGate,
) -> TestResult<JobService> {
    let private = UpbitPrivateClient::new_mock_with_policy_and_send_gate(
        LiveExecutionPolicy::OperatorEnabled,
        gate,
    );
    live_service_over(database, root, upbit, adapter, private, risk_guard)
}

/// A Live service over `adapter`, with `private` as its automation live venue.
fn live_service_over(
    database: DatabaseHandle,
    root: PathBuf,
    upbit: Option<backcraft_market::market_data::UpbitClient>,
    adapter: Arc<dyn VenueAdapter>,
    private: UpbitPrivateClient,
    risk_guard: backcraft_upbit::upbit::risk::RiskGuard,
) -> TestResult<JobService> {
    let upbit = match upbit {
        Some(upbit) => upbit,
        None => backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:1")?,
    };
    let mock_venue = crate::jobs::mock_venue::PersistentMockVenue::new(database.clone());
    let mut service = make_service_with_live_override(database, upbit, mock_venue, root, adapter);
    let inner =
        Arc::get_mut(&mut service.inner).expect("test service is unique before its first clone");
    inner.automation_live_venue = private;
    inner.risk_guard = risk_guard;
    Ok(service)
}

fn live_policy_definition() -> PolicyDefinition {
    live_policy_definition_at(TARGET_WEIGHT)
}

fn live_policy_definition_at(weight: f64) -> PolicyDefinition {
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: "synthetic-live-target-weight".into(),
        description: "one deterministic target-weight LIVE fixture".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![PolicyIndicator {
                    id: "close".into(),
                    indicator: PolicyIndicatorKind::Close,
                    source_interval: None,
                    source_market: None,
                }],
                states: vec![PolicyState {
                    id: "memory".into(),
                    scope: crate::contracts::PolicyStateScope::Global,
                    initial: 0.0,
                    next: NumericExpr::State {
                        id: "memory".into(),
                    },
                }],
                rules: vec![PolicyRule {
                    id: "enter".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Constant { value: 0.0 },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: weight },
                    },
                }],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    }
}

fn live_risk() -> TestResult<crate::contracts::AutomationRiskPolicy> {
    Ok(crate::contracts::AutomationRiskPolicy {
        max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
        max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
        max_asset_exposure_krw: QuoteAmount::new(Decimal::from(100_000))?,
        max_daily_loss_krw: QuoteAmount::new(Decimal::from(100_000))?,
        activation_loss_limit_krw: Some(QuoteAmount::new(Decimal::from(LIVE_LOSS_LIMIT_KRW))?),
        // LIVE Start requires a stop and the entry book guard; this stop is
        // wider than any price path these tests serve.
        hard_stop_loss_bps: Some(5_000),
        reentry_cooldown_bars: None,
        max_open_orders: 1,
        max_orders_per_interval: 1,
        max_balance_age_seconds: 3_600,
        max_feed_age_seconds: 3_600,
        max_spread_bps: Some(30),
        max_estimated_slippage_bps: Some(30),
        max_orderbook_age_seconds: Some(5),
        block_warning_market_entries: false,
        trailing_stop_bps: None,
        breakeven_trigger_bps: None,
        breakeven_offset_bps: None,
    })
}

/// A deep, tight `MARKET` book stamped now: a guarded LIVE entry needs one at
/// most `max_orderbook_age_seconds` old, so seed it just before the entry.
fn seed_fresh_book(service: &JobService) -> TestResult {
    seed_book(service, UtcTimestamp::now(), "1000000")
}

/// Deep, tight `MARKET` book centered at 100,000,000 KRW (10 bps spread) for
/// tests whose candles and fills are denominated at 100,000,000 KRW.
fn seed_fresh_book_100m(service: &JobService) -> TestResult {
    let size = AssetQuantity::new(Decimal::from_str_exact("1000000")?)?;
    let unit = crate::contracts::OrderbookUnit {
        ask_price: PriceKrw::new(Decimal::from(100_050_000))?,
        bid_price: PriceKrw::new(Decimal::from(99_950_000))?,
        ask_size: size,
        bid_size: size,
    };
    let at = UtcTimestamp::now();
    service.seed_orderbook_for_test(crate::contracts::OrderbookSnapshot::build_validated(
        MarketId::parse_upbit(MARKET)?,
        at,
        at,
        unit.ask_size,
        unit.bid_size,
        vec![unit],
        crate::contracts::MarketDataOrigin::SyntheticTestOnly,
    )?);
    Ok(())
}

fn seed_book(service: &JobService, at: UtcTimestamp, bid_size: &str) -> TestResult {
    let size = |raw: &str| AssetQuantity::new(Decimal::from_str_exact(raw)?);
    let unit = crate::contracts::OrderbookUnit {
        ask_price: PriceKrw::new(Decimal::from(100_050))?,
        bid_price: PriceKrw::new(Decimal::from(99_950))?,
        ask_size: size("1000000")?,
        bid_size: size(bid_size)?,
    };
    service.seed_orderbook_for_test(crate::contracts::OrderbookSnapshot::build_validated(
        MarketId::parse_upbit(MARKET)?,
        at,
        at,
        unit.ask_size,
        unit.bid_size,
        vec![unit],
        crate::contracts::MarketDataOrigin::SyntheticTestOnly,
    )?);
    Ok(())
}

fn first_post_start_close(now: UtcTimestamp) -> (UtcTimestamp, UtcTimestamp) {
    let close_epoch = now.0.timestamp().div_euclid(60) * 60;
    let close = chrono::DateTime::from_timestamp(close_epoch, 0)
        .map(UtcTimestamp)
        .expect("current minute timestamp is in range");
    (UtcTimestamp(close.0 - chrono::Duration::seconds(30)), close)
}

async fn create_policy(
    database: &DatabaseHandle,
    at: UtcTimestamp,
) -> TestResult<FrozenPolicyRevision> {
    let write = crate::contracts::PolicyWrite::Create {
        request_id: RequestId::new("synthetic-live-policy")?,
        definition: live_policy_definition(),
    };
    let response = database
        .call("test_create_synthetic_live_policy", move |store| {
            store.write_policy(&write, at)
        })
        .await?;
    Ok(response.snapshot)
}

/// What a Live session start varies; [`LiveStart::new`] is the synthetic
/// fixture's start on `LIVE_ACCOUNT_ID` and `MARKET`.
struct LiveStart<'a> {
    account: &'a str,
    risk: crate::contracts::AutomationRiskPolicy,
    request_id: &'a str,
    market: &'a str,
}

impl LiveStart<'_> {
    fn new(risk: crate::contracts::AutomationRiskPolicy) -> Self {
        Self {
            account: LIVE_ACCOUNT_ID,
            risk,
            request_id: "synthetic-live-session-start",
            market: MARKET,
        }
    }
}

async fn start_live_session(
    database: &DatabaseHandle,
    policy: &FrozenPolicyRevision,
    started_at: UtcTimestamp,
    live: LiveStart<'_>,
) -> TestResult<(AutomationSessionId, AutomationSessionWrite)> {
    let account_identity = live.account;
    let mut start = AutomationSessionWrite::Start {
        request_id: RequestId::new(live.request_id)?,
        policy_ref: policy.reference.clone(),
        market: MarketId::parse_upbit(live.market)?,
        decision_interval: CandleInterval::M1,
        mode: AutomationSessionMode::Live,
        risk: live.risk,
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    let frozen_policy = policy.clone();
    let account_for_store = account_identity.to_owned();
    let (response, start) = database
        .call("test_start_synthetic_live_session", move |store| {
            let approval_id =
                backcraft_storage::storage::test_support::register_matching_live_approval_for_test(
                    store,
                    &account_for_store,
                    &frozen_policy,
                    &start,
                    started_at,
                )?;
            if let AutomationSessionWrite::Start {
                approval_id: slot, ..
            } = &mut start
            {
                *slot = Some(approval_id);
            }
            store.automation_begin_request(&start, Some(&account_for_store), started_at)?;
            let resp = store.automation_write_with_policy(
                &start,
                Some(frozen_policy),
                Some(account_for_store),
                started_at,
                LiveExecutionPolicy::OperatorEnabled,
            )?;
            Ok((resp, start))
        })
        .await?;
    assert_eq!(response.session.mode, AutomationSessionMode::Live);
    assert_eq!(response.session.state, AutomationSessionState::Running);
    seed_active_allocation(database, response.session.session_id.clone()).await?;
    Ok((response.session.session_id, start))
}

async fn seed_causal_live_buy(
    database: &DatabaseHandle,
    policy: &FrozenPolicyRevision,
    session_id: &AutomationSessionId,
    close_time: UtcTimestamp,
) -> TestResult<()> {
    let weight = seed_causal_buy_at(database, policy, session_id, close_time, 10_000).await?;
    assert_eq!(weight, Decimal::new(1, 3));
    Ok(())
}

/// Records one causal BUY decision at `close_time` closing at `price`;
/// returns the target weight the policy asked for.
async fn seed_causal_buy_at(
    database: &DatabaseHandle,
    policy: &FrozenPolicyRevision,
    session_id: &AutomationSessionId,
    close_time: UtcTimestamp,
    price: i64,
) -> TestResult<Decimal> {
    let market = MarketId::parse_upbit(MARKET)?;
    let close_price = PriceKrw::new(Decimal::from(price))?;
    let candle = CandleRecord {
        market: market.code().clone(),
        interval: CandleInterval::M1,
        open_time_utc: UtcTimestamp(close_time.0 - chrono::Duration::minutes(1)),
        close_time_utc: close_time,
        open: close_price,
        high: close_price,
        low: close_price,
        close: close_price,
        volume: AssetQuantity::new(Decimal::ONE)?,
        quote_turnover: QuoteAmount::new(Decimal::from(price))?,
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
    let mut checkpoint = AutomationCheckpoint::compile(policy, market, CandleInterval::M1)?;
    let position = backcraft_engine::strategy::PositionView::cash()?;
    let evaluation = checkpoint
        .observe(&observation, position)?
        .ok_or("one completed Close bar should evaluate the synthetic Rules policy")?;
    checkpoint.last_observation = Some(observation.clone());
    checkpoint.held_decision_bars = 1;
    let checkpoint_json = serde_json::to_string(&checkpoint)?;
    let evaluation_json =
        super::super::decision::evaluation_to_value(&evaluation, Some(position.actual_weight));
    let action = super::super::decision::action_for_target(
        evaluation.constrained_target_weight,
        Weight::new(Decimal::ZERO)?,
    );
    assert_eq!(action, "BUY");
    let intent_id = crate::contracts::AutomationIntentId::from_seed("synthetic-live-buy-intent");
    let session_id = session_id.clone();
    let observation_for_store = observation.clone();
    let received_at = UtcTimestamp::now();
    let inserted = database
        .call("test_record_synthetic_live_decision", move |store| {
            store.automation_record_decision(
                &session_id,
                &observation_for_store,
                &checkpoint_json,
                &intent_id,
                action,
                &evaluation_json,
                received_at,
            )
        })
        .await?;
    assert!(inserted);
    Ok(evaluation.constrained_target_weight.get())
}

async fn read_session(
    service: &JobService,
    session_id: &AutomationSessionId,
) -> TestResult<AutomationSessionView> {
    let value = service
        .automation_session_query(AutomationSessionQuery::Get {
            session_id: session_id.clone(),
        })
        .await?;
    Ok(serde_json::from_value(value)?)
}

async fn read_ledger(
    service: &JobService,
    session_id: &AutomationSessionId,
) -> TestResult<serde_json::Value> {
    Ok(service
        .automation_session_query(AutomationSessionQuery::Ledger {
            cursor: None,
            session_id: session_id.clone(),
            limit: 20,
        })
        .await?)
}

fn assert_activation_projection(
    session: &AutomationSessionView,
    expected_reference: Option<&crate::contracts::AutomationLiveActivationReferenceView>,
) -> TestResult<serde_json::Value> {
    let account_risk = session
        .account_risk
        .as_ref()
        .ok_or("LIVE session omitted its account risk projection")?;
    let effective_loss: &AutomationEffectiveLossProjection = &account_risk.effective_loss;
    assert_eq!(
        effective_loss.basis,
        AutomationLossReferenceBasis::LiveActivationObserved
    );
    assert_eq!(
        effective_loss.limit_krw,
        Some(QuoteAmount::new(Decimal::from(LIVE_LOSS_LIMIT_KRW))?)
    );
    assert!(effective_loss.used_krw.is_some());
    assert!(!effective_loss.admission_blocked);

    let reference = account_risk
        .activation_reference
        .as_ref()
        .ok_or("LIVE projection omitted its immutable activation reference")?;
    assert_eq!(reference.account_identity, LIVE_ACCOUNT_ID);
    assert_eq!(reference.mode, AutomationSessionMode::Live);
    assert_eq!(
        reference.source,
        AutomationActivationReferenceSource::CurrentLocalObserved
    );
    assert_eq!(
        reference.valuation_state,
        AutomationActivationValuationState::Verified
    );
    assert!(reference.snapshot_sequence > 0);
    assert!(reference.control_sequence > 0);
    assert_eq!(
        reference.reference_equity_krw,
        Some(QuoteAmount::new(Decimal::from(INITIAL_KRW))?)
    );
    assert_eq!(
        reference.balances_digest,
        ContentHash::of_value(&vec![
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: Decimal::from(INITIAL_KRW),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: Decimal::ZERO,
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ])?
    );
    assert_ne!(reference.valuation_digest, ContentHash::of_bytes(b""));
    if let Some(expected) = expected_reference {
        assert_eq!(reference, expected);
    }

    let day_baseline = account_risk
        .day_baseline
        .as_ref()
        .ok_or("LIVE projection omitted the auto-recorded UTC-day baseline")?;
    assert_eq!(
        day_baseline.verification_state,
        crate::contracts::AutomationBaselineVerificationState::Verified
    );
    assert!(day_baseline.sufficient_for_risk_admission);
    assert!(day_baseline.block_reasons.is_empty());
    assert_eq!(
        day_baseline.total_equity_krw,
        Some(QuoteAmount::new(Decimal::from(INITIAL_KRW))?)
    );

    Ok(serde_json::to_value(effective_loss)?)
}

async fn start_live_control(
    database: DatabaseHandle,
    risk_control: std::sync::Arc<backcraft_upbit::upbit::risk::RiskGuardController>,
) -> TestResult<TradingControlService> {
    let control = TradingControlService::production_with_policy(
        database,
        risk_control,
        ExchangeReadMode::LiveRead,
        LiveExecutionPolicy::OperatorEnabled,
    );
    let current = control
        .execute(TradingControlRequest {
            action: TradingControlAction::Status,
            request_id: None,
            expected_sequence: None,
            approval_token: None,
        })
        .await?;
    let started = control
        .execute_with_operator_approval(
            TradingControlRequest {
                action: TradingControlAction::Start,
                request_id: Some("synthetic-live-control-start".into()),
                expected_sequence: Some(current.sequence),
                approval_token: None,
            },
            crate::control_services::OperatorApprovalIssuer::claim()?.approve(),
        )
        .await?;
    assert!(started.live_trading_enabled);
    assert!(!started.order_admission_blocked);
    Ok(control)
}

async fn set_live_order_sending(
    control: &LiveOrderControlService,
    action: LiveOrderControlAction,
    request_id: &str,
) -> TestResult<backcraft_upbit::upbit::live_order_control::LiveOrderControlResponse> {
    let current = control
        .execute(LiveOrderControlRequest {
            action: LiveOrderControlAction::Status,
            request_id: None,
            expected_sequence: None,
            expected_epoch: None,
            confirmation: None,
        })
        .await?;
    let confirmation =
        (action == LiveOrderControlAction::Enable).then(|| "ENABLE_LIVE_ORDER_SENDING".to_owned());
    Ok(control
        .execute(LiveOrderControlRequest {
            action,
            request_id: Some(request_id.to_owned()),
            expected_sequence: Some(current.sequence),
            expected_epoch: Some(current.boot_epoch),
            confirmation,
        })
        .await?)
}

async fn seed_pending_live_intent(
    database: &DatabaseHandle,
    service: &JobService,
) -> TestResult<(AutomationSessionId, crate::contracts::AutomationIntentId)> {
    let close_time = first_post_start_close(UtcTimestamp::now()).1;
    let (session_id, policy, close_time) =
        seed_live_session_with_baseline(database, service, close_time).await?;
    seed_causal_live_buy(database, &policy, &session_id, close_time).await?;

    let pending = database
        .call("test_read_seeded_live_intent", {
            let session_id = session_id.clone();
            move |store| store.automation_pending_intents(&session_id)
        })
        .await?;
    let intent = pending
        .first()
        .ok_or("live intent fixture did not persist a pending decision")?;
    Ok((session_id, intent.intent_id.clone()))
}

async fn seed_live_session_with_baseline(
    database: &DatabaseHandle,
    service: &JobService,
    close_time: UtcTimestamp,
) -> TestResult<(AutomationSessionId, FrozenPolicyRevision, UtcTimestamp)> {
    seed_live_session_with_baseline_for_account(database, service, close_time, LIVE_ACCOUNT_ID)
        .await
}

async fn seed_live_session_with_baseline_for_account(
    database: &DatabaseHandle,
    service: &JobService,
    close_time: UtcTimestamp,
    account_identity: &str,
) -> TestResult<(AutomationSessionId, FrozenPolicyRevision, UtcTimestamp)> {
    let started_at = UtcTimestamp(close_time.0 - chrono::Duration::seconds(30));
    let policy = create_policy(database, started_at).await?;
    let (session_id, _) = start_live_session(
        database,
        &policy,
        started_at,
        LiveStart {
            account: account_identity,
            ..LiveStart::new(live_risk()?)
        },
    )
    .await?;

    service
        .refresh_account(AutomationSessionMode::Live, account_identity)
        .await?;
    let view_after_refresh = read_session(service, &session_id).await?;
    if view_after_refresh
        .account_risk
        .as_ref()
        .and_then(|risk| risk.day_baseline.as_ref())
        .is_none()
    {
        let day = UtcTimestamp::now().0.format("%Y-%m-%d").to_string();
        let midnight = UtcTimestamp::parse_rfc3339(&format!("{day}T00:00:00Z"))?;
        let baseline = AutomationSessionWrite::RecordBaseline {
            request_id: RequestId::new("live-order-switch-pending-baseline")?,
            session_id: session_id.clone(),
            expected_sequence: view_after_refresh.sequence,
            baseline: AutomationAccountDayBaselineInput {
                account_identity: account_identity.into(),
                day_utc: day,
                reference_time_utc: midnight,
                source: AutomationBaselineSource::ExchangeObservedDayStart,
                assets: vec![AutomationBaselineAssetInput {
                    currency: "KRW".into(),
                    free: AssetQuantity::new(Decimal::from(INITIAL_KRW))?,
                    locked: AssetQuantity::new(Decimal::ZERO)?,
                    valuation_basis:
                        crate::contracts::AutomationAssetValuationBasis::QuoteCurrencyParity,
                    mark_price_krw: None,
                }],
                operator_note: None,
            },
        };
        service.automation_session_write(baseline).await?;
    }
    Ok((session_id, policy, close_time))
}

async fn assert_intent_rejected_event(
    service: &JobService,
    session_id: &AutomationSessionId,
    intent_id: &crate::contracts::AutomationIntentId,
    expected_reason: &str,
) -> TestResult<()> {
    let decision = service
        .automation_session_query(AutomationSessionQuery::Decision {
            session_id: session_id.clone(),
            intent_id: intent_id.clone(),
        })
        .await?;
    assert_eq!(decision["decision"]["state"], "REJECTED");

    let events = service
        .automation_session_query(AutomationSessionQuery::Events {
            cursor: None,
            session_id: session_id.clone(),
            limit: 100,
            tail: false,
        })
        .await?;
    let items = events["items"]
        .as_array()
        .ok_or("event page omitted items")?;
    let rejected = items.iter().find(|event| {
        event["kind"] == "INTENT_REJECTED"
            && event["detail"]["intent_id"] == intent_id.as_str()
            && event["detail"]["reason"] == expected_reason
    });
    assert!(
        rejected.is_some(),
        "LIVE intent lacks a durable OFF rejection event"
    );
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one actual service-to-Store-to-projection journey proves deferred gate capture and unchanged financial state"
)]
async fn pending_intent_records_private_readiness_deferral_without_re_evaluation_or_orders()
-> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let (session_id, intent_id) = seed_pending_live_intent(&database, &service).await?;
    let id = session_id.clone();
    let (before, pending) = database
        .call("read_before_deferred_admission", move |store| {
            Ok((
                store.automation_runtime_record_with_policy(
                    &id,
                    UtcTimestamp::now(),
                    LiveExecutionPolicy::OperatorEnabled,
                )?,
                store.automation_pending_intents(&id)?,
            ))
        })
        .await?;
    let intent = pending.first().ok_or("seeded pending intent missing")?;
    assert_eq!(intent.intent_id, intent_id);
    let evaluation = intent.evaluation_json.clone();
    let fence = service
        .inner
        .automation_live_venue
        .private_readiness_fence();
    fence.invalidate_for_recovery(fence.generation())?;
    service.admit_pending_intent(&before, intent).await?;
    service.admit_pending_intent(&before, intent).await?;
    let id = session_id.clone();
    let (after, still_pending, events) = database
        .call("read_after_deferred_admission", move |store| {
            Ok((
                store.automation_runtime_record_with_policy(
                    &id,
                    UtcTimestamp::now(),
                    LiveExecutionPolicy::OperatorEnabled,
                )?,
                store.automation_pending_intents(&id)?,
                store.automation_query(
                    AutomationSessionQuery::Events {
                        cursor: None,
                        session_id: id,
                        limit: 100,
                        tail: false,
                    },
                    UtcTimestamp::now(),
                )?,
            ))
        })
        .await?;
    assert_eq!(before.checkpoint_json, after.checkpoint_json);
    assert_eq!(before.view.sequence, after.view.sequence);
    assert_eq!(still_pending.len(), 1);
    assert_eq!(still_pending[0].evaluation_json, evaluation);
    let deferred: Vec<_> = events["items"]
        .as_array()
        .ok_or("event page missing")?
        .iter()
        .filter(|event| event["kind"] == "DECISION_DEFERRED")
        .collect();
    assert_eq!(deferred.len(), 1);
    assert_eq!(deferred[0]["detail"]["intent_id"], intent_id.as_str());
    assert_eq!(
        deferred[0]["detail"]["admission_deferral"]["phase"],
        "BEFORE_ADMISSION"
    );
    assert_eq!(
        deferred[0]["detail"]["admission_deferral"]["reason"],
        "PRIVATE_ACCOUNT_RECOVERY_REQUIRED"
    );
    let selected_session = session_id.clone();
    let selected_intent = intent_id.clone();
    let projected = database
        .call("read_stored_admission_deferral_projection", move |store| {
            store.automation_review_detail(&selected_session, &selected_intent)
        })
        .await?
        .recorded_decision
        .ok_or("stored decision projection missing")?;
    assert!(projected.reasons.iter().any(|reason| reason.stage
        == crate::contracts::RecordedDecisionStage::Admission
        && reason.code == "PRIVATE_ACCOUNT_RECOVERY_REQUIRED"));
    assert_eq!(
        projected.execution_state,
        crate::contracts::RecordedExecutionState::NotCaptured
    );
    assert_eq!(
        projected.strategy_action,
        crate::contracts::RecordedDecisionAction::Buy
    );
    assert_eq!(
        projected.actual_weight_at_decision,
        Some(Weight::new(Decimal::ZERO)?)
    );
    assert_eq!(
        projected.condition_trace_capture,
        crate::contracts::SavedFactCaptureStatus::Captured
    );
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(ledger["orders"].as_array().map(Vec::len), Some(0));
    assert_eq!(ledger["fills"].as_array().map(Vec::len), Some(0));
    assert_eq!(venue_state_counts(&venue_state), (0, 0));
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn private_account_not_ready_releases_claimed_live_order_without_venue_effect() -> TestResult
{
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let (_, send_gate_control) = LiveOrderSendGate::new_disabled();
    let send_gate_control = std::sync::Arc::new(send_gate_control);
    let send_control = LiveOrderControlService::new(
        database.clone(),
        LiveExecutionPolicy::OperatorEnabled,
        Some(std::sync::Arc::clone(&send_gate_control)),
        ExchangeReadMode::Mock,
    );
    assert!(
        set_live_order_sending(
            &send_control,
            LiveOrderControlAction::Enable,
            "enable-private-not-ready-test"
        )
        .await?
        .live_trading_enabled
    );
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .private_not_ready = true;
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;

    let close_time = first_post_start_close(UtcTimestamp::now()).1;
    let (session_id, policy, _) =
        seed_live_session_with_baseline(&database, &service, close_time).await?;
    seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
    seed_fresh_book(&service)?;

    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;

    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(ledger["orders"].as_array().map(Vec::len), Some(1));
    assert_eq!(ledger["orders"][0]["state"], "REJECTED");
    assert_eq!(ledger["fills"].as_array().map(Vec::len), Some(0));
    let intent_id: crate::contracts::AutomationIntentId =
        serde_json::from_value(ledger["orders"][0]["intent_id"].clone())?;
    assert_intent_rejected_event(
        &service,
        &session_id,
        &intent_id,
        "PRIVATE_ACCOUNT_RECOVERY_REQUIRED",
    )
    .await?;
    let projection = service
        .automation_session_query(AutomationSessionQuery::Get {
            session_id: session_id.clone(),
        })
        .await?;
    assert_eq!(projection["account_risk"]["risk"]["open_order_count"], 0);
    let quote_reserved: QuoteAmount = serde_json::from_value(
        projection["account_risk"]["balance"]["quote_local_reserved"].clone(),
    )?;
    assert_eq!(quote_reserved.get(), Decimal::ZERO);
    let state = venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(state.private_not_ready_count, 1);
    assert_eq!(state.submit_count, 0);
    assert_eq!(state.lookup_count, 0);
    assert!(state.order.is_none());
    drop(state);

    drop(service);
    drop(send_control);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// A pause keeps the hard stop only: a strategy BUY left PENDING when the
/// session was paused is rejected, never reserved or sent, so it cannot hold
/// off the stop.
#[tokio::test]
async fn a_paused_session_never_places_a_strategy_order() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    let (_, send_gate_control) = LiveOrderSendGate::new_disabled();
    let send_control = LiveOrderControlService::new(
        database.clone(),
        LiveExecutionPolicy::OperatorEnabled,
        Some(Arc::new(send_gate_control)),
        ExchangeReadMode::Mock,
    );
    set_live_order_sending(&send_control, LiveOrderControlAction::Enable, "paused-buy").await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let close_time = first_post_start_close(UtcTimestamp::now()).1;
    let (session_id, policy, _) =
        seed_live_session_with_baseline(&database, &service, close_time).await?;
    seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
    seed_fresh_book(&service)?;
    let current = read_session(&service, &session_id).await?;
    service
        .automation_session_write(AutomationSessionWrite::Pause {
            request_id: RequestId::new("paused-buy-pause")?,
            session_id: session_id.clone(),
            expected_sequence: current.sequence,
        })
        .await?;

    let _ = service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await;

    assert_eq!(venue_state_counts(&venue_state), (0, 0));
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(ledger["orders"].as_array().map(Vec::len), Some(0));
    assert_intent_rejected_event(
        &service,
        &session_id,
        &crate::contracts::AutomationIntentId::from_seed("synthetic-live-buy-intent"),
        "SESSION_PAUSED_BEFORE_ADMISSION",
    )
    .await?;
    drop(service);
    drop(send_control);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn private_readback_rejection_closes_only_the_denied_generation() -> TestResult {
    use crate::contracts::{LabError, RealtimeFeedFailureCode};
    use axum::http::{StatusCode, Uri};
    use backcraft_upbit::upbit::realtime::{PrivateAssetObservation, PrivateRealtimeState};

    for (path, status, asset_event) in [
        ("/v1/orders/closed", StatusCode::UNAUTHORIZED, false),
        ("/v1/accounts", StatusCode::FORBIDDEN, false),
        ("/v1/accounts", StatusCode::UNAUTHORIZED, true),
        ("/v1/orders/closed", StatusCode::SERVICE_UNAVAILABLE, false),
    ] {
        let root = TestRoot::new()?;
        let owner = DatabaseOwner::open(root.0.clone())?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let client = UpbitPrivateClient::loopback_fixture(
            &format!("http://{}", listener.local_addr()?),
            LiveExecutionPolicy::Disabled,
        )?;
        let fence = client.private_readiness_fence();
        let generation = if asset_event {
            fence.generation()
        } else {
            fence.invalidate_for_recovery(fence.generation())?
        };
        let service = live_service_with_private_client(
            owner.handle(),
            root.0.clone(),
            Arc::new(Mutex::new(SyntheticVenueState::new())),
            RiskGuard::new().0,
            client,
        )?;
        let denied = r#"{"error":{"name":"out_of_scope","message":"private-marker"}}"#;
        let app = axum::Router::new().fallback(move |uri: Uri| async move {
            if uri.path() == path {
                (status, denied)
            } else {
                (StatusCode::OK, "[]")
            }
        });
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await
        });
        let result = if asset_event {
            let now = UtcTimestamp::now();
            service
                .consume_private_stream_event(&PrivateAccountEvent::AssetObserved(
                    PrivateAssetObservation {
                        generation,
                        stream_sequence: 1,
                        asset_uuid: "test-asset-change".into(),
                        event_payload_hash: "test-asset-hash".into(),
                        assets: Vec::new(),
                        provider_asset_at_utc: now,
                        provider_at_utc: now,
                        received_at_utc: now,
                    },
                ))
                .await
                .map(|_| ())
        } else {
            service
                .complete_private_stream_bootstrap(generation, true, true, false)
                .await
        };
        let _ = stop.send(());
        server.await??;
        let error = result.unwrap_err();
        assert!(!error.to_string().contains("private-marker"));
        let health = fence.snapshot();
        assert_eq!(health.generation, generation);
        if status == StatusCode::SERVICE_UNAVAILABLE {
            assert!(matches!(error, LabError::NetworkUnavailable(_)));
            assert_eq!(health.state, PrivateRealtimeState::Recovering);
            assert!(fence.invalidate_for_recovery(generation).is_ok());
        } else {
            assert!(matches!(error, LabError::BlockedEvidence(_)));
            assert_eq!(
                health.authentication_failure_code(),
                Some(RealtimeFeedFailureCode::AuthenticationScope)
            );
            assert!(!fence.is_ready());
            let replacement = fence.prepare_manual_restart()?;
            let stale = VenueClientError::Api {
                status: 401,
                body: denied.into(),
            };
            let _ = service.private_readback_error(generation, stale);
            assert_eq!(fence.generation(), replacement);
            assert_eq!(fence.snapshot().state, PrivateRealtimeState::Connecting);
        }
        drop(service);
        owner.shutdown()?;
    }
    Ok(())
}

#[tokio::test]
async fn duplicate_private_trade_is_durably_deduplicated_without_creating_manual_intent()
-> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        RiskGuard::new().0,
        None,
    )?;
    let generation = service
        .inner
        .automation_live_venue
        .private_readiness_fence()
        .generation();
    let provider_at = UtcTimestamp::parse_rfc3339("2026-10-17T01:02:03Z")?;
    let received_at = UtcTimestamp::now();
    let order = PrivateOrderObservation {
        generation,
        stream_sequence: 1,
        identity: PrivateOrderEventIdentity::Trade {
            trade_uuid: "manual-provider-trade-duplicate-test".into(),
        },
        order_uuid: "manual-provider-order-duplicate-test".into(),
        client_identifier: Some("provider/manual order id".into()),
        market: MarketId::parse_upbit(MARKET)?,
        side: PrivateOrderSide::Bid,
        order_type: "limit".into(),
        state: PrivateOrderState::Trade,
        price: Some(Decimal::from(10_000)),
        average_price: Some(Decimal::from(10_000)),
        volume: Some(Decimal::ONE),
        remaining_volume: Some(Decimal::ZERO),
        executed_volume: Some(Decimal::ONE),
        trades_count: Some(1),
        reserved_fee: Some(Decimal::ZERO),
        remaining_fee: Some(Decimal::ZERO),
        paid_fee: Some(Decimal::ZERO),
        locked: Some(Decimal::ZERO),
        executed_funds: Some(Decimal::from(10_000)),
        trade_fee: Some(Decimal::ZERO),
        is_maker: Some(false),
        smp_type: None,
        prevented_volume: None,
        prevented_locked: None,
        provider_order_at_utc: provider_at,
        provider_trade_at_utc: Some(provider_at),
        provider_at_utc: provider_at,
        received_at_utc: received_at,
    };
    service
        .consume_private_stream_event(&PrivateAccountEvent::OrderObserved(Box::new(order.clone())))
        .await?;
    let duplicate = PrivateAccountEvent::OrderObserved(Box::new(PrivateOrderObservation {
        stream_sequence: 2,
        received_at_utc: UtcTimestamp(received_at.0 + chrono::Duration::seconds(1)),
        ..order
    }));
    service.consume_private_stream_event(&duplicate).await?;

    let account_identity = service.inner.automation_live_venue.account_identity();
    let observations = database
        .call("test_duplicate_private_trade_journal", {
            let account_identity = account_identity.clone();
            move |store| store.private_stream_observations(&account_identity, 0, 100)
        })
        .await?;
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0].sequence, 1);
    assert_eq!(
        observations[0]
            .observation
            .transport
            .as_ref()
            .map(|transport| transport.message_sequence),
        Some(1),
        "duplicate provider trade keeps its first transport receipt"
    );
    let automation_orders = database
        .call("test_manual_private_trade_no_owned_intent", move |store| {
            store.automation_account_order_readback_targets(&account_identity)
        })
        .await?;
    assert!(
        automation_orders.is_empty(),
        "manual orders do not create intents"
    );
    let venue_state = venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(venue_state.submit_count, 0);
    assert_eq!(venue_state.lookup_count, 0);
    assert!(venue_state.order.is_none());
    drop(venue_state);

    drop(service);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// Owner decision 2026-12-22: an order released because the venue denied it
/// can still turn up.
#[tokio::test]
async fn a_released_order_that_turns_up_filled_is_booked_once() -> TestResult {
    Box::pin(a_closed_order_that_turns_up_is_booked_once(false)).await
}

#[tokio::test]
async fn a_venue_refused_order_that_turns_up_filled_is_booked_once() -> TestResult {
    Box::pin(a_closed_order_that_turns_up_is_booked_once(true)).await
}

/// The order was closed without a venue order: refused by the venue
/// (`refused`), or released after it was not found. The private event books its
/// fill once, the private lane stays ready and the session keeps running on
/// the account it then reads.
#[expect(
    clippy::too_many_lines,
    reason = "one journey from a closed order to both of its late trades"
)]
async fn a_closed_order_that_turns_up_is_booked_once(refused: bool) -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    // The venue's REST answers: the order as last set here, and its account.
    let order_body = Arc::new(Mutex::new(String::new()));
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let client = UpbitPrivateClient::loopback_fixture(
        &format!("http://{}", listener.local_addr()?),
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let app = axum::Router::new().fallback({
        let order_body = Arc::clone(&order_body);
        let venue_state = Arc::clone(&venue_state);
        move |uri: axum::http::Uri| {
            let body = if uri.path() == "/v1/accounts" {
                serde_json::to_string(
                    &synthetic_balances(
                        &venue_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner),
                    )
                    .into_iter()
                    .map(UpbitAccountBalance::from)
                    .collect::<Vec<_>>(),
                )
                .unwrap_or_default()
            } else {
                order_body
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            };
            async move { ([("Remaining-Req", "group=default; min=1800; sec=59")], body) }
        }
    });
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
    });
    let account = client.account_identity();
    let fence = client.private_readiness_fence();
    let service = live_service_with_private_client(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        client,
    )?;
    {
        let mut venue = venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        venue.hide_order_readbacks = true;
        venue.refuses_recorded_buy = refused;
    }
    let (session_id, policy, close_time) = seed_live_session_with_baseline_for_account(
        &database,
        &service,
        first_post_start_close(UtcTimestamp::now()).1,
        &account,
    )
    .await?;
    seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
    seed_fresh_book(&service)?;
    // Send, then a first miss; the second miss comes after the wait.
    for _ in 0..2 {
        past_the_recorded_second().await;
        service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
    }
    backdate_events(&database, "NEEDS_RECONCILIATION", Some(NOT_FOUND)).await?;
    for _ in 0..2 {
        past_the_recorded_second().await;
        service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
    }
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(
        ledger["orders"][0]["state"],
        if refused { "REJECTED" } else { "CANCELLED" },
        "{ledger}"
    );
    assert_eq!(
        last_reservation_state(&database, &session_id).await?,
        "RELEASED"
    );
    let released = read_session(&service, &session_id).await?;
    assert_eq!(released.state, AutomationSessionState::Running);
    assert_eq!(released.recovery_reason, None);

    // The order turns up: half filled, then done, each event delivered twice.
    past_the_recorded_second().await;
    let generation = fence.generation();
    for (sequence, trade, partial, state, reservation) in [
        (1, "1", true, "PARTIALLY_FILLED", "ACTIVE"),
        (2, "2", false, "FILLED", "RELEASED"),
    ] {
        let observation = {
            let mut venue = venue_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let order = venue.order.take().ok_or("the venue holds the order")?;
            apply_synthetic_fill(&mut venue, &order);
            let detail = synthetic_order_detail(&order, partial);
            *order_body
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                serde_json::to_string(&detail)?;
            let half = order.volume / Decimal::from(2);
            let now = UtcTimestamp::now();
            let observation = PrivateOrderObservation {
                generation,
                stream_sequence: sequence,
                identity: PrivateOrderEventIdentity::Trade {
                    trade_uuid: format!("synthetic-live-trade-{trade}"),
                },
                order_uuid: detail.uuid,
                client_identifier: Some(order.identifier.clone()),
                market: MarketId::parse_upbit(MARKET)?,
                side: PrivateOrderSide::Bid,
                order_type: "price".into(),
                state: PrivateOrderState::Trade,
                price: Some(order.mark),
                average_price: Some(order.mark),
                volume: Some(half),
                remaining_volume: None,
                executed_volume: detail.executed_volume,
                trades_count: detail.trades_count,
                reserved_fee: detail.reserved_fee,
                remaining_fee: detail.remaining_fee,
                paid_fee: detail.paid_fee,
                locked: detail.locked,
                executed_funds: Some(order.funds / Decimal::from(2)),
                trade_fee: Some(order.fee / Decimal::from(2)),
                is_maker: Some(false),
                smp_type: None,
                prevented_volume: None,
                prevented_locked: None,
                provider_order_at_utc: order.created_at,
                provider_trade_at_utc: Some(order.created_at),
                provider_at_utc: now,
                received_at_utc: now,
            };
            venue.order = Some(order);
            observation
        };
        let repeated = PrivateOrderObservation {
            stream_sequence: sequence + 10,
            ..observation.clone()
        };
        for event in [observation, repeated] {
            service
                .consume_private_stream_event(&PrivateAccountEvent::OrderObserved(Box::new(event)))
                .await?;
            let ledger = read_ledger(&service, &session_id).await?;
            assert_eq!(ledger["orders"][0]["state"], state, "{ledger}");
            assert_eq!(
                last_reservation_state(&database, &session_id).await?,
                reservation
            );
        }
        past_the_recorded_second().await;
    }
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(
        ledger["fills"].as_array().map(Vec::len),
        Some(2),
        "{ledger}"
    );
    assert!(fence.is_ready(), "the private lane stays open");
    assert_eq!(fence.generation(), generation);
    // The account now holds the coins the ledger books: no external flow.
    service
        .refresh_account(AutomationSessionMode::Live, &account)
        .await?;
    let session = read_session(&service, &session_id).await?;
    assert_eq!(session.state, AutomationSessionState::Running);
    assert_eq!(session.recovery_reason, None);
    assert_eq!(session.unresolved_order_count, 0);

    let _ = stop.send(());
    server.await??;
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[expect(
    clippy::too_many_lines,
    reason = "one loopback private owner journey proves baseline, buffered trade, exact pending readback, bounded history marker, readiness, and idempotent fill"
)]
async fn private_bootstrap_exact_reads_pending_orders_and_marks_only_bounded_coverage() -> TestResult
{
    use axum::http::{StatusCode, Uri};
    use futures_util::{SinkExt, StreamExt};
    use std::sync::atomic::AtomicUsize;
    use tokio::net::TcpListener;
    use tokio::sync::{Notify, oneshot};
    use tokio_tungstenite::tungstenite::Message;
    use tokio_util::sync::CancellationToken;

    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let (_, send_gate_control) = LiveOrderSendGate::new_disabled();
    let send_gate_control = std::sync::Arc::new(send_gate_control);
    let send_control = LiveOrderControlService::new(
        database.clone(),
        LiveExecutionPolicy::OperatorEnabled,
        Some(std::sync::Arc::clone(&send_gate_control)),
        ExchangeReadMode::Mock,
    );
    assert!(
        set_live_order_sending(
            &send_control,
            LiveOrderControlAction::Enable,
            "enable-private-bootstrap-test"
        )
        .await?
        .live_trading_enabled
    );

    let order_body = Arc::new(Mutex::new(Vec::<u8>::new()));
    let open_orders_body = Arc::new(Mutex::new(Vec::<u8>::new()));
    let closed_orders_body = Arc::new(Mutex::new(b"[]".to_vec()));
    let baseline_account_body = Arc::new(Mutex::new(Vec::<u8>::new()));
    let account_body = Arc::new(Mutex::new(Vec::<u8>::new()));
    let frame_body = Arc::new(Mutex::new(Vec::<u8>::new()));
    let open_reads = Arc::new(AtomicUsize::new(0));
    let exact_order_reads = Arc::new(AtomicUsize::new(0));
    let closed_history_reads = Arc::new(AtomicUsize::new(0));
    let account_reads = Arc::new(AtomicUsize::new(0));
    let frame_sent = Arc::new(AtomicBool::new(false));
    let frame_sent_notify = Arc::new(Notify::new());
    let rest_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let rest_address = rest_listener.local_addr()?;
    let rest_app = axum::Router::new().fallback({
        let order_body = Arc::clone(&order_body);
        let open_orders_body = Arc::clone(&open_orders_body);
        let closed_orders_body = Arc::clone(&closed_orders_body);
        let baseline_account_body = Arc::clone(&baseline_account_body);
        let account_body = Arc::clone(&account_body);
        let open_reads = Arc::clone(&open_reads);
        let exact_order_reads = Arc::clone(&exact_order_reads);
        let closed_history_reads = Arc::clone(&closed_history_reads);
        let account_reads = Arc::clone(&account_reads);
        let frame_sent = Arc::clone(&frame_sent);
        let frame_sent_notify = Arc::clone(&frame_sent_notify);
        move |uri: Uri| {
            let order_body = Arc::clone(&order_body);
            let open_orders_body = Arc::clone(&open_orders_body);
            let closed_orders_body = Arc::clone(&closed_orders_body);
            let baseline_account_body = Arc::clone(&baseline_account_body);
            let account_body = Arc::clone(&account_body);
            let open_reads = Arc::clone(&open_reads);
            let exact_order_reads = Arc::clone(&exact_order_reads);
            let closed_history_reads = Arc::clone(&closed_history_reads);
            let account_reads = Arc::clone(&account_reads);
            let frame_sent = Arc::clone(&frame_sent);
            let frame_sent_notify = Arc::clone(&frame_sent_notify);
            let path = uri.path().to_owned();
            async move {
                let body = match path.as_str() {
                    "/v1/accounts" => {
                        let read_index = account_reads.fetch_add(1, Ordering::SeqCst);
                        if !frame_sent.load(Ordering::Acquire) {
                            frame_sent_notify.notified().await;
                        }
                        if read_index == 0 {
                            baseline_account_body
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clone()
                        } else {
                            account_body
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .clone()
                        }
                    }
                    "/v1/orders/open" => {
                        open_reads.fetch_add(1, Ordering::SeqCst);
                        open_orders_body
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone()
                    }
                    "/v1/order" => {
                        exact_order_reads.fetch_add(1, Ordering::SeqCst);
                        order_body
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone()
                    }
                    "/v1/orders/closed" => {
                        closed_history_reads.fetch_add(1, Ordering::SeqCst);
                        closed_orders_body
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone()
                    }
                    _ => br#"{"error":{"name":"order_not_found"}}"#.to_vec(),
                };
                (
                    StatusCode::OK,
                    [("Remaining-Req", "group=default; min=1800; sec=59")],
                    body,
                )
            }
        }
    });
    let (rest_stop, rest_stopped) = oneshot::channel();
    let rest_server = tokio::spawn(async move {
        axum::serve(rest_listener, rest_app)
            .with_graceful_shutdown(async {
                let _ = rest_stopped.await;
            })
            .await
    });

    let ws_listener = TcpListener::bind("127.0.0.1:0").await?;
    let ws_address = ws_listener.local_addr()?;
    let ws_endpoint = format!("ws://{ws_address}/websocket/v1/private");
    let (subscription_tx, subscription_rx) = oneshot::channel();
    let (ws_closed_tx, ws_closed_rx) = oneshot::channel();
    let ws_frame_buffer = Arc::clone(&frame_body);
    let ws_frame_sent = Arc::clone(&frame_sent);
    let cancellation = CancellationToken::new();
    let ws_cancellation = cancellation.clone();
    let ws_server = tokio::spawn(async move {
        let mut subscription_tx = Some(subscription_tx);
        let mut ws_closed_tx = Some(ws_closed_tx);
        for _ in 0..8 {
            let (stream, _) =
                tokio::time::timeout(std::time::Duration::from_secs(10), ws_listener.accept())
                    .await??;
            let mut socket = tokio_tungstenite::accept_async(stream)
                .await
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            let subscription =
                match tokio::time::timeout(std::time::Duration::from_secs(5), socket.next()).await?
                {
                    Some(Ok(Message::Text(text))) => text.to_string(),
                    _ => {
                        return Err(std::io::Error::other(
                            "private subscription request missing",
                        ));
                    }
                };
            if let Some(sender) = subscription_tx.take() {
                let _sent = sender.send(subscription);
            }
            let frame = ws_frame_buffer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            socket
                .send(Message::Text(
                    String::from_utf8(frame)
                        .map_err(|error| std::io::Error::other(error.to_string()))?
                        .into(),
                ))
                .await
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            ws_frame_sent.store(true, Ordering::Release);
            frame_sent_notify.notify_one();
            loop {
                match socket.next().await {
                    Some(Ok(Message::Ping(payload))) => {
                        socket
                            .send(Message::Pong(payload))
                            .await
                            .map_err(|error| std::io::Error::other(error.to_string()))?;
                    }
                    Some(Ok(Message::Close(_frame))) => {
                        socket
                            .flush()
                            .await
                            .map_err(|error| std::io::Error::other(error.to_string()))?;
                        if ws_cancellation.is_cancelled() {
                            if let Some(sender) = ws_closed_tx.take() {
                                let _sent = sender.send(());
                            }
                            return Ok::<(), std::io::Error>(());
                        }
                        break;
                    }
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return Err(std::io::Error::other(error.to_string())),
                    None => break,
                }
            }
        }
        Err(std::io::Error::other(
            "private WebSocket fixture reconnect bound exhausted",
        ))
    });

    let private_client = UpbitPrivateClient::loopback_fixture(
        &format!("http://{rest_address}"),
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let account_identity = private_client.account_identity();
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .hide_order_readbacks = true;
    let service = live_service_with_private_client(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        private_client.clone(),
    )?;
    let close_time = first_post_start_close(UtcTimestamp::now()).1;
    let (session_id, policy, close_time) = seed_live_session_with_baseline_for_account(
        &database,
        &service,
        close_time,
        &account_identity,
    )
    .await?;
    seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
    seed_fresh_book(&service)?;
    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    let pending_ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(pending_ledger["orders"][0]["state"], "SUBMITTED_UNKNOWN");
    let (
        order_detail_body,
        open_orders_body_bytes,
        baseline_account_body_bytes,
        account_body_bytes,
        ws_frame_body,
    ) = {
        let state = venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let order = state
            .order
            .as_ref()
            .ok_or("synthetic order was not prepared")?;
        let detail = synthetic_order_detail(order, true);
        let detail_json = serde_json::to_vec(&detail)?;
        let open_orders_json = serde_json::to_vec(&vec![detail])?;
        let partial_volume = order.volume / Decimal::from(2);
        let partial_funds = order.funds / Decimal::from(2);
        let partial_fee = order.fee / Decimal::from(2);
        let balances = vec![
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: Decimal::from(INITIAL_KRW) - order.budget - order.fee,
                locked: order.budget - partial_funds + order.fee - partial_fee,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: partial_volume,
                locked: Decimal::ZERO,
                avg_buy_price: order.mark,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ];
        let post_order_balances = serde_json::to_vec(&balances)?;
        let frame_timestamp = UtcTimestamp::now();
        let frame = serde_json::json!({
            "type": "myOrder",
            "code": order.market,
            "uuid": "synthetic-live-order-1",
            "ask_bid": "BID",
            "order_type": "price",
            "state": "trade",
            "trade_uuid": "synthetic-live-trade-1",
            "identifier": order.identifier,
            "price": order.mark.to_string(),
            "avg_price": order.mark.to_string(),
            "volume": order.volume.to_string(),
            "remaining_volume": "0.5",
            "executed_volume": partial_volume.to_string(),
            "trades_count": 1,
            "reserved_fee": order.fee.to_string(),
            "remaining_fee": (order.fee - partial_fee).to_string(),
            "paid_fee": partial_fee.to_string(),
            "locked": (order.budget - partial_funds + order.fee - partial_fee).to_string(),
            "executed_funds": partial_funds.to_string(),
            "trade_fee": partial_fee.to_string(),
            "is_maker": true,
            "smp_type": null,
            "prevented_volume": "0",
            "prevented_locked": "0",
            "order_timestamp": order.created_at.0.timestamp_millis(),
            "trade_timestamp": frame_timestamp.0.timestamp_millis(),
            "timestamp": frame_timestamp.0.timestamp_millis(),
            "stream_type": "REALTIME",
        });
        (
            detail_json,
            open_orders_json,
            post_order_balances.clone(),
            post_order_balances,
            serde_json::to_vec(&frame)?,
        )
    };
    // Upbit's history list names the order and its trade count, never the trades.
    let mut listed: serde_json::Value = serde_json::from_slice(&order_detail_body)?;
    listed["trades"] = serde_json::json!([]);
    *closed_orders_body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = serde_json::to_vec(&vec![listed])?;
    *order_body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = order_detail_body;
    *open_orders_body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = open_orders_body_bytes;
    *baseline_account_body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = baseline_account_body_bytes;
    *account_body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = account_body_bytes;
    *frame_body
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = ws_frame_body;

    let (producer, consumer) =
        private_account_realtime_channels(&private_client).expect("first private channels");
    let private_task = tokio::spawn(run_private_account_stream_for_test(
        private_client.clone(),
        cancellation.clone(),
        producer,
        ws_endpoint,
        SessionTiming::test(),
    ));
    let coordinator_service = service.clone();
    let coordinator =
        tokio::spawn(async move { coordinator_service.coordinate(Some(consumer)).await });
    let _subscription = tokio::time::timeout(std::time::Duration::from_secs(10), subscription_rx)
        .await
        .map_err(|error| {
            std::io::Error::other(format!("private WS subscription timed out: {error}"))
        })??;
    let readiness = tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if private_client
                .private_readiness_fence()
                .snapshot()
                .ready_for_decisions
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await;
    if let Err(error) = readiness {
        let health = private_client.private_readiness_fence().snapshot();
        service.inner.stop.cancel();
        cancellation.cancel();
        let coordinator_result = coordinator.await;
        let private_result = private_task.await;
        let websocket_result = ws_server.await;
        let _sent = rest_stop.send(());
        let _rest_result = rest_server.await;
        return Err(std::io::Error::other(format!(
            "private bootstrap readiness timed out: {error}; health={health:?}; frame_sent={}; account_reads={}, open_reads={}, exact_reads={}, closed_reads={}; task={private_result:?}; websocket={websocket_result:?}; coordinator={coordinator_result:?}",
            frame_sent.load(Ordering::Acquire),
            account_reads.load(Ordering::SeqCst),
            open_reads.load(Ordering::SeqCst),
            exact_order_reads.load(Ordering::SeqCst),
            closed_history_reads.load(Ordering::SeqCst),
        ))
        .into());
    }

    assert!(service.realtime_status().private.ready_for_decisions);
    assert_eq!(exact_order_reads.load(Ordering::SeqCst), 4);
    assert_eq!(open_reads.load(Ordering::SeqCst), 1);
    assert_eq!(closed_history_reads.load(Ordering::SeqCst), 1);
    assert!(account_reads.load(Ordering::SeqCst) >= 2);
    let observations = database
        .call("test_private_bootstrap_journal", {
            let account_identity = account_identity.clone();
            move |store| store.private_stream_observations(&account_identity, 0, 100)
        })
        .await?;
    let baseline_position = observations
        .iter()
        .position(|record| {
            record.observation.kind == crate::contracts::PrivateStreamObservationKind::Baseline
        })
        .ok_or("private baseline journal record missing")?;
    let stream_order_position = observations
        .iter()
        .position(|record| {
            record.observation.kind == crate::contracts::PrivateStreamObservationKind::OrderObserved
        })
        .ok_or("buffered private order journal record missing")?;
    let stream_order = &observations[stream_order_position].observation;
    assert_eq!(stream_order.event_key, "trade:synthetic-live-trade-1");
    assert_eq!(
        stream_order
            .transport
            .as_ref()
            .map(|transport| transport.message_sequence),
        Some(1),
        "the private REST readback is preceded by the buffered WebSocket trade"
    );
    let baseline_balances = observations[baseline_position].observation.payload["balances"]
        .as_array()
        .ok_or("private baseline journal omitted balances")?;
    let btc_balance = baseline_balances
        .iter()
        .find(|balance| balance["currency"] == "BTC")
        .and_then(|balance| balance["balance"].as_str())
        .ok_or("post-fill baseline omitted the BTC balance")?;
    assert_eq!(Decimal::from_str_exact(btc_balance)?, Decimal::new(5, 1));
    let reconciliation = observations
        .iter()
        .find(|record| {
            record.observation.kind
                == crate::contracts::PrivateStreamObservationKind::RestReconciled
        })
        .ok_or("bounded closed-order coverage marker missing")?;
    let complete_position = observations
        .iter()
        .position(|record| {
            record.observation.kind
                == crate::contracts::PrivateStreamObservationKind::BootstrapComplete
        })
        .ok_or("private bootstrap completion marker missing")?;
    assert!(baseline_position < stream_order_position);
    assert!(stream_order_position < complete_position);
    assert!(
        observations
            .iter()
            .position(|record| record.observation.kind
                == crate::contracts::PrivateStreamObservationKind::RestReconciled)
            .is_some_and(|position| position < complete_position)
    );
    assert_eq!(reconciliation.observation.payload["window_complete"], true);
    assert_eq!(
        reconciliation.observation.payload["full_history_complete"],
        false
    );
    assert_eq!(
        reconciliation.observation.payload["coverage_kind"],
        "CLOSED_ORDER_CREATED_TIME_RANGE"
    );
    assert_eq!(
        reconciliation.observation.payload["time_basis"],
        "PROVIDER_ORDER_CREATED_AT"
    );
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(ledger["fills"].as_array().map(Vec::len), Some(1));

    cancellation.cancel();
    private_task.await??;
    service.inner.stop.cancel();
    coordinator.await??;
    tokio::time::timeout(std::time::Duration::from_secs(2), ws_closed_rx).await??;
    ws_server.await??;
    let _sent = rest_stop.send(());
    rest_server.await??;
    drop(service);
    drop(send_control);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "one financial journey binds approval, lost reply, partial fills, immutable risk reference and lifecycle receipts"
)]
async fn run_initial_live_journey(
    owner: &DatabaseOwner,
    root: PathBuf,
    venue_state: Arc<Mutex<SyntheticVenueState>>,
) -> TestResult<(
    AutomationSessionId,
    crate::contracts::AutomationLiveActivationReferenceView,
    serde_json::Value,
)> {
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let service = live_service(
        database.clone(),
        root,
        venue_state.clone(),
        risk_guard,
        None,
    )?;

    let close_time = first_post_start_close(UtcTimestamp::now()).1;
    let started_at = UtcTimestamp(close_time.0 - chrono::Duration::seconds(30));
    let policy = create_policy(&database, started_at).await?;
    let (session_id, start_write) =
        start_live_session(&database, &policy, started_at, LiveStart::new(live_risk()?)).await?;
    let start_replay = service
        .automation_session_write(start_write.clone())
        .await?;
    assert_eq!(
        start_replay.receipt.outcome,
        AutomationCommandOutcome::Replayed
    );
    assert_eq!(start_replay.session.session_id, session_id);

    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let view_after_anchor = read_session(&service, &session_id).await?;
    let anchor = view_after_anchor
        .account_risk
        .as_ref()
        .and_then(|account| account.activation_reference.clone())
        .ok_or("LIVE activation refresh did not persist its account reference")?;
    assert_eq!(
        anchor.valuation_state,
        AutomationActivationValuationState::Verified
    );

    let day = UtcTimestamp::now().0.format("%Y-%m-%d").to_string();
    let midnight = UtcTimestamp::parse_rfc3339(&format!("{day}T00:00:00Z"))?;
    let today_baseline = view_after_anchor
        .account_risk
        .as_ref()
        .and_then(|account| account.day_baseline.as_ref())
        .ok_or("LIVE refresh did not auto-capture today's UTC day baseline")?;
    assert_eq!(today_baseline.day_utc, day);
    assert_eq!(
        today_baseline.verification_state,
        crate::contracts::AutomationBaselineVerificationState::Verified
    );

    let duplicate_baseline = AutomationSessionWrite::RecordBaseline {
        request_id: RequestId::new("synthetic-live-provider-asof-baseline")?,
        session_id: session_id.clone(),
        expected_sequence: view_after_anchor.sequence,
        baseline: AutomationAccountDayBaselineInput {
            account_identity: LIVE_ACCOUNT_ID.into(),
            day_utc: day,
            reference_time_utc: midnight,
            source: AutomationBaselineSource::ExchangeObservedDayStart,
            assets: vec![AutomationBaselineAssetInput {
                currency: "KRW".into(),
                free: AssetQuantity::new(Decimal::from(INITIAL_KRW))?,
                locked: AssetQuantity::new(Decimal::ZERO)?,
                valuation_basis:
                    crate::contracts::AutomationAssetValuationBasis::QuoteCurrencyParity,
                mark_price_krw: None,
            }],
            operator_note: None,
        },
    };
    let duplicate_err = service
        .automation_session_write(duplicate_baseline)
        .await
        .expect_err("duplicate same-day manual baseline must not overwrite auto day baseline");
    assert!(
        matches!(&duplicate_err, crate::contracts::LabError::Conflict(msg) if msg.contains("already has a recorded baseline")),
        "{duplicate_err:?}"
    );

    seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
    seed_fresh_book(&service)?;
    let stale_pause = service
        .automation_session_write(AutomationSessionWrite::Pause {
            request_id: RequestId::new("synthetic-live-stale-pause")?,
            session_id: session_id.clone(),
            expected_sequence: start_replay.session.sequence + 1,
        })
        .await;
    assert!(matches!(
        stale_pause,
        Err(crate::contracts::LabError::Conflict(_))
    ));

    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_eq!(venue_state_counts(&venue_state).0, 1);
    assert_eq!(venue_state_counts(&venue_state).1, 0);
    let unknown = read_ledger(&service, &session_id).await?;
    assert_eq!(unknown["orders"].as_array().map(Vec::len), Some(1));
    assert_eq!(unknown["orders"][0]["state"], "SUBMITTED_UNKNOWN");
    assert_eq!(unknown["fills"].as_array().map(Vec::len), Some(0));

    let current = read_session(&service, &session_id).await?;
    let pause_write = AutomationSessionWrite::Pause {
        request_id: RequestId::new("synthetic-live-pause")?,
        session_id: session_id.clone(),
        expected_sequence: current.sequence,
    };
    let paused = service
        .automation_session_write(pause_write.clone())
        .await?;
    assert_eq!(paused.session.state, AutomationSessionState::Paused);
    let pause_replay = service.automation_session_write(pause_write).await?;
    assert_eq!(
        pause_replay.receipt.outcome,
        AutomationCommandOutcome::Replayed
    );

    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_eq!(venue_state_counts(&venue_state), (1, 1));
    let partial = read_ledger(&service, &session_id).await?;
    assert_eq!(partial["orders"][0]["state"], "PARTIALLY_FILLED");
    assert_eq!(partial["fills"].as_array().map(Vec::len), Some(1));

    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_eq!(venue_state_counts(&venue_state), (1, 2));
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(ledger["orders"].as_array().map(Vec::len), Some(1));
    assert_eq!(ledger["orders"][0]["state"], "FILLED");
    assert_eq!(ledger["fills"].as_array().map(Vec::len), Some(2));
    let paid_fee: QuoteAmount =
        serde_json::from_value(ledger["orders"][0]["paid_fee_krw"].clone())?;
    assert_eq!(paid_fee.get(), Decimal::from(5));
    // A read requested in the fill's own second is not comparable yet; the
    // next one is, and it carries the loss projection.
    past_the_recorded_second().await;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;

    let running_view = read_session(&service, &session_id).await?;
    let effective_loss = assert_activation_projection(&running_view, Some(&anchor))?;
    assert_eq!(effective_loss["basis"], "LIVE_ACTIVATION_OBSERVED");
    assert_eq!(effective_loss["admission_blocked"], false);
    let used_loss: QuoteAmount = serde_json::from_value(effective_loss["used_krw"].clone())?;
    assert_eq!(used_loss.get(), Decimal::from(5));

    let resumed = service
        .automation_session_write(AutomationSessionWrite::Resume {
            request_id: RequestId::new("synthetic-live-resume")?,
            session_id: session_id.clone(),
            expected_sequence: paused.session.sequence,
        })
        .await?;
    assert_eq!(resumed.session.state, AutomationSessionState::Running);
    let stopped = service
        .automation_session_write(AutomationSessionWrite::Stop {
            request_id: RequestId::new("synthetic-live-stop")?,
            session_id: session_id.clone(),
            expected_sequence: resumed.session.sequence,
        })
        .await?;
    assert_eq!(stopped.session.state, AutomationSessionState::Stopped);
    assert_eq!(venue_state_counts(&venue_state), (1, 2));

    let events = service
        .automation_session_query(AutomationSessionQuery::Events {
            cursor: None,
            session_id: session_id.clone(),
            limit: 100,
            tail: false,
        })
        .await?;
    let items = events["items"]
        .as_array()
        .ok_or("event page omitted items")?;
    assert_eq!(
        items
            .iter()
            .filter(|event| event["kind"] == "ORDER_SEND_CLAIMED")
            .count(),
        1
    );

    drop(service);
    drop(control);
    drop(database);
    Ok((session_id, anchor, ledger))
}

fn venue_state_counts(state: &Arc<Mutex<SyntheticVenueState>>) -> (usize, usize) {
    let state = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    (state.submit_count, state.lookup_count)
}

#[test]
fn synthetic_live_service_lifecycle_books_partial_fills_and_uses_activation_loss_anchor()
-> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let outcome = runtime.block_on(async {
        let outcome = Box::pin(run_initial_live_journey(
            &owner,
            root.0.clone(),
            Arc::clone(&venue_state),
        ))
        .await?;
        drop_seeded_allocation(&owner.handle(), outcome.0.clone()).await?;
        TestResult::Ok(outcome)
    });
    drop(runtime);
    owner.shutdown()?;
    let (session_id, anchor, ledger) = outcome?;
    assert_eq!(venue_state_counts(&venue_state), (1, 2));

    let restored = DatabaseOwner::open(root.0.clone())?;
    let restored_runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let recovered = restored_runtime.block_on(async {
        let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
        let risk_guard_control = std::sync::Arc::new(risk_guard_control);
        let control = TradingControlService::production_with_policy(
            restored.handle(),
            std::sync::Arc::clone(&risk_guard_control),
            ExchangeReadMode::LiveRead,
            LiveExecutionPolicy::OperatorEnabled,
        );
        control.synchronize_from_storage().await?;
        let status = control
            .execute(TradingControlRequest {
                action: TradingControlAction::Status,
                request_id: None,
                expected_sequence: None,
                approval_token: None,
            })
            .await?;
        assert_eq!(
            status.state,
            backcraft_upbit::upbit::control::TradingControlState::Paused
        );
        assert!(status.order_admission_blocked);
        let service = live_service(
            restored.handle(),
            root.0.clone(),
            venue_state.clone(),
            risk_guard,
            None,
        )?;
        let view = read_session(&service, &session_id).await?;
        assert_eq!(view.state, AutomationSessionState::Stopped);
        assert_activation_projection(&view, Some(&anchor))?;
        let recovered_ledger = read_ledger(&service, &session_id).await?;
        assert_eq!(recovered_ledger["orders"], ledger["orders"]);
        assert_eq!(recovered_ledger["fills"], ledger["fills"]);
        service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        assert_eq!(venue_state_counts(&venue_state), (1, 2));
        Ok::<(), Box<dyn std::error::Error>>(())
    });
    drop(restored_runtime);
    restored.shutdown()?;
    recovered?;
    Ok(())
}

#[tokio::test]
async fn old_live_intent_cannot_be_reserved_after_disable_then_enable() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let trading_control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let (gate, gate_control) = LiveOrderSendGate::new_disabled();
    let gate_control = std::sync::Arc::new(gate_control);
    let live_control = LiveOrderControlService::new(
        database.clone(),
        LiveExecutionPolicy::OperatorEnabled,
        Some(std::sync::Arc::clone(&gate_control)),
        ExchangeReadMode::Mock,
    );
    assert!(
        set_live_order_sending(
            &live_control,
            LiveOrderControlAction::Enable,
            "enable-stale-live"
        )
        .await?
        .live_trading_enabled
    );

    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let knobs = ChaosKnobs::default();
    knobs.hold_next_order_chance.store(true, Ordering::SeqCst);
    let adapter: Arc<dyn VenueAdapter> = Arc::new(ChaosMockVenue::new(
        SyntheticLiveVenue::new(venue_state.clone()),
        knobs.clone(),
    ));
    let service = Arc::new(live_service_with_gate(
        database.clone(),
        root.0.clone(),
        None,
        adapter,
        risk_guard,
        gate,
    )?);
    let (session_id, intent_id) = seed_pending_live_intent(&database, &service).await?;

    let processing_service = Arc::clone(&service);
    let processing = tokio::spawn(async move {
        processing_service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await
    });
    knobs.wait_for_held_read().await?;

    assert!(
        !set_live_order_sending(
            &live_control,
            LiveOrderControlAction::Disable,
            "disable-stale-live"
        )
        .await?
        .live_trading_enabled
    );
    assert!(
        set_live_order_sending(
            &live_control,
            LiveOrderControlAction::Enable,
            "reenable-stale-live"
        )
        .await?
        .live_trading_enabled
    );
    knobs.release_held_read.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(10), processing).await???;

    assert_eq!(
        venue_state_counts(&venue_state).0,
        0,
        "old LIVE intent reached submit"
    );
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(ledger["orders"].as_array().map(Vec::len), Some(0));
    assert_eq!(ledger["fills"].as_array().map(Vec::len), Some(0));
    let session_for_read = session_id.clone();
    let pending = database
        .call(
            "test_read_stale_live_pending_after_reenable",
            move |store| store.automation_pending_intents(&session_for_read),
        )
        .await?;
    assert!(pending.is_empty(), "old intent was not durably rejected");
    assert_intent_rejected_event(
        &service,
        &session_id,
        &intent_id,
        "LIVE_ORDER_SENDING_DISABLED",
    )
    .await?;

    drop(service);
    drop(live_control);
    drop(trading_control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "the race fixture holds a real decision batch across a durable LIVE switch transition"
)]
async fn disable_then_enable_during_live_decision_account_read_rejects_old_decision() -> TestResult
{
    use axum::http::StatusCode;

    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let trading_control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let (gate, gate_control) = LiveOrderSendGate::new_disabled();
    let gate_control = std::sync::Arc::new(gate_control);
    let live_control = LiveOrderControlService::new(
        database.clone(),
        LiveExecutionPolicy::OperatorEnabled,
        Some(std::sync::Arc::clone(&gate_control)),
        ExchangeReadMode::Mock,
    );
    assert!(
        set_live_order_sending(
            &live_control,
            LiveOrderControlAction::Enable,
            "enable-decision-race"
        )
        .await?
        .live_trading_enabled
    );

    let close_time = first_post_start_close(UtcTimestamp::now()).1;
    let open_time = close_time.0 - chrono::Duration::minutes(1);
    let candle_body = serde_json::json!([{
        "market": MARKET,
        "candle_date_time_utc": open_time.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "opening_price": 10000,
        "high_price": 10000,
        "low_price": 10000,
        "trade_price": 10000,
        "candle_acc_trade_volume": 1,
        "candle_acc_trade_price": 10000
    }])
    .to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().fallback(move || {
        let body = candle_body.clone();
        async move {
            (
                StatusCode::OK,
                [("Remaining-Req", "group=candle; min=1800; sec=59")],
                body,
            )
        }
    });
    let (stop_http, stopped_http) = tokio::sync::oneshot::channel();
    let http_server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped_http.await;
            })
            .await
    });
    let upbit =
        backcraft_market::market_data::UpbitClient::synthetic_local(&format!("http://{address}"))?;

    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let knobs = ChaosKnobs::default();
    let adapter: Arc<dyn VenueAdapter> = Arc::new(ChaosMockVenue::new(
        SyntheticLiveVenue::new(venue_state.clone()),
        knobs.clone(),
    ));
    let service = Arc::new(live_service_with_gate(
        database.clone(),
        root.0.clone(),
        Some(upbit),
        adapter,
        risk_guard,
        gate,
    )?);
    let (session_id, _policy, _) =
        seed_live_session_with_baseline(&database, &service, close_time).await?;

    knobs.hold_next_account_read.store(true, Ordering::SeqCst);
    let processing_service = Arc::clone(&service);
    let processing = tokio::spawn(async move {
        processing_service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await
    });
    knobs.wait_for_held_read().await?;

    assert!(
        !set_live_order_sending(
            &live_control,
            LiveOrderControlAction::Disable,
            "disable-decision-race"
        )
        .await?
        .live_trading_enabled
    );
    assert!(
        set_live_order_sending(
            &live_control,
            LiveOrderControlAction::Enable,
            "reenable-decision-race"
        )
        .await?
        .live_trading_enabled
    );
    knobs.release_held_read.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(15), processing).await???;

    let session = read_session(&service, &session_id).await?;
    assert_eq!(session.last_finalized_candle_at, Some(close_time));
    let decisions = service
        .automation_session_query(AutomationSessionQuery::Decisions {
            cursor: None,
            session_id: session_id.clone(),
            limit: 100,
        })
        .await?;
    let decision_items = decisions["items"]
        .as_array()
        .ok_or("decision page omitted items")?;
    assert_eq!(decision_items.len(), 1);
    assert_eq!(decision_items[0]["state"], "REJECTED");
    let intent_id = crate::contracts::AutomationIntentId::new(
        decision_items[0]["intent_id"]
            .as_str()
            .ok_or("decision page omitted intent identity")?,
    )?;
    assert_intent_rejected_event(
        &service,
        &session_id,
        &intent_id,
        "LIVE_ORDER_SEND_GENERATION_CHANGED",
    )
    .await?;

    let session_for_read = session_id.clone();
    let pending = database
        .call("test_read_decision_race_pending_intents", move |store| {
            store.automation_pending_intents(&session_for_read)
        })
        .await?;
    assert!(pending.is_empty());
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(ledger["orders"].as_array().map(Vec::len), Some(0));
    assert_eq!(ledger["fills"].as_array().map(Vec::len), Some(0));
    assert_eq!(venue_state_counts(&venue_state).0, 0);

    let _ = stop_http.send(());
    http_server.await??;
    drop(service);
    drop(live_control);
    drop(trading_control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one operator acknowledgement journey from the fenced read through replay and the next read"
)]
async fn acknowledged_external_deposit_reads_the_venue_and_leaves_sessions_paused() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let started_at = UtcTimestamp::now();
    let policy = create_policy(&database, started_at).await?;
    let (session_id, _) =
        start_live_session(&database, &policy, started_at, LiveStart::new(live_risk()?)).await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;

    // A synthetic external deposit; no real venue is contacted. It is read
    // after the activation reference's second, so the read is comparable.
    // Part of it is still locked at the venue, which the server never
    // acknowledges by itself: the operator must.
    {
        let mut state = venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.quote_free += Decimal::from(249_000);
        state.quote_locked = Decimal::from(1_000);
    }
    past_the_recorded_second().await;
    assert!(matches!(
        service
            .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
            .await,
        Err(crate::contracts::LabError::BlockedEvidence(_))
    ));
    let fenced = read_session(&service, &session_id).await?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    let projection = serde_json::to_value(&fenced)?;
    let unexplained = &projection["account_risk"]["external_account_flow"]["unexplained"];
    assert_eq!(unexplained["delta_krw"], "250000");
    assert_eq!(unexplained["acknowledgeable"], true);
    // Before submitting, the dialog sees each session that settles and
    // whether the account holds its base asset (this one holds none).
    let preview = serde_json::json!([{"session_id": session_id.as_str(),
        "state": "NEEDS_RECONCILIATION", "holds_position": false}]);
    assert_eq!(unexplained["affected_sessions"], preview);

    let acknowledge =
        |request_id: &str, confirmation: &str| -> TestResult<AutomationSessionWrite> {
            Ok(AutomationSessionWrite::AcknowledgeAccountFlow {
                request_id: RequestId::new(request_id)?,
                session_id: session_id.clone(),
                expected_sequence: fenced.sequence,
                expected_delta_krw: crate::contracts::SignedAmount::new(Decimal::from(250_000))?,
                confirmation: confirmation.to_owned(),
                expected_asset_deltas: Vec::new(),
            })
        };
    let unconfirmed = service
        .automation_session_write(acknowledge("service-ack-unconfirmed", "ok")?)
        .await;
    assert!(
        matches!(&unconfirmed, Err(error) if error.to_string().starts_with("INVALID_CONFIG: "))
    );
    assert_eq!(
        unconfirmed
            .err()
            .and_then(|error| error.actionable_hint().reason_code),
        Some(crate::contracts::RefusalReasonCode::ConfirmationRequired)
    );
    let write = acknowledge(
        "service-ack-deposit",
        crate::contracts::ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
    )?;
    let applied = service.automation_session_write(write.clone()).await?;
    assert_eq!(applied.receipt.outcome, AutomationCommandOutcome::Applied);
    assert_eq!(applied.session.state, AutomationSessionState::Paused);
    assert_eq!(
        applied
            .account_flow_acknowledgement
            .as_ref()
            .map(|acknowledgement| acknowledgement.amount_krw.get()),
        Some(Decimal::from(250_000))
    );
    let replayed = service.automation_session_write(write).await?;
    assert_eq!(replayed.receipt.outcome, AutomationCommandOutcome::Replayed);
    assert_eq!(
        replayed.account_flow_acknowledgement,
        applied.account_flow_acknowledgement
    );
    let paused = read_session(&service, &session_id).await?;
    assert_eq!(paused.state, AutomationSessionState::Paused);
    assert_eq!(paused.recovery_reason, None);
    // The next ordinary account read reconciles without another fence.
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    assert_eq!(
        read_session(&service, &session_id).await?.state,
        AutomationSessionState::Paused
    );

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// With every LIVE session on the account STOPPED, a deposit nobody can
/// acknowledge must not fail the account read the private stream bootstrap
/// takes: there is nothing to fence. The divergence stays in the projection.
#[tokio::test]
async fn a_divergent_read_with_only_stopped_sessions_succeeds_and_stays_visible() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let started_at = UtcTimestamp::now();
    let policy = create_policy(&database, started_at).await?;
    let (session_id, _) =
        start_live_session(&database, &policy, started_at, LiveStart::new(live_risk()?)).await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let stopped = service
        .automation_session_write(AutomationSessionWrite::Stop {
            request_id: RequestId::new("stopped-before-deposit")?,
            session_id: session_id.clone(),
            expected_sequence: read_session(&service, &session_id).await?.sequence,
        })
        .await?;
    assert_eq!(stopped.session.state, AutomationSessionState::Stopped);

    venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .quote_free += Decimal::from(250_000);
    past_the_recorded_second().await;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let view = read_session(&service, &session_id).await?;
    assert_eq!(view.state, AutomationSessionState::Stopped);
    assert_eq!(view.sequence, stopped.session.sequence);
    let projection = serde_json::to_value(&view)?;
    assert_eq!(
        projection["account_risk"]["external_account_flow"]["unexplained"]["delta_krw"],
        "250000"
    );

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

fn service_acknowledgement(
    request_id: &str,
    session_id: &AutomationSessionId,
    expected_sequence: u64,
    delta: i64,
) -> TestResult<AutomationSessionWrite> {
    Ok(AutomationSessionWrite::AcknowledgeAccountFlow {
        request_id: RequestId::new(request_id)?,
        session_id: session_id.clone(),
        expected_sequence,
        expected_delta_krw: crate::contracts::SignedAmount::new(Decimal::from(delta))?,
        confirmation: crate::contracts::ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION.to_owned(),
        expected_asset_deltas: Vec::new(),
    })
}

#[tokio::test]
async fn acknowledgement_refuses_a_venue_for_another_account() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let started_at = UtcTimestamp::now();
    let policy = create_policy(&database, started_at).await?;
    let other_account = format!("live:upbit:{}", "c".repeat(64));
    let (session_id, _) = start_live_session(
        &database,
        &policy,
        started_at,
        LiveStart {
            account: &other_account,
            ..LiveStart::new(live_risk()?)
        },
    )
    .await?;
    let session = read_session(&service, &session_id).await?;
    let refused = service
        .automation_session_write(service_acknowledgement(
            "service-ack-other-account",
            &session_id,
            session.sequence,
            250_000,
        )?)
        .await;
    assert!(
        matches!(&refused, Err(error) if error.to_string().starts_with("CONFLICT: ") && error.to_string().contains("identity")),
        "{refused:?}"
    );
    assert_eq!(
        refused
            .err()
            .and_then(|error| error.actionable_hint().reason_code),
        Some(crate::contracts::RefusalReasonCode::AccountIdentityMismatch)
    );
    let readback = service
        .automation_session_query(AutomationSessionQuery::Request {
            request_id: RequestId::new("service-ack-other-account")?,
        })
        .await?;
    assert_eq!(readback["state"], "REJECTED");
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn acknowledgement_retries_the_same_request_after_a_failed_venue_read() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let risk_guard_control = std::sync::Arc::new(risk_guard_control);
    let control =
        start_live_control(database.clone(), std::sync::Arc::clone(&risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let started_at = UtcTimestamp::now();
    let policy = create_policy(&database, started_at).await?;
    let (session_id, _) =
        start_live_session(&database, &policy, started_at, LiveStart::new(live_risk()?)).await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    {
        let mut state = venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.quote_free += Decimal::from(250_000);
        state.failing_account_reads = 1;
    }
    let session = read_session(&service, &session_id).await?;
    let write =
        service_acknowledgement("service-ack-retry", &session_id, session.sequence, 250_000)?;
    assert!(
        service
            .automation_session_write(write.clone())
            .await
            .is_err()
    );
    let pending = service
        .automation_session_query(AutomationSessionQuery::Request {
            request_id: RequestId::new("service-ack-retry")?,
        })
        .await?;
    assert_eq!(pending["state"], "PENDING");
    let applied = service.automation_session_write(write).await?;
    assert_eq!(applied.receipt.outcome, AutomationCommandOutcome::Applied);
    assert_eq!(applied.session.state, AutomationSessionState::Paused);
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// Cancelling a LIVE order that the venue holds open (it has a venue uuid and
/// a partial fill) is refused by storage with `LIVE_CANCELLATION_UNSUPPORTED`
/// before any venue call, and the refusal is recorded as the request's
/// durable rejection.
#[tokio::test]
async fn live_cancellation_is_refused_durably_without_a_venue_call() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    let (_, send_gate_control) = LiveOrderSendGate::new_disabled();
    let send_control = LiveOrderControlService::new(
        database.clone(),
        LiveExecutionPolicy::OperatorEnabled,
        Some(Arc::new(send_gate_control)),
        ExchangeReadMode::Mock,
    );
    assert!(
        set_live_order_sending(
            &send_control,
            LiveOrderControlAction::Enable,
            "enable-live-cancel-test"
        )
        .await?
        .live_trading_enabled
    );
    let knobs = ChaosKnobs::default();
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let adapter: Arc<dyn VenueAdapter> = Arc::new(ChaosMockVenue::new(
        SyntheticLiveVenue::new(Arc::clone(&venue_state)),
        knobs.clone(),
    ));
    let mut service = make_service_with_live_override(
        database.clone(),
        backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:1")?,
        crate::jobs::mock_venue::PersistentMockVenue::new(database.clone()),
        root.0.clone(),
        adapter,
    );
    let inner = Arc::get_mut(&mut service.inner).ok_or("test service is not yet shared")?;
    inner.automation_live_venue = UpbitPrivateClient::loopback_fixture(
        "http://127.0.0.1:1",
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    inner.risk_guard = risk_guard;
    let close_time = first_post_start_close(UtcTimestamp::now()).1;
    let (session_id, policy, close_time) =
        seed_live_session_with_baseline(&database, &service, close_time).await?;
    seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
    seed_fresh_book(&service)?;
    // The submit reply is lost; the next pass reads the order back with its
    // venue uuid and a partial fill, so it is open at the venue.
    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_eq!(venue_state_counts(&venue_state), (1, 1));
    let open = read_ledger(&service, &session_id).await?;
    assert_eq!(open["orders"].as_array().map(Vec::len), Some(1));
    assert_eq!(open["orders"][0]["state"], "PARTIALLY_FILLED");
    assert_eq!(
        open["orders"][0]["venue_order_uuid"],
        "synthetic-live-order-1"
    );
    let session = read_session(&service, &session_id).await?;
    let request_id = RequestId::new("live-cancel-unsupported")?;
    let intent_id = crate::contracts::AutomationIntentId::from_seed("synthetic-live-buy-intent");

    let refused = service
        .automation_session_write(AutomationSessionWrite::CancelOrder {
            request_id: request_id.clone(),
            session_id: session_id.clone(),
            expected_sequence: session.sequence,
            client_identifier: crate::contracts::AutomationOrderIdentifier::from_intent(&intent_id),
        })
        .await;

    let Err(crate::contracts::LabError::BlockedEvidence(reason)) = refused else {
        return Err(format!("LIVE cancellation was not refused: {refused:?}").into());
    };
    assert_eq!(reason, "LIVE_CANCELLATION_UNSUPPORTED");
    assert_eq!(knobs.cancel_attempts.load(Ordering::SeqCst), 0);
    assert_eq!(venue_state_counts(&venue_state), (1, 1));
    let after = read_ledger(&service, &session_id).await?;
    assert_eq!(after["orders"], open["orders"]);
    let readback = service
        .automation_session_query(AutomationSessionQuery::Request { request_id })
        .await?;
    assert_eq!(readback["state"], "REJECTED");
    assert_eq!(
        readback["reason"],
        "BLOCKED_EVIDENCE: LIVE_CANCELLATION_UNSUPPORTED"
    );
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// A LIVE session whose market buy was sent and is not yet read back; the
/// synthetic venue executes it in two halves on the next two readbacks.
struct LiveOrderInFlight {
    root: TestRoot,
    owner: DatabaseOwner,
    control: TradingControlService,
    service: JobService,
    venue_state: Arc<Mutex<SyntheticVenueState>>,
    session_id: AutomationSessionId,
}

async fn live_order_in_flight() -> TestResult<LiveOrderInFlight> {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        venue_state.clone(),
        risk_guard,
        None,
    )?;
    let close_time = first_post_start_close(UtcTimestamp::now()).1;
    let started_at = UtcTimestamp(close_time.0 - chrono::Duration::seconds(30));
    let policy = create_policy(&database, started_at).await?;
    let (session_id, _) =
        start_live_session(&database, &policy, started_at, LiveStart::new(live_risk()?)).await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
    seed_fresh_book(&service)?;
    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_eq!(venue_state_counts(&venue_state), (1, 0));
    Ok(LiveOrderInFlight {
        root,
        owner,
        control,
        service,
        venue_state,
        session_id,
    })
}

impl LiveOrderInFlight {
    async fn session(&self) -> TestResult<AutomationSessionView> {
        read_session(&self.service, &self.session_id).await
    }

    fn finish(self) -> TestResult {
        let Self {
            root,
            owner,
            control,
            service,
            ..
        } = self;
        drop(service);
        drop(control);
        owner.shutdown()?;
        drop(root);
        Ok(())
    }
}

const FLOW_FENCE: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";

fn is_flow_fence(result: &Result<(), crate::contracts::LabError>) -> bool {
    matches!(result, Err(crate::contracts::LabError::BlockedEvidence(reason))
        if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED"))
}

/// An account read whose balances were computed before our own fill, and
/// whose response arrives after that fill is durable. Before the
/// comparability rule this read was stamped at arrival, judged against a
/// ledger that already held the fill, fenced the session as an external flow
/// and the next matching read left it PAUSED. The read is not comparable
/// while the order is in flight: the order is read back and one fresh read
/// is taken, and the session keeps RUNNING.
#[tokio::test]
async fn own_fill_recorded_while_an_account_read_is_in_flight_keeps_the_session_running()
-> TestResult {
    let fixture = live_order_in_flight().await?;
    let (computed_tx, computed_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    fixture
        .venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .held_account_read = Some(HeldAccountRead {
        computed: computed_tx,
        release: release_rx,
    });
    let read = fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID);
    let fill = async {
        // Balances are computed; the venue then executes half the order and
        // the order readback records that fill durably before the read lands.
        computed_rx.await?;
        fixture
            .service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        let _ = release_tx.send(());
        TestResult::Ok(())
    };
    let (read, fill) = tokio::join!(read, fill);
    fill?;
    read?;
    // The read's own order readback executed and recorded the second half.
    assert_eq!(venue_state_counts(&fixture.venue_state), (1, 2));
    let ledger = read_ledger(&fixture.service, &fixture.session_id).await?;
    assert_eq!(ledger["orders"][0]["state"], "FILLED");
    let running = fixture.session().await?;
    assert_eq!(running.state, AutomationSessionState::Running);
    assert_eq!(running.recovery_reason, None);

    // Once the fills' second has passed a read is comparable and matches.
    past_the_recorded_second().await;
    fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    fixture
        .service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_eq!(
        fixture.session().await?.state,
        AutomationSessionState::Running
    );
    assert_eq!(venue_state_counts(&fixture.venue_state).0, 1);
    fixture.finish()
}

/// An account read that already reflects our own fill, taken before the order
/// readback records it (as a myAsset change signal can trigger). Before the
/// comparability rule it fenced the session and left it PAUSED. It is not
/// comparable while the order is in flight; the readback it triggers records
/// the fill and the session keeps RUNNING.
#[tokio::test]
async fn account_read_ahead_of_our_own_fill_readback_keeps_the_session_running() -> TestResult {
    let fixture = live_order_in_flight().await?;
    {
        let mut state = fixture
            .venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut order = state.order.take().ok_or("order in flight")?;
        apply_synthetic_fill(&mut state, &order);
        order.partial_applied = true;
        state.order = Some(order);
    }
    fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let ledger = read_ledger(&fixture.service, &fixture.session_id).await?;
    assert_eq!(ledger["orders"][0]["state"], "FILLED");
    assert_eq!(
        fixture.session().await?.state,
        AutomationSessionState::Running
    );
    past_the_recorded_second().await;
    fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    assert_eq!(
        fixture.session().await?.state,
        AutomationSessionState::Running
    );
    fixture.finish()
}

/// A genuine external deposit while our own order is open is not taken for
/// our fill: no read is comparable while the order is open. Once the order is
/// reconciled the next read acknowledges the pure KRW inflow by itself, once,
/// and the session keeps RUNNING.
#[tokio::test]
async fn external_deposit_during_an_open_own_order_is_acknowledged_once_the_order_is_reconciled()
-> TestResult {
    let fixture = live_order_in_flight().await?;
    fixture
        .venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .quote_free += Decimal::from(250_000);
    // In flight: the read is not comparable; its readback books one half.
    fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    assert_eq!(
        fixture.session().await?.state,
        AutomationSessionState::Running
    );
    let fill = fixture
        .service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await;
    let ledger = read_ledger(&fixture.service, &fixture.session_id).await?;
    assert_eq!(ledger["orders"][0]["state"], "FILLED", "{fill:?}");
    past_the_recorded_second().await;
    fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let running = fixture.session().await?;
    assert_eq!(
        (running.state, running.recovery_reason.as_deref()),
        (AutomationSessionState::Running, None)
    );
    let projection = serde_json::to_value(&running)?;
    let flow = &projection["account_risk"]["external_account_flow"];
    let amount = flow["last_auto_acknowledgement"]["amount_krw"]
        .as_str()
        .map(Decimal::from_str_exact)
        .transpose()?;
    assert_eq!(amount, Some(Decimal::from(250_000)), "{flow}");
    let automatic: i64 = fixture
        .service
        .inner
        .database
        .call("test_count_auto_acknowledgements", |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_account_flow_acknowledgements \
                     WHERE request_id LIKE 'SYSTEM_AUTO_KRW_INFLOW-%'",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| crate::contracts::LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(automatic, 1);
    fixture.finish()
}

/// A genuine external sale of the held coin fences at the first comparable
/// read.
#[tokio::test]
async fn external_coin_sale_fences() -> TestResult {
    let fixture = live_order_in_flight().await?;
    for _ in 0..2 {
        fixture
            .service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
    }
    let ledger = read_ledger(&fixture.service, &fixture.session_id).await?;
    assert_eq!(ledger["orders"][0]["state"], "FILLED");
    past_the_recorded_second().await;
    fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    assert_eq!(
        fixture.session().await?.state,
        AutomationSessionState::Running
    );
    {
        let mut state = fixture
            .venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sold = state.base_free / Decimal::from(2);
        state.base_free -= sold;
        state.quote_free += Decimal::from(1_000);
    }
    let read = fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await;
    assert!(is_flow_fence(&read), "{read:?}");
    let fenced = fixture.session().await?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(fenced.recovery_reason.as_deref(), Some(FLOW_FENCE));
    fixture.finish()
}

/// The order readback a differing account read triggers tolerates only a
/// transient venue failure; a corrupt venue response propagates. (Before,
/// every readback failure was logged and the read answered Ok.)
#[tokio::test]
async fn an_account_read_tolerates_only_a_transient_order_readback_failure() -> TestResult {
    let fixture = live_order_in_flight().await?;
    let fail_readbacks = |failure| {
        let mut state = fixture
            .venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.failing_order_readbacks = Some(failure);
    };
    fixture
        .venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .quote_free += Decimal::from(250_000);
    fail_readbacks(OrderReadbackFailure::Network);
    fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    assert_eq!(
        fixture.session().await?.state,
        AutomationSessionState::Running
    );

    fail_readbacks(OrderReadbackFailure::CorruptResponse);
    let read = fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await;
    assert!(
        matches!(read, Err(crate::contracts::LabError::DataCorrupt(_))),
        "{read:?}"
    );
    assert_eq!(
        fixture.session().await?.state,
        AutomationSessionState::Running
    );
    fixture.finish()
}

/// A genuine external sale of the coin while our own buy is still in flight
/// is not taken for our fill: it fences once the order is reconciled.
#[tokio::test]
async fn external_coin_sale_during_an_open_own_order_fences_after_the_order_is_reconciled()
-> TestResult {
    let fixture = live_order_in_flight().await?;
    // The first readback books half the order; it stays in flight.
    let partial = fixture
        .service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await;
    let ledger = read_ledger(&fixture.service, &fixture.session_id).await?;
    assert_eq!(
        ledger["orders"][0]["state"], "PARTIALLY_FILLED",
        "{partial:?}"
    );
    {
        let mut state = fixture
            .venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sold = state.base_free / Decimal::from(2);
        state.base_free -= sold;
        state.quote_free += Decimal::from(1_000);
    }
    // In flight: the differing read is not judged; its readback books the
    // rest of the order. The fresh read after it is judged only once no own
    // effect is newer than its request.
    let read = fixture
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await;
    let ledger = read_ledger(&fixture.service, &fixture.session_id).await?;
    assert_eq!(ledger["orders"][0]["state"], "FILLED", "{read:?}");
    if read.is_ok() {
        assert_eq!(
            fixture.session().await?.state,
            AutomationSessionState::Running
        );
        past_the_recorded_second().await;
        let read = fixture
            .service
            .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
            .await;
        assert!(is_flow_fence(&read), "{read:?}");
    } else {
        assert!(is_flow_fence(&read), "{read:?}");
    }
    let fenced = fixture.session().await?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(fenced.recovery_reason.as_deref(), Some(FLOW_FENCE));
    fixture.finish()
}

/// One served M1 candle at `close` whose low and close are `low`.
fn candle_json(close: UtcTimestamp, low: i64) -> serde_json::Value {
    let open = close.0 - chrono::Duration::minutes(1);
    serde_json::json!({
        "market": MARKET,
        "candle_date_time_utc": open.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "opening_price": 10000,
        "high_price": 10000,
        "low_price": low,
        "trade_price": low,
        "candle_acc_trade_volume": 1,
        "candle_acc_trade_price": 10000
    })
}

/// An own order that turns terminal in a tick makes that tick's decision
/// read not comparable (requested in the fill's recorded second), so the
/// bar's position read fails and the bar is not decided. The next pass
/// redoes the bar, and a hard-stop breach in it is still acted on. The read
/// and reconcile clock is pinned for that tick, so the same second holds by
/// construction rather than by how fast the pass runs.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one LIVE journey from entry fill through a skipped bar to its redone stop exit"
)]
async fn a_bar_skipped_after_an_own_fill_in_the_same_second_is_redone_and_its_stop_acted_on()
-> TestResult {
    use axum::http::StatusCode;

    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    // Keep the whole journey on one UTC day: only in the first three minutes
    // of a day does this wait.
    let into_day = UtcTimestamp::now().0.timestamp().rem_euclid(86_400);
    if into_day < 180 {
        tokio::time::sleep(std::time::Duration::from_secs(
            u64::try_from(180 - into_day).unwrap_or(180),
        ))
        .await;
    }
    // Both bars have already closed. The venue's clock puts the entry's
    // trades inside the stop bar (after the baseline the account read below
    // is pinned to), so no minute boundary is awaited.
    let stop_close = first_post_start_close(UtcTimestamp(
        UtcTimestamp::now().0 - chrono::Duration::seconds(5),
    ))
    .1;
    let entry_close = UtcTimestamp(stop_close.0 - chrono::Duration::minutes(1));
    let started_at = UtcTimestamp(entry_close.0 - chrono::Duration::seconds(30));
    // Newest first, as Upbit serves it: the bar after the entry trades
    // through the 9,700 stop of a 10,000 entry.
    let candles = serde_json::json!([
        candle_json(stop_close, 9_000),
        candle_json(entry_close, 10_000)
    ])
    .to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().fallback(move || {
        let body = candles.clone();
        async move {
            (
                StatusCode::OK,
                [("Remaining-Req", "group=candle; min=1800; sec=59")],
                body,
            )
        }
    });
    let (stop_http, stopped_http) = tokio::sync::oneshot::channel();
    let http_server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped_http.await;
            })
            .await
    });
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .venue_order_at = Some(UtcTimestamp(entry_close.0 + chrono::Duration::seconds(30)));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        venue_state.clone(),
        risk_guard,
        Some(backcraft_market::market_data::UpbitClient::synthetic_local(
            &format!("http://{address}"),
        )?),
    )?;
    let policy = create_policy(&database, started_at).await?;
    let mut risk = live_risk()?;
    risk.hard_stop_loss_bps = Some(300);
    let (session_id, _) =
        start_live_session(&database, &policy, started_at, LiveStart::new(risk)).await?;
    {
        let _baseline_read = crate::jobs::automation_service::pinned_read_and_reconcile_clock::pin(
            UtcTimestamp(entry_close.0 + chrono::Duration::seconds(10)),
        );
        service
            .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
            .await?;
    }
    seed_causal_live_buy(&database, &policy, &session_id, entry_close).await?;
    seed_fresh_book(&service)?;
    let entry_cursor = read_session(&service, &session_id)
        .await?
        .last_finalized_candle_at;

    // Send the entry, then the first readback books half of it.
    for _ in 0..2 {
        let _ = service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await;
    }
    assert_eq!(venue_state_counts(&venue_state), (1, 1));

    // In a later second than the last recorded account read, the readback
    // books the rest: the order is FILLED, its second trade newer than that
    // read. With the clock pinned for this pass, the fill is recorded in the
    // second this tick's account reads are requested in.
    past_the_recorded_second().await;
    let pinned_second = UtcTimestamp::now().0.timestamp();
    let pinned =
        crate::jobs::automation_service::pinned_read_and_reconcile_clock::pin(UtcTimestamp(
            chrono::DateTime::from_timestamp(pinned_second, 0).ok_or("pinned second in range")?,
        ));
    let skipped = service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await;
    drop(pinned);
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(ledger["orders"][0]["state"], "FILLED", "{skipped:?}");
    let waiting = read_session(&service, &session_id).await?;
    assert_eq!(waiting.state, AutomationSessionState::Running);
    assert_eq!(
        waiting.last_finalized_candle_at, entry_cursor,
        "the bar waits for a comparable account read"
    );

    // The next pass reads comparably, redoes the bar and acts on the stop.
    past_the_recorded_second().await;
    let redone = service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await;
    let session = read_session(&service, &session_id).await?;
    assert_eq!(
        session.last_finalized_candle_at,
        Some(stop_close),
        "{redone:?}"
    );
    let session_for_read = session_id.clone();
    let intents = database
        .call("test_read_skipped_bar_intents", move |store| {
            store.automation_test_intent_outcomes(&session_for_read)
        })
        .await?;
    let (action, _, evaluation, _) = intents.last().ok_or("the redone bar was decided")?;
    assert_eq!(action, "SELL", "{intents:?}");
    assert!(
        evaluation["hard_stop_loss_breached"].is_object(),
        "{evaluation}"
    );

    let _ = stop_http.send(());
    http_server.await??;
    drop(service);
    drop(control);
    owner.shutdown()?;
    drop(root);
    Ok(())
}

#[tokio::test]
async fn acknowledgement_refuses_a_venue_that_serves_another_mode() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        venue_state.clone(),
        risk_guard,
        None,
    )?;
    let started_at = UtcTimestamp::now();
    let policy = create_policy(&database, started_at).await?;
    let (session_id, _) =
        start_live_session(&database, &policy, started_at, LiveStart::new(live_risk()?)).await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let session = read_session(&service, &session_id).await?;
    venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .reports_mock = true;
    let refused = service
        .automation_session_write(service_acknowledgement(
            "service-ack-mock-venue",
            &session_id,
            session.sequence,
            250_000,
        )?)
        .await;
    assert!(
        matches!(&refused, Err(error) if error.to_string().starts_with("BLOCKED_EVIDENCE: ")),
        "{refused:?}"
    );
    assert_eq!(
        refused
            .err()
            .and_then(|error| error.actionable_hint().reason_code),
        Some(crate::contracts::RefusalReasonCode::VenueModeMismatch)
    );
    let readback = service
        .automation_session_query(AutomationSessionQuery::Request {
            request_id: RequestId::new("service-ack-mock-venue")?,
        })
        .await?;
    assert_eq!(readback["state"], "REJECTED");
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// Public M1 candle JSON (Upbit's shape) closing flat at `price`.
fn flat_candle_json(close: UtcTimestamp, price: i64) -> serde_json::Value {
    let open = close.0 - chrono::Duration::minutes(1);
    serde_json::json!({
        "market": MARKET,
        "candle_date_time_utc": open.format("%Y-%m-%dT%H:%M:%S").to_string(),
        "opening_price": price,
        "high_price": price,
        "low_price": price,
        "trade_price": price,
        "candle_acc_trade_volume": 1,
        "candle_acc_trade_price": price
    })
}

fn sale_acknowledgement(
    request_id: &str,
    session_id: &AutomationSessionId,
    expected_sequence: u64,
) -> TestResult<AutomationSessionWrite> {
    Ok(AutomationSessionWrite::AcknowledgeAccountFlow {
        request_id: RequestId::new(request_id)?,
        session_id: session_id.clone(),
        expected_sequence,
        expected_delta_krw: crate::contracts::SignedAmount::new(Decimal::from(197_900))?,
        confirmation: crate::contracts::ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION.to_owned(),
        expected_asset_deltas: vec![crate::contracts::AutomationAccountAssetDelta {
            currency: "BTC".into(),
            delta: crate::contracts::SignedAmount::new(Decimal::new(-2, 3))?,
        }],
    })
}

/// The only LIVE session holds a position, the owner sells it by hand, the
/// session is stopped and its claim released, and a new LIVE session starts
/// on the same market. Its first account read fences it; while fenced it
/// keeps saving finalized candles (no decision, no order), so the
/// acknowledgement finds a fresh mark after the older ones went stale. Once
/// acknowledged and resumed it decides normally, and the loss measured
/// against the moved reference is the 1,100 KRW the sale actually cost.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one LIVE recovery journey from a hand sale through release, fence and acknowledgement to a normal decision"
)]
async fn a_new_session_after_a_hand_sale_and_release_recovers_through_an_acknowledgement()
-> TestResult {
    use axum::http::StatusCode;

    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    // Keep the journey on one UTC day.
    let into_day = UtcTimestamp::now().0.timestamp().rem_euclid(86_400);
    if into_day < 420 {
        tokio::time::sleep(std::time::Duration::from_secs(
            u64::try_from(420 - into_day).unwrap_or(420),
        ))
        .await;
    }
    let latest = first_post_start_close(UtcTimestamp(
        UtcTimestamp::now().0 - chrono::Duration::seconds(5),
    ))
    .1;
    let minutes = |n: i64| UtcTimestamp(latest.0 - chrono::Duration::minutes(n));
    let candles = Arc::new(Mutex::new(String::from("[]")));
    let served = Arc::clone(&candles);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().fallback(move || {
        let body = served
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        async move {
            (
                StatusCode::OK,
                [("Remaining-Req", "group=candle; min=1800; sec=59")],
                body,
            )
        }
    });
    let (stop_http, stopped_http) = tokio::sync::oneshot::channel();
    let http_server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped_http.await;
            })
            .await
    });
    let serve = |closes: &[UtcTimestamp]| {
        let body = serde_json::Value::Array(
            closes
                .iter()
                .map(|close| flat_candle_json(*close, 99_500_000))
                .collect(),
        );
        *candles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = body.to_string();
    };
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    {
        let mut state = venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.quote_free = Decimal::from(350_000);
        state.fixed_fill_volume = Some(Decimal::new(2, 3));
    }
    let service = live_service(
        database.clone(),
        root.0.clone(),
        venue_state.clone(),
        risk_guard,
        Some(backcraft_market::market_data::UpbitClient::synthetic_local(
            &format!("http://{address}"),
        )?),
    )?;
    let write = crate::contracts::PolicyWrite::Create {
        request_id: RequestId::new("single-session-policy")?,
        definition: live_policy_definition_at(0.6),
    };
    let created_at = minutes(6);
    let policy = database
        .call("test_create_single_session_policy", move |store| {
            store.write_policy(&write, created_at)
        })
        .await?
        .snapshot;
    let risk = crate::contracts::AutomationRiskPolicy {
        max_order_notional_krw: QuoteAmount::new(Decimal::from(300_000))?,
        max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
        max_asset_exposure_krw: QuoteAmount::new(Decimal::from(300_000))?,
        max_daily_loss_krw: QuoteAmount::new(Decimal::from(100_000))?,
        activation_loss_limit_krw: Some(QuoteAmount::new(Decimal::from(3_000))?),
        hard_stop_loss_bps: Some(5_000),
        reentry_cooldown_bars: None,
        max_open_orders: 1,
        max_orders_per_interval: 1,
        max_balance_age_seconds: 3_600,
        max_feed_age_seconds: 300,
        max_spread_bps: Some(30),
        max_estimated_slippage_bps: Some(30),
        max_orderbook_age_seconds: Some(5),
        block_warning_market_entries: false,
        trailing_stop_bps: None,
        breakeven_trigger_bps: None,
        breakeven_offset_bps: None,
    };

    // Session A buys 0.002 BTC at 100,000,000 (fee 100) from 350,000 KRW.
    let (first, _) = start_live_session(
        &database,
        &policy,
        UtcTimestamp(minutes(2).0 - chrono::Duration::seconds(30)),
        LiveStart {
            request_id: "single-session-first",
            ..LiveStart::new(risk.clone())
        },
    )
    .await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    seed_causal_buy_at(&database, &policy, &first, minutes(2), 100_000_000).await?;
    seed_fresh_book_100m(&service)?;
    let mut passes = Vec::new();
    for _ in 0..4 {
        past_the_recorded_second().await;
        passes.push(
            service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await,
        );
    }
    let ledger = read_ledger(&service, &first).await?;
    assert_eq!(
        ledger["orders"][0]["state"], "FILLED",
        "{ledger} {passes:?}"
    );
    past_the_recorded_second().await;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    assert_eq!(
        read_session(&service, &first).await?.state,
        AutomationSessionState::Running
    );

    // The owner sells the coins by hand at 99,000,000 and receives 197,900.
    {
        let mut state = venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(state.quote_free, Decimal::from(149_900));
        state.base_free -= Decimal::new(2, 3);
        state.quote_free += Decimal::from(197_900);
        state.order = None;
    }
    past_the_recorded_second().await;
    assert!(
        service
            .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
            .await
            .is_err()
    );
    let fenced_first = read_session(&service, &first).await?;
    assert_eq!(
        fenced_first.state,
        AutomationSessionState::NeedsReconciliation
    );
    let shortfall = service
        .automation_session_write(sale_acknowledgement(
            "single-ack-shortfall",
            &first,
            fenced_first.sequence,
        )?)
        .await;
    assert!(
        matches!(&shortfall, Err(error) if error.to_string().contains("NON_KRW_POSITION_SHORTFALL")),
        "{shortfall:?}"
    );

    // Stop A and release its claim on the coins it no longer holds.
    let stopped = service
        .automation_session_write(AutomationSessionWrite::Stop {
            request_id: RequestId::new("single-session-stop")?,
            session_id: first.clone(),
            expected_sequence: read_session(&service, &first).await?.sequence,
        })
        .await?;
    assert_eq!(stopped.session.state, AutomationSessionState::Stopped);
    let released = service
        .release_session_position(
            crate::contracts::AutomationPositionReleaseRequest {
                request_id: RequestId::new("single-session-release")?,
                session_id: first.clone(),
                expected_quantity: AssetQuantity::new(Decimal::new(2, 3))?,
                reason: "sold by hand on the exchange".into(),
            },
            crate::control_services::OperatorApprovalIssuer::claim()?.approve(),
        )
        .await?;
    assert_eq!(released.quantity.get(), Decimal::new(2, 3));

    // Session B starts on the same market; its first read fences it.
    let (second, _) = start_live_session(
        &database,
        &policy,
        UtcTimestamp(minutes(1).0 - chrono::Duration::seconds(30)),
        LiveStart {
            request_id: "single-session-second",
            ..LiveStart::new(risk)
        },
    )
    .await?;
    past_the_recorded_second().await;
    assert!(
        service
            .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
            .await
            .is_err()
    );
    let fenced = read_session(&service, &second).await?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(
        fenced.recovery_reason.as_deref(),
        Some("LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION")
    );

    // A bar closes while it is fenced: it is saved, not traded. Without it
    // the only mark is A's older bar at 100,000,000, which would value the
    // sale at the wrong price and, once past the feed window, not at all.
    serve(&[minutes(1)]);
    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    let caught_up = read_session(&service, &second).await?;
    assert_eq!(caught_up.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(caught_up.last_finalized_candle_at, Some(minutes(1)));
    let session_for_read = second.clone();
    let fenced_bars = database
        .call("test_read_fenced_bars", move |store| {
            store.automation_test_intent_actions(&session_for_read)
        })
        .await?;
    let expected_bar = (
        "HOLD".to_owned(),
        Some("LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION".to_owned()),
    );
    assert_eq!(fenced_bars, vec![expected_bar]);
    assert_eq!(
        venue_state_counts(&venue_state).0,
        1,
        "no order while fenced"
    );

    // The coin and KRW difference is acknowledged against the fresh mark.
    let acknowledged = service
        .automation_session_write(sale_acknowledgement(
            "single-ack-sale",
            &second,
            caught_up.sequence,
        )?)
        .await?;
    assert_eq!(
        acknowledged.receipt.outcome,
        AutomationCommandOutcome::Applied
    );
    assert_eq!(acknowledged.session.state, AutomationSessionState::Paused);
    past_the_recorded_second().await;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let paused = read_session(&service, &second).await?;
    let loss = &paused
        .account_risk
        .as_ref()
        .ok_or("LIVE session omitted its account risk")?
        .effective_loss;
    // Reference 350,000 moved by 197,900 - 0.002 x 99,500,000 = -1,100;
    // the account now holds 347,800 KRW and no BTC.
    assert_eq!(
        loss.used_krw.map(QuoteAmount::get),
        Some(Decimal::from(1_100))
    );
    assert!(!loss.admission_blocked);

    // Resumed, the next fresh bar is decided normally: no user-held BTC and
    // no claim left, so the policy buys again.
    let resumed = service
        .automation_session_write(AutomationSessionWrite::Resume {
            request_id: RequestId::new("single-session-resume")?,
            session_id: second.clone(),
            expected_sequence: paused.sequence,
        })
        .await?;
    assert_eq!(resumed.session.state, AutomationSessionState::Running);
    serve(&[latest, minutes(1)]);
    past_the_recorded_second().await;
    seed_fresh_book_100m(&service)?;
    let decided = service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await;
    let session_for_read = second.clone();
    let bars = database
        .call("test_read_resumed_bars", move |store| {
            store.automation_test_intent_actions(&session_for_read)
        })
        .await?;
    assert_eq!(
        bars.last(),
        Some(&("BUY".to_owned(), None)),
        "{bars:?} {decided:?}"
    );
    assert_eq!(venue_state_counts(&venue_state).0, 2, "{decided:?}");

    let _ = stop_http.send(());
    http_server.await??;
    drop(service);
    drop(control);
    owner.shutdown()?;
    drop(root);
    Ok(())
}

/// Coins a STOPPED session still holds on its market block a new LIVE Start
/// there: two sessions holding coins on one market cannot be reached. The
/// Start is refused with the cause and the way out, and is accepted once the
/// stopped session's position record is released.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one LIVE journey: a holder buys and stops, a Start is refused, the release lets it in"
)]
async fn a_live_start_waits_for_a_stopped_holders_release_on_its_market() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    {
        let mut state = venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.quote_free = Decimal::from(350_000);
        state.fixed_fill_volume = Some(Decimal::new(2, 3));
    }
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let close = first_post_start_close(UtcTimestamp(
        UtcTimestamp::now().0 - chrono::Duration::seconds(5),
    ))
    .1;
    let write = crate::contracts::PolicyWrite::Create {
        request_id: RequestId::new("stopped-holder-policy")?,
        definition: live_policy_definition_at(0.6),
    };
    let created_at = UtcTimestamp(close.0 - chrono::Duration::minutes(5));
    let policy = database
        .call("test_create_stopped_holder_policy", move |store| {
            store.write_policy(&write, created_at)
        })
        .await?
        .snapshot;
    let mut risk = live_risk()?;
    risk.max_order_notional_krw = QuoteAmount::new(Decimal::from(300_000))?;
    risk.max_asset_exposure_krw = QuoteAmount::new(Decimal::from(300_000))?;
    let started_at = UtcTimestamp(close.0 - chrono::Duration::seconds(30));

    // The holder buys 0.002 BTC and is stopped holding it.
    let (holder, _) = start_live_session(
        &database,
        &policy,
        started_at,
        LiveStart {
            request_id: "stopped-holder-start",
            ..LiveStart::new(risk.clone())
        },
    )
    .await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    seed_causal_buy_at(&database, &policy, &holder, close, 100_000_000).await?;
    let mut passes = Vec::new();
    for _ in 0..4 {
        past_the_recorded_second().await;
        seed_fresh_book_100m(&service)?;
        passes.push(
            service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await,
        );
    }
    let ledger = read_ledger(&service, &holder).await?;
    assert_eq!(
        ledger["orders"][0]["state"], "FILLED",
        "{ledger} {passes:?}"
    );
    let stopped = service
        .automation_session_write(AutomationSessionWrite::Stop {
            request_id: RequestId::new("stopped-holder-stop")?,
            session_id: holder.clone(),
            expected_sequence: read_session(&service, &holder).await?.sequence,
        })
        .await?;
    assert_eq!(stopped.session.state, AutomationSessionState::Stopped);

    // A new LIVE session on the same market is refused with the cause.
    let refused = start_live_session(
        &database,
        &policy,
        started_at,
        LiveStart {
            request_id: "stopped-holder-refused-start",
            ..LiveStart::new(risk.clone())
        },
    )
    .await;
    let message = refused
        .err()
        .map(|error| error.to_string())
        .unwrap_or_default();
    assert!(
        message.contains(&format!(
            "LIVE_MARKET_HELD_BY_STOPPED_SESSION: session {holder} still holds 0.002 BTC on KRW-BTC"
        )),
        "{message}"
    );

    // Released, the stopped session holds no record and the Start is accepted.
    let released = service
        .release_session_position(
            crate::contracts::AutomationPositionReleaseRequest {
                request_id: RequestId::new("stopped-holder-release")?,
                session_id: holder.clone(),
                expected_quantity: AssetQuantity::new(Decimal::new(2, 3))?,
                reason: "kept on the exchange by hand".into(),
            },
            crate::control_services::OperatorApprovalIssuer::claim()?.approve(),
        )
        .await?;
    assert_eq!(released.quantity.get(), Decimal::new(2, 3));
    let (accepted, _) = start_live_session(
        &database,
        &policy,
        started_at,
        LiveStart {
            request_id: "stopped-holder-accepted-start",
            ..LiveStart::new(risk)
        },
    )
    .await?;
    assert_eq!(
        read_session(&service, &accepted).await?.state,
        AutomationSessionState::Running
    );

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// A deposit does not change an allocated strategy's size. The deposit is
/// acknowledged automatically and the session keeps RUNNING, but its entry is
/// sized on its 100,000 KRW allocation, not on the inflated account, and the
/// position it then holds still weighs its target after a further deposit, so
/// the deposit neither buys more nor trims it.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one LIVE journey: an allocated entry after a deposit, then the held weight after another"
)]
async fn a_deposit_does_not_change_an_allocated_sessions_size() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .quote_free = Decimal::from(350_000);
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let close = first_post_start_close(UtcTimestamp(
        UtcTimestamp::now().0 - chrono::Duration::seconds(5),
    ))
    .1;
    let write = crate::contracts::PolicyWrite::Create {
        request_id: RequestId::new("allocated-size-policy")?,
        definition: live_policy_definition_at(0.6),
    };
    let created_at = UtcTimestamp(close.0 - chrono::Duration::minutes(5));
    let policy = database
        .call("test_create_allocated_size_policy", move |store| {
            store.write_policy(&write, created_at)
        })
        .await?
        .snapshot;
    let mut risk = live_risk()?;
    risk.max_order_notional_krw = QuoteAmount::new(Decimal::from(300_000))?;
    risk.max_asset_exposure_krw = QuoteAmount::new(Decimal::from(300_000))?;
    let (session_id, _) = start_live_session(
        &database,
        &policy,
        UtcTimestamp(close.0 - chrono::Duration::seconds(30)),
        LiveStart {
            request_id: "allocated-size-start",
            ..LiveStart::new(risk)
        },
    )
    .await?;
    let session = session_id.clone();
    database
        .call("test_allocate_100000", move |store| {
            store
                .connection
                .execute(
                    "UPDATE automation_strategy_capital_allocations \
                     SET allocated_amount_krw='100000' WHERE session_id=?1",
                    [session.as_str()],
                )
                .map_err(|e| crate::contracts::LabError::Internal(e.to_string()))
        })
        .await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let deposit = |amount: i64| {
        venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .quote_free += Decimal::from(amount);
    };

    deposit(10_000_000);
    past_the_recorded_second().await;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    assert_eq!(
        read_session(&service, &session_id).await?.state,
        AutomationSessionState::Running
    );
    // Weight 0.6 of the 100,000 allocation, not of 10,350,000.
    seed_causal_buy_at(&database, &policy, &session_id, close, 100_000_000).await?;
    let mut passes = Vec::new();
    for _ in 0..4 {
        past_the_recorded_second().await;
        seed_fresh_book_100m(&service)?;
        passes.push(
            service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await,
        );
    }
    let ledger = read_ledger(&service, &session_id).await?;
    assert_eq!(
        ledger["orders"][0]["state"], "FILLED",
        "{ledger} {passes:?}"
    );
    assert_eq!(
        ledger["orders"][0]["requested_notional_krw"], "60000",
        "{ledger}"
    );

    deposit(5_000_000);
    past_the_recorded_second().await;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let mark = PriceKrw::new(Decimal::from(100_000_000))?;
    let position = service
        .read_account_position(&session_id, mark, UtcTimestamp::now())
        .await?;
    let target = Weight::new(Decimal::new(6, 1))?;
    assert_eq!(position.actual_weight, target);
    assert_eq!(
        super::super::decision::action_for_target(target, position.actual_weight),
        "HOLD"
    );
    assert!(super::super::admission::plan_order(target, &position, mark)?.is_none());

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// The first real fill (2026-12-10) left its session fenced for an order readback.
/// The recovery needs a fresh mark, and the fenced session neither reached the bar
/// batch nor advanced its cursor, so it stayed fenced with the position held.
#[tokio::test]
async fn an_order_readback_fence_saves_new_bars_and_clears_once_the_order_is_read() -> TestResult {
    use axum::http::StatusCode;

    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;

    // The decision bar is one minute old; the provider already has the next one.
    let newest = first_post_start_close(UtcTimestamp::now()).1;
    let close_time = UtcTimestamp(newest.0 - chrono::Duration::minutes(1));
    let row = |close: UtcTimestamp| {
        let open = close.0 - chrono::Duration::minutes(1);
        serde_json::json!({
            "market": MARKET,
            "candle_date_time_utc": open.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "opening_price": 10000,
            "high_price": 10000,
            "low_price": 10000,
            "trade_price": 10000,
            "candle_acc_trade_volume": 1,
            "candle_acc_trade_price": 10000
        })
    };
    let candle_body = serde_json::json!([row(newest), row(close_time)]).to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().fallback(move || {
        let body = candle_body.clone();
        async move {
            (
                StatusCode::OK,
                [("Remaining-Req", "group=candle; min=1800; sec=59")],
                body,
            )
        }
    });
    let (stop_http, stopped_http) = tokio::sync::oneshot::channel::<()>();
    let http_server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped_http.await;
            })
            .await
    });
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        venue_state,
        risk_guard,
        Some(backcraft_market::market_data::UpbitClient::synthetic_local(
            &format!("http://{address}"),
        )?),
    )?;

    // The decision bar stays fresh for the admission only, so the mark is stale
    // by the time the order has been read back.
    let age = (UtcTimestamp::now().0 - close_time.0).num_seconds();
    let mut risk = live_risk()?;
    risk.max_feed_age_seconds = u32::try_from(age + 3)?;
    let started_at = UtcTimestamp(close_time.0 - chrono::Duration::seconds(30));
    let policy = create_policy(&database, started_at).await?;
    let (session_id, _) =
        start_live_session(&database, &policy, started_at, LiveStart::new(risk)).await?;
    service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
    seed_fresh_book(&service)?;
    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    tokio::time::sleep(std::time::Duration::from_secs(4)).await;
    let ledger = read_ledger(&service, &session_id).await?;
    let identifier = AutomationOrderIdentifier::new(
        ledger["orders"][0]["client_identifier"]
            .as_str()
            .ok_or("sent order missing")?
            .to_owned(),
    )?;
    service
        .mark_order_needs_reconciliation(&identifier, "synthetic refused readback")
        .await?;
    let fenced = read_session(&service, &session_id).await?;
    assert_eq!(
        fenced.recovery_reason.as_deref(),
        Some("ORDER_READBACK_REQUIRED")
    );

    // Account reads are second-stamped: each tick must read after the fee it recorded.
    for _ in 0..6 {
        past_the_recorded_second().await;
        service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
    }
    let cleared = read_session(&service, &session_id).await?;
    assert_eq!(cleared.recovery_reason, None, "{cleared:?}");
    assert_eq!(cleared.state, AutomationSessionState::Running);
    assert_eq!(cleared.last_finalized_candle_at, Some(newest));

    let _sent = stop_http.send(());
    http_server.await??;
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

/// A hand sale is acknowledged from a new session's candles, while the account
/// difference keeps private recovery closed. Refusing that start deadlocked the
/// account, and the refusal was not recorded, so a restart replayed it.
#[tokio::test]
async fn a_live_start_is_admitted_while_private_recovery_is_closed_and_never_replayed() -> TestResult
{
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::new(Mutex::new(SyntheticVenueState::new())),
        risk_guard,
        None,
    )?;
    let fence = service
        .inner
        .automation_live_venue
        .private_readiness_fence();
    fence.invalidate_for_recovery(fence.generation())?;
    assert!(!fence.is_ready());
    let policy = create_policy(&database, UtcTimestamp::now()).await?;
    let start = |request_id: &str| -> TestResult<AutomationSessionWrite> {
        Ok(AutomationSessionWrite::Start {
            request_id: RequestId::new(request_id)?,
            policy_ref: policy.reference.clone(),
            market: MarketId::parse_upbit(MARKET)?,
            decision_interval: CandleInterval::M1,
            mode: AutomationSessionMode::Live,
            risk: live_risk()?,
            active_from: None,
            active_until: None,
            approval_id: None,
        })
    };

    // Admitted before a restart but never applied.
    let stale = start("synthetic-stale-start")?;
    let account = service
        .automation_venue(AutomationSessionMode::Live)
        .account_identity();
    database
        .call("test_admit_unapplied_start", move |store| {
            store.automation_begin_request(&stale, Some(&account), UtcTimestamp::now())
        })
        .await?;
    service.recover_pending_automation_requests().await?;
    let pending = database
        .call("test_pending_after_recovery", |store| {
            store.automation_pending_lifecycle_requests(10)
        })
        .await?;
    assert!(pending.is_empty());

    let mut recovery_start = start("synthetic-start-during-recovery")?;
    let recovery_account = service
        .automation_venue(AutomationSessionMode::Live)
        .account_identity();
    let policy_for_appr = policy.clone();
    let start_for_appr = recovery_start.clone();
    let approval_id = database
        .call("test_reg_appr_during_recovery", move |store| {
            backcraft_storage::storage::test_support::register_matching_live_approval_for_test(
                store,
                &recovery_account,
                &policy_for_appr,
                &start_for_appr,
                UtcTimestamp::now(),
            )
        })
        .await?;
    if let AutomationSessionWrite::Start {
        approval_id: slot, ..
    } = &mut recovery_start
    {
        *slot = Some(approval_id);
    }
    let started = service.write_automation_session(recovery_start).await?;
    assert_eq!(started.session.state, AutomationSessionState::Running);

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

async fn read_protection(
    service: &JobService,
    session_id: &AutomationSessionId,
) -> TestResult<crate::contracts::AutomationProtectionAvailability> {
    let raw = service
        .automation_session_query(AutomationSessionQuery::Dashboard {
            session_id: session_id.clone(),
            kst_date: None,
        })
        .await?;
    let dashboard: crate::contracts::AutomationOperationalDashboard = serde_json::from_value(raw)?;
    Ok(dashboard
        .protection_availability
        .ok_or("LIVE dashboard omitted protection_availability")?)
}

struct ProtectionLiveFixture {
    root: TestRoot,
    owner: DatabaseOwner,
    database: DatabaseHandle,
    risk_guard_control: Arc<backcraft_upbit::upbit::risk::RiskGuardController>,
    control: TradingControlService,
    live_control: LiveOrderControlService,
    venue_state: Arc<Mutex<SyntheticVenueState>>,
    service: JobService,
    session_id: AutomationSessionId,
}

impl ProtectionLiveFixture {
    async fn start(max_balance_age_seconds: u32, enable_req: &str) -> TestResult<Self> {
        let root = TestRoot::new()?;
        let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
        let database = owner.handle();
        let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
        let risk_guard_control = Arc::new(risk_guard_control);
        let control = start_live_control(database.clone(), Arc::clone(&risk_guard_control)).await?;
        let (gate, gate_control) = LiveOrderSendGate::new_disabled();
        let live_control = LiveOrderControlService::new(
            database.clone(),
            LiveExecutionPolicy::OperatorEnabled,
            Some(Arc::new(gate_control)),
            ExchangeReadMode::Mock,
        );
        assert!(
            set_live_order_sending(&live_control, LiveOrderControlAction::Enable, enable_req)
                .await?
                .live_trading_enabled
        );
        let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
        let adapter: Arc<dyn VenueAdapter> = Arc::new(SyntheticLiveVenue::new(venue_state.clone()));
        let mut service = live_service_over(
            database.clone(),
            root.0.clone(),
            None,
            adapter,
            UpbitPrivateClient::new_mock_with_policy_and_send_gate(
                LiveExecutionPolicy::OperatorEnabled,
                gate.clone(),
            ),
            risk_guard,
        )?;
        Arc::get_mut(&mut service.inner)
            .expect("unique test service")
            .automation_live_venue = UpbitPrivateClient::loopback_fixture_with_send_gate(
            "http://127.0.0.1:1",
            LiveExecutionPolicy::OperatorEnabled,
            gate,
        )?;

        let close_time = first_post_start_close(UtcTimestamp::now()).1;
        let started_at = UtcTimestamp(close_time.0 - chrono::Duration::seconds(30));
        let policy = create_policy(&database, started_at).await?;
        let mut risk = live_risk()?;
        risk.hard_stop_loss_bps = Some(500);
        risk.max_balance_age_seconds = max_balance_age_seconds;
        risk.max_orders_per_interval = 4;
        let (session_id, _) =
            start_live_session(&database, &policy, started_at, LiveStart::new(risk)).await?;
        service
            .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
            .await?;
        seed_causal_live_buy(&database, &policy, &session_id, close_time).await?;
        seed_fresh_book(&service)?;
        Ok(Self {
            root,
            owner,
            database,
            risk_guard_control,
            control,
            live_control,
            venue_state,
            service,
            session_id,
        })
    }

    async fn reconcile_buy_fills(&self, passes: usize) -> TestResult {
        for _ in 0..passes {
            self.service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await?;
        }
        past_the_recorded_second().await;
        self.service
            .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
            .await?;
        Ok(())
    }

    async fn set_db_rules_observed_at(&self, observed_at: UtcTimestamp) -> TestResult {
        let session_id = self.session_id.clone();
        self.database
            .call("test_set_order_rules_observed_at", move |store| {
                let mut rules: backcraft_engine::automation::VerifiedMarketRules =
                    serde_json::from_str(
                        &store
                            .connection
                            .query_row(
                                "SELECT rules_snapshot_json FROM automation_orders WHERE session_id=?1 LIMIT 1",
                                [session_id.as_str()],
                                |row| row.get::<_, String>(0),
                            )
                            .map_err(|e| crate::contracts::LabError::Internal(e.to_string()))?,
                    )?;
                rules.observed_at_utc = observed_at;
                let raw = serde_json::to_string(&rules)?;
                store
                    .connection
                    .execute(
                        "UPDATE automation_orders SET rules_snapshot_json=?1 WHERE session_id=?2",
                        rusqlite::params![raw, session_id.as_str()],
                    )
                    .map_err(|e| crate::contracts::LabError::Internal(e.to_string()))?;
                Ok(())
            })
            .await?;
        Ok(())
    }

    fn finish(self) -> TestResult {
        let Self {
            root,
            owner,
            database,
            control,
            live_control,
            service,
            ..
        } = self;
        drop(service);
        drop(live_control);
        drop(control);
        drop(database);
        owner.shutdown()?;
        drop(root);
        Ok(())
    }
}

/// Holding a LIVE position past `max_balance_age_seconds` without placing a new
/// order must refresh cached exchange rules instead of degrading permanently to
/// `ORDER_RULES_UNKNOWN`, and an inactive market response must invalidate the
/// cache immediately without falling back to an older order snapshot.
#[tokio::test]
async fn live_protection_refreshes_market_rules_while_holding_and_invalidates_on_closed_market()
-> TestResult {
    use crate::contracts::{
        AutomationProtectionBlocker as Blocker, AutomationProtectionStatus as Status,
    };

    let fx = ProtectionLiveFixture::start(60, "enable-protection-refresh").await?;
    fx.reconcile_buy_fills(3).await?;

    // Age the saved order's rules snapshot past `max_balance_age_seconds` and
    // drop the in-memory cache to simulate holding beyond 60s / after restart.
    fx.set_db_rules_observed_at(UtcTimestamp(
        UtcTimestamp::now().0 - chrono::Duration::seconds(120),
    ))
    .await?;
    fx.service
        .inner
        .live_market_rules
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();

    let before_refresh = read_protection(&fx.service, &fx.session_id).await?;
    assert!(before_refresh.hard_stop_configured);
    assert!(
        before_refresh
            .blockers
            .contains(&Blocker::OrderRulesUnknown)
    );

    let calls_before = fx
        .venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .order_chance_calls;
    fx.service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    let calls_after = fx
        .venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .order_chance_calls;
    assert_eq!(calls_after, calls_before + 1);

    let after_refresh = read_protection(&fx.service, &fx.session_id).await?;
    assert!(!after_refresh.blockers.contains(&Blocker::OrderRulesUnknown));
    assert_eq!(after_refresh.status, Status::Blocked);
    assert_eq!(after_refresh.blockers, [Blocker::MarketNotReady]);

    // Suspend the market and force the next refresh past cooldown: even if the
    // DB snapshot were fresh, invalidation must fail closed immediately.
    fx.venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .market_state = "closed";
    fx.set_db_rules_observed_at(UtcTimestamp::now()).await?;
    {
        let mut cache = fx
            .service
            .inner
            .live_market_rules
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let expired = UtcTimestamp(UtcTimestamp::now().0 - chrono::Duration::seconds(40));
        for entry in cache.values_mut() {
            entry.last_attempt_at = expired;
            if let Some(crate::jobs::LiveMarketRulesState::Verified(rules)) = &mut entry.state {
                rules.observed_at_utc = expired;
            }
        }
    }
    fx.service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    let suspended = read_protection(&fx.service, &fx.session_id).await?;
    assert!(suspended.blockers.contains(&Blocker::OrderRulesUnknown));
    fx.finish()
}

/// Runtime protection projection reflects unresolved orders, feed/private
/// outages, live-send OFF, emergency stop, expired active window while holding,
/// and restart reconciliation against real storage and controls.
#[tokio::test]
async fn live_protection_dashboard_reports_outage_control_and_window_gates_end_to_end() -> TestResult
{
    use crate::contracts::{
        AutomationProtectionBlocker as Blocker, AutomationProtectionStatus as Status,
    };

    let fx = ProtectionLiveFixture::start(3_600, "enable-protection-outages").await?;

    // 1. Unresolved venue order: qty is still 0, must report UNKNOWN (not NO_POSITION).
    fx.service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    let unresolved = read_protection(&fx.service, &fx.session_id).await?;
    assert_eq!(unresolved.status, Status::Unknown);
    assert_eq!(unresolved.blockers, [Blocker::UnresolvedOrders]);
    assert_eq!(
        unresolved
            .strategy_quantity
            .map(crate::contracts::AssetQuantity::get),
        Some(Decimal::ZERO)
    );

    fx.reconcile_buy_fills(2).await?;

    // 2. While private stream is ready, set a short active window that expires
    // while holding BTC: the session stays RUNNING and stop-loss remains armed.
    let current = read_session(&fx.service, &fx.session_id).await?;
    let window_end = chrono::DateTime::from_timestamp(UtcTimestamp::now().0.timestamp() + 2, 0)
        .map(UtcTimestamp)
        .ok_or("whole-second window end out of range")?;
    let _updated = fx
        .service
        .write_automation_session(AutomationSessionWrite::SetWindow {
            request_id: RequestId::new("protection-expire-window")?,
            session_id: fx.session_id.clone(),
            expected_sequence: current.sequence,
            active_from: None,
            active_until: Some(window_end),
        })
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(2_100)).await;
    fx.service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    let still_running = read_session(&fx.service, &fx.session_id).await?;
    assert_eq!(still_running.state, AutomationSessionState::Running);
    assert_eq!(still_running.active_until, Some(window_end));
    let after_window = read_protection(&fx.service, &fx.session_id).await?;
    assert!(after_window.hard_stop_configured);
    assert!(!after_window.blockers.contains(&Blocker::PrivateNotReady));
    assert!(!after_window.blockers.contains(&Blocker::SessionNotRunning));
    assert!(!after_window.blockers.contains(&Blocker::TriggerUnavailable));
    assert!(after_window.blockers.contains(&Blocker::MarketNotReady));

    // 3. Private stream only fails (real readiness fence closes).
    let fence = fx
        .service
        .inner
        .automation_live_venue
        .private_readiness_fence();
    fence.invalidate_for_recovery(fence.generation())?;
    let private_down = read_protection(&fx.service, &fx.session_id).await?;
    assert_eq!(private_down.status, Status::Blocked);
    assert!(private_down.blockers.contains(&Blocker::MarketNotReady));
    assert!(private_down.blockers.contains(&Blocker::PrivateNotReady));

    // 4. Live send switch OFF.
    set_live_order_sending(
        &fx.live_control,
        LiveOrderControlAction::Disable,
        "disable-protection-outages",
    )
    .await?;
    let send_off = read_protection(&fx.service, &fx.session_id).await?;
    assert_eq!(send_off.status, Status::Blocked);
    assert!(send_off.blockers.contains(&Blocker::LiveSendDisabled));

    // 5. Emergency stop latched.
    let _emergency_token = fx.risk_guard_control.latch_order_admission(true);
    let emergency = read_protection(&fx.service, &fx.session_id).await?;
    assert_eq!(emergency.status, Status::Blocked);
    assert!(emergency.blockers.contains(&Blocker::EmergencyStop));

    // 6. Process restart reconciliation fences the session.
    fx.database
        .call("test_restart_reconciliation_for_protection", |store| {
            store.automation_require_restart_reconciliation(UtcTimestamp::now())
        })
        .await?;
    let restarted = read_protection(&fx.service, &fx.session_id).await?;
    assert_eq!(restarted.status, Status::Blocked);
    assert!(restarted.blockers.contains(&Blocker::SessionNotRunning));
    assert!(
        restarted
            .blockers
            .contains(&Blocker::ReconciliationRequired)
    );
    fx.finish()
}

/// A LIVE session that holds its filled entry and is fenced for a KRW
/// withdrawal it cannot explain, or paused (see [`HoldShape`]). The served
/// candles are swapped between passes: the entry bar first, then later bars
/// one at a time.
struct FencedHoldFixture {
    root: TestRoot,
    owner: DatabaseOwner,
    database: DatabaseHandle,
    control: TradingControlService,
    live_control: LiveOrderControlService,
    venue_state: Arc<Mutex<SyntheticVenueState>>,
    service: JobService,
    session_id: AutomationSessionId,
    candles: Arc<Mutex<String>>,
    policy: FrozenPolicyRevision,
    entry_close: UtcTimestamp,
    bought_volume: Decimal,
    stop_http: tokio::sync::oneshot::Sender<()>,
    http_server: tokio::task::JoinHandle<std::io::Result<()>>,
}

/// The protective-scope shape a [`FencedHoldFixture`] holds its entry in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HoldShape {
    /// `NEEDS_RECONCILIATION` for the account flow.
    Fenced,
    /// An explicit Pause: PAUSED with no recovery reason.
    Paused,
    /// Fenced, then an explicit Pause: PAUSED with the flow reason.
    PausedUnderFence,
}

impl FencedHoldFixture {
    async fn start() -> TestResult<Self> {
        Self::start_with(HoldShape::Fenced).await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one LIVE setup from send gate and candle server through a filled entry to the flow fence"
    )]
    async fn start_with(shape: HoldShape) -> TestResult<Self> {
        use axum::http::StatusCode;

        let root = TestRoot::new()?;
        let owner = DatabaseOwner::open_with_live_order_control(root.0.clone(), true)?;
        let database = owner.handle();
        let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
        let control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
        let (gate, gate_control) = LiveOrderSendGate::new_disabled();
        let live_control = LiveOrderControlService::new(
            database.clone(),
            LiveExecutionPolicy::OperatorEnabled,
            Some(Arc::new(gate_control)),
            ExchangeReadMode::Mock,
        );
        assert!(
            set_live_order_sending(
                &live_control,
                LiveOrderControlAction::Enable,
                "fenced-enable"
            )
            .await?
            .live_trading_enabled
        );
        // Keep the journey on one UTC day and inside its first fresh bars.
        let into_day = UtcTimestamp::now().0.timestamp().rem_euclid(86_400);
        if into_day < 240 {
            tokio::time::sleep(std::time::Duration::from_secs(
                u64::try_from(240 - into_day).unwrap_or(240),
            ))
            .await;
        }
        // Three closed bars: the entry, the fenced stop bar and one after it.
        let last_close = first_post_start_close(UtcTimestamp(
            UtcTimestamp::now().0 - chrono::Duration::seconds(5),
        ))
        .1;
        let entry_close = UtcTimestamp(last_close.0 - chrono::Duration::minutes(2));
        let started_at = UtcTimestamp(entry_close.0 - chrono::Duration::seconds(30));
        let candles = Arc::new(Mutex::new(
            serde_json::json!([candle_json(entry_close, 10_000)]).to_string(),
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let served = Arc::clone(&candles);
        let app = axum::Router::new().fallback(move || {
            let body = served
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            async move {
                (
                    StatusCode::OK,
                    [("Remaining-Req", "group=candle; min=1800; sec=59")],
                    body,
                )
            }
        });
        let (stop_http, stopped_http) = tokio::sync::oneshot::channel();
        let http_server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stopped_http.await;
                })
                .await
        });
        let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
        venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .venue_order_at = Some(UtcTimestamp(entry_close.0 + chrono::Duration::seconds(30)));
        let adapter: Arc<dyn VenueAdapter> = Arc::new(SyntheticLiveVenue::new(venue_state.clone()));
        let mut service = live_service_over(
            database.clone(),
            root.0.clone(),
            Some(backcraft_market::market_data::UpbitClient::synthetic_local(
                &format!("http://{address}"),
            )?),
            adapter,
            UpbitPrivateClient::new_mock_with_policy_and_send_gate(
                LiveExecutionPolicy::OperatorEnabled,
                gate.clone(),
            ),
            risk_guard,
        )?;
        Arc::get_mut(&mut service.inner)
            .expect("unique test service")
            .automation_live_venue = UpbitPrivateClient::loopback_fixture_with_send_gate(
            "http://127.0.0.1:1",
            LiveExecutionPolicy::OperatorEnabled,
            gate,
        )?;
        let policy = create_policy(&database, started_at).await?;
        let mut risk = live_risk()?;
        risk.hard_stop_loss_bps = Some(300);
        risk.max_orders_per_interval = 4;
        let (session_id, _) =
            start_live_session(&database, &policy, started_at, LiveStart::new(risk)).await?;
        {
            let _baseline_read =
                crate::jobs::automation_service::pinned_read_and_reconcile_clock::pin(
                    UtcTimestamp(entry_close.0 + chrono::Duration::seconds(10)),
                );
            service
                .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
                .await?;
        }
        seed_causal_live_buy(&database, &policy, &session_id, entry_close).await?;
        seed_fresh_book(&service)?;
        // Send the entry and book both of its trades.
        for _ in 0..4 {
            past_the_recorded_second().await;
            let _ = service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await;
        }
        let ledger = read_ledger(&service, &session_id).await?;
        assert_eq!(ledger["orders"][0]["state"], "FILLED", "{ledger}");
        let bought_volume = venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .base_free;
        assert!(bought_volume > Decimal::ZERO);

        if shape != HoldShape::Paused {
            // An unexplained KRW withdrawal fences the session; its coins match.
            past_the_recorded_second().await;
            venue_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .quote_free -= Decimal::from(100_000);
            let fenced = service
                .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
                .await;
            assert!(is_flow_fence(&fenced), "{fenced:?}");
        }
        if shape != HoldShape::Fenced {
            let current = read_session(&service, &session_id).await?;
            service
                .automation_session_write(AutomationSessionWrite::Pause {
                    request_id: RequestId::new("fenced-owner-pause")?,
                    session_id: session_id.clone(),
                    expected_sequence: current.sequence,
                })
                .await?;
        }
        let fx = Self {
            root,
            owner,
            database,
            control,
            live_control,
            venue_state,
            service,
            session_id,
            candles,
            policy,
            entry_close,
            bought_volume,
            stop_http,
            http_server,
        };
        fx.assert_shape(shape).await?;
        Ok(fx)
    }

    /// Serve the entry bar and then `later_lows.len()` bars after it, newest
    /// first, and run one pass.
    async fn pass_with_bars(
        &self,
        later_lows: &[i64],
    ) -> TestResult<Result<(), crate::contracts::LabError>> {
        self.serve_bars(later_lows).await;
        Ok(self
            .service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await)
    }

    /// As [`Self::pass_with_bars`], for the held session alone.
    async fn pass_holder_only(
        &self,
        later_lows: &[i64],
    ) -> TestResult<Result<(), crate::contracts::LabError>> {
        self.serve_bars(later_lows).await;
        let mut record = self
            .service
            .load_runtime_record(&self.session_id, UtcTimestamp::now())
            .await?;
        Ok(self.service.process_automation_record(&mut record).await)
    }

    async fn serve_bars(&self, later_lows: &[i64]) {
        let mut bars = vec![candle_json(self.entry_close, 10_000)];
        for (offset, low) in (1..).zip(later_lows) {
            bars.push(candle_json(
                UtcTimestamp(self.entry_close.0 + chrono::Duration::minutes(offset)),
                *low,
            ));
        }
        bars.reverse();
        *self
            .candles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            serde_json::Value::Array(bars).to_string();
        past_the_recorded_second().await;
    }

    fn sell_volumes(&self) -> Vec<Decimal> {
        self.venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sell_volumes
            .clone()
    }

    fn submit_count(&self) -> usize {
        self.venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .submit_count
    }

    async fn last_intent(&self) -> TestResult<(String, String, serde_json::Value)> {
        let session = self.session_id.clone();
        let intents = self
            .database
            .call("test_read_fenced_intents", move |store| {
                store.automation_test_intent_outcomes(&session)
            })
            .await?;
        let (action, state, evaluation, _) = intents.last().cloned().ok_or("an intent")?;
        Ok((action, state, evaluation))
    }

    async fn assert_still_fenced(&self) -> TestResult {
        self.assert_shape(HoldShape::Fenced).await
    }

    /// Neither the fence nor the pause is cleared or advanced by the stop.
    async fn assert_shape(&self, shape: HoldShape) -> TestResult {
        let session = read_session(&self.service, &self.session_id).await?;
        let expected = match shape {
            HoldShape::Fenced => (
                AutomationSessionState::NeedsReconciliation,
                Some(FLOW_FENCE),
            ),
            HoldShape::Paused => (AutomationSessionState::Paused, None),
            HoldShape::PausedUnderFence => (AutomationSessionState::Paused, Some(FLOW_FENCE)),
        };
        assert_eq!(
            (session.state, session.recovery_reason.as_deref()),
            expected
        );
        Ok(())
    }

    async fn finish(self) -> TestResult {
        let _ = self.stop_http.send(());
        self.http_server.await??;
        drop(self.service);
        drop(self.live_control);
        drop(self.control);
        drop(self.database);
        self.owner.shutdown()?;
        drop(self.root);
        Ok(())
    }
}

/// Owner decision 2026-12-16: the account-flow fence stays up, and the hard
/// stop keeps running under it. A breach sells the session's own coins and
/// nothing else; the fence is neither cleared nor advanced.
#[tokio::test]
async fn a_breached_stop_under_the_account_flow_fence_sells_the_sessions_own_coins() -> TestResult {
    let fx = FencedHoldFixture::start().await?;
    let submits = fx.submit_count();
    let outcome = fx.pass_with_bars(&[9_000]).await?;
    assert_eq!(fx.sell_volumes(), vec![fx.bought_volume], "{outcome:?}");
    assert_eq!(fx.submit_count(), submits + 1, "only the protective sell");
    let (action, _, evaluation) = fx.last_intent().await?;
    assert_eq!(action, "SELL");
    assert!(
        evaluation["protective_exit_under_fence"].is_object(),
        "{evaluation}"
    );
    assert!(
        evaluation["hard_stop_loss_breached"].is_object(),
        "{evaluation}"
    );
    fx.assert_still_fenced().await?;
    fx.finish().await
}

/// The emergency latch holds under the fence: a breach sends nothing.
#[tokio::test]
async fn a_breached_stop_under_the_fence_sends_nothing_while_the_emergency_latch_holds()
-> TestResult {
    let fx = FencedHoldFixture::start().await?;
    let current = fx
        .control
        .execute(TradingControlRequest {
            action: TradingControlAction::Status,
            request_id: None,
            expected_sequence: None,
            approval_token: None,
        })
        .await?;
    let latched = fx
        .control
        .execute(TradingControlRequest {
            action: TradingControlAction::EmergencyStop,
            request_id: Some("fenced-emergency".into()),
            expected_sequence: Some(current.sequence),
            approval_token: None,
        })
        .await?;
    assert!(latched.emergency_latched);
    let submits = fx.submit_count();
    let outcome = fx.pass_with_bars(&[9_000]).await?;
    assert_eq!(fx.submit_count(), submits, "{outcome:?}");
    let (action, _, evaluation) = fx.last_intent().await?;
    assert_eq!(action, "HOLD", "{evaluation}");
    assert_eq!(
        evaluation["protective_stop_under_fence"]["reason"],
        "EMERGENCY_LATCH_OR_LIVE_GRANT_INACTIVE",
        "{evaluation}"
    );
    fx.assert_still_fenced().await?;
    fx.finish().await
}

/// Without a breach the fenced bar stays a HOLD: no sell and no buy.
#[tokio::test]
async fn an_unbreached_stop_under_the_fence_holds_and_sends_nothing() -> TestResult {
    let fx = FencedHoldFixture::start().await?;
    let submits = fx.submit_count();
    let outcome = fx.pass_with_bars(&[9_800]).await?;
    assert_eq!(fx.submit_count(), submits, "{outcome:?}");
    let (action, _, evaluation) = fx.last_intent().await?;
    assert_eq!(action, "HOLD", "{evaluation}");
    assert_eq!(
        evaluation["protective_stop_under_fence"]["breached"], false,
        "{evaluation}"
    );
    fx.assert_still_fenced().await?;
    fx.finish().await
}

/// While an own order on the market is unresolved (here the protective sell
/// whose reply was lost), a further breach sends nothing more.
#[tokio::test]
async fn an_unresolved_order_under_the_fence_blocks_another_protective_sell() -> TestResult {
    let fx = FencedHoldFixture::start().await?;
    let first = fx.pass_with_bars(&[9_000]).await?;
    assert_eq!(fx.sell_volumes().len(), 1, "{first:?}");
    let submits = fx.submit_count();
    let second = fx.pass_with_bars(&[9_000, 8_500]).await?;
    assert_eq!(fx.submit_count(), submits, "{second:?}");
    assert_eq!(fx.sell_volumes().len(), 1);
    fx.assert_still_fenced().await?;
    fx.finish().await
}

/// The fence admits a sell only while the venue's coin total matches what
/// the fills booked: when the coins themselves moved, which coins are the
/// session's own is unknown, so the breached stop sells nothing.
#[tokio::test]
async fn a_breached_stop_under_the_fence_sells_nothing_once_the_coins_themselves_diverge()
-> TestResult {
    let fx = FencedHoldFixture::start().await?;
    fx.venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .base_free -= fx.bought_volume / Decimal::from(2);
    let submits = fx.submit_count();
    let outcome = fx.pass_with_bars(&[9_000]).await?;
    assert_eq!(fx.submit_count(), submits, "{outcome:?}");
    let (action, state, evaluation) = fx.last_intent().await?;
    assert_eq!(
        (action.as_str(), state.as_str()),
        ("SELL", "REJECTED"),
        "{evaluation}"
    );
    fx.assert_still_fenced().await?;
    fx.finish().await
}

/// Under the fence no periodic read is taken, so a recorded read short of
/// the session's own bought coins (a venue lagging its own buy fill) would
/// hold the stop until the operator acts. The stop takes one fresh read:
/// while the venue is still short the bar holds and sends nothing; once the
/// venue shows the coins the breach sells exactly the session's quantity.
#[tokio::test]
async fn a_fenced_stop_takes_one_fresh_read_past_a_read_short_of_its_own_coins() -> TestResult {
    let fx = FencedHoldFixture::start().await?;
    let set_base = |base: Decimal| {
        fx.venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .base_free = base;
    };
    set_base(Decimal::ZERO);
    past_the_recorded_second().await;
    let short = fx
        .service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await;
    assert!(short.is_err(), "{short:?}");
    fx.assert_still_fenced().await?;
    let submits = fx.submit_count();
    let persisting = fx.pass_with_bars(&[9_000]).await?;
    assert_eq!(fx.submit_count(), submits, "{persisting:?}");
    let (action, _, evaluation) = fx.last_intent().await?;
    assert_eq!(action, "HOLD", "{evaluation}");
    assert!(
        evaluation["protective_stop_under_fence"]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("below the ledger")),
        "{evaluation}"
    );

    set_base(fx.bought_volume);
    let outcome = fx.pass_with_bars(&[9_000, 9_000]).await?;
    assert_eq!(fx.sell_volumes(), vec![fx.bought_volume], "{outcome:?}");
    assert_eq!(fx.submit_count(), submits + 1, "only the protective sell");
    fx.assert_still_fenced().await?;
    fx.finish().await
}

/// Owner decision 2026-12-16: an explicit Pause keeps the hard stop (the AI
/// pauses around macro events and no one may be at the app). A breach sells
/// the session's own coins and the pause stays. The stop never consults the
/// book: a stale, thin one is only logged.
#[tokio::test]
async fn a_paused_session_keeps_its_hard_stop() -> TestResult {
    let fx = FencedHoldFixture::start_with(HoldShape::Paused).await?;
    seed_book(
        &fx.service,
        UtcTimestamp(UtcTimestamp::now().0 - chrono::Duration::minutes(10)),
        "0.00000001",
    )?;
    let submits = fx.submit_count();
    let outcome = fx.pass_with_bars(&[9_000]).await?;
    assert_eq!(fx.sell_volumes(), vec![fx.bought_volume], "{outcome:?}");
    assert_eq!(fx.submit_count(), submits + 1, "only the protective sell");
    let (action, state, evaluation) = fx.last_intent().await?;
    assert_eq!(action, "SELL", "{evaluation}");
    assert_ne!(state, "REJECTED", "{evaluation}");
    assert_eq!(
        evaluation["protective_exit_under_fence"]["fence_reason"], "SESSION_PAUSED",
        "{evaluation}"
    );
    fx.assert_shape(HoldShape::Paused).await?;
    fx.finish().await
}

/// An explicit Pause under the account-flow fence keeps the stop as well.
#[tokio::test]
async fn a_session_paused_under_the_fence_keeps_its_hard_stop() -> TestResult {
    let fx = FencedHoldFixture::start_with(HoldShape::PausedUnderFence).await?;
    let submits = fx.submit_count();
    let outcome = fx.pass_with_bars(&[9_000]).await?;
    assert_eq!(fx.sell_volumes(), vec![fx.bought_volume], "{outcome:?}");
    assert_eq!(fx.submit_count(), submits + 1, "only the protective sell");
    fx.assert_shape(HoldShape::PausedUnderFence).await?;
    fx.finish().await
}

/// The protective scope is storage's exactly: a pause or the flow fence of a
/// LIVE session. An own order whose venue state is unknown (order readback,
/// restart readback), STOPPED, FAULTED and MOCK keep no stop.
#[tokio::test]
async fn only_a_live_pause_or_the_flow_fence_is_in_the_protective_scope() -> TestResult {
    use AutomationSessionState::{Faulted, NeedsReconciliation, Paused, Running, Stopped};
    let fx = FencedHoldFixture::start_with(HoldShape::Paused).await?;
    let view = read_session(&fx.service, &fx.session_id).await?;
    let restart = "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";
    for (state, reason, mode, expected) in [
        (Paused, None, AutomationSessionMode::Live, true),
        (Paused, Some(FLOW_FENCE), AutomationSessionMode::Live, true),
        (
            NeedsReconciliation,
            Some(FLOW_FENCE),
            AutomationSessionMode::Live,
            true,
        ),
        (
            Paused,
            Some("ORDER_READBACK_REQUIRED"),
            AutomationSessionMode::Live,
            false,
        ),
        (Paused, Some(restart), AutomationSessionMode::Live, false),
        (
            NeedsReconciliation,
            Some("ORDER_READBACK_REQUIRED"),
            AutomationSessionMode::Live,
            false,
        ),
        (Stopped, None, AutomationSessionMode::Live, false),
        (Faulted, None, AutomationSessionMode::Live, false),
        (Running, None, AutomationSessionMode::Live, false),
        (Paused, None, AutomationSessionMode::Mock, false),
    ] {
        let mut shape = view.clone();
        shape.state = state;
        shape.recovery_reason = reason.map(str::to_owned);
        shape.mode = mode;
        assert_eq!(
            super::super::in_protective_scope(&shape),
            expected,
            "{state:?} {reason:?} {mode:?}"
        );
    }
    fx.finish().await
}

/// Strategies keep running through a deposit: the account read a paused
/// holder's stop takes is the ordinary one, so a pure KRW inflow is
/// acknowledged under its usual preconditions instead of fencing a sibling
/// RUNNING session on the account, and the breached stop is still sent.
#[tokio::test]
async fn a_deposit_seen_by_a_paused_holders_stop_leaves_a_running_sibling_running() -> TestResult {
    let fx = FencedHoldFixture::start_with(HoldShape::Paused).await?;
    // One active session per account market: the sibling trades KRW-ETH.
    let (sibling, _) = start_live_session(
        &fx.database,
        &fx.policy,
        UtcTimestamp::now(),
        LiveStart {
            request_id: "fenced-sibling-start",
            market: "KRW-ETH",
            ..LiveStart::new(read_session(&fx.service, &fx.session_id).await?.risk)
        },
    )
    .await?;
    fx.venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .quote_free += Decimal::from(50_000);
    let outcome = fx.pass_holder_only(&[9_000]).await?;
    assert_eq!(fx.sell_volumes(), vec![fx.bought_volume], "{outcome:?}");
    let sibling_view = read_session(&fx.service, &sibling).await?;
    assert_eq!(
        (sibling_view.state, sibling_view.recovery_reason.as_deref()),
        (AutomationSessionState::Running, None),
        "{outcome:?}"
    );
    fx.assert_shape(HoldShape::Paused).await?;
    let acknowledgements: i64 = fx
        .database
        .call("test_count_acknowledgements", |store| {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_account_flow_acknowledgements",
                    [],
                    |row| row.get(0),
                )
                .map_err(|e| crate::contracts::LabError::Internal(e.to_string()))
        })
        .await?;
    assert_eq!(acknowledgements, 1);
    fx.finish().await
}

/// A dip seen while the stop could not act (sending OFF) does not fire
/// later: once sending is back and the price has recovered, nothing sells.
#[tokio::test]
async fn a_dip_while_the_fenced_stop_could_not_act_does_not_sell_after_recovery() -> TestResult {
    let fx = FencedHoldFixture::start().await?;
    set_live_order_sending(
        &fx.live_control,
        LiveOrderControlAction::Disable,
        "fenced-off",
    )
    .await?;
    let refused = fx.pass_with_bars(&[9_000]).await?;
    let (_, _, evaluation) = fx.last_intent().await?;
    assert_eq!(
        evaluation["protective_stop_under_fence"]["evaluated"], false,
        "{refused:?} {evaluation}"
    );
    set_live_order_sending(
        &fx.live_control,
        LiveOrderControlAction::Enable,
        "fenced-on",
    )
    .await?;
    let submits = fx.submit_count();
    let recovered = fx.pass_with_bars(&[9_000, 10_000]).await?;
    assert_eq!(fx.submit_count(), submits, "{recovered:?}");
    let (action, _, evaluation) = fx.last_intent().await?;
    assert_eq!(action, "HOLD", "{evaluation}");
    assert_eq!(
        evaluation["protective_stop_under_fence"]["breached"], false,
        "{evaluation}"
    );
    fx.assert_still_fenced().await?;
    fx.finish().await
}

/// A protective intent left PENDING when the fence clears to PAUSED is not
/// released as stranded (storage releases only out of the protective scope,
/// and a pause keeps the stop): the paused pass admits and sends it.
#[tokio::test]
async fn a_protective_intent_left_when_the_fence_clears_to_paused_is_still_sent() -> TestResult {
    let fx = FencedHoldFixture::start().await?;
    let half = fx.bought_volume / Decimal::from(2);
    fx.venue_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .base_free -= half;
    let refused = fx.pass_with_bars(&[9_000]).await?;
    let (action, state, _) = fx.last_intent().await?;
    assert_eq!(
        (action.as_str(), state.as_str()),
        ("SELL", "REJECTED"),
        "{refused:?}"
    );
    // Stand in for a pass that ended before the intent was settled.
    let session = fx.session_id.clone();
    fx.database
        .call("test_strand_protective_intent", move |store| {
            store
                .connection
                .execute(
                    "UPDATE automation_intents SET state='PENDING' WHERE session_id=?1 AND action='SELL'",
                    [session.as_str()],
                )
                .map_err(|e| crate::contracts::LabError::Internal(e.to_string()))
        })
        .await?;
    // Coins and KRW back as booked: the next read reconciles, fence -> PAUSED.
    {
        let mut venue = fx
            .venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        venue.base_free += half;
        venue.quote_free += Decimal::from(100_000);
    }
    past_the_recorded_second().await;
    fx.service
        .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
        .await?;
    let paused = read_session(&fx.service, &fx.session_id).await?;
    assert_eq!(paused.state, AutomationSessionState::Paused);
    assert_eq!(paused.recovery_reason, None);
    let pass = fx.pass_with_bars(&[9_000]).await?;
    assert_eq!(fx.sell_volumes(), vec![fx.bought_volume], "{pass:?}");
    let (action, state, _) = fx.last_intent().await?;
    assert_eq!(action, "SELL");
    assert_ne!(state, "REJECTED");
    fx.assert_shape(HoldShape::Paused).await?;
    fx.finish().await
}

#[tokio::test]
async fn an_owner_account_refresh_reads_a_stopped_live_session_once_per_interval() -> TestResult {
    let root = TestRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_guard_control) = backcraft_upbit::upbit::risk::RiskGuard::new();
    let _control = start_live_control(database.clone(), Arc::new(risk_guard_control)).await?;
    let venue_state = Arc::new(Mutex::new(SyntheticVenueState::new()));
    let service = live_service(
        database.clone(),
        root.0.clone(),
        Arc::clone(&venue_state),
        risk_guard,
        None,
    )?;
    let now = UtcTimestamp::now();
    let write = crate::contracts::PolicyWrite::Create {
        request_id: RequestId::new("owner-refresh-policy")?,
        definition: live_policy_definition_at(0.6),
    };
    let created_at = UtcTimestamp(now.0 - chrono::Duration::minutes(10));
    let policy = database
        .call("test_create_owner_refresh_policy", move |store| {
            store.write_policy(&write, created_at)
        })
        .await?
        .snapshot;
    let (session, _) = start_live_session(
        &database,
        &policy,
        UtcTimestamp(now.0 - chrono::Duration::minutes(5)),
        LiveStart {
            request_id: "owner-refresh-start",
            ..LiveStart::new(live_risk()?)
        },
    )
    .await?;
    // The store keeps whole seconds.
    let old = UtcTimestamp(chrono::SubsecRound::trunc_subsecs(
        now.0 - chrono::Duration::minutes(1),
        0,
    ));
    {
        let _old_read = crate::jobs::automation_service::pinned_read_and_reconcile_clock::pin(old);
        service
            .refresh_account(AutomationSessionMode::Live, LIVE_ACCOUNT_ID)
            .await?;
    }
    let stopped = service
        .automation_session_write(AutomationSessionWrite::Stop {
            request_id: RequestId::new("owner-refresh-stop")?,
            session_id: session.clone(),
            expected_sequence: read_session(&service, &session).await?.sequence,
        })
        .await?;
    assert_eq!(stopped.session.state, AutomationSessionState::Stopped);
    assert_eq!(
        read_session(&service, &session)
            .await?
            .last_balance_observed_at,
        Some(old)
    );
    let reads = || {
        venue_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .account_reads
    };

    let before = reads();
    let fresh = service.refresh_account_read(&session).await?;
    assert!(fresh.observed_at_utc > old, "{fresh:?}");
    assert_eq!(reads(), before + 1);
    assert_eq!(
        read_session(&service, &session)
            .await?
            .last_balance_observed_at,
        Some(fresh.observed_at_utc)
    );

    // A second request inside the interval returns the stored read untouched.
    let cached = service.refresh_account_read(&session).await?;
    assert_eq!(cached, fresh);
    assert_eq!(reads(), before + 1);
    Ok(())
}
