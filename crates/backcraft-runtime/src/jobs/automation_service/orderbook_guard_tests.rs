use super::admission::PlannedOrder;
use super::decision::{action_for_target, evaluation_to_value};
use super::entry_guard::{
    compute_non_blocking_orderbook_telemetry, evaluate_live_buy_orderbook_guard,
};
use crate::contracts::venue::{
    VenueAccountBalance, VenueClientError, VenueOrderChance, VenueOrderDetail,
};
use crate::contracts::{
    AssetQuantity, AutomationAccountDayBaselineInput, AutomationAssetValuationBasis,
    AutomationBaselineAssetInput, AutomationBaselineSource, AutomationOrderIdentifier,
    AutomationOrderKind, AutomationOrderRequest, AutomationRiskPolicy, AutomationSessionId,
    AutomationSessionMode, AutomationSessionQuery, AutomationSessionState, AutomationSessionView,
    AutomationSessionWrite, AutomationSide, BoolExpr, CandleInterval, CandleObservation,
    CandleRecord, CompareOp, FrozenPolicyRevision, LabError, MarketCautionFlags, MarketDataOrigin,
    MarketId, MicrostructureDataSource, NumericExpr, ObservationId, OrderbookExecutionTarget,
    OrderbookLiquidityGuard, OrderbookSnapshot, OrderbookUnit, PolicyDefinition, PolicyIndicator,
    PolicyIndicatorKind, PolicyProgram, PolicyRule, PolicySignalExpiry, PolicyState, PolicyTarget,
    PriceKrw, QuoteAmount, RequestId, RulesProgram, UpbitKrwMarketEntry, UtcTimestamp, Weight,
};
use crate::control_services::{OperatorApprovalIssuer, TradingControlService};
use crate::jobs::mock_venue::PersistentMockVenue;
use crate::jobs::{Inner, JobService};
use backcraft_engine::automation::{
    AutomationCheckpoint, AutomationRuntimeRecord, VenueAdapter, VenueFuture,
};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::{DatabaseHandle, DatabaseOwner};
use backcraft_upbit::upbit::client::UpbitPrivateClient;
use backcraft_upbit::upbit::control::{
    ExchangeReadMode, TradingControlAction, TradingControlRequest,
};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use backcraft_upbit::upbit::risk::{RiskGuard, RiskGuardController};
use rust_decimal::Decimal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

mod unresolved_order_tests;

const TEST_ACCOUNT_ID: &str =
    "live:upbit:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const TEST_MARKET: &str = "KRW-BTC";

static GUARD_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempRoot(PathBuf);

impl TempRoot {
    fn new() -> Result<Self, std::io::Error> {
        let path = std::env::temp_dir().join(format!(
            "backcraft-orderbook-guard-{}-{}",
            std::process::id(),
            GUARD_TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct GuardVenueState {
    quote_free: Decimal,
    /// Coins by currency.
    base_free: std::collections::BTreeMap<String, Decimal>,
    submit_count: usize,
    last_submitted_side: Option<AutomationSide>,
    orders: std::collections::BTreeMap<String, VenueOrderDetail>,
    /// Orders of this market and side are not booked: the venue answers with
    /// this HTTP status (201 acknowledges the order without naming its
    /// identifier, and no lookup finds it yet), or (`None`) the request is
    /// lost on the way.
    unbooked: Option<(&'static str, AutomationSide, Option<u16>)>,
    /// An order only its venue UUID finds.
    known_by_uuid: Option<VenueOrderDetail>,
    lookups_fail: bool,
}

#[derive(Clone)]
struct GuardLiveVenue {
    state: Arc<Mutex<GuardVenueState>>,
}

impl GuardLiveVenue {
    fn new(quote_free: Decimal, base_free: Decimal) -> Self {
        Self::new_for_base("BTC", quote_free, base_free)
    }

    fn new_for_base(base_currency: &str, quote_free: Decimal, base_free: Decimal) -> Self {
        Self {
            state: Arc::new(Mutex::new(GuardVenueState {
                quote_free,
                base_free: [(base_currency.to_owned(), base_free)].into(),
                submit_count: 0,
                last_submitted_side: None,
                orders: std::collections::BTreeMap::new(),
                unbooked: None,
                known_by_uuid: None,
                lookups_fail: false,
            })),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, GuardVenueState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn submit_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .submit_count
    }

    /// See [`GuardVenueState::unbooked`], for `TEST_MARKET`.
    fn leave_unbooked(&self, side: AutomationSide, status: Option<u16>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .unbooked = Some((TEST_MARKET, side, status));
    }

    fn last_submitted_side(&self) -> Option<AutomationSide> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_submitted_side
    }
}

fn buy_fill_detail(
    request: &AutomationOrderRequest,
    decision_mark: PriceKrw,
    order_seq: usize,
    budget: Decimal,
    now: UtcTimestamp,
) -> (VenueOrderDetail, Decimal, Decimal) {
    let fee_rate = Decimal::new(5, 4);
    let volume = (budget / decision_mark.get())
        .round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero);
    let fee = budget * fee_rate;
    let trade = serde_json::json!({
        "market": request.market.code(),
        "uuid": format!("guard-trade-{order_seq}"),
        "price": decision_mark.get().to_string(),
        "volume": volume.to_string(),
        "funds": budget.to_string(),
        "trend": "even",
        "created_at": now.to_rfc3339(),
        "side": "bid",
    });
    let detail = VenueOrderDetail {
        uuid: format!("guard-venue-order-{order_seq}"),
        identifier: Some(request.client_identifier.as_str().to_owned()),
        side: "bid".into(),
        ord_type: "price".into(),
        price: Some(budget),
        state: "done".into(),
        market: request.market.code(),
        created_at: now.to_rfc3339(),
        volume: None,
        remaining_volume: None,
        reserved_fee: Some(fee),
        remaining_fee: Some(Decimal::ZERO),
        paid_fee: Some(fee),
        locked: Some(Decimal::ZERO),
        executed_volume: Some(volume),
        trades_count: Some(1),
        trades: vec![trade],
    };
    (detail, -(budget + fee), volume)
}

fn fill_detail_for_request(
    request: &AutomationOrderRequest,
    decision_mark: PriceKrw,
    order_seq: usize,
    now: UtcTimestamp,
) -> (VenueOrderDetail, Decimal, Decimal) {
    let identifier = request.client_identifier.as_str().to_owned();
    let uuid = format!("guard-venue-order-{order_seq}");
    let fee_rate = Decimal::new(5, 4);
    match &request.order {
        AutomationOrderKind::MarketBuy { budget } => {
            buy_fill_detail(request, decision_mark, order_seq, budget.get(), now)
        }
        AutomationOrderKind::MarketSell { volume } => {
            let vol = volume.get();
            let funds = vol * decision_mark.get();
            let fee = funds * fee_rate;
            let trade = serde_json::json!({
                "market": request.market.code(),
                "uuid": format!("guard-trade-{order_seq}"),
                "price": decision_mark.get().to_string(),
                "volume": vol.to_string(),
                "funds": funds.to_string(),
                "trend": "even",
                "created_at": now.to_rfc3339(),
                "side": "ask",
            });
            let detail = VenueOrderDetail {
                uuid,
                identifier: Some(identifier),
                side: "ask".into(),
                ord_type: "market".into(),
                price: None,
                state: "done".into(),
                market: request.market.code(),
                created_at: now.to_rfc3339(),
                volume: Some(vol),
                remaining_volume: Some(Decimal::ZERO),
                reserved_fee: Some(Decimal::ZERO),
                remaining_fee: Some(Decimal::ZERO),
                paid_fee: Some(fee),
                locked: Some(Decimal::ZERO),
                executed_volume: Some(vol),
                trades_count: Some(1),
                trades: vec![trade],
            };
            (detail, funds - fee, -vol)
        }
        AutomationOrderKind::Limit { volume, price } => {
            let vol = volume.get();
            let detail = VenueOrderDetail {
                uuid,
                identifier: Some(identifier),
                side: if request.side == AutomationSide::Bid {
                    "bid".into()
                } else {
                    "ask".into()
                },
                ord_type: "limit".into(),
                price: Some(price.get()),
                state: "done".into(),
                market: request.market.code(),
                created_at: now.to_rfc3339(),
                volume: Some(vol),
                remaining_volume: Some(Decimal::ZERO),
                reserved_fee: Some(Decimal::ZERO),
                remaining_fee: Some(Decimal::ZERO),
                paid_fee: Some(Decimal::ZERO),
                locked: Some(Decimal::ZERO),
                executed_volume: Some(vol),
                trades_count: Some(0),
                trades: Vec::new(),
            };
            (detail, Decimal::ZERO, Decimal::ZERO)
        }
    }
}

impl VenueAdapter for GuardLiveVenue {
    fn is_live(&self) -> bool {
        true
    }

    fn account_identity(&self) -> String {
        TEST_ACCOUNT_ID.to_owned()
    }

    fn account_balances(&self) -> VenueFuture<'_, Vec<VenueAccountBalance>> {
        let state = Arc::clone(&self.state);
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let row = |currency: &str, balance, avg_buy_price| VenueAccountBalance {
                currency: currency.to_owned(),
                balance,
                locked: Decimal::ZERO,
                avg_buy_price,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            };
            Ok(std::iter::once(row("KRW", guard.quote_free, Decimal::ZERO))
                .chain(
                    guard
                        .base_free
                        .iter()
                        .map(|(base, free)| row(base, *free, Decimal::from(100_000))),
                )
                .collect())
        })
    }

    fn order_chance<'a>(&'a self, market: &'a MarketId) -> VenueFuture<'a, VenueOrderChance> {
        Box::pin(async move {
            let base = market.base.code();
            Ok(VenueOrderChance {
                bid_fee: Decimal::new(5, 4),
                ask_fee: Decimal::new(5, 4),
                maker_bid_fee: None,
                maker_ask_fee: None,
                market: serde_json::json!({
                    "id": market.code(),
                    "name": format!("{base}/KRW"),
                    "tick_size_source": "UPBIT_ORDERBOOK_INSTRUMENTS",
                    "order_sides": ["bid", "ask"],
                    "bid_types": ["price"],
                    "ask_types": ["market"],
                    "bid": {"currency": "KRW", "min_total": "5000", "price_unit": null},
                    "ask": {"currency": base, "min_total": "5000", "price_unit": null},
                    "max_total": "1000000000",
                    "state": "active"
                }),
                bid_account: None,
                ask_account: None,
            })
        })
    }

    fn submit_order<'a>(
        &'a self,
        request: &'a AutomationOrderRequest,
        decision_mark: PriceKrw,
        _send_generation: Option<u64>,
    ) -> VenueFuture<'a, VenueOrderDetail> {
        let state = Arc::clone(&self.state);
        let request = request.clone();
        Box::pin(async move {
            let mut guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.submit_count += 1;
            guard.last_submitted_side = Some(request.side);
            let seq = guard.submit_count;
            if let Some((market, side, status)) = guard.unbooked
                && market == request.market.code()
                && side == request.side
            {
                if status == Some(201) {
                    let (mut acknowledged, ..) =
                        fill_detail_for_request(&request, decision_mark, seq, UtcTimestamp::now());
                    acknowledged.identifier = None;
                    return Ok(acknowledged);
                }
                return Err(status.map_or_else(
                    || VenueClientError::Network("the request never arrived".into()),
                    |status| VenueClientError::Api {
                        status,
                        body: r#"{"error":{"name":"insufficient_funds_bid"}}"#.into(),
                    },
                ));
            }
            let (detail, quote_delta, base_delta) =
                fill_detail_for_request(&request, decision_mark, seq, UtcTimestamp::now());
            guard.quote_free += quote_delta;
            *guard
                .base_free
                .entry(request.market.base.code().to_owned())
                .or_default() += base_delta;
            guard.orders.insert(
                request.client_identifier.as_str().to_owned(),
                detail.clone(),
            );
            Ok(detail)
        })
    }

    fn order_by_identifier<'a>(
        &'a self,
        identifier: &'a AutomationOrderIdentifier,
    ) -> VenueFuture<'a, Option<VenueOrderDetail>> {
        let state = Arc::clone(&self.state);
        let id = identifier.as_str().to_owned();
        Box::pin(async move {
            let guard = state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.lookups_fail {
                return Err(VenueClientError::Network("no answer".into()));
            }
            Ok(guard.orders.get(&id).cloned())
        })
    }

    fn order_by_uuid<'a>(&'a self, uuid: &'a str) -> VenueFuture<'a, Option<VenueOrderDetail>> {
        let known = self.state().known_by_uuid.clone();
        Box::pin(async move { Ok(known.filter(|detail| detail.uuid == uuid)) })
    }

    fn cancel_order<'a>(&'a self, _uuid: &'a str) -> VenueFuture<'a, VenueOrderDetail> {
        Box::pin(async { Err(VenueClientError::LiveTradingDisabled) })
    }
}

fn price(raw: &str) -> Result<PriceKrw, LabError> {
    PriceKrw::new(Decimal::from_str_exact(raw)?)
}

fn qty(raw: &str) -> Result<AssetQuantity, LabError> {
    AssetQuantity::new(Decimal::from_str_exact(raw)?)
}

fn build_snapshot(
    market: MarketId,
    provider_at: UtcTimestamp,
    levels: &[(&str, &str, &str, &str)],
) -> Result<OrderbookSnapshot, LabError> {
    let mut total_ask = Decimal::ZERO;
    let mut total_bid = Decimal::ZERO;
    let mut units = Vec::with_capacity(levels.len());
    for (ask_p, bid_p, ask_s, bid_s) in levels {
        let ask_size = qty(ask_s)?;
        let bid_size = qty(bid_s)?;
        total_ask += ask_size.get();
        total_bid += bid_size.get();
        units.push(OrderbookUnit {
            ask_price: price(ask_p)?,
            bid_price: price(bid_p)?,
            ask_size,
            bid_size,
        });
    }
    OrderbookSnapshot::build_validated(
        market,
        provider_at,
        provider_at,
        AssetQuantity::new(total_ask)?,
        AssetQuantity::new(total_bid)?,
        units,
        MarketDataOrigin::SyntheticTestOnly,
    )
}

/// Level 0: ask `100_050` (2), bid `99_950` (3) -> mid `100_000`, spread 100 -> 10 bps.
/// Level 1: ask `100_150` (4), bid `99_850` (5).
/// Level 2: ask `100_300` (4), bid `99_700` (7).
fn hand_computed_book(provider_at: UtcTimestamp) -> Result<OrderbookSnapshot, LabError> {
    build_snapshot(
        MarketId::krw_btc(),
        provider_at,
        &[
            ("100050", "99950", "2", "3"),
            ("100150", "99850", "4", "5"),
            ("100300", "99700", "4", "7"),
        ],
    )
}

fn build_live_service(
    database: DatabaseHandle,
    root: PathBuf,
    live_venue: Arc<dyn VenueAdapter>,
    risk_guard: RiskGuard,
) -> TestResult<JobService> {
    let upbit = UpbitClient::synthetic_local("http://127.0.0.1:1")?;
    build_live_service_with_feed(database, root, live_venue, risk_guard, upbit, None)
}

fn build_live_service_with_feed(
    database: DatabaseHandle,
    root: PathBuf,
    live_venue: Arc<dyn VenueAdapter>,
    risk_guard: RiskGuard,
    upbit: UpbitClient,
    public_market_feed: Option<crate::realtime::PublicMarketFeed>,
) -> TestResult<JobService> {
    let (private_restart_tx, _private_restart_rx) = mpsc::channel(1);
    let mock_venue = PersistentMockVenue::new(database.clone());
    Ok(JobService {
        inner: Arc::new(Inner {
            database,
            upbit,
            public_market_feed,
            automation_live_venue: UpbitPrivateClient::loopback_fixture(
                "http://127.0.0.1:1",
                LiveExecutionPolicy::OperatorEnabled,
            )?,
            automation_mock_venue: mock_venue,
            risk_guard,
            automation_due_cursor: Mutex::new(None),
            sleep_inhibitor: Mutex::new(crate::jobs::sleep_guard::SleepInhibitor::new()),
            live_market_rules: Mutex::new(std::collections::BTreeMap::new()),
            market_catalog_cache: Mutex::new(None),
            market_catalog_refresh_gate: tokio::sync::Mutex::new(()),
            market_ticker_cache: Mutex::new(None),
            market_ticker_refresh_gate: tokio::sync::Mutex::new(()),
            account_read_claims: Mutex::new(std::collections::BTreeMap::new()),
            instrument_rule_cache: Mutex::new(std::collections::BTreeMap::new()),
            automation_mock_venue_override: None,
            automation_live_venue_override: Some(live_venue),
            seeded_orderbooks: Mutex::new(std::collections::BTreeMap::new()),
            seeded_trades: Mutex::new(std::collections::BTreeMap::new()),
            seeded_market_catalog: Mutex::new(None),
            seeded_market_tickers: Mutex::new(None),
            seeded_instrument_rules: Mutex::new(std::collections::BTreeMap::new()),
            root,
            revision: None,
            build_identity: crate::jobs::build_identity::build_identity()?,
            wake: Notify::new(),
            realtime_status: crate::jobs::new_realtime_status_channel(),
            private_restart_tx,
            private_restart_admission: Arc::new(tokio::sync::Semaphore::new(1)),
            stop: CancellationToken::new(),
            admitting: AtomicBool::new(true),
            admission_gate: Arc::new(tokio::sync::Mutex::new(())),
            automation_review_budget: Arc::new(tokio::sync::Semaphore::new(2)),
            runner_available: AtomicBool::new(true),
            active: Mutex::new(None),
        }),
    })
}

async fn start_trading_control(
    database: DatabaseHandle,
    risk_control: Arc<RiskGuardController>,
) -> TestResult<TradingControlService> {
    let control = TradingControlService::production_with_policy(
        database,
        risk_control,
        ExchangeReadMode::LiveRead,
        LiveExecutionPolicy::OperatorEnabled,
    );
    let status = control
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
                request_id: Some("orderbook-guard-control-start".into()),
                expected_sequence: Some(status.sequence),
                approval_token: None,
            },
            OperatorApprovalIssuer::claim()?.approve(),
        )
        .await?;
    assert!(started.live_trading_enabled);
    Ok(control)
}

fn rules_policy_with_threshold(entry_weight: f64, exit_below_price: f64) -> PolicyDefinition {
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: "orderbook-guard-test-policy".into(),
        description: "deterministic rules policy for LIVE orderbook guard tests".into(),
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
                    id: "signal".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Constant {
                            value: exit_below_price,
                        },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant {
                            value: entry_weight,
                        },
                    },
                }],
                fallback: PolicyTarget::Weight {
                    value: NumericExpr::Constant { value: 0.0 },
                },
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    }
}

fn rules_policy_with_target(target_weight: f64) -> PolicyDefinition {
    rules_policy_with_threshold(target_weight, 0.0)
}

/// LIVE Start requires a stop and every guard bound: a bound the case does
/// not set takes the owner-approved value (30 bps, 30 bps, 5 s), and the
/// stop is wider than any price path these tests serve.
fn guard_risk_policy(guard: OrderbookLiquidityGuard) -> TestResult<AutomationRiskPolicy> {
    Ok(AutomationRiskPolicy {
        max_order_notional_krw: QuoteAmount::new(Decimal::from(600_000))?,
        max_daily_notional_krw: QuoteAmount::new(Decimal::from(2_000_000))?,
        max_asset_exposure_krw: QuoteAmount::new(Decimal::from(600_000))?,
        max_daily_loss_krw: QuoteAmount::new(Decimal::from(200_000))?,
        activation_loss_limit_krw: Some(QuoteAmount::new(Decimal::from(100_000))?),
        hard_stop_loss_bps: Some(5_000),
        reentry_cooldown_bars: None,
        max_open_orders: 1,
        max_orders_per_interval: 1,
        max_balance_age_seconds: 3_600,
        max_feed_age_seconds: 3_600,
        max_spread_bps: guard.max_spread_bps.or(Some(30)),
        max_estimated_slippage_bps: guard.max_estimated_slippage_bps.or(Some(30)),
        max_orderbook_age_seconds: guard.max_orderbook_age_seconds.or(Some(5)),
        block_warning_market_entries: false,
        trailing_stop_bps: None,
        breakeven_trigger_bps: None,
        breakeven_offset_bps: None,
    })
}

struct LiveMarketSessionSpec<'a> {
    market_code: &'a str,
    policy_def: PolicyDefinition,
    risk: AutomationRiskPolicy,
    krw_free: Decimal,
    base_free: Decimal,
    base_mark_krw: i64,
}

async fn start_guard_session(
    database: &DatabaseHandle,
    policy: &FrozenPolicyRevision,
    request_id: &str,
    market: &MarketId,
    risk: AutomationRiskPolicy,
    started_at: UtcTimestamp,
) -> TestResult<AutomationSessionView> {
    let mut start = AutomationSessionWrite::Start {
        request_id: RequestId::new(request_id)?,
        policy_ref: policy.reference.clone(),
        market: market.clone(),
        decision_interval: CandleInterval::M1,
        mode: AutomationSessionMode::Live,
        risk,
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    let frozen = policy.clone();
    let session = database
        .call("test_start_orderbook_guard_session", move |store| {
            let approval_id =
                backcraft_storage::storage::test_support::register_matching_live_approval_for_test(
                    store,
                    TEST_ACCOUNT_ID,
                    &frozen,
                    &start,
                    started_at,
                )?;
            if let AutomationSessionWrite::Start {
                approval_id: slot, ..
            } = &mut start
            {
                *slot = Some(approval_id);
            }
            store.automation_begin_request(&start, Some(TEST_ACCOUNT_ID), started_at)?;
            store.automation_write_with_policy(
                &start,
                Some(frozen),
                Some(TEST_ACCOUNT_ID.to_owned()),
                started_at,
                LiveExecutionPolicy::OperatorEnabled,
            )
        })
        .await?
        .session;
    assert_eq!(session.state, AutomationSessionState::Running);
    super::tests::seed_active_allocation(database, session.session_id.clone()).await?;
    Ok(session)
}

async fn setup_live_session_for_market(
    database: &DatabaseHandle,
    service: &JobService,
    spec: LiveMarketSessionSpec<'_>,
) -> TestResult<(AutomationSessionId, FrozenPolicyRevision, UtcTimestamp)> {
    let market = MarketId::parse_upbit(spec.market_code)?;
    let now = UtcTimestamp::now();
    let close_epoch = now.0.timestamp().div_euclid(60) * 60;
    let close_time = UtcTimestamp(
        chrono::DateTime::from_timestamp(close_epoch, 0).ok_or("valid close epoch timestamp")?,
    );
    let started_at = UtcTimestamp(close_time.0 - chrono::Duration::seconds(30));

    let write_policy = crate::contracts::PolicyWrite::Create {
        request_id: RequestId::new("orderbook-guard-policy-create")?,
        definition: spec.policy_def,
    };
    let policy = database
        .call("test_create_orderbook_guard_policy", move |store| {
            store.write_policy(&write_policy, started_at)
        })
        .await?
        .snapshot;

    let session = start_guard_session(
        database,
        &policy,
        "orderbook-guard-session-start",
        &market,
        spec.risk,
        started_at,
    )
    .await?;

    service
        .refresh_account(AutomationSessionMode::Live, TEST_ACCOUNT_ID)
        .await?;
    let view: AutomationSessionView = serde_json::from_value(
        service
            .automation_session_query(AutomationSessionQuery::Get {
                session_id: session.session_id.clone(),
            })
            .await?,
    )?;

    if view
        .account_risk
        .as_ref()
        .and_then(|risk| risk.day_baseline.as_ref())
        .is_none()
    {
        let mut assets = vec![AutomationBaselineAssetInput {
            currency: "KRW".into(),
            free: AssetQuantity::new(spec.krw_free)?,
            locked: AssetQuantity::new(Decimal::ZERO)?,
            valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
            mark_price_krw: None,
        }];
        if spec.base_free > Decimal::ZERO {
            assets.push(AutomationBaselineAssetInput {
                currency: market.base.code().to_owned(),
                free: AssetQuantity::new(spec.base_free)?,
                locked: AssetQuantity::new(Decimal::ZERO)?,
                valuation_basis: AutomationAssetValuationBasis::OperatorAttestedPrice,
                mark_price_krw: Some(PriceKrw::new(Decimal::from(spec.base_mark_krw))?),
            });
        }

        let day = UtcTimestamp::now().0.format("%Y-%m-%d").to_string();
        let midnight = UtcTimestamp::parse_rfc3339(&format!("{day}T00:00:00Z"))?;
        service
            .automation_session_write(AutomationSessionWrite::RecordBaseline {
                request_id: RequestId::new("orderbook-guard-baseline")?,
                session_id: session.session_id.clone(),
                expected_sequence: view.sequence,
                baseline: AutomationAccountDayBaselineInput {
                    account_identity: TEST_ACCOUNT_ID.into(),
                    day_utc: day,
                    reference_time_utc: midnight,
                    source: AutomationBaselineSource::ExchangeObservedDayStart,
                    assets,
                    operator_note: None,
                },
            })
            .await?;
    }

    Ok((session.session_id, policy, close_time))
}

async fn setup_live_session_with_baseline(
    database: &DatabaseHandle,
    service: &JobService,
    policy_def: PolicyDefinition,
    risk: AutomationRiskPolicy,
    krw_free: Decimal,
    btc_free: Decimal,
) -> TestResult<(AutomationSessionId, FrozenPolicyRevision, UtcTimestamp)> {
    setup_live_session_for_market(
        database,
        service,
        LiveMarketSessionSpec {
            market_code: TEST_MARKET,
            policy_def,
            risk,
            krw_free,
            base_free: btc_free,
            base_mark_krw: 100_000,
        },
    )
    .await
}

struct SeedDecisionSpec<'a> {
    market_code: &'a str,
    close_time: UtcTimestamp,
    close_price_krw: i64,
    position: &'a backcraft_engine::strategy::PositionView,
    expected_action: &'a str,
}

async fn seed_causal_decision_for_market_with_checkpoint(
    database: &DatabaseHandle,
    mut checkpoint: AutomationCheckpoint,
    session_id: &AutomationSessionId,
    spec: SeedDecisionSpec<'_>,
) -> TestResult<(crate::contracts::AutomationIntentId, AutomationCheckpoint)> {
    let market = MarketId::parse_upbit(spec.market_code)?;
    let close_price = PriceKrw::new(Decimal::from(spec.close_price_krw))?;
    let candle = CandleRecord {
        market: market.code(),
        interval: CandleInterval::M1,
        open_time_utc: UtcTimestamp(spec.close_time.0 - chrono::Duration::minutes(1)),
        close_time_utc: spec.close_time,
        open: close_price,
        high: close_price,
        low: close_price,
        close: close_price,
        volume: AssetQuantity::new(Decimal::ONE)?,
        quote_turnover: QuoteAmount::new(Decimal::from(spec.close_price_krw))?,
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
    let actual_weight = spec.position.actual_weight;
    let evaluation = checkpoint
        .observe(&observation, *spec.position)?
        .ok_or("completed candle must evaluate Rules policy")?;
    checkpoint.last_observation = Some(observation.clone());
    checkpoint.held_decision_bars = 1;
    let checkpoint_json = serde_json::to_string(&checkpoint)?;
    let evaluation_json = evaluation_to_value(&evaluation, Some(actual_weight));
    let action = action_for_target(evaluation.constrained_target_weight, actual_weight);
    assert_eq!(action, spec.expected_action);

    let intent_id = crate::contracts::AutomationIntentId::from_seed(&format!(
        "guard-test-{}-{}-{}",
        session_id.as_str(),
        spec.expected_action,
        spec.close_time.0.timestamp()
    ));
    let sid = session_id.clone();
    let iid = intent_id.clone();
    let received_at = UtcTimestamp::now();
    let inserted = database
        .call("test_record_guard_decision", move |store| {
            store.automation_record_decision(
                &sid,
                &observation,
                &checkpoint_json,
                &iid,
                action,
                &evaluation_json,
                received_at,
            )
        })
        .await?;
    assert!(inserted);
    Ok((intent_id, checkpoint))
}

async fn seed_causal_decision_with_checkpoint(
    database: &DatabaseHandle,
    checkpoint: AutomationCheckpoint,
    session_id: &AutomationSessionId,
    close_time: UtcTimestamp,
    close_price_krw: i64,
    position: &backcraft_engine::strategy::PositionView,
    expected_action: &str,
) -> TestResult<(crate::contracts::AutomationIntentId, AutomationCheckpoint)> {
    seed_causal_decision_for_market_with_checkpoint(
        database,
        checkpoint,
        session_id,
        SeedDecisionSpec {
            market_code: TEST_MARKET,
            close_time,
            close_price_krw,
            position,
            expected_action,
        },
    )
    .await
}

async fn seed_causal_decision_for_market(
    database: &DatabaseHandle,
    policy: &FrozenPolicyRevision,
    session_id: &AutomationSessionId,
    market_code: &str,
    close_time: UtcTimestamp,
    expected_action: &str,
) -> TestResult<crate::contracts::AutomationIntentId> {
    let checkpoint = AutomationCheckpoint::compile(
        policy,
        MarketId::parse_upbit(market_code)?,
        CandleInterval::M1,
    )?;
    let position = backcraft_engine::strategy::PositionView::cash()?;
    let (intent_id, _) = seed_causal_decision_for_market_with_checkpoint(
        database,
        checkpoint,
        session_id,
        SeedDecisionSpec {
            market_code,
            close_time,
            close_price_krw: 100_000,
            position: &position,
            expected_action,
        },
    )
    .await?;
    Ok(intent_id)
}

#[test]
fn pure_orderbook_guard_helper_verifies_exact_vwap_telemetry_and_sell_non_blocking() -> TestResult {
    let provider_at = UtcTimestamp::parse_rfc3339("2026-12-15T09:00:00Z")?;
    let fresh_at = UtcTimestamp(provider_at.0 + chrono::Duration::seconds(5));
    let book = hand_computed_book(provider_at)?;
    let market = MarketId::krw_btc();
    let target = OrderbookExecutionTarget::BuyQuoteBudget {
        budget_krw: QuoteAmount::new(Decimal::from(400_400))?,
    };
    let resolved = (book, MicrostructureDataSource::RealtimeWebsocket);

    // Passing guard yields exact VWAP (100_100), slippage (4.9975 bps), spread (10 bps), 2 levels.
    let passing = OrderbookLiquidityGuard {
        max_spread_bps: Some(15),
        max_estimated_slippage_bps: Some(10),
        max_orderbook_age_seconds: Some(10),
    };
    let telemetry =
        evaluate_live_buy_orderbook_guard(&market, Some(&resolved), target, &passing, fresh_at)
            .map_err(|err| format!("expected passing guard, got {err}"))?;
    assert_eq!(
        telemetry.source,
        MicrostructureDataSource::RealtimeWebsocket
    );
    assert_eq!(telemetry.spread_bps.get(), Decimal::from(10));
    assert_eq!(
        telemetry.estimate.estimated_vwap_krw,
        Some(price("100100")?)
    );
    assert_eq!(
        telemetry.estimate.estimated_slippage_vs_top_bps,
        Some(QuoteAmount::new(Decimal::from_str_exact("4.9975")?)?)
    );
    assert_eq!(telemetry.estimate.levels_consumed, 2);
    let json = telemetry.as_json();
    assert_eq!(json["source"], "REALTIME_WEBSOCKET");
    assert_eq!(json["spread_bps"], "10");
    assert_eq!(json["estimated_vwap_krw"], "100100");
    assert_eq!(json["estimated_slippage_vs_top_bps"], "4.9975");
    assert_eq!(json["levels_consumed"], 2);

    // Protective SELL non-blocking telemetry computes under wide spread without failing.
    let wide_book = build_snapshot(
        market.clone(),
        provider_at,
        &[("102500", "97500", "2", "5")],
    )?;
    let sell_telemetry = compute_non_blocking_orderbook_telemetry(
        &market,
        Some(&(wide_book, MicrostructureDataSource::RealtimeWebsocket)),
        OrderbookExecutionTarget::SellBaseVolume { volume: qty("4")? },
    )
    .ok_or("expected non-blocking sell telemetry")?;
    assert_eq!(sell_telemetry.spread_bps.get(), Decimal::from(500));
    assert_eq!(
        sell_telemetry.estimate.estimated_vwap_krw,
        Some(price("97500")?)
    );
    Ok(())
}

#[test]
fn pure_orderbook_guard_helper_rejects_mismatched_crossed_shallow_and_wide_books() -> TestResult {
    let provider_at = UtcTimestamp::parse_rfc3339("2026-12-15T09:00:00Z")?;
    let fresh_at = UtcTimestamp(provider_at.0 + chrono::Duration::seconds(5));
    let book = hand_computed_book(provider_at)?;
    let market = MarketId::krw_btc();
    let target = OrderbookExecutionTarget::BuyQuoteBudget {
        budget_krw: QuoteAmount::new(Decimal::from(400_400))?,
    };
    let resolved = (book.clone(), MicrostructureDataSource::RealtimeWebsocket);
    let passing = OrderbookLiquidityGuard {
        max_spread_bps: Some(15),
        max_estimated_slippage_bps: Some(10),
        max_orderbook_age_seconds: Some(10),
    };

    let eth_market = MarketId::parse_upbit("KRW-ETH")?;
    let mismatch =
        evaluate_live_buy_orderbook_guard(&eth_market, Some(&resolved), target, &passing, fresh_at)
            .err()
            .ok_or("expected market mismatch failure")?;
    assert!(mismatch.starts_with("ORDERBOOK_INVALID_OR_CROSSED:"));

    let mut crossed = book;
    crossed.units[0].ask_price = price("99900")?;
    let crossed_resolved = (crossed, MicrostructureDataSource::RestSnapshot);
    let invalid = evaluate_live_buy_orderbook_guard(
        &market,
        Some(&crossed_resolved),
        target,
        &passing,
        fresh_at,
    )
    .err()
    .ok_or("expected crossed book failure")?;
    assert!(invalid.starts_with("ORDERBOOK_INVALID_OR_CROSSED:"));

    let wide_target = OrderbookExecutionTarget::BuyQuoteBudget {
        budget_krw: QuoteAmount::new(Decimal::from(5_000_000))?,
    };
    let shallow = evaluate_live_buy_orderbook_guard(
        &market,
        Some(&resolved),
        wide_target,
        &passing,
        fresh_at,
    )
    .err()
    .ok_or("expected depth failure")?;
    assert!(shallow.starts_with("INSUFFICIENT_ORDERBOOK_DEPTH:"));

    let tight_spread = OrderbookLiquidityGuard {
        max_spread_bps: Some(5),
        ..Default::default()
    };
    let spread_err = evaluate_live_buy_orderbook_guard(
        &market,
        Some(&resolved),
        target,
        &tight_spread,
        fresh_at,
    )
    .err()
    .ok_or("expected spread failure")?;
    assert!(spread_err.starts_with("ORDERBOOK_SPREAD_EXCEEDED:"));
    Ok(())
}

struct LiveBuyCaseSpec<'a> {
    market_code: &'a str,
    guard: OrderbookLiquidityGuard,
    block_warning_market_entries: bool,
    seeded_book: Option<OrderbookSnapshot>,
    seeded_catalog: Option<Vec<UpbitKrwMarketEntry>>,
}

async fn run_live_market_buy_case(
    spec: LiveBuyCaseSpec<'_>,
) -> TestResult<(
    usize,
    serde_json::Value,
    serde_json::Value,
    serde_json::Value,
)> {
    let market = MarketId::parse_upbit(spec.market_code)?;
    let root = TempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_control) = RiskGuard::new();
    let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;

    let venue = Arc::new(GuardLiveVenue::new_for_base(
        market.base.code(),
        Decimal::from(10_000_000),
        Decimal::ZERO,
    ));
    let venue_adapter: Arc<dyn VenueAdapter> = venue.clone();
    let service = build_live_service(database.clone(), root.0.clone(), venue_adapter, risk_guard)?;

    if let Some(book) = spec.seeded_book {
        service.seed_orderbook_for_test(book);
    }
    if let Some(entries) = spec.seeded_catalog {
        service.seed_market_catalog_for_test(entries);
    }

    let mut risk = guard_risk_policy(spec.guard)?;
    risk.block_warning_market_entries = spec.block_warning_market_entries;

    let (session_id, policy, close_time) = setup_live_session_for_market(
        &database,
        &service,
        LiveMarketSessionSpec {
            market_code: spec.market_code,
            // 0.04004 * 10,000,000 = 400,400 KRW -> consumes 2 levels (4.9975 bps slippage).
            policy_def: rules_policy_with_target(0.04004),
            risk,
            krw_free: Decimal::from(10_000_000),
            base_free: Decimal::ZERO,
            base_mark_krw: 100_000,
        },
    )
    .await?;

    let intent_id = seed_causal_decision_for_market(
        &database,
        &policy,
        &session_id,
        spec.market_code,
        close_time,
        "BUY",
    )
    .await?;

    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;

    let decision = service
        .automation_session_query(AutomationSessionQuery::Decision {
            session_id: session_id.clone(),
            intent_id,
        })
        .await?;
    let ledger = service
        .automation_session_query(AutomationSessionQuery::Ledger {
            cursor: None,
            session_id: session_id.clone(),
            limit: 20,
        })
        .await?;
    let events = service
        .automation_session_query(AutomationSessionQuery::Events {
            cursor: None,
            session_id,
            limit: 50,
            tail: false,
        })
        .await?;

    let submits = venue.submit_count();
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok((submits, decision, ledger, events))
}

async fn run_live_buy_case(
    guard: OrderbookLiquidityGuard,
    seeded_book: Option<OrderbookSnapshot>,
) -> TestResult<(
    usize,
    serde_json::Value,
    serde_json::Value,
    serde_json::Value,
)> {
    run_live_market_buy_case(LiveBuyCaseSpec {
        market_code: TEST_MARKET,
        guard,
        block_warning_market_entries: false,
        seeded_book,
        seeded_catalog: None,
    })
    .await
}

fn assert_rejected_intent(
    submits: usize,
    decision: &serde_json::Value,
    ledger: &serde_json::Value,
    events: &serde_json::Value,
    expected_prefix: &str,
) -> TestResult {
    assert_eq!(submits, 0, "{expected_prefix} must not submit order");
    assert_eq!(
        ledger["orders"].as_array().map(Vec::len),
        Some(0),
        "{expected_prefix} must not reserve order"
    );
    assert_eq!(decision["decision"]["state"], "REJECTED");
    let items = events["items"]
        .as_array()
        .ok_or("events missing items array")?;
    let rejected_reason = items
        .iter()
        .find(|event| event["kind"] == "INTENT_REJECTED")
        .and_then(|event| event["detail"]["reason"].as_str())
        .ok_or("expected durable INTENT_REJECTED event with reason")?;
    assert!(
        rejected_reason.starts_with(expected_prefix),
        "expected prefix {expected_prefix}, got {rejected_reason}"
    );
    Ok(())
}

#[tokio::test]
async fn live_buy_intent_rejected_fail_closed_on_slippage_stale_and_unavailable() -> TestResult {
    let fresh_at = UtcTimestamp::now();
    let fresh_book = hand_computed_book(fresh_at)?;
    let stale_book = hand_computed_book(UtcTimestamp(fresh_at.0 - chrono::Duration::seconds(30)))?;

    let cases = [
        (
            "ORDERBOOK_SLIPPAGE_EXCEEDED:",
            OrderbookLiquidityGuard {
                max_spread_bps: Some(20),
                max_estimated_slippage_bps: Some(4),
                max_orderbook_age_seconds: Some(30),
            },
            Some(fresh_book),
        ),
        (
            "ORDERBOOK_STALE:",
            OrderbookLiquidityGuard {
                max_spread_bps: Some(20),
                max_estimated_slippage_bps: Some(50),
                max_orderbook_age_seconds: Some(10),
            },
            Some(stale_book),
        ),
        (
            "ORDERBOOK_UNAVAILABLE:",
            OrderbookLiquidityGuard {
                max_spread_bps: Some(20),
                max_estimated_slippage_bps: None,
                max_orderbook_age_seconds: Some(30),
            },
            None,
        ),
    ];

    for (expected_prefix, guard, book) in cases {
        let (submits, decision, ledger, events) = Box::pin(run_live_buy_case(guard, book)).await?;
        assert_rejected_intent(submits, &decision, &ledger, &events, expected_prefix)?;
    }
    Ok(())
}

/// Owner decision 2026-12-16: an entry is sized for its exit. A tight, deep
/// ask side passes the buy check, but the thin bid side could not take the
/// position back within the same slippage bound, so the entry is refused.
#[tokio::test]
async fn live_buy_intent_rejected_when_the_bid_side_could_not_take_the_exit() -> TestResult {
    let thin_bids = build_snapshot(
        MarketId::krw_btc(),
        UtcTimestamp::now(),
        &[
            ("100050", "99950", "10", "0.1"),
            ("100150", "99850", "10", "0.1"),
            ("100300", "90000", "10", "10"),
        ],
    )?;
    let (submits, decision, ledger, events) = Box::pin(run_live_buy_case(
        OrderbookLiquidityGuard {
            max_spread_bps: Some(15),
            max_estimated_slippage_bps: Some(10),
            max_orderbook_age_seconds: Some(20),
        },
        Some(thin_bids),
    ))
    .await?;
    assert_rejected_intent(
        submits,
        &decision,
        &ledger,
        &events,
        "EXIT_ESTIMATE_ORDERBOOK_SLIPPAGE_EXCEEDED:",
    )
}

/// The private stream drops once the entry is priced, after the guard and
/// before the send claim: the reservation is kept for a later cycle.
struct ReadinessDropVenue {
    inner: GuardLiveVenue,
    fence: Arc<std::sync::OnceLock<backcraft_upbit::upbit::realtime::PrivateReadinessFence>>,
}

impl VenueAdapter for ReadinessDropVenue {
    fn is_live(&self) -> bool {
        true
    }

    fn account_identity(&self) -> String {
        self.inner.account_identity()
    }

    fn account_balances(&self) -> VenueFuture<'_, Vec<VenueAccountBalance>> {
        self.inner.account_balances()
    }

    fn order_chance<'a>(&'a self, market: &'a MarketId) -> VenueFuture<'a, VenueOrderChance> {
        if let Some(fence) = self.fence.get() {
            let _ = fence.invalidate_for_recovery(fence.generation());
        }
        self.inner.order_chance(market)
    }

    fn submit_order<'a>(
        &'a self,
        request: &'a AutomationOrderRequest,
        decision_mark: PriceKrw,
        send_generation: Option<u64>,
    ) -> VenueFuture<'a, VenueOrderDetail> {
        self.inner
            .submit_order(request, decision_mark, send_generation)
    }

    fn order_by_identifier<'a>(
        &'a self,
        identifier: &'a AutomationOrderIdentifier,
    ) -> VenueFuture<'a, Option<VenueOrderDetail>> {
        self.inner.order_by_identifier(identifier)
    }

    fn cancel_order<'a>(&'a self, uuid: &'a str) -> VenueFuture<'a, VenueOrderDetail> {
        self.inner.cancel_order(uuid)
    }
}

/// A LIVE entry reserved against a good book, unsent because the private stream
/// dropped in the same cycle.
struct CarriedEntry {
    root: TempRoot,
    owner: DatabaseOwner,
    database: DatabaseHandle,
    risk_guard: RiskGuard,
    control: TradingControlService,
    venue: GuardLiveVenue,
    session_id: AutomationSessionId,
}

impl CarriedEntry {
    /// Decided on the bar that closed `bars_ago` minutes before the newest
    /// one. The returned service's private readiness is still closed.
    async fn reserve(
        risk: AutomationRiskPolicy,
        catalog: Option<Vec<UpbitKrwMarketEntry>>,
        upbit: UpbitClient,
        bars_ago: i64,
    ) -> TestResult<(Self, JobService, UtcTimestamp)> {
        let root = TempRoot::new()?;
        let owner = DatabaseOwner::open(root.0.clone())?;
        let database = owner.handle();
        let (risk_guard, risk_control) = RiskGuard::new();
        let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;
        let venue = GuardLiveVenue::new(Decimal::from(10_000_000), Decimal::ZERO);
        let fence = Arc::new(std::sync::OnceLock::new());
        let first = build_live_service_with_feed(
            database.clone(),
            root.0.clone(),
            Arc::new(ReadinessDropVenue {
                inner: venue.clone(),
                fence: Arc::clone(&fence),
            }),
            risk_guard.clone(),
            upbit,
            None,
        )?;
        let _ = fence.set(first.inner.automation_live_venue.private_readiness_fence());
        first.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
        if let Some(entries) = catalog {
            first.seed_market_catalog_for_test(entries);
        }
        let (session_id, policy, newest_close) = setup_live_session_with_baseline(
            &database,
            &first,
            rules_policy_with_target(0.04004),
            risk,
            Decimal::from(10_000_000),
            Decimal::ZERO,
        )
        .await?;
        let close_time = UtcTimestamp(newest_close.0 - chrono::Duration::minutes(bars_ago));
        backdate_session_start(&database, &session_id, close_time).await?;
        seed_causal_decision_for_market(
            &database,
            &policy,
            &session_id,
            TEST_MARKET,
            close_time,
            "BUY",
        )
        .await?;
        first
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        let carried = Self {
            root,
            owner,
            database,
            risk_guard,
            control,
            venue,
            session_id,
        };
        assert_eq!(carried.order_state(&first).await?, "RESERVED");
        Ok((carried, first, newest_close))
    }

    /// The same for an exit: the entry filled one bar earlier. The feed-age
    /// bound is a day.
    async fn reserve_exit(
        upbit: UpbitClient,
        bars_ago: i64,
    ) -> TestResult<(Self, JobService, UtcTimestamp)> {
        let root = TempRoot::new()?;
        let owner = DatabaseOwner::open(root.0.clone())?;
        let database = owner.handle();
        let (risk_guard, risk_control) = RiskGuard::new();
        let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;
        let venue = GuardLiveVenue::new(Decimal::from(1_000_000), Decimal::ZERO);
        let fence = Arc::new(std::sync::OnceLock::new());
        let closed = build_live_service_with_feed(
            database.clone(),
            root.0.clone(),
            Arc::new(ReadinessDropVenue {
                inner: venue.clone(),
                fence: Arc::clone(&fence),
            }),
            risk_guard.clone(),
            upbit,
            None,
        )?;
        closed.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
        let mut risk = carried_entry_risk()?;
        risk.max_feed_age_seconds = 86_400;
        let (session_id, policy, newest_close) = setup_live_session_with_baseline(
            &database,
            &closed,
            rules_policy_with_threshold(0.4, 95_000.0),
            risk,
            Decimal::from(1_000_000),
            Decimal::ZERO,
        )
        .await?;
        let sell_close = UtcTimestamp(newest_close.0 - chrono::Duration::minutes(bars_ago));
        let buy_close = UtcTimestamp(sell_close.0 - chrono::Duration::minutes(1));
        let checkpoint = Box::pin(seed_filled_buy_episode(
            &database,
            &closed,
            &venue,
            &policy,
            &session_id,
            buy_close,
        ))
        .await?;
        let held = backcraft_engine::strategy::PositionView::basic(
            AssetQuantity::new(Decimal::from(4))?,
            Weight::new(Decimal::new(4, 1))?,
            Some(buy_close),
            Some(1),
        );
        seed_causal_decision_with_checkpoint(
            &database,
            checkpoint,
            &session_id,
            sell_close,
            90_000,
            &held,
            "SELL",
        )
        .await?;
        // From here the private stream drops while the exit is priced.
        let _ = fence.set(closed.inner.automation_live_venue.private_readiness_fence());
        let carried = Self {
            root,
            owner,
            database,
            risk_guard,
            control,
            venue,
            session_id,
        };
        closed
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        assert_eq!(carried.exit_state(&closed).await?, "RESERVED");
        assert_eq!(carried.venue.submit_count(), 1, "only the entry was sent");
        Ok((carried, closed, newest_close))
    }

    /// Stands in for the clock passing the session's own feed-age bound.
    async fn set_max_feed_age(&self, seconds: u32) -> TestResult {
        let session_id = self.session_id.clone();
        self.database
            .call("test_feed_age_bound_passed", move |store| {
                store
                    .connection
                    .execute(
                        "UPDATE automation_sessions SET risk_json=\
                         json_set(risk_json,'$.max_feed_age_seconds',?1) WHERE session_id=?2",
                        rusqlite::params![seconds, session_id.as_str()],
                    )
                    .map_err(|err| LabError::Internal(err.to_string()))
            })
            .await?;
        Ok(())
    }

    /// A fresh service on the same database, venue and risk guard, its private
    /// readiness open. The startup recovery of a restarted process is not run.
    fn reopened(&self, upbit: UpbitClient) -> TestResult<JobService> {
        build_live_service_with_feed(
            self.database.clone(),
            self.root.0.clone(),
            Arc::new(self.venue.clone()),
            self.risk_guard.clone(),
            upbit,
            None,
        )
    }

    async fn order_state(&self, service: &JobService) -> TestResult<serde_json::Value> {
        Ok(self.orders(service).await?[0]["state"].clone())
    }

    async fn exit_state(&self, service: &JobService) -> TestResult<serde_json::Value> {
        Ok(self
            .orders(service)
            .await?
            .as_array()
            .and_then(|orders| orders.iter().find(|order| order["side"] == "ASK"))
            .ok_or("the ledger holds no exit order")?["state"]
            .clone())
    }

    async fn orders(&self, service: &JobService) -> TestResult<serde_json::Value> {
        session_orders(service, &self.session_id).await
    }

    async fn pre_send_rejection(&self, service: &JobService) -> TestResult<String> {
        let events = service
            .automation_session_query(AutomationSessionQuery::Events {
                cursor: None,
                session_id: self.session_id.clone(),
                limit: 50,
                tail: false,
            })
            .await?;
        Ok(events["items"]
            .as_array()
            .ok_or("events missing items array")?
            .iter()
            .find(|event| event["kind"] == "INTENT_REJECTED" && event["detail"]["pre_send"] == true)
            .and_then(|event| event["detail"]["reason"].as_str())
            .ok_or("expected a pre-send INTENT_REJECTED event")?
            .to_owned())
    }

    fn finish(self) -> TestResult {
        drop(self.control);
        drop(self.database);
        self.owner.shutdown()?;
        Ok(())
    }
}

async fn session_orders(
    service: &JobService,
    session_id: &AutomationSessionId,
) -> TestResult<serde_json::Value> {
    let ledger = service
        .automation_session_query(AutomationSessionQuery::Ledger {
            cursor: None,
            session_id: session_id.clone(),
            limit: 20,
        })
        .await?;
    Ok(ledger["orders"].clone())
}

fn offline_upbit() -> Result<UpbitClient, LabError> {
    UpbitClient::synthetic_local("http://127.0.0.1:1")
}

fn carried_entry_risk() -> TestResult<AutomationRiskPolicy> {
    guard_risk_policy(OrderbookLiquidityGuard {
        max_spread_bps: Some(20),
        max_estimated_slippage_bps: Some(10),
        max_orderbook_age_seconds: Some(30),
    })
}

/// A LIVE entry reserved against a good book but not sent in that cycle is
/// guarded again when a later cycle (here with readiness open again) would send
/// it: the book has widened since, so the reservation is released unsent.
#[tokio::test]
async fn a_carried_over_live_entry_is_released_unsent_when_its_book_turned_bad() -> TestResult {
    let (carried, first, _) =
        CarriedEntry::reserve(carried_entry_risk()?, None, offline_upbit()?, 0).await?;
    drop(first);

    let second = carried.reopened(offline_upbit()?)?;
    second.seed_orderbook_for_test(build_snapshot(
        MarketId::krw_btc(),
        UtcTimestamp::now(),
        &[("102500", "97500", "100", "100")],
    )?);
    second
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;

    assert_eq!(
        carried.venue.submit_count(),
        0,
        "a bad book must keep the entry unsent"
    );
    assert_eq!(carried.order_state(&second).await?, "REJECTED");
    let reason = carried.pre_send_rejection(&second).await?;
    assert!(
        reason.starts_with("ORDERBOOK_SPREAD_EXCEEDED:"),
        "got {reason}"
    );
    drop(second);
    carried.finish()
}

/// The same carry-over with a book that stays good: the exchange flagged the
/// market after the reservation, so the entry is released unsent.
#[tokio::test]
async fn a_carried_over_live_entry_is_released_unsent_when_its_market_became_flagged() -> TestResult
{
    let mut risk = carried_entry_risk()?;
    risk.block_warning_market_entries = true;
    let unflagged = vec![catalog_entry(TEST_MARKET, false)?];
    let (carried, first, _) =
        CarriedEntry::reserve(risk, Some(unflagged), offline_upbit()?, 0).await?;
    drop(first);

    let second = carried.reopened(offline_upbit()?)?;
    second.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
    second.seed_market_catalog_for_test(vec![catalog_entry(TEST_MARKET, true)?]);
    second
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;

    assert_eq!(
        carried.venue.submit_count(),
        0,
        "a flagged market must keep the entry unsent"
    );
    assert_eq!(carried.order_state(&second).await?, "REJECTED");
    let reason = carried.pre_send_rejection(&second).await?;
    assert!(
        reason.starts_with("MARKET_INVESTMENT_WARNING_ACTIVE:"),
        "got {reason}"
    );
    drop(second);
    carried.finish()
}

/// The same carry-over with nothing wrong: both guards pass again and the
/// entry is sent, once.
#[tokio::test]
async fn a_carried_over_live_entry_is_sent_once_when_its_guards_still_pass() -> TestResult {
    let mut risk = carried_entry_risk()?;
    risk.block_warning_market_entries = true;
    let unflagged = vec![catalog_entry(TEST_MARKET, false)?];
    let (carried, first, _) =
        CarriedEntry::reserve(risk, Some(unflagged.clone()), offline_upbit()?, 0).await?;
    drop(first);
    assert_eq!(carried.venue.submit_count(), 0);

    let second = carried.reopened(offline_upbit()?)?;
    second.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
    second.seed_market_catalog_for_test(unflagged);
    for _ in 0..2 {
        second
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
    }

    assert_eq!(carried.venue.submit_count(), 1);
    assert_eq!(carried.order_state(&second).await?, "FILLED");
    drop(second);
    carried.finish()
}

/// Private readiness stays closed over a carried-over entry. No candle
/// is saved while it waits, so it is released before the backlog outgrows one
/// 199-candle page: at the feed age the send claim refuses, or, when that age
/// is longer than a page, one catch-up batch short of the page. The session
/// then catches up behind the closed readiness and judges the newest bar once
/// it reopens.
#[tokio::test]
async fn a_reservation_kept_by_closed_readiness_is_released_before_the_cursor_is_lost() -> TestResult
{
    use super::position_journey_tests::{flat, page, serve_feed};

    // (bars behind the newest close, the feed-age bound that then applies)
    for (bars_ago, max_feed_age_seconds) in [(100, 3_600), (180, 86_400)] {
        let served = Arc::new(Mutex::new(None));
        let (_stop_feed, feed_stopped) = tokio::sync::oneshot::channel();
        let feed = serve_feed(Arc::clone(&served), feed_stopped).await?;
        let upbit = || UpbitClient::synthetic_local(&format!("http://{feed}"));
        let mut risk = carried_entry_risk()?;
        risk.max_feed_age_seconds = 86_400;
        let (carried, closed, newest_close) =
            CarriedEntry::reserve(risk, None, upbit()?, bars_ago).await?;
        carried.set_max_feed_age(max_feed_age_seconds).await?;
        let newest = newest_close.0.timestamp();
        let bars: Vec<_> = (1..=bars_ago)
            .map(|age| flat(newest - age * 60, 100_000))
            .collect();
        *served
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(page(&bars));

        // One pass releases; each later one saves up to 32 bars.
        for _ in 0..8 {
            closed
                .process_due_automation_sessions(UtcTimestamp::now())
                .await?;
        }
        assert_eq!(carried.order_state(&closed).await?, "REJECTED");
        let reason = carried.pre_send_rejection(&closed).await?;
        assert!(
            reason.ends_with("finalized feed became stale before send"),
            "got {reason}"
        );
        // Only the newest bar still waits for the private account.
        let view = closed
            .load_runtime_record(&carried.session_id, UtcTimestamp::now())
            .await?
            .view;
        assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
        assert_eq!(view.recovery_reason, None);
        assert_eq!(
            view.last_finalized_candle_at,
            Some(UtcTimestamp(newest_close.0 - chrono::Duration::minutes(1)))
        );
        drop(closed);

        let reopened = carried.reopened(upbit()?)?;
        reopened
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        let view = reopened
            .load_runtime_record(&carried.session_id, UtcTimestamp::now())
            .await?
            .view;
        assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
        assert_eq!(view.last_finalized_candle_at, Some(newest_close));
        assert_eq!(carried.venue.submit_count(), 0);
        drop(reopened);
        carried.finish()?;
    }
    Ok(())
}

/// A carried-over exit past the entry's bar bound but within the feed age, the
/// public feed down with the private account: it waits and is sent once when
/// the account is back. Released, it could not be decided again.
#[tokio::test]
async fn a_carried_over_live_exit_outlasts_the_bar_bound_and_is_sent_once() -> TestResult {
    let (carried, closed, _) = CarriedEntry::reserve_exit(offline_upbit()?, 180).await?;
    for _ in 0..3 {
        closed
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        assert_eq!(carried.exit_state(&closed).await?, "RESERVED");
    }
    assert_eq!(carried.venue.submit_count(), 1, "only the entry was sent");
    drop(closed);

    let reopened = carried.reopened(offline_upbit()?)?;
    for _ in 0..2 {
        reopened
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
    }
    assert_eq!(carried.venue.submit_count(), 2);
    assert_eq!(
        carried.venue.last_submitted_side(),
        Some(AutomationSide::Ask)
    );
    assert_eq!(carried.exit_state(&reopened).await?, "FILLED");
    drop(reopened);
    carried.finish()
}

/// Past the feed age with no candle to be had, the send claim refuses an exit
/// too, so it is released behind the closed readiness; once the feed is back
/// the session's candle cursor moves again.
#[tokio::test]
async fn a_carried_over_live_exit_is_released_once_the_feed_is_older_than_its_bound() -> TestResult
{
    use super::position_journey_tests::{flat, page, serve_feed};

    let served = Arc::new(Mutex::new(None));
    let (_stop_feed, feed_stopped) = tokio::sync::oneshot::channel();
    let feed = serve_feed(Arc::clone(&served), feed_stopped).await?;
    let upbit = UpbitClient::synthetic_local(&format!("http://{feed}"))?;
    let (carried, closed, newest_close) = CarriedEntry::reserve_exit(upbit, 20).await?;
    carried.set_max_feed_age(600).await?;

    closed
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_eq!(carried.exit_state(&closed).await?, "REJECTED");
    assert_eq!(
        carried.pre_send_rejection(&closed).await?,
        "BLOCKED_EVIDENCE: finalized feed became stale before send"
    );
    let newest = newest_close.0.timestamp();
    let bars: Vec<_> = (1..=20)
        .map(|age| flat(newest - age * 60, 100_000))
        .collect();
    *served
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(page(&bars));
    closed
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    let view = closed
        .load_runtime_record(&carried.session_id, UtcTimestamp::now())
        .await?
        .view;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
    // Only the newest bar still waits for the private account.
    assert_eq!(
        view.last_finalized_candle_at,
        Some(UtcTimestamp(newest_close.0 - chrono::Duration::minutes(1)))
    );
    assert_eq!(carried.venue.submit_count(), 1, "only the entry was sent");
    drop(closed);
    carried.finish()
}

/// Move the session's start to half a minute before `close`.
async fn backdate_session_start(
    database: &DatabaseHandle,
    session_id: &AutomationSessionId,
    close: UtcTimestamp,
) -> TestResult {
    let session_id = session_id.clone();
    database
        .call("test_backdate_session_start_for_buy", move |store| {
            let start = UtcTimestamp(close.0 - chrono::Duration::seconds(30));
            store
                .connection
                .execute(
                    "UPDATE automation_sessions SET created_at_utc=?1 WHERE session_id=?2",
                    rusqlite::params![start.to_rfc3339(), session_id.as_str()],
                )
                .map_err(|err| LabError::Internal(err.to_string()))?;
            Ok(())
        })
        .await?;
    Ok(())
}

struct BuyEpisodeSpec<'a> {
    session_id: &'a AutomationSessionId,
    market_code: &'a str,
    close_price_krw: i64,
    buy_close: UtcTimestamp,
}

async fn seed_filled_buy_episode_for_market(
    database: &DatabaseHandle,
    service: &JobService,
    venue: &GuardLiveVenue,
    policy: &FrozenPolicyRevision,
    spec: BuyEpisodeSpec<'_>,
) -> TestResult<AutomationCheckpoint> {
    backdate_session_start(database, spec.session_id, spec.buy_close).await?;

    let initial_cp = AutomationCheckpoint::compile(
        policy,
        MarketId::parse_upbit(spec.market_code)?,
        CandleInterval::M1,
    )?;
    let position = backcraft_engine::strategy::PositionView::cash()?;
    let (_, cp_after_buy) = seed_causal_decision_for_market_with_checkpoint(
        database,
        initial_cp,
        spec.session_id,
        SeedDecisionSpec {
            market_code: spec.market_code,
            close_time: spec.buy_close,
            close_price_krw: spec.close_price_krw,
            position: &position,
            expected_action: "BUY",
        },
    )
    .await?;
    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_eq!(venue.submit_count(), 1);
    assert_eq!(venue.last_submitted_side(), Some(AutomationSide::Bid));

    // Account reads are comparable only in a later whole second than the fill.
    let now_subsec = UtcTimestamp::now().0.timestamp_subsec_millis();
    tokio::time::sleep(std::time::Duration::from_millis(
        1_020 - u64::from(now_subsec),
    ))
    .await;
    Ok(cp_after_buy)
}

async fn seed_filled_buy_episode(
    database: &DatabaseHandle,
    service: &JobService,
    venue: &GuardLiveVenue,
    policy: &FrozenPolicyRevision,
    session_id: &AutomationSessionId,
    buy_close: UtcTimestamp,
) -> TestResult<AutomationCheckpoint> {
    seed_filled_buy_episode_for_market(
        database,
        service,
        venue,
        policy,
        BuyEpisodeSpec {
            session_id,
            market_code: TEST_MARKET,
            close_price_krw: 100_000,
            buy_close,
        },
    )
    .await
}

fn catalog_entry(
    market_code: &str,
    investment_warning: bool,
) -> Result<UpbitKrwMarketEntry, LabError> {
    Ok(UpbitKrwMarketEntry {
        market: MarketId::parse_upbit(market_code)?,
        korean_name: format!("{market_code} 테스트"),
        english_name: market_code.to_owned(),
        investment_warning,
        caution: MarketCautionFlags::default(),
        tick_size_krw: None,
        supported_levels: Vec::new(),
    })
}

fn book_for_market(
    market_code: &str,
    provider_at: UtcTimestamp,
) -> Result<OrderbookSnapshot, LabError> {
    build_snapshot(
        MarketId::parse_upbit(market_code)?,
        provider_at,
        &[
            ("100050", "99950", "2", "3"),
            ("100150", "99850", "4", "5"),
            ("100300", "99700", "4", "7"),
        ],
    )
}

#[tokio::test]
async fn live_altcoin_sol_admitted_and_executes_when_not_warning_flagged() -> TestResult {
    let sol_book = book_for_market("KRW-SOL", UtcTimestamp::now())?;
    let (submits, decision, ledger, _) = Box::pin(run_live_market_buy_case(LiveBuyCaseSpec {
        market_code: "KRW-SOL",
        guard: OrderbookLiquidityGuard {
            max_spread_bps: Some(15),
            max_estimated_slippage_bps: Some(10),
            max_orderbook_age_seconds: Some(30),
        },
        block_warning_market_entries: true,
        seeded_book: Some(sol_book),
        seeded_catalog: Some(vec![catalog_entry("KRW-SOL", false)?]),
    }))
    .await?;

    assert_eq!(submits, 1);
    assert_eq!(decision["decision"]["state"], "ORDER_RECONCILED");
    let orders = ledger["orders"]
        .as_array()
        .ok_or("ledger orders array missing")?;
    assert_eq!(orders.len(), 1);
    assert_eq!(orders[0]["market"], "KRW-SOL");
    assert_eq!(orders[0]["side"], "BID");
    assert_eq!(orders[0]["state"], "FILLED");
    Ok(())
}

#[tokio::test]
async fn live_investment_warning_and_unlisted_market_entries_reject_bid_fail_closed() -> TestResult
{
    let now = UtcTimestamp::now();
    let guard = OrderbookLiquidityGuard {
        max_spread_bps: Some(15),
        max_estimated_slippage_bps: Some(10),
        max_orderbook_age_seconds: Some(30),
    };
    let pepe_book = book_for_market("KRW-PEPE", now)?;

    let cases = [
        (
            "MARKET_INVESTMENT_WARNING_ACTIVE:",
            Some(vec![catalog_entry("KRW-PEPE", true)?]),
        ),
        (
            "MARKET_NOT_LISTED_IN_KRW_CATALOG:",
            Some(vec![catalog_entry("KRW-BTC", false)?]),
        ),
        ("MARKET_CATALOG_UNVERIFIED:", None),
    ];

    for (expected_prefix, seeded_catalog) in cases {
        let (submits, decision, ledger, events) =
            Box::pin(run_live_market_buy_case(LiveBuyCaseSpec {
                market_code: "KRW-PEPE",
                guard,
                block_warning_market_entries: true,
                seeded_book: Some(pepe_book.clone()),
                seeded_catalog,
            }))
            .await?;
        assert_rejected_intent(submits, &decision, &ledger, &events, expected_prefix)?;
    }
    Ok(())
}

async fn assert_second_order_filled_ask(
    service: &JobService,
    venue: &GuardLiveVenue,
    session_id: AutomationSessionId,
    sell_intent_id: crate::contracts::AutomationIntentId,
    expected_market: &str,
) -> TestResult {
    let decision = service
        .automation_session_query(AutomationSessionQuery::Decision {
            session_id: session_id.clone(),
            intent_id: sell_intent_id,
        })
        .await?;
    let ledger = service
        .automation_session_query(AutomationSessionQuery::Ledger {
            cursor: None,
            session_id,
            limit: 20,
        })
        .await?;
    assert_eq!(venue.submit_count(), 2);
    assert_eq!(venue.last_submitted_side(), Some(AutomationSide::Ask));
    assert_eq!(decision["decision"]["state"], "ORDER_RECONCILED");
    let orders = ledger["orders"]
        .as_array()
        .ok_or("ledger orders array missing")?;
    assert_eq!(orders.len(), 2);
    assert_eq!(orders[1]["market"], expected_market);
    assert_eq!(orders[1]["side"], "ASK");
    assert_eq!(orders[1]["state"], "FILLED");
    Ok(())
}

#[tokio::test]
async fn live_protective_sell_exit_succeeds_on_warning_flagged_pepe_market() -> TestResult {
    let root = TempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_control) = RiskGuard::new();
    let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;

    let venue = Arc::new(GuardLiveVenue::new_for_base(
        "PEPE",
        Decimal::from(1_000_000),
        Decimal::ZERO,
    ));
    let venue_adapter: Arc<dyn VenueAdapter> = venue.clone();
    let service = build_live_service(database.clone(), root.0.clone(), venue_adapter, risk_guard)?;

    // Phase 1: enter a 4.0 PEPE position while KRW-PEPE is clean and not investment-warning flagged.
    service.seed_orderbook_for_test(book_for_market("KRW-PEPE", UtcTimestamp::now())?);
    service.seed_market_catalog_for_test(vec![catalog_entry("KRW-PEPE", false)?]);
    let mut risk = guard_risk_policy(OrderbookLiquidityGuard {
        max_spread_bps: Some(15),
        max_estimated_slippage_bps: Some(10),
        max_orderbook_age_seconds: Some(30),
    })?;
    risk.block_warning_market_entries = true;

    let (session_id, policy, close_time) = setup_live_session_for_market(
        &database,
        &service,
        LiveMarketSessionSpec {
            market_code: "KRW-PEPE",
            policy_def: rules_policy_with_threshold(0.4, 95_000.0),
            risk,
            krw_free: Decimal::from(1_000_000),
            base_free: Decimal::ZERO,
            base_mark_krw: 100_000,
        },
    )
    .await?;

    let buy_close = UtcTimestamp(close_time.0 - chrono::Duration::minutes(1));
    let cp_after_buy = Box::pin(seed_filled_buy_episode_for_market(
        &database,
        &service,
        &venue,
        &policy,
        BuyEpisodeSpec {
            session_id: &session_id,
            market_code: "KRW-PEPE",
            close_price_krw: 100_000,
            buy_close,
        },
    ))
    .await?;

    // Phase 2: exchange flags KRW-PEPE with investment_warning=true AND spread blows out;
    // protective SELL exit MUST STILL admit and execute.
    service.seed_market_catalog_for_test(vec![catalog_entry("KRW-PEPE", true)?]);
    service.seed_orderbook_for_test(build_snapshot(
        MarketId::parse_upbit("KRW-PEPE")?,
        UtcTimestamp::now(),
        &[("105000", "95000", "2", "2"), ("110000", "90000", "2", "5")],
    )?);

    let position_after_buy = backcraft_engine::strategy::PositionView::basic(
        AssetQuantity::new(Decimal::from(4))?,
        Weight::new(Decimal::new(4, 1))?,
        Some(buy_close),
        Some(1),
    );
    let (sell_intent_id, _) = seed_causal_decision_for_market_with_checkpoint(
        &database,
        cp_after_buy,
        &session_id,
        SeedDecisionSpec {
            market_code: "KRW-PEPE",
            close_time,
            close_price_krw: 90_000,
            position: &position_after_buy,
            expected_action: "SELL",
        },
    )
    .await?;

    service
        .process_due_automation_sessions(UtcTimestamp::now())
        .await?;
    assert_second_order_filled_ask(&service, &venue, session_id, sell_intent_id, "KRW-PEPE")
        .await?;

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

struct LoopbackTelemetryProbe {
    rest_ob_calls: Arc<AtomicU64>,
    ws_connections: Arc<AtomicU64>,
    ws_subscribes: Arc<Mutex<Vec<String>>>,
    ws_endpoint: String,
    rest_url: String,
    stop_tx: tokio::sync::watch::Sender<bool>,
    rest_server: tokio::task::JoinHandle<Result<(), std::io::Error>>,
    ws_server: tokio::task::JoinHandle<()>,
}

async fn start_loopback_telemetry_probe() -> TestResult<LoopbackTelemetryProbe> {
    use futures_util::{SinkExt as _, StreamExt as _};
    use std::future::IntoFuture as _;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    let rest_ob_calls = Arc::new(AtomicU64::new(0));
    let rest_ob_calls_srv = Arc::clone(&rest_ob_calls);
    let rest_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let rest_addr = rest_listener.local_addr()?;
    let (stop_tx, mut rest_stop_rx) = tokio::sync::watch::channel(false);
    let mut ws_stop_rx = stop_tx.subscribe();

    let app = axum::Router::new().route(
        "/v1/orderbook",
        axum::routing::get(move || {
            let calls = Arc::clone(&rest_ob_calls_srv);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                (axum::http::StatusCode::OK, "[]")
            }
        }),
    );
    let rest_server = tokio::spawn(
        axum::serve(rest_listener, app)
            .with_graceful_shutdown(async move {
                while !*rest_stop_rx.borrow() {
                    if rest_stop_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .into_future(),
    );

    let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let ws_addr = ws_listener.local_addr()?;
    let ws_endpoint = format!("ws://{ws_addr}/websocket/v1");
    let ws_connections = Arc::new(AtomicU64::new(0));
    let ws_subscribes = Arc::new(Mutex::new(Vec::<String>::new()));
    let ws_connections_srv = Arc::clone(&ws_connections);
    let ws_subscribes_srv = Arc::clone(&ws_subscribes);

    let ws_server = tokio::spawn(async move {
        'outer: loop {
            if *ws_stop_rx.borrow() {
                break 'outer;
            }
            let accept = tokio::select! {
                _ = ws_stop_rx.changed() => break 'outer,
                res = ws_listener.accept() => res,
            };
            let Ok((stream, _)) = accept else {
                break 'outer;
            };
            ws_connections_srv.fetch_add(1, Ordering::SeqCst);
            let Ok(mut socket) = accept_async(stream).await else {
                continue;
            };
            loop {
                if *ws_stop_rx.borrow() {
                    break 'outer;
                }
                let msg = tokio::select! {
                    _ = ws_stop_rx.changed() => break 'outer,
                    msg = socket.next() => msg,
                };
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        ws_subscribes_srv
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push(text.to_string());
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = socket.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    });

    Ok(LoopbackTelemetryProbe {
        rest_ob_calls,
        ws_connections,
        ws_subscribes,
        ws_endpoint,
        rest_url: format!("http://{rest_addr}"),
        stop_tx,
        rest_server,
        ws_server,
    })
}

async fn load_unguarded_runtime_record() -> TestResult<AutomationRuntimeRecord> {
    let root = TempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_control) = RiskGuard::new();
    let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;
    let service = build_live_service(
        database.clone(),
        root.0.clone(),
        Arc::new(GuardLiveVenue::new(Decimal::from(1_000_000), Decimal::ZERO)),
        risk_guard,
    )?;
    let (session_id, _, _) = setup_live_session_with_baseline(
        &database,
        &service,
        rules_policy_with_target(0.04004),
        guard_risk_policy(OrderbookLiquidityGuard::default())?,
        Decimal::from(1_000_000),
        Decimal::ZERO,
    )
    .await?;
    let now = UtcTimestamp::now();
    let mut record = database
        .call("load_unguarded_runtime_record_for_ws_check", move |store| {
            store.automation_runtime_record_with_policy(
                &session_id,
                now,
                LiveExecutionPolicy::OperatorEnabled,
            )
        })
        .await?;
    // A LIVE session can no longer start unguarded (one started earlier may
    // still run so); the checker's unguarded branch is covered on the
    // in-memory record.
    record.view.risk.max_spread_bps = None;
    record.view.risk.max_estimated_slippage_bps = None;
    record.view.risk.max_orderbook_age_seconds = None;
    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(record)
}

async fn assert_connected_feed_direct_non_blocking_checks(
    service: &JobService,
    feed: &crate::realtime::PublicMarketFeed,
    probe: &LoopbackTelemetryProbe,
    unguarded_record: &AutomationRuntimeRecord,
    guarded_record: &AutomationRuntimeRecord,
) -> TestResult {
    // Watch an unrelated market (KRW-ETH) so the WS connection is live, then verify
    // unguarded Bid and guarded protective Ask for KRW-BTC neither register a WS watch
    // nor call REST.
    feed.watch_microstructure_market(MarketId::parse_upbit("KRW-ETH")?);
    for _ in 0..40 {
        let subscribed = probe
            .ws_subscribes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|msg| msg.contains("KRW-ETH"));
        if subscribed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }

    let bid_plan = PlannedOrder {
        side: AutomationSide::Bid,
        order: AutomationOrderKind::MarketBuy {
            budget: QuoteAmount::new(Decimal::from(100_000))?,
        },
        requested_notional: QuoteAmount::new(Decimal::from(100_000))?,
        asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
    };
    let ask_plan = PlannedOrder {
        side: AutomationSide::Ask,
        order: AutomationOrderKind::MarketSell {
            volume: AssetQuantity::new(Decimal::from(1))?,
        },
        requested_notional: QuoteAmount::new(Decimal::from(100_000))?,
        asset_reserve: AssetQuantity::new(Decimal::from(1))?,
    };
    let held = AssetQuantity::new(Decimal::ZERO)?;
    assert!(
        service
            .check_live_orderbook_liquidity(unguarded_record, &bid_plan, held)
            .await
            .map_err(|err| format!("unguarded bid check failed: {err}"))?
            .is_none()
    );
    assert!(
        service
            .check_live_orderbook_liquidity(guarded_record, &ask_plan, held)
            .await
            .map_err(|err| format!("protective ask check failed: {err}"))?
            .is_none()
    );
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    assert!(
        !probe
            .ws_subscribes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .any(|msg| msg.contains("KRW-BTC")),
        "unguarded Bid / protective Ask must never register a WS watch for KRW-BTC"
    );
    assert_eq!(probe.rest_ob_calls.load(Ordering::SeqCst), 0);

    // When a cached book is present, protective Ask returns synchronous telemetry without REST.
    service.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
    let cached_telemetry = service
        .check_live_orderbook_liquidity(guarded_record, &ask_plan, held)
        .await
        .map_err(|err| format!("cached protective ask telemetry failed: {err}"))?;
    assert_eq!(
        cached_telemetry.map(|t| t.source),
        Some(MicrostructureDataSource::RealtimeWebsocket)
    );
    assert_eq!(probe.rest_ob_calls.load(Ordering::SeqCst), 0);
    Ok(())
}

async fn setup_guarded_session_with_pending_sell(
    database: &DatabaseHandle,
    service: &JobService,
    venue: &Arc<GuardLiveVenue>,
) -> TestResult<(
    AutomationSessionId,
    crate::contracts::AutomationIntentId,
    UtcTimestamp,
)> {
    service.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
    let (guarded_session_id, guarded_policy, close_time) = setup_live_session_with_baseline(
        database,
        service,
        rules_policy_with_threshold(0.4, 95_000.0),
        guard_risk_policy(OrderbookLiquidityGuard {
            max_spread_bps: Some(15),
            max_estimated_slippage_bps: Some(10),
            max_orderbook_age_seconds: Some(30),
        })?,
        Decimal::from(1_000_000),
        Decimal::ZERO,
    )
    .await?;
    let buy_close = UtcTimestamp(close_time.0 - chrono::Duration::minutes(1));
    let cp_after_buy = Box::pin(seed_filled_buy_episode(
        database,
        service,
        venue,
        &guarded_policy,
        &guarded_session_id,
        buy_close,
    ))
    .await?;
    service.clear_seeded_orderbooks_for_test();

    let position_after_buy = backcraft_engine::strategy::PositionView::basic(
        AssetQuantity::new(Decimal::from(4))?,
        Weight::new(Decimal::new(4, 1))?,
        Some(buy_close),
        Some(1),
    );
    let (sell_intent, _) = seed_causal_decision_with_checkpoint(
        database,
        cp_after_buy,
        &guarded_session_id,
        close_time,
        90_000,
        &position_after_buy,
        "SELL",
    )
    .await?;
    Ok((guarded_session_id, sell_intent, close_time))
}

async fn verify_protective_ask_and_connected_feed_no_watch(
    unguarded_record: &AutomationRuntimeRecord,
) -> TestResult {
    let root = TempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let probe = start_loopback_telemetry_probe().await?;
    let upbit = UpbitClient::synthetic_local(&probe.rest_url)?;
    let (feed, feed_runtime) = crate::realtime::PublicMarketFeed::start(
        upbit.clone(),
        database.clone(),
        crate::realtime::PublicMarketFeedConfig::loopback_fixture(&probe.ws_endpoint)?,
    )?;

    let (risk_guard, risk_control) = RiskGuard::new();
    let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;
    let venue = Arc::new(GuardLiveVenue::new(Decimal::from(1_000_000), Decimal::ZERO));
    let venue_adapter: Arc<dyn VenueAdapter> = venue.clone();
    let service = build_live_service_with_feed(
        database.clone(),
        root.0.clone(),
        venue_adapter,
        risk_guard,
        upbit,
        Some(feed.clone()),
    )?;

    let (guarded_session_id, sell_intent, close_time) =
        setup_guarded_session_with_pending_sell(&database, &service, &venue).await?;

    service
        .process_due_automation_sessions(UtcTimestamp(close_time.0 + chrono::Duration::seconds(5)))
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(60)).await;
    assert_second_order_filled_ask(
        &service,
        &venue,
        guarded_session_id.clone(),
        sell_intent,
        TEST_MARKET,
    )
    .await?;
    assert_eq!(probe.ws_connections.load(Ordering::SeqCst), 0);
    assert!(
        probe
            .ws_subscribes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    );
    assert_eq!(probe.rest_ob_calls.load(Ordering::SeqCst), 0);

    let now = UtcTimestamp::now();
    let guarded_record = database
        .call("load_guarded_runtime_record_for_ws_check", move |store| {
            store.automation_runtime_record_with_policy(
                &guarded_session_id,
                now,
                LiveExecutionPolicy::OperatorEnabled,
            )
        })
        .await?;
    assert_connected_feed_direct_non_blocking_checks(
        &service,
        &feed,
        &probe,
        unguarded_record,
        &guarded_record,
    )
    .await?;

    feed_runtime.shutdown().await?;
    drop(feed);
    drop(service);
    drop(control);
    drop(database);
    let _ = probe.stop_tx.send(true);
    let _ = probe.rest_server.await;
    let _ = probe.ws_server.await;
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn unguarded_bid_and_protective_ask_checks_do_not_register_ws_watch_or_call_rest()
-> TestResult {
    let unguarded_record = load_unguarded_runtime_record().await?;
    verify_protective_ask_and_connected_feed_no_watch(&unguarded_record).await
}

fn recent_h1_bar_close() -> Result<(UtcTimestamp, UtcTimestamp), Box<dyn std::error::Error>> {
    let now = UtcTimestamp::now();
    let hour_bucket = now.0.timestamp().div_euclid(3_600) * 3_600;
    let bar_close_ts = if now.0.timestamp() - hour_bucket < 10 {
        hour_bucket - 3_600
    } else {
        hour_bucket
    };
    let bar_close = UtcTimestamp(
        chrono::DateTime::from_timestamp(bar_close_ts, 0).ok_or("valid H1 bar close")?,
    );
    let started_at = UtcTimestamp(bar_close.0 - chrono::Duration::seconds(30));
    Ok((bar_close, started_at))
}

async fn start_live_h1_session(
    database: &backcraft_storage::storage::owner::DatabaseHandle,
    prefix: &str,
    target_weight: f64,
    risk: crate::contracts::AutomationRiskPolicy,
    started_at: UtcTimestamp,
) -> Result<
    (
        crate::contracts::AutomationSessionId,
        crate::contracts::FrozenPolicyRevision,
    ),
    Box<dyn std::error::Error>,
> {
    let write_policy = crate::contracts::PolicyWrite::Create {
        request_id: RequestId::new(format!("{prefix}-policy-create"))?,
        definition: rules_policy_with_target(target_weight),
    };
    let policy = database
        .call("test_create_h1_policy", move |store| {
            store.write_policy(&write_policy, started_at)
        })
        .await?
        .snapshot;
    let mut start = AutomationSessionWrite::Start {
        request_id: RequestId::new(format!("{prefix}-session-start"))?,
        policy_ref: policy.reference.clone(),
        market: MarketId::krw_btc(),
        decision_interval: CandleInterval::H1,
        mode: AutomationSessionMode::Live,
        risk,
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    let frozen = policy.clone();
    let session_id = database
        .call("test_start_h1_session", move |store| {
            let approval_id =
                backcraft_storage::storage::test_support::register_matching_live_approval_for_test(
                    store,
                    TEST_ACCOUNT_ID,
                    &frozen,
                    &start,
                    started_at,
                )?;
            if let AutomationSessionWrite::Start {
                approval_id: slot, ..
            } = &mut start
            {
                *slot = Some(approval_id);
            }
            store.automation_begin_request(&start, Some(TEST_ACCOUNT_ID), started_at)?;
            store.automation_write_with_policy(
                &start,
                Some(frozen),
                Some(TEST_ACCOUNT_ID.to_owned()),
                started_at,
                LiveExecutionPolicy::OperatorEnabled,
            )
        })
        .await?
        .session
        .session_id;
    super::tests::seed_active_allocation(database, session_id.clone()).await?;
    Ok((session_id, policy))
}

async fn seed_finalized_h1_decision(
    database: &backcraft_storage::storage::owner::DatabaseHandle,
    session_id: &crate::contracts::AutomationSessionId,
    policy: &crate::contracts::FrozenPolicyRevision,
    bar_close: UtcTimestamp,
    intent_seed: &str,
    decision_label: &'static str,
) -> TestResult {
    let candle = CandleRecord {
        market: TEST_MARKET.into(),
        interval: CandleInterval::H1,
        open_time_utc: UtcTimestamp(bar_close.0 - chrono::Duration::hours(1)),
        close_time_utc: bar_close,
        open: price("100000")?,
        high: price("100000")?,
        low: price("100000")?,
        close: price("100000")?,
        volume: qty("1")?,
        quote_turnover: QuoteAmount::new(Decimal::from(100_000))?,
        completed: true,
    };
    let digest = crate::contracts::observation_digest(&candle)?;
    let obs = CandleObservation {
        id: ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    };
    let mut cp = AutomationCheckpoint::compile(policy, MarketId::krw_btc(), CandleInterval::H1)?;
    let cash_pos = backcraft_engine::strategy::PositionView::cash()?;
    let eval = cp
        .observe(&obs, cash_pos)?
        .ok_or("H1 evaluation must fire")?;
    cp.last_observation = Some(obs.clone());
    let cp_json = serde_json::to_string(&cp)?;
    let eval_json = evaluation_to_value(&eval, Some(cash_pos.actual_weight));
    let intent_id = crate::contracts::AutomationIntentId::from_seed(intent_seed);
    let sid = session_id.clone();
    database
        .call("seed_finalized_h1_decision", move |store| {
            store.automation_record_decision(
                &sid,
                &obs,
                &cp_json,
                &intent_id,
                decision_label,
                &eval_json,
                UtcTimestamp::now(),
            )
        })
        .await?;
    Ok(())
}

async fn verify_intrabar_rally_and_trailing_stop_exit(
    service: &JobService,
    venue: &GuardLiveVenue,
    session_id: &crate::contracts::AutomationSessionId,
    bar_close: UtcTimestamp,
    mut record: AutomationRuntimeRecord,
) -> TestResult {
    // Phase 1 (mid-H1 rally): best_bid = 104,000 -> peak ratchets to 104,000, trailing floor = 101,400.
    let rally_book = build_snapshot(
        MarketId::krw_btc(),
        UtcTimestamp::now(),
        &[
            ("104050", "104000", "5", "5"),
            ("104100", "103950", "5", "5"),
        ],
    )?;
    service.seed_orderbook_for_test(rally_book);
    assert!(
        !service
            .evaluate_intrabar_realtime_protection(&mut record)
            .await?
    );
    assert_eq!(venue.submit_count(), 1);
    let cp_after_rally: AutomationCheckpoint = serde_json::from_str(&record.checkpoint_json)?;
    assert_eq!(cp_after_rally.episode_peak_price, Some(price("104000")?));
    assert_eq!(
        cp_after_rally
            .last_observation
            .as_ref()
            .map(|o| o.candle.close_time_utc),
        Some(bar_close)
    );

    // Phase 2 (mid-H1 drop below 101,400): best_bid = 101,000 -> immediate protective SELL before bar close.
    let drop_book = build_snapshot(
        MarketId::krw_btc(),
        UtcTimestamp::now(),
        &[
            ("101050", "101000", "5", "5"),
            ("101100", "100950", "5", "5"),
        ],
    )?;
    service.seed_orderbook_for_test(drop_book);
    assert!(
        service
            .evaluate_intrabar_realtime_protection(&mut record)
            .await?
    );
    record = service
        .load_runtime_record(session_id, UtcTimestamp::now())
        .await?;
    assert!(service.process_pending_intents(&record).await?);
    assert_eq!(venue.submit_count(), 2);
    assert_eq!(venue.last_submitted_side(), Some(AutomationSide::Ask));

    // Finalized candle cursor and checkpoint invariants remain preserved; position is now flat.
    service
        .refresh_account(AutomationSessionMode::Live, TEST_ACCOUNT_ID)
        .await?;
    let final_record = service
        .load_runtime_record(session_id, UtcTimestamp::now())
        .await?;
    assert_eq!(final_record.view.last_finalized_candle_at, Some(bar_close));
    let final_cp: AutomationCheckpoint = serde_json::from_str(&final_record.checkpoint_json)?;
    assert_eq!(
        final_cp
            .last_observation
            .as_ref()
            .map(|o| o.candle.close_time_utc),
        Some(bar_close)
    );
    assert_eq!(final_cp.episode_peak_price, None);
    assert_eq!(
        final_record
            .view
            .releasable_quantity
            .map(AssetQuantity::get),
        Some(Decimal::ZERO)
    );
    // Review snapshot & CandleObserved bijection must succeed with synthetic intrabar rows isolated.
    let _perf = service
        .automation_session_query(AutomationSessionQuery::Performance {
            session_id: session_id.clone(),
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn intrabar_realtime_orderbook_stop_exits_before_bar_close_and_preserves_cursor() -> TestResult
{
    let root = TempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_control) = RiskGuard::new();
    let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;

    let venue = Arc::new(GuardLiveVenue::new(Decimal::from(1_000_000), Decimal::ZERO));
    let venue_adapter: Arc<dyn VenueAdapter> = venue.clone();
    let service = build_live_service(database.clone(), root.0.clone(), venue_adapter, risk_guard)?;
    let (bar_close, started_at) = recent_h1_bar_close()?;

    let mut risk = guard_risk_policy(OrderbookLiquidityGuard {
        max_spread_bps: Some(30),
        max_estimated_slippage_bps: Some(30),
        max_orderbook_age_seconds: Some(30),
    })?;
    risk.hard_stop_loss_bps = Some(300); // 97,000 floor from 100,000 entry
    risk.trailing_stop_bps = Some(250); // 2.5% trail below episode peak
    risk.breakeven_trigger_bps = Some(200); // arms at 102,000
    risk.breakeven_offset_bps = Some(20); // floor 100,200 once armed
    risk.max_orders_per_interval = 5;
    risk.max_feed_age_seconds = 7_200;

    let (session_id, policy) =
        start_live_h1_session(&database, "intrabar-h1", 0.25, risk, started_at).await?;
    service
        .refresh_account(AutomationSessionMode::Live, TEST_ACCOUNT_ID)
        .await?;
    service.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
    seed_finalized_h1_decision(
        &database,
        &session_id,
        &policy,
        bar_close,
        "intrabar-h1-entry",
        "BUY",
    )
    .await?;

    // Admit & execute the entry BUY order on the H1 bar.
    let mut record = service
        .load_runtime_record(&session_id, UtcTimestamp::now())
        .await?;
    assert!(service.process_pending_intents(&record).await?);
    assert_eq!(venue.submit_count(), 1);
    assert_eq!(venue.last_submitted_side(), Some(AutomationSide::Bid));

    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    service
        .refresh_account(AutomationSessionMode::Live, TEST_ACCOUNT_ID)
        .await?;
    record = service
        .load_runtime_record(&session_id, UtcTimestamp::now())
        .await?;
    assert_eq!(record.view.last_finalized_candle_at, Some(bar_close));
    assert!(
        record
            .view
            .releasable_quantity
            .is_some_and(|held| held.get() > Decimal::ZERO)
    );

    verify_intrabar_rally_and_trailing_stop_exit(&service, &venue, &session_id, bar_close, record)
        .await?;

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

fn tactical_bid(
    request_id: &str,
    session_id: &crate::contracts::AutomationSessionId,
    expected_sequence: u64,
    krw: i64,
    rationale: &str,
) -> Result<AutomationSessionWrite, Box<dyn std::error::Error>> {
    Ok(AutomationSessionWrite::TacticalOrder {
        request_id: RequestId::new(request_id)?,
        session_id: session_id.clone(),
        expected_sequence,
        side: AutomationSide::Bid,
        quote_amount_krw: Some(QuoteAmount::new(Decimal::from(krw))?),
        volume: None,
        sell_fraction: None,
        rationale: rationale.into(),
    })
}

fn tactical_ask(
    request_id: &str,
    session_id: &crate::contracts::AutomationSessionId,
    expected_sequence: u64,
    volume: Option<AssetQuantity>,
    sell_fraction: Option<Weight>,
    rationale: &str,
) -> Result<AutomationSessionWrite, Box<dyn std::error::Error>> {
    Ok(AutomationSessionWrite::TacticalOrder {
        request_id: RequestId::new(request_id)?,
        session_id: session_id.clone(),
        expected_sequence,
        side: AutomationSide::Ask,
        quote_amount_krw: None,
        volume,
        sell_fraction,
        rationale: rationale.into(),
    })
}

async fn verify_tactical_bid_guards_and_cas(
    service: &JobService,
    venue: &GuardLiveVenue,
    session_id: &crate::contracts::AutomationSessionId,
    seq0: u64,
) -> Result<u64, Box<dyn std::error::Error>> {
    // 1. Wide spread (200 bps > 30 bps guard) MUST block tactical BID at liquidity guard.
    service.seed_orderbook_for_test(build_snapshot(
        MarketId::krw_btc(),
        UtcTimestamp::now(),
        &[("101000", "99000", "5", "5")],
    )?);
    let wide_resp = service
        .automation_session_write(tactical_bid(
            "tactical-bid-wide-spread",
            session_id,
            seq0,
            100_000,
            "Attempt entry on wide book",
        )?)
        .await?;
    assert!(wide_resp.order.is_none());
    assert_eq!(venue.submit_count(), 0);
    assert!(
        wide_resp
            .receipt
            .reason
            .as_deref()
            .is_some_and(|r| r.contains("SPREAD") || r.contains("REJECTED"))
    );
    let seq1 = wide_resp.session.sequence;
    assert_eq!(seq1, seq0 + 1);

    // 2. Tight book (10 bps <= 30 bps) admits & executes tactical BID of 100,000 KRW; replay & stale CAS hold.
    service.seed_orderbook_for_test(build_snapshot(
        MarketId::krw_btc(),
        UtcTimestamp::now(),
        &[("100000", "99900", "5", "5"), ("100100", "99800", "5", "5")],
    )?);
    let bid_write = tactical_bid(
        "tactical-bid-tight-book",
        session_id,
        seq1,
        100_000,
        "Breakout confirmation tactical entry",
    )?;
    let bid_resp = service.automation_session_write(bid_write.clone()).await?;
    assert_eq!(
        bid_resp
            .order
            .as_ref()
            .ok_or("tight-book BID must execute")?
            .side,
        AutomationSide::Bid
    );
    assert_eq!(venue.submit_count(), 1);
    let seq2 = bid_resp.session.sequence;
    assert_eq!(seq2, seq1 + 1);

    let replayed = service.automation_session_write(bid_write).await?;
    assert_eq!(
        replayed.receipt.outcome,
        crate::contracts::AutomationCommandOutcome::Replayed
    );
    assert_eq!(venue.submit_count(), 1);
    assert!(
        service
            .automation_session_write(tactical_bid(
                "tactical-bid-stale-seq",
                session_id,
                seq1,
                50_000,
                "Stale sequence"
            )?)
            .await
            .is_err()
    );
    Ok(seq2)
}

async fn verify_tactical_ask_session_scope(
    service: &JobService,
    venue: &GuardLiveVenue,
    session_id: &crate::contracts::AutomationSessionId,
    seq2: u64,
) -> TestResult {
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    service
        .refresh_account(AutomationSessionMode::Live, TEST_ACCOUNT_ID)
        .await?;
    let after_buy: AutomationSessionView = serde_json::from_value(
        service
            .automation_session_query(AutomationSessionQuery::Get {
                session_id: session_id.clone(),
            })
            .await?,
    )?;
    let owned_qty = after_buy
        .releasable_quantity
        .ok_or("session must own bought BTC")?
        .get();
    assert!(owned_qty > Decimal::ZERO && owned_qty < Decimal::from(2));

    // 3. Explicit ASK volume exceeding session's own releasable_quantity MUST fail closed.
    assert!(
        service
            .automation_session_write(tactical_ask(
                "tactical-ask-oversell",
                session_id,
                seq2,
                Some(AssetQuantity::new(Decimal::from(2))?),
                None,
                "Never sell user inventory",
            )?)
            .await
            .is_err()
    );
    assert_eq!(venue.submit_count(), 1);

    // 4. Tactical ASK with sell_fraction = 0.5 sells exactly 50% of session-owned BTC.
    let expected_half = (owned_qty * Decimal::new(5, 1))
        .round_dp_with_strategy(8, rust_decimal::RoundingStrategy::ToZero);
    let ask_resp = service
        .automation_session_write(tactical_ask(
            "tactical-ask-half",
            session_id,
            seq2,
            None,
            Some(Weight::new(Decimal::new(5, 1))?),
            "Scale out half",
        )?)
        .await?;
    let ask_order = ask_resp
        .order
        .as_ref()
        .ok_or("tactical ASK 50% must execute")?;
    assert_eq!(ask_order.side, AutomationSide::Ask);
    assert_eq!(ask_order.executed_volume.get(), expected_half);
    assert_eq!(venue.submit_count(), 2);
    // Review snapshot & CandleObserved bijection must succeed with synthetic tactical rows isolated.
    let _perf = service
        .automation_session_query(AutomationSessionQuery::Performance {
            session_id: session_id.clone(),
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn tactical_order_bid_and_ask_enforce_liquidity_guard_session_scope_and_cas() -> TestResult {
    let root = TempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_control) = RiskGuard::new();
    let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;

    // Venue starts with 1,000,000 KRW plus 2.0 BTC of pre-existing user inventory that the session MUST NOT sell.
    let venue = Arc::new(GuardLiveVenue::new(
        Decimal::from(1_000_000),
        Decimal::from(2),
    ));
    let venue_adapter: Arc<dyn VenueAdapter> = venue.clone();
    let service = build_live_service(database.clone(), root.0.clone(), venue_adapter, risk_guard)?;

    let mut risk = guard_risk_policy(OrderbookLiquidityGuard {
        max_spread_bps: Some(30),
        max_estimated_slippage_bps: Some(30),
        max_orderbook_age_seconds: Some(30),
    })?;
    risk.max_orders_per_interval = 5;
    risk.max_feed_age_seconds = 7_200;

    let (bar_close, started_at) = recent_h1_bar_close()?;
    let (session_id, policy) =
        start_live_h1_session(&database, "tactical", 0.0, risk, started_at).await?;
    seed_finalized_h1_decision(
        &database,
        &session_id,
        &policy,
        bar_close,
        "tactical-mark-hold",
        "HOLD",
    )
    .await?;
    service
        .refresh_account(AutomationSessionMode::Live, TEST_ACCOUNT_ID)
        .await?;

    let initial_view: AutomationSessionView = serde_json::from_value(
        service
            .automation_session_query(AutomationSessionQuery::Get {
                session_id: session_id.clone(),
            })
            .await?,
    )?;
    let seq2 =
        verify_tactical_bid_guards_and_cas(&service, &venue, &session_id, initial_view.sequence)
            .await?;
    verify_tactical_ask_session_scope(&service, &venue, &session_id, seq2).await?;

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}

#[tokio::test]
async fn intrabar_realtime_trade_fallback_fires_hard_stop_without_orderbook() -> TestResult {
    let root = TempRoot::new()?;
    let owner = DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let (risk_guard, risk_control) = RiskGuard::new();
    let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;

    let venue = Arc::new(GuardLiveVenue::new(Decimal::from(1_000_000), Decimal::ZERO));
    let venue_adapter: Arc<dyn VenueAdapter> = venue.clone();
    let service = build_live_service(database.clone(), root.0.clone(), venue_adapter, risk_guard)?;
    let (bar_close, started_at) = recent_h1_bar_close()?;

    let mut risk = guard_risk_policy(OrderbookLiquidityGuard {
        max_spread_bps: Some(30),
        max_estimated_slippage_bps: Some(30),
        max_orderbook_age_seconds: Some(30),
    })?;
    risk.hard_stop_loss_bps = Some(300); // 97,000 floor from 100,000 entry
    risk.max_orders_per_interval = 5;
    risk.max_feed_age_seconds = 7_200;

    let (session_id, policy) =
        start_live_h1_session(&database, "intrabar-trade-fallback", 0.25, risk, started_at).await?;
    service
        .refresh_account(AutomationSessionMode::Live, TEST_ACCOUNT_ID)
        .await?;
    service.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
    seed_finalized_h1_decision(
        &database,
        &session_id,
        &policy,
        bar_close,
        "intrabar-trade-entry",
        "BUY",
    )
    .await?;

    let mut record = service
        .load_runtime_record(&session_id, UtcTimestamp::now())
        .await?;
    assert!(service.process_pending_intents(&record).await?);
    assert_eq!(venue.submit_count(), 1);
    assert_eq!(venue.last_submitted_side(), Some(AutomationSide::Bid));

    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    service
        .refresh_account(AutomationSessionMode::Live, TEST_ACCOUNT_ID)
        .await?;
    // Clear cached orderbook so intrabar protection MUST fall back to the WS trade stream.
    service.clear_seeded_orderbooks_for_test();
    let now = UtcTimestamp::now();
    service.seed_trade_for_test(crate::contracts::TradeTick {
        market: MarketId::krw_btc(),
        sequential_id: 9_901,
        trade_at_utc: now,
        observed_at_utc: now,
        trade_price: PriceKrw::new(Decimal::from(96_500))?,
        trade_volume: AssetQuantity::new(Decimal::ONE)?,
        notional_krw: QuoteAmount::new(Decimal::from(96_500))?,
        ask_bid: crate::contracts::TradeSide::Ask,
        change: crate::contracts::TradeChange::Fall,
        change_price: crate::contracts::SignedAmount::new(Decimal::from(-3_500))?,
        prev_closing_price: PriceKrw::new(Decimal::from(100_000))?,
        best_ask_price: None,
        best_bid_price: None,
        origin: MarketDataOrigin::ExchangeObserved,
    });
    record = service
        .load_runtime_record(&session_id, UtcTimestamp::now())
        .await?;
    assert!(
        service
            .evaluate_intrabar_realtime_protection(&mut record)
            .await?
    );
    assert!(service.process_pending_intents(&record).await?);
    assert_eq!(venue.submit_count(), 2);
    assert_eq!(venue.last_submitted_side(), Some(AutomationSide::Ask));
    service.clear_seeded_trades_for_test();

    // Confirmed bar cursor remains untouched after intrabar trade-fallback exit.
    let after = service
        .load_runtime_record(&session_id, UtcTimestamp::now())
        .await?;
    assert_eq!(after.view.last_finalized_candle_at, Some(bar_close));

    drop(service);
    drop(control);
    drop(database);
    owner.shutdown()?;
    Ok(())
}
