//! Service journeys for a held position on the durable mock venue: exits
//! under tripped risk limits, a gap with catch-up, and fail-closed evidence.
//!
//! Fixture bars are minutes in the past. The bar-clock venue settles each
//! mock fill one second after the newest served bar so the position stays
//! causal for the next bar's decision, exactly as a live fill would be.

use super::tests::make_service_with_mock_override;
use crate::contracts::venue::{
    VenueAccountBalance, VenueClientError, VenueOrderChance, VenueOrderDetail,
};
use crate::contracts::{
    AutomationOrderIdentifier, AutomationOrderRequest, AutomationRiskPolicy, AutomationSessionId,
    AutomationSessionMode, AutomationSessionState, AutomationSessionView, AutomationSessionWrite,
    BoolExpr, CandleInterval, CandleObservation, CompareOp, LabError, MarketDataOrigin, MarketId,
    NumericExpr, ObservationId, PolicyDefinition, PolicyIndicator, PolicyIndicatorKind,
    PolicyProgram, PolicyRule, PolicySignalExpiry, PolicyTarget, PolicyWrite, PriceKrw,
    QuoteAmount, RequestId, RulesProgram, UtcTimestamp, observation_digest,
};
use crate::jobs::JobService;
use crate::jobs::mock_venue::PersistentMockVenue;
use backcraft_engine::automation::{VenueAdapter, VenueFuture};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::RawObjectInput;
use backcraft_storage::storage::owner::{DatabaseHandle, DatabaseOwner};
use backcraft_upbit::upbit::risk::{RiskConfig, RiskGuard};
use rust_decimal::Decimal;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

type TestResult = Result<(), Box<dyn std::error::Error>>;
type IntentOutcome = (String, String, serde_json::Value, Option<String>);

const ACCOUNT: &str = "mock:upbit-default";

fn ts(epoch: i64) -> UtcTimestamp {
    UtcTimestamp(chrono::DateTime::from_timestamp(epoch, 0).expect("fixture instant"))
}

#[derive(Clone, Copy)]
struct Bar {
    open: i64,
    low: i64,
    close: i64,
}

fn flat(open: i64, price: i64) -> Bar {
    Bar {
        open,
        low: price,
        close: price,
    }
}

/// Provider page, newest first, as Upbit returns it.
fn page(bars: &[Bar]) -> String {
    let mut bars = bars.to_vec();
    bars.sort_unstable_by_key(|bar| std::cmp::Reverse(bar.open));
    serde_json::Value::Array(
        bars.into_iter()
            .map(|bar| {
                let open = chrono::DateTime::from_timestamp(bar.open, 0).expect("fixture open");
                serde_json::json!({
                    "market": "KRW-BTC",
                    "candle_date_time_utc": open.format("%Y-%m-%dT%H:%M:%S").to_string(),
                    "opening_price": bar.close,
                    "high_price": bar.close,
                    "low_price": bar.low,
                    "trade_price": bar.close,
                    "candle_acc_trade_volume": 1,
                    "candle_acc_trade_price": bar.close
                })
            })
            .collect(),
    )
    .to_string()
}

/// Durable mock venue whose fills settle at the fixture's bar clock.
struct BarClockVenue {
    inner: PersistentMockVenue,
    database: DatabaseHandle,
    fill_at: Arc<Mutex<UtcTimestamp>>,
}

impl VenueAdapter for BarClockVenue {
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
        _send_generation: Option<u64>,
    ) -> VenueFuture<'a, VenueOrderDetail> {
        let fill_at = *self.fill_at.lock().expect("bar clock");
        Box::pin(async move {
            let request = request.clone();
            self.database
                .call("test_bar_clock_submit", move |store| {
                    store.automation_mock_submit_order(&request, decision_mark, fill_at)
                })
                .await
                .map(Into::into)
                .map_err(|error| VenueClientError::Network(error.to_string()))
        })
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

/// Close > 0 targets `weight` of equity on every bar; `None` never fires.
fn policy(weight: Option<f64>) -> PolicyDefinition {
    let (comparison, value) = match weight {
        Some(weight) => (CompareOp::Gt, weight),
        None => (CompareOp::Lt, 1.0),
    };
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: "position-journey".into(),
        description: "SYNTHETIC_TEST_ONLY position journey".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![PolicyIndicator {
                    id: "close".into(),
                    indicator: PolicyIndicatorKind::Close,
                    source_interval: None,
                    source_market: None,
                }],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "entry".into(),
                    condition: BoolExpr::Compare {
                        comparison,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Constant { value: 0.0 },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value },
                    },
                }],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    }
}

fn risk(max_daily_loss: i64, max_feed_age_seconds: u32) -> Result<AutomationRiskPolicy, LabError> {
    Ok(AutomationRiskPolicy {
        max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
        max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
        max_asset_exposure_krw: QuoteAmount::new(Decimal::from(100_000))?,
        max_daily_loss_krw: QuoteAmount::new(Decimal::from(max_daily_loss))?,
        activation_loss_limit_krw: None,
        hard_stop_loss_bps: Some(300),
        reentry_cooldown_bars: None,
        max_open_orders: 1,
        max_orders_per_interval: 1,
        max_balance_age_seconds: 3_600,
        max_feed_age_seconds,
        max_spread_bps: None,
        max_estimated_slippage_bps: None,
        max_orderbook_age_seconds: None,
        block_warning_market_entries: false,
    })
}

/// Local provider fixture: serves the current page, or HTTP 500 when unset.
async fn serve_feed(
    served: Arc<Mutex<Option<String>>>,
    stopped: tokio::sync::oneshot::Receiver<()>,
) -> std::io::Result<std::net::SocketAddr> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let app = axum::Router::new().fallback(move || {
        let body = served.lock().expect("fixture feed").clone();
        async move {
            let status = if body.is_some() {
                axum::http::StatusCode::OK
            } else {
                axum::http::StatusCode::INTERNAL_SERVER_ERROR
            };
            (
                status,
                [("Remaining-Req", "group=candle; min=1800; sec=59")],
                body.unwrap_or_default(),
            )
        }
    });
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
    });
    Ok(address)
}

/// One isolated database, local provider fixture, mock venue and M1 session.
struct Desk {
    root: PathBuf,
    owner: Option<DatabaseOwner>,
    runtime: tokio::runtime::Runtime,
    database: DatabaseHandle,
    service: JobService,
    feed: Arc<Mutex<Option<String>>>,
    fill_at: Arc<Mutex<UtcTimestamp>>,
    stop_http: Option<tokio::sync::oneshot::Sender<()>>,
    session_id: AutomationSessionId,
    /// Consecutive minute opens, all closed before the test began.
    slots: Vec<i64>,
}

impl Desk {
    fn open(
        label: &str,
        definition: PolicyDefinition,
        risk: AutomationRiskPolicy,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::open_with_history(label, definition, risk, 12)
    }

    /// As [`Self::open`] with `minutes` consecutive closed slots.
    fn open_with_history(
        label: &str,
        definition: PolicyDefinition,
        risk: AutomationRiskPolicy,
        minutes: i64,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::open_windowed(label, definition, risk, minutes, (None, None))
    }

    /// As [`Self::open_with_history`], the session's active window bounded
    /// at the close of the named slots.
    fn open_windowed(
        label: &str,
        definition: PolicyDefinition,
        risk: AutomationRiskPolicy,
        minutes: i64,
        (from_slot, until_slot): (Option<usize>, Option<usize>),
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "backcraft-position-journey-{label}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&root)?;
        let owner = DatabaseOwner::open(root.clone())?;
        let database = owner.handle();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let base = chrono::Utc::now().timestamp().div_euclid(60) * 60;
        let slots: Vec<i64> = (0..minutes)
            .map(|index| base - (minutes + 1 - index) * 60)
            .collect();
        let feed = Arc::new(Mutex::new(None::<String>));
        let fill_at = Arc::new(Mutex::new(ts(slots[0])));
        let served = feed.clone();
        let (stop_http, stopped_http) = tokio::sync::oneshot::channel::<()>();
        let (service, session_id) = runtime.block_on(async {
            let address = serve_feed(served, stopped_http).await?;
            let mock_venue = PersistentMockVenue::new(database.clone());
            mock_venue.initialize(ts(slots[0])).await?;
            let venue = BarClockVenue {
                inner: PersistentMockVenue::new(database.clone()),
                database: database.clone(),
                fill_at: fill_at.clone(),
            };
            let service = make_service_with_mock_override(
                database.clone(),
                UpbitClient::synthetic_local(&format!("http://{address}"))?,
                mock_venue,
                root.clone(),
                Some(Arc::new(venue)),
            );
            let policy_write = PolicyWrite::Create {
                request_id: RequestId::new("position-journey-policy")?,
                definition,
            };
            let policy = database
                .call("test_create_position_policy", move |store| {
                    store.write_policy(&policy_write, UtcTimestamp::now())
                })
                .await?;
            // slots[0] is pre-start warmup; slots[1] is the first post-start bar.
            let started_at = ts(slots[2] - 1);
            let start = AutomationSessionWrite::Start {
                request_id: RequestId::new("position-journey-start")?,
                policy_ref: policy.snapshot.reference.clone(),
                market: MarketId::parse_upbit("KRW-BTC")?,
                decision_interval: CandleInterval::M1,
                mode: AutomationSessionMode::Mock,
                risk,
                active_from: from_slot.map(|slot| ts(slots[slot] + 60)),
                active_until: until_slot.map(|slot| ts(slots[slot] + 60)),
                approval_id: None,
            };
            let frozen = policy.snapshot.clone();
            let session_id = database
                .call("test_start_position_session", move |store| {
                    store.automation_begin_request(&start, Some(ACCOUNT), started_at)?;
                    store.automation_write(&start, Some(frozen), Some(ACCOUNT.into()), started_at)
                })
                .await?
                .session
                .session_id;
            Ok::<_, Box<dyn std::error::Error>>((service, session_id))
        })?;
        Ok(Self {
            root,
            owner: Some(owner),
            runtime,
            database,
            service,
            feed,
            fill_at,
            stop_http: Some(stop_http),
            session_id,
            slots,
        })
    }

    fn slot(&self, index: usize) -> i64 {
        self.slots[index]
    }

    /// Serve `bars`; fills settle one second after the newest bar closes.
    fn serve(&self, bars: &[Bar]) {
        *self.feed.lock().expect("fixture feed") = Some(page(bars));
        if let Some(newest) = bars.iter().map(|bar| bar.open).max() {
            *self.fill_at.lock().expect("bar clock") = ts(newest + 61);
        }
    }

    fn fail_feed(&self) {
        *self.feed.lock().expect("fixture feed") = None;
    }

    /// Three coordinator passes: decide, admit and send, then read back.
    fn settle(&self) -> Result<(), LabError> {
        for _ in 0..3 {
            self.runtime.block_on(
                self.service
                    .process_due_automation_sessions(UtcTimestamp::now()),
            )?;
        }
        Ok(())
    }

    /// Move the window through the store at fixture time `now`, as the
    /// wall-clock write path would when `now` was the present.
    fn set_window_at(
        &self,
        now: UtcTimestamp,
        until: Option<UtcTimestamp>,
    ) -> Result<AutomationSessionView, LabError> {
        let expected_sequence = self.session()?.sequence;
        let write = AutomationSessionWrite::SetWindow {
            request_id: RequestId::new("position-journey-set-window-at")?,
            session_id: self.session_id.clone(),
            expected_sequence,
            active_from: None,
            active_until: until,
        };
        Ok(self
            .runtime
            .block_on(self.database.call("test_set_window_at", move |store| {
                store.automation_write(&write, None, None, now)
            }))?
            .session)
    }

    fn write(&self, write: AutomationSessionWrite) -> Result<AutomationSessionView, LabError> {
        Ok(self
            .runtime
            .block_on(self.service.automation_session_write(write))?
            .session)
    }

    fn session(&self) -> Result<AutomationSessionView, LabError> {
        let session_id = self.session_id.clone();
        self.runtime.block_on(
            self.database
                .call("test_read_position_session", move |store| {
                    store.automation_get_session(&session_id, UtcTimestamp::now())
                }),
        )
    }

    fn intents(&self) -> Result<Vec<IntentOutcome>, LabError> {
        let session_id = self.session_id.clone();
        self.runtime.block_on(
            self.database
                .call("test_read_position_intents", move |store| {
                    store.automation_test_intent_outcomes(&session_id)
                }),
        )
    }

    fn checkpoint_and_events(
        &self,
        kind: &'static str,
    ) -> Result<(serde_json::Value, Vec<serde_json::Value>), LabError> {
        let session_id = self.session_id.clone();
        self.runtime.block_on(
            self.database
                .call("test_read_position_checkpoint", move |store| {
                    store.automation_test_checkpoint_and_events(&session_id, kind)
                }),
        )
    }

    fn btc(&self) -> Result<Decimal, LabError> {
        let balances =
            self.runtime
                .block_on(self.database.call("test_read_position_btc", |store| {
                    store.automation_mock_venue_accounts()
                }))?;
        Ok(balances
            .into_iter()
            .find(|row| row.currency == "BTC")
            .map_or(Decimal::ZERO, |row| row.balance))
    }

    /// One provider read recorded through the public-feed evidence owner.
    fn record_absence_read(
        &self,
        bars: &[Bar],
        fetched_at: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let body = page(bars).into_bytes();
        self.runtime.block_on(self.database.call(
            "test_record_position_absence_read",
            move |store| {
                let published = store.publish_raw(RawObjectInput {
                    source_url: "http://127.0.0.1/v1/candles/minutes/1?market=KRW-BTC&count=200"
                        .into(),
                    fetched_at,
                    persisted_at: fetched_at,
                    http_status: 200,
                    remaining_req: Some("group=candle; sec=9".into()),
                    origin: MarketDataOrigin::SyntheticTestOnly,
                    body,
                })?;
                store.catalog_raw(&published.object)?;
                let market = MarketId::parse_upbit("KRW-BTC")?;
                let observations = backcraft_market::upbit_candles::decode_candles(
                    &published.body,
                    &market,
                    CandleInterval::M1,
                    fetched_at,
                )?
                .into_iter()
                .filter(|candle| candle.completed)
                .rev()
                .map(|candle| {
                    let content_digest = observation_digest(&candle)?;
                    Ok(CandleObservation {
                        id: ObservationId::from_seed(content_digest.as_str()),
                        candle,
                        content_digest,
                        raw_object_ids: vec![published.object.id.clone()],
                        constituent_ids: Vec::new(),
                    })
                })
                .collect::<Result<Vec<_>, LabError>>()?;
                let outcome = store.observe_provider_absence_snapshot(
                    &published.object,
                    &market,
                    CandleInterval::M1,
                    &observations,
                    fetched_at,
                )?;
                Ok(!outcome.confirmed_spans.is_empty())
            },
        ))
    }

    /// Two independent reads one second apart confirm the page's gaps.
    fn confirm_absence(&self, bars: &[Bar]) -> Result<(), LabError> {
        let now = UtcTimestamp::now();
        assert!(
            !self.record_absence_read(bars, UtcTimestamp(now.0 - chrono::Duration::seconds(2)))?
        );
        assert!(
            self.record_absence_read(bars, UtcTimestamp(now.0 - chrono::Duration::seconds(1)))?
        );
        Ok(())
    }

    fn finish(mut self) -> TestResult {
        if let Some(stop) = self.stop_http.take() {
            let _ = stop.send(());
        }
        drop(self.service);
        drop(self.runtime);
        if let Some(owner) = self.owner.take() {
            owner.shutdown()?;
        }
        std::fs::remove_dir_all(&self.root)?;
        Ok(())
    }
}

fn reasons(evaluation: &serde_json::Value) -> Vec<String> {
    evaluation["reasons"]
        .as_array()
        .map(|reasons| {
            reasons
                .iter()
                .filter_map(|reason| reason.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn stop_exit_is_sent_after_the_loss_limit_trips_and_a_later_entry_is_refused() -> TestResult {
    // 0.5% of 10,000,000 KRW is a 50,000 KRW entry; a 3% stop; 1,000 KRW loss limit.
    let desk = Desk::open("loss-limit-exit", policy(Some(0.005)), risk(1_000, 3_600)?)?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::from(5));

    // -2.5%: the 1,275 KRW loss trips the limit; the stop (9,700) holds.
    bars.push(flat(desk.slot(2), 9_750));
    desk.serve(&bars);
    desk.settle()?;
    let tripped = desk.session()?;
    let loss = tripped.account_risk.as_ref().expect("risk projection");
    assert!(loss.effective_loss.admission_blocked, "{loss:?}");
    assert_eq!(desk.btc()?, Decimal::from(5));

    // The next bar's low breaches the stop: the exit is admitted and sent.
    bars.push(Bar {
        open: desk.slot(3),
        low: 9_600,
        close: 9_650,
    });
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::ZERO);

    // A later entry signal is refused by the still-tripped loss limit.
    bars.push(flat(desk.slot(4), 9_650));
    desk.serve(&bars);
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
    assert_eq!(desk.btc()?, Decimal::ZERO);

    let intents = desk.intents()?;
    assert_eq!(intents.len(), 4, "{intents:?}");
    let (action, state, _, _) = &intents[0];
    assert_eq!(
        (action.as_str(), state.as_str()),
        ("BUY", "ORDER_RECONCILED")
    );
    let (action, state, evaluation, rejection) = &intents[2];
    assert_eq!(action, "SELL", "{intents:?}");
    assert_eq!(state, "ORDER_RECONCILED", "{rejection:?}");
    assert!(reasons(evaluation).contains(&"HARD_STOP_LOSS_BREACHED".to_owned()));
    let (action, state, _, rejection) = &intents[3];
    assert_eq!((action.as_str(), state.as_str()), ("BUY", "REJECTED"));
    assert!(
        rejection
            .as_deref()
            .is_some_and(|reason| reason.contains("daily-loss")),
        "{rejection:?}"
    );
    desk.finish()
}

#[test]
fn a_reentry_cooldown_holds_the_bar_after_a_stop_and_enters_on_the_next() -> TestResult {
    let cooldown = AutomationRiskPolicy {
        reentry_cooldown_bars: Some(1),
        ..risk(100_000, 3_600)?
    };
    let desk = Desk::open("reentry-cooldown", policy(Some(0.005)), cooldown)?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::from(5));

    // The low breaches the 3% stop (9,700): the exit is sent.
    bars.push(Bar {
        open: desk.slot(2),
        low: 9_600,
        close: 9_650,
    });
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::ZERO);

    // The one cooldown bar: the entry signal is held, after a checkpoint reload.
    bars.push(flat(desk.slot(3), 9_650));
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::ZERO);

    // Past the window, the same signal enters.
    bars.push(flat(desk.slot(4), 9_650));
    desk.serve(&bars);
    desk.settle()?;
    assert!(desk.btc()? > Decimal::ZERO);

    let intents = desk.intents()?;
    let actions: Vec<_> = intents.iter().map(|intent| intent.0.as_str()).collect();
    assert_eq!(actions, ["BUY", "SELL", "HOLD", "BUY"], "{intents:?}");
    assert!(reasons(&intents[1].2).contains(&"HARD_STOP_LOSS_BREACHED".to_owned()));
    assert!(reasons(&intents[2].2).contains(&"REENTRY_COOLDOWN".to_owned()));
    assert_eq!(intents[3].1, "ORDER_RECONCILED", "{intents:?}");
    desk.finish()
}

#[test]
fn no_entry_is_made_before_the_active_window_opens_until_set_window_opens_it() -> TestResult {
    // The window opens at slot 3's close.
    let desk = Desk::open_windowed(
        "window-before",
        policy(Some(0.005)),
        risk(100_000, 3_600)?,
        12,
        (Some(3), None),
    )?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::ZERO);
    // A flat session before its window is not stopped.
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");

    // Both bounds omitted: the window is open from the next bar.
    let view = desk.write(AutomationSessionWrite::SetWindow {
        request_id: RequestId::new("position-journey-set-window")?,
        session_id: desk.session_id.clone(),
        expected_sequence: view.sequence,
        active_from: None,
        active_until: None,
    })?;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
    assert_eq!((view.active_from, view.active_until), (None, None));

    bars.push(flat(desk.slot(2), 10_000));
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::from(5));

    let intents = desk.intents()?;
    let actions: Vec<_> = intents.iter().map(|intent| intent.0.as_str()).collect();
    assert_eq!(actions, ["HOLD", "BUY"], "{intents:?}");
    assert!(reasons(&intents[0].2).contains(&"OUTSIDE_ACTIVE_WINDOW".to_owned()));
    desk.finish()
}

#[test]
fn the_stop_loss_still_sells_after_the_window_and_the_flat_session_then_stops() -> TestResult {
    let desk = Desk::open(
        "window-stop-loss",
        policy(Some(0.005)),
        risk(100_000, 3_600)?,
    )?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::from(5));
    // Then the window is set to end at slot 2's close, while slot 2 is open.
    desk.set_window_at(ts(desk.slot(2)), Some(ts(desk.slot(2) + 60)))?;

    // Past the window a holder keeps running; the strategy does nothing.
    bars.push(flat(desk.slot(2), 10_000));
    desk.serve(&bars);
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
    assert_eq!(desk.btc()?, Decimal::from(5));

    // The low breaches the 3% stop (9,700): the exit is still sent.
    bars.push(Bar {
        open: desk.slot(3),
        low: 9_600,
        close: 9_650,
    });
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::ZERO);

    let intents = desk.intents()?;
    let actions: Vec<_> = intents.iter().map(|intent| intent.0.as_str()).collect();
    assert_eq!(actions, ["BUY", "HOLD", "SELL"], "{intents:?}");
    assert!(reasons(&intents[1].2).contains(&"OUTSIDE_ACTIVE_WINDOW".to_owned()));
    assert!(reasons(&intents[2].2).contains(&"HARD_STOP_LOSS_BREACHED".to_owned()));

    // Flat past its window, the session ends without another bar.
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Stopped, "{view:?}");
    desk.finish()
}

#[test]
fn a_buy_decided_in_the_window_is_not_sent_once_it_has_closed() -> TestResult {
    // Slot 1 closes inside the window, which ends at slot 2's close; by the
    // wall clock that close has already passed when the BUY is admitted.
    let desk = Desk::open_windowed(
        "window-late-buy",
        policy(Some(0.005)),
        risk(100_000, 3_600)?,
        12,
        (None, Some(2)),
    )?;
    desk.serve(&[flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)]);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::ZERO);
    let intents = desk.intents()?;
    let (action, state, _, rejection) = &intents[0];
    assert_eq!((action.as_str(), state.as_str()), ("BUY", "REJECTED"));
    assert_eq!(rejection.as_deref(), Some("OUTSIDE_ACTIVE_WINDOW"));
    desk.finish()
}

#[test]
fn a_window_requires_a_hard_stop() -> TestResult {
    let no_stop = AutomationRiskPolicy {
        hard_stop_loss_bps: None,
        ..risk(100_000, 3_600)?
    };
    let desk = Desk::open("window-no-stop", policy(None), no_stop.clone())?;
    let view = desk.session()?;
    let refused = |result: Result<AutomationSessionView, LabError>| matches!(result, Err(LabError::InvalidConfig(reason)) if reason.contains("hard_stop_loss_bps"));
    let until = Some(UtcTimestamp(
        chrono::Utc::now() + chrono::Duration::hours(1),
    ));
    assert!(refused(desk.write(AutomationSessionWrite::Start {
        request_id: RequestId::new("window-no-stop-start")?,
        policy_ref: view.policy_ref.clone(),
        market: MarketId::parse_upbit("KRW-ETH")?,
        decision_interval: CandleInterval::M1,
        mode: AutomationSessionMode::Mock,
        risk: no_stop,
        active_from: None,
        active_until: until,
        approval_id: None,
    })));
    assert!(refused(desk.write(AutomationSessionWrite::SetWindow {
        request_id: RequestId::new("window-no-stop-set")?,
        session_id: desk.session_id.clone(),
        expected_sequence: view.sequence,
        active_from: None,
        active_until: until,
    })));
    // Clearing both bounds needs no stop-loss.
    let cleared = desk.write(AutomationSessionWrite::SetWindow {
        request_id: RequestId::new("window-no-stop-clear")?,
        session_id: desk.session_id.clone(),
        expected_sequence: view.sequence,
        active_from: None,
        active_until: None,
    })?;
    assert_eq!(cleared.sequence, view.sequence + 1);
    desk.finish()
}

#[test]
fn set_window_committed_after_the_last_bar_wins_over_a_stale_auto_stop() -> TestResult {
    let desk = Desk::open_windowed(
        "window-extended-before-stop",
        policy(Some(0.005)),
        risk(100_000, 3_600)?,
        12,
        (None, Some(1)),
    )?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    // Split the coordinator tick at the auto-stop boundary. Its snapshot
    // really is flat and caught up to the old deadline.
    let stale = desk.runtime.block_on(async {
        let mut record = desk
            .service
            .load_runtime_record(&desk.session_id, UtcTimestamp::now())
            .await?;
        desk.service
            .process_next_decision_batch(&mut record, false)
            .await?;
        desk.service
            .load_runtime_record(&desk.session_id, UtcTimestamp::now())
            .await
    })?;
    assert_eq!(stale.view.state, AutomationSessionState::Running);
    assert_eq!(stale.view.active_until, Some(ts(desk.slot(1) + 60)));
    assert_eq!(stale.view.last_finalized_candle_at, stale.view.active_until);
    assert_eq!(desk.btc()?, Decimal::ZERO);
    let until = ts(UtcTimestamp::now().0.timestamp() + 3_600);
    let extended = desk.write(AutomationSessionWrite::SetWindow {
        request_id: RequestId::new("extend-before-auto-stop")?,
        session_id: desk.session_id.clone(),
        expected_sequence: stale.view.sequence,
        active_from: None,
        active_until: Some(until),
    })?;
    desk.runtime
        .block_on(desk.service.stop_flat_session_past_window(&stale))?;
    let current = desk.session()?;
    assert_eq!(current.state, AutomationSessionState::Running);
    assert_eq!(current.active_until, Some(until));
    assert_eq!(current.sequence, extended.sequence);

    bars.push(flat(desk.slot(2), 10_000));
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::from(5));
    desk.finish()
}

#[test]
fn an_expired_pending_set_window_is_rejected_without_blocking_restart() -> TestResult {
    use crate::contracts::AutomationRequestReadbackState;
    use crate::jobs::JobRuntime;

    let mut desk = Desk::open(
        "window-expired-on-restart",
        policy(None),
        risk(100_000, 3_600)?,
    )?;
    let initial = desk.session()?;
    let window_id = RequestId::new("window-expires-while-down")?;
    let pause_id = RequestId::new("pause-after-pending-window")?;
    let window = AutomationSessionWrite::SetWindow {
        request_id: window_id.clone(),
        session_id: desk.session_id.clone(),
        expected_sequence: initial.sequence,
        active_from: None,
        active_until: Some(ts(desk.slot(5))),
    };
    let pause = AutomationSessionWrite::Pause {
        request_id: pause_id.clone(),
        session_id: desk.session_id.clone(),
        expected_sequence: initial.sequence,
    };
    // Both requests reached durable admission, but the process was lost
    // before either CAS. Only the window has lapsed by the next startup.
    let admitted = ts(desk.slot(3));
    let later = ts(desk.slot(4));
    desk.runtime.block_on(
        desk.database
            .call("test_pending_window_and_pause", move |store| {
                store.automation_begin_request(&window, None, admitted)?;
                store.automation_begin_request(&pause, None, later)?;
                Ok(())
            }),
    )?;
    desk.owner
        .take()
        .ok_or("fixture database owner")?
        .shutdown()?;
    let reopened = DatabaseOwner::open(desk.root.clone())?;
    desk.database = reopened.handle();
    desk.owner = Some(reopened);
    desk.runtime.block_on(async {
        let started = JobRuntime::start(
            desk.database.clone(),
            desk.service.inner.upbit.clone(),
            desk.root.clone(),
            None,
        )
        .await?;
        let rejected = started
            .service()
            .read_automation_request(&window_id)
            .await?;
        let applied = started.service().read_automation_request(&pause_id).await?;
        started.shutdown().await?;
        assert_eq!(rejected.state, AutomationRequestReadbackState::Rejected);
        assert!(
            rejected
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("active_until must be in the future"))
        );
        assert_eq!(applied.state, AutomationRequestReadbackState::Applied);
        TestResult::Ok(())
    })?;
    let current = desk.session()?;
    assert_eq!(current.state, AutomationSessionState::Paused);
    assert_eq!(current.active_until, None);
    assert_eq!(current.sequence, initial.sequence + 1);
    assert!(desk.intents()?.is_empty());
    desk.finish()
}

#[test]
fn a_flat_session_past_its_window_is_stopped() -> TestResult {
    // The window ends at slot 1's close, the first post-start decision.
    let desk = Desk::open_windowed(
        "window-flat-stop",
        policy(Some(0.005)),
        risk(100_000, 3_600)?,
        12,
        (None, Some(1)),
    )?;
    desk.serve(&[flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)]);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::ZERO);
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Stopped, "{view:?}");
    let intents = desk.intents()?;
    assert_eq!(intents.len(), 1, "{intents:?}");
    assert!(reasons(&intents[0].2).contains(&"OUTSIDE_ACTIVE_WINDOW".to_owned()));
    desk.finish()
}

#[test]
fn held_position_crosses_a_confirmed_gap_and_catch_up_counting_real_bars() -> TestResult {
    let desk = Desk::open("held-gap", policy(Some(0.005)), risk(100_000, 3_600)?)?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::from(5));
    bars.push(flat(desk.slot(2), 10_000));
    desk.serve(&bars);
    desk.settle()?;
    let (checkpoint, _) = desk.checkpoint_and_events("RECOVERY_BLOCKED")?;
    assert_eq!(checkpoint["held_decision_bars"], 1, "{checkpoint}");

    // slots[3] never existed at the provider; slots[4] arrives with slots[5]
    // in one page, so it is superseded catch-up and slots[5] is decided.
    bars.extend([flat(desk.slot(4), 10_000), flat(desk.slot(5), 10_000)]);
    desk.confirm_absence(&bars)?;
    desk.serve(&bars);
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(5) + 60)));
    let intents = desk.intents()?;
    let catch_up = &intents[intents.len() - 2];
    assert_eq!(
        catch_up.2["recovery_disposition"],
        "SUPERSEDED_BY_CURRENT_CAUSAL_CANDLE"
    );
    let decided = &intents[intents.len() - 1];
    assert!(
        decided.2["actual_weight_at_decision"]
            .as_str()
            .and_then(|weight| Decimal::from_str_exact(weight).ok())
            .is_some_and(|weight| weight > Decimal::ZERO),
        "{decided:?}"
    );
    // slots[2], slots[4] and slots[5]: real bars only, not the absent minute.
    let (checkpoint, _) = desk.checkpoint_and_events("RECOVERY_BLOCKED")?;
    assert_eq!(checkpoint["held_decision_bars"], 3, "{checkpoint}");
    assert_eq!(desk.btc()?, Decimal::from(5));
    desk.finish()
}

#[test]
fn a_stop_breached_only_during_catch_up_exits_on_the_first_fresh_bar() -> TestResult {
    let desk = Desk::open("catch-up-stop", policy(Some(0.005)), risk(100_000, 3_600)?)?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::from(5));

    // slots[2] trades through the 9,700 stop and recovers; it arrives only
    // as catch-up behind slots[3], whose own low stays above the stop.
    bars.extend([
        Bar {
            open: desk.slot(2),
            low: 9_500,
            close: 10_000,
        },
        flat(desk.slot(3), 10_000),
    ]);
    desk.serve(&bars);
    desk.settle()?;
    let intents = desk.intents()?;
    let (action, _, evaluation, _) = intents.last().expect("fresh decision");
    assert_eq!(action, "SELL", "{intents:?}");
    assert!(reasons(evaluation).contains(&"HARD_STOP_LOSS_BREACHED".to_owned()));
    assert_eq!(
        evaluation["hard_stop_loss_breached"]["catch_up_low"],
        "9500"
    );
    assert_eq!(desk.btc()?, Decimal::ZERO);
    desk.finish()
}

#[test]
fn a_paused_session_stays_resumable_and_ignores_a_dip_that_recovered_while_paused() -> TestResult {
    let mut limits = risk(100_000, 3_600)?;
    limits.max_balance_age_seconds = 1;
    let desk = Desk::open("paused-upkeep", policy(Some(0.005)), limits)?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(desk.btc()?, Decimal::from(5));
    let paused = desk.write(AutomationSessionWrite::Pause {
        request_id: RequestId::new("paused-upkeep-pause")?,
        session_id: desk.session_id.clone(),
        expected_sequence: desk.session()?.sequence,
    })?;
    let balance_at = |view: &AutomationSessionView| {
        view.account_risk
            .as_ref()
            .and_then(|risk| risk.balance.observed_at_utc)
    };
    let balance_before = balance_at(&paused);
    std::thread::sleep(std::time::Duration::from_millis(1_500));

    // slots[2] trades through the 9,700 stop and recovers while paused.
    bars.push(Bar {
        open: desk.slot(2),
        low: 9_500,
        close: 10_000,
    });
    desk.serve(&bars);
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Paused, "{view:?}");
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(2) + 60)));
    assert!(balance_at(&view) > balance_before, "{view:?}");
    let intents = desk.intents()?;
    let (action, _, evaluation, _) = intents.last().expect("paused bar");
    assert_eq!(action, "HOLD", "{intents:?}");
    assert_eq!(evaluation["recovery_disposition"], "SESSION_PAUSED");

    desk.write(AutomationSessionWrite::Resume {
        request_id: RequestId::new("paused-upkeep-resume")?,
        session_id: desk.session_id.clone(),
        expected_sequence: view.sequence,
    })?;
    desk.runtime
        .block_on(desk.service.automation_session_query(
            crate::contracts::AutomationSessionQuery::Decisions {
                cursor: None,
                session_id: desk.session_id.clone(),
                offset: Some(0),
                limit: 100,
            },
        ))?;
    bars.push(flat(desk.slot(3), 10_000));
    desk.serve(&bars);
    desk.settle()?;
    let intents = desk.intents()?;
    assert!(
        intents
            .iter()
            .all(|intent| !reasons(&intent.2).contains(&"HARD_STOP_LOSS_BREACHED".to_owned())),
        "{intents:?}"
    );
    assert_eq!(desk.btc()?, Decimal::from(5));
    desk.finish()
}

#[test]
fn a_session_paused_during_restart_recovery_still_saves_new_bars() -> TestResult {
    // A one-second feed bound: no saved mark is fresh enough to clear the
    // restart reason before the next bar is saved.
    let desk = Desk::open("paused-restart-bars", policy(None), risk(100_000, 1)?)?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    desk.runtime.block_on(
        desk.database
            .call("test_require_restart_while_paused", |store| {
                store.automation_require_restart_reconciliation(UtcTimestamp::now())
            }),
    )?;
    desk.write(AutomationSessionWrite::Pause {
        request_id: RequestId::new("paused-restart-pause")?,
        session_id: desk.session_id.clone(),
        expected_sequence: desk.session()?.sequence,
    })?;
    assert!(desk.session()?.recovery_reason.is_some());

    bars.push(flat(desk.slot(2), 10_000));
    desk.serve(&bars);
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Paused, "{view:?}");
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(2) + 60)));
    desk.finish()
}

#[test]
fn a_paused_session_with_a_missing_bar_says_why_it_cannot_resume() -> TestResult {
    let desk = Desk::open("paused-gap", policy(None), risk(100_000, 3_600)?)?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    desk.write(AutomationSessionWrite::Pause {
        request_id: RequestId::new("paused-gap-pause")?,
        session_id: desk.session_id.clone(),
        expected_sequence: desk.session()?.sequence,
    })?;
    bars.push(flat(desk.slot(3), 10_000));
    desk.serve(&bars);
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(
        view.state,
        AutomationSessionState::NeedsReconciliation,
        "{view:?}"
    );
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("MISSING_FINALIZED_CANDLE_GAP")
    );
    desk.finish()
}

#[test]
fn a_contradicted_consumed_proof_enters_recovery_while_the_feed_fails() -> TestResult {
    let desk = Desk::open("late-contradiction", policy(None), risk(100_000, 3_600)?)?;
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    // slots[2] is confirmed absent and stepped across.
    bars.push(flat(desk.slot(3), 10_000));
    desk.confirm_absence(&bars)?;
    desk.serve(&bars);
    desk.settle()?;
    assert_eq!(
        desk.session()?.last_finalized_candle_at,
        Some(ts(desk.slot(3) + 60))
    );

    // The provider later publishes slots[2]; the contradiction is persisted
    // and every feed read fails from now on.
    let mut late = bars.clone();
    late.push(flat(desk.slot(2), 10_000));
    assert!(matches!(
        desk.record_absence_read(&late, UtcTimestamp::now()),
        Err(LabError::Conflict(_))
    ));
    desk.fail_feed();
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(
        view.state,
        AutomationSessionState::NeedsReconciliation,
        "{view:?}"
    );
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("PROVIDER_ABSENCE_PROOF_CONTRADICTED")
    );
    desk.finish()
}

/// Serve W and A, then a page whose slots[2] is absent with only one read of
/// that absence recorded.
fn await_unconfirmed_absence(desk: &Desk) -> Result<(), LabError> {
    let mut bars = vec![flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)];
    desk.serve(&bars);
    desk.settle()?;
    bars.push(flat(desk.slot(3), 10_000));
    let now = UtcTimestamp::now();
    assert!(!desk.record_absence_read(&bars, UtcTimestamp(now.0 - chrono::Duration::seconds(1)))?);
    desk.serve(&bars);
    desk.settle()
}

#[test]
fn a_stale_catch_up_gap_waits_from_first_sight_and_steps_once_confirmed() -> TestResult {
    // The candle the wait blocks closed minutes ago, far past 90 s; it is
    // never traded on, so the wait starts when the session first sees it.
    let desk = Desk::open("stale-confirmation-wait", policy(None), risk(100_000, 90)?)?;
    await_unconfirmed_absence(&desk)?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(1) + 60)));
    let (_, waits) = desk.checkpoint_and_events("RECOVERY_BLOCKED")?;
    assert_eq!(waits.len(), 1, "{waits:?}");

    // The independent confirming read arrives: the session steps across.
    let bars = [
        flat(desk.slot(0), 10_000),
        flat(desk.slot(1), 10_000),
        flat(desk.slot(3), 10_000),
    ];
    assert!(desk.record_absence_read(&bars, UtcTimestamp::now())?);
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(3) + 60)));
    desk.finish()
}

#[test]
fn a_page_that_cannot_reach_the_cursor_without_evidence_enters_recovery() -> TestResult {
    let desk = Desk::open("page-short", policy(None), risk(100_000, 3_600)?)?;
    desk.serve(&[flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)]);
    desk.settle()?;
    // The bounded page holds only candles after an unexplained gap.
    desk.serve(&[flat(desk.slot(3), 10_000), flat(desk.slot(4), 10_000)]);
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(
        view.state,
        AutomationSessionState::NeedsReconciliation,
        "{view:?}"
    );
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("MISSING_FINALIZED_CANDLE_GAP")
    );
    desk.finish()
}

#[test]
fn an_unconfirmed_absence_wait_is_recorded_once_while_within_the_bound() -> TestResult {
    let desk = Desk::open("confirmation-wait", policy(None), risk(100_000, 3_600)?)?;
    await_unconfirmed_absence(&desk)?;
    desk.settle()?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::Running, "{view:?}");
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(1) + 60)));
    let (_, waits) = desk.checkpoint_and_events("RECOVERY_BLOCKED")?;
    assert_eq!(waits.len(), 1, "one durable wait record per gap: {waits:?}");
    assert_eq!(waits[0]["reason"], "AWAITING_PROVIDER_ABSENCE_CONFIRMATION");
    assert_eq!(
        waits[0]["blocked_candle_close_utc"],
        serde_json::json!(ts(desk.slot(3) + 60))
    );
    desk.finish()
}

#[test]
fn downtime_longer_than_one_feed_page_enters_recovery_naming_the_backlog() -> TestResult {
    let desk = desk_before_long_downtime("backlog")?;
    serve_unreachable_cursor(&desk)?;
    let view = desk.session()?;
    assert_eq!(
        view.state,
        AutomationSessionState::NeedsReconciliation,
        "{view:?}"
    );
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("CANDLE_BACKLOG_EXCEEDS_FEED_PAGE")
    );
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(1) + 60)));
    desk.finish()
}

fn desk_before_long_downtime(label: &str) -> Result<Desk, Box<dyn std::error::Error>> {
    let desk = Desk::open_with_history(label, policy(None), risk(100_000, 3_600)?, 205)?;
    desk.serve(&[flat(desk.slot(0), 10_000), flat(desk.slot(1), 10_000)]);
    desk.settle()?;
    assert_eq!(
        desk.session()?.last_finalized_candle_at,
        Some(ts(desk.slot(1) + 60))
    );
    Ok(desk)
}

fn serve_unreachable_cursor(desk: &Desk) -> TestResult {
    let before = desk.intents()?;
    // More than 199 minutes later the newest bounded page holds only real
    // candles after the cursor; nothing says any candle is missing.
    let page: Vec<Bar> = (3..202)
        .map(|index| flat(desk.slot(index), 10_000))
        .collect();
    desk.serve(&page);
    desk.settle()?;
    assert_eq!(desk.intents()?, before);
    assert_eq!(desk.btc()?, Decimal::ZERO);
    Ok(())
}

#[test]
fn a_paused_session_cannot_resume_across_a_backlog_larger_than_one_page() -> TestResult {
    let desk = desk_before_long_downtime("paused-backlog")?;
    desk.write(AutomationSessionWrite::Pause {
        request_id: RequestId::new("pause-before-backlog")?,
        session_id: desk.session_id.clone(),
        expected_sequence: desk.session()?.sequence,
    })?;
    serve_unreachable_cursor(&desk)?;
    let view = desk.session()?;
    assert_eq!(
        view.state,
        AutomationSessionState::NeedsReconciliation,
        "{view:?}"
    );
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some("CANDLE_BACKLOG_EXCEEDS_FEED_PAGE")
    );
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(1) + 60)));
    let resume = desk.write(AutomationSessionWrite::Resume {
        request_id: RequestId::new("resume-over-backlog")?,
        session_id: desk.session_id.clone(),
        expected_sequence: view.sequence,
    });
    assert!(matches!(resume, Err(LabError::Conflict(_))), "{resume:?}");
    assert_eq!(
        desk.session()?.state,
        AutomationSessionState::NeedsReconciliation
    );
    desk.finish()
}

#[test]
fn a_backlog_under_an_account_flow_fence_is_reported_once_without_replacing_the_fence() -> TestResult
{
    let desk = desk_before_long_downtime("flow-backlog")?;
    // Seed the durable fence directly. This test exercises candle recovery
    // while an account discrepancy is outstanding, not its detection.
    let session = desk.session()?;
    desk.runtime.block_on(
        desk.database
            .call("test_seed_account_flow_fence", move |store| {
                store.automation_hold_source_gap(
                    &session.session_id,
                    session.sequence,
                    super::ACCOUNT_FLOW_FENCE_REASON,
                    UtcTimestamp::now(),
                )
            }),
    )?;
    serve_unreachable_cursor(&desk)?;
    let view = desk.session()?;
    assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(
        view.recovery_reason.as_deref(),
        Some(super::ACCOUNT_FLOW_FENCE_REASON)
    );
    assert_eq!(view.last_finalized_candle_at, Some(ts(desk.slot(1) + 60)));
    let (_, blocked) = desk.checkpoint_and_events("RECOVERY_BLOCKED")?;
    assert_eq!(
        blocked.len(),
        1,
        "one event across three passes: {blocked:?}"
    );
    assert_eq!(blocked[0]["reason"], "CANDLE_BACKLOG_EXCEEDS_FEED_PAGE");
    assert_eq!(blocked[0]["stage"], "FEED_GAP_DURING_ACCOUNT_FLOW_FENCE");
    assert_eq!(
        blocked[0]["blocked_candle_open_utc"],
        ts(desk.slot(3)).to_rfc3339()
    );
    desk.finish()
}

/// The production feed path once: the runtime's own coordinator ticks, and the
/// public feed (loopback WebSocket plus REST) records both absence reads
/// itself. The REST page lacks one minute; the session must step across it
/// within seconds and decide the newest bar, never timing out at 120 s.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_public_feed_confirms_a_one_minute_hole_and_the_session_steps_across_it() -> TestResult
{
    wait_for_minute_room().await?;
    let current_open = chrono::Utc::now().timestamp().div_euclid(60) * 60;
    // W and A (pre-start warmup and first post-start bar), then the hole,
    // then C and D; D is the newest completed minute.
    let (hole, c, d) = (current_open - 180, current_open - 120, current_open - 60);
    // Continuous provider history except the hole; pages honour `to`/`count`.
    let history: Vec<Bar> = (1..=400)
        .map(|age| current_open - age * 60)
        .filter(|open| *open != hole)
        .map(|open| flat(open, 10_000))
        .collect();

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-position-journey-real-feed-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&root)?;
    let owner = DatabaseOwner::open(root.clone())?;
    let database = owner.handle();

    let rest_requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (rest_address, rest_stop, rest_server) =
        serve_provider_history(history, current_open, rest_requests.clone()).await?;
    let (ws_endpoint, ws_stop, ws_server) = serve_current_minute_socket(current_open).await?;
    let runtime = crate::jobs::JobRuntime::start_with_test_market_feed_config(
        database.clone(),
        UpbitClient::synthetic_local(&format!("http://{rest_address}"))?,
        backcraft_upbit::upbit::client::UpbitPrivateClient::new_mock(),
        Arc::new(RiskGuard::new(RiskConfig::default()).1),
        root.clone(),
        Some("position-journey-real-feed".into()),
        crate::realtime::PublicMarketFeedConfig::loopback_fixture(&ws_endpoint)?,
    )
    .await?;
    let service = runtime.service();

    let session_id = start_real_feed_session(&database, ts(hole - 1)).await?;
    if let Some(feed) = service.inner.public_market_feed.as_ref() {
        feed.wake().notify_one();
    }

    let view = wait_for_cursor(&database, &session_id, ts(d + 60)).await?;
    let absence_spans = database
        .call("test_read_real_feed_spans", move |store| {
            store.load_provider_absence_spans(
                &MarketId::parse_upbit("KRW-BTC")?,
                CandleInterval::M1,
                ts(hole),
                ts(c),
            )
        })
        .await?;
    let decided_session = session_id.clone();
    let intents = database
        .call("test_read_real_feed_intents", move |store| {
            store.automation_test_intent_outcomes(&decided_session)
        })
        .await?;

    let diagnostics = format!(
        "rest_requests={} spans={} feed={:?} events={:?}",
        rest_requests.load(std::sync::atomic::Ordering::SeqCst),
        absence_spans.len(),
        service.realtime_status().market,
        {
            let events_session = session_id.clone();
            database
                .call("test_read_real_feed_events", move |store| {
                    store.automation_test_checkpoint_and_events(&events_session, "RECOVERY_BLOCKED")
                })
                .await
                .map(|(_, events)| events)
        }
    );
    runtime.shutdown().await?;
    let _ = ws_stop.send(());
    ws_server.await??;
    let _ = rest_stop.send(());
    rest_server.await??;
    owner.shutdown()?;
    std::fs::remove_dir_all(&root)?;

    assert_eq!(
        view.state,
        AutomationSessionState::Running,
        "{view:?} {diagnostics}"
    );
    assert_eq!(view.recovery_reason, None, "{diagnostics}");
    assert_eq!(
        view.last_finalized_candle_at,
        Some(ts(d + 60)),
        "{view:?} {diagnostics}"
    );
    assert_eq!(
        absence_spans.len(),
        1,
        "the feed confirmed the hole itself: {diagnostics}"
    );
    assert!(rest_requests.load(std::sync::atomic::Ordering::SeqCst) >= 2);
    let decided = intents.last().ok_or("no decision")?;
    assert_eq!(
        decided.2["decision_time_utc"],
        serde_json::json!(ts(d + 60)),
        "{intents:?}"
    );
    Ok(())
}

/// Upbit-like candle page: newest first, opens before `to` (exclusive), at
/// most `count` rows.
fn provider_page(history: &[Bar], query: &str, current_open: i64) -> String {
    let mut to = current_open;
    let mut count = 200_usize;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let value = value.replace("%3A", ":").replace("%2B", "+");
        match key {
            "count" => count = value.parse().unwrap_or(count),
            "to" => {
                let trimmed = value.trim_end_matches('Z');
                if let Ok(parsed) =
                    chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S")
                {
                    to = parsed.and_utc().timestamp();
                } else if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(&value) {
                    to = parsed.timestamp();
                }
            }
            _ => {}
        }
    }
    let rows: Vec<Bar> = history
        .iter()
        .filter(|bar| bar.open < to)
        .take(count)
        .copied()
        .collect();
    page(&rows)
}

type FixtureServer = tokio::task::JoinHandle<std::io::Result<()>>;

/// Loopback REST provider over `history`, counting requests.
async fn serve_provider_history(
    history: Vec<Bar>,
    current_open: i64,
    requests: Arc<std::sync::atomic::AtomicUsize>,
) -> std::io::Result<(
    std::net::SocketAddr,
    tokio::sync::oneshot::Sender<()>,
    FixtureServer,
)> {
    let rest_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let rest_address = rest_listener.local_addr()?;
    let rest_app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        requests.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let body = provider_page(&history, uri.query().unwrap_or_default(), current_open);
        async move {
            (
                axum::http::StatusCode::OK,
                [("Remaining-Req", "group=candle; min=1800; sec=59")],
                body,
            )
        }
    });
    let (rest_stop, rest_stopped) = tokio::sync::oneshot::channel::<()>();
    let rest_server = tokio::spawn(async move {
        axum::serve(rest_listener, rest_app)
            .with_graceful_shutdown(async {
                let _ = rest_stopped.await;
            })
            .await
    });
    Ok((rest_address, rest_stop, rest_server))
}

/// Loopback public WebSocket answering every subscription with a snapshot of
/// the current (open) minute.
async fn serve_current_minute_socket(
    current_open: i64,
) -> Result<(String, tokio::sync::oneshot::Sender<()>, FixtureServer), Box<dyn std::error::Error>> {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let ws_endpoint = format!("ws://{}/websocket/v1", ws_listener.local_addr()?);
    let frame = serde_json::json!({
        "type": "candle.1m",
        "code": "KRW-BTC",
        "timestamp": chrono::Utc::now().timestamp_millis(),
        "candle_date_time_utc": chrono::DateTime::from_timestamp(current_open, 0)
            .ok_or("fixture open")?
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string(),
        "opening_price": 10_000,
        "high_price": 10_000,
        "low_price": 10_000,
        "trade_price": 10_000,
        "candle_acc_trade_volume": 1,
        "candle_acc_trade_price": 10_000,
        "stream_type": "SNAPSHOT",
    })
    .to_string();
    let (ws_stop, mut ws_stopped) = tokio::sync::oneshot::channel::<()>();
    let ws_server = tokio::spawn(async move {
        loop {
            let (stream, _) = tokio::select! {
                _ = &mut ws_stopped => return Ok::<(), std::io::Error>(()),
                accepted = ws_listener.accept() => accepted?,
            };
            let mut socket = accept_async(stream)
                .await
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            loop {
                tokio::select! {
                    _ = &mut ws_stopped => return Ok(()),
                    incoming = socket.next() => match incoming {
                        Some(Ok(Message::Text(_))) => {
                            socket
                                .send(Message::Text(frame.clone().into()))
                                .await
                                .map_err(|error| std::io::Error::other(error.to_string()))?;
                        }
                        Some(Ok(Message::Ping(payload))) => {
                            socket
                                .send(Message::Pong(payload))
                                .await
                                .map_err(|error| std::io::Error::other(error.to_string()))?;
                        }
                        Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                        Some(Ok(_)) => {}
                    },
                }
            }
        }
    });

    Ok((ws_endpoint, ws_stop, ws_server))
}

/// A MOCK hold-only m1 session started at `started_at` (before the hole).
async fn start_real_feed_session(
    database: &DatabaseHandle,
    started_at: UtcTimestamp,
) -> Result<AutomationSessionId, Box<dyn std::error::Error>> {
    // A five-bar warmup: the first bounded page of a session without a cursor
    // then reaches back over W and A, as it would for an older session.
    let mut definition = policy(None);
    if let PolicyProgram::Rules { program } = &mut definition.program {
        program.indicators[0].indicator = PolicyIndicatorKind::Sma { window: 5 };
    }
    let policy_write = PolicyWrite::Create {
        request_id: RequestId::new("position-journey-real-feed-policy")?,
        definition,
    };
    let policy = database
        .call("test_create_real_feed_policy", move |store| {
            store.write_policy(&policy_write, UtcTimestamp::now())
        })
        .await?;
    let start = AutomationSessionWrite::Start {
        request_id: RequestId::new("position-journey-real-feed-start")?,
        policy_ref: policy.snapshot.reference.clone(),
        market: MarketId::parse_upbit("KRW-BTC")?,
        decision_interval: CandleInterval::M1,
        mode: AutomationSessionMode::Mock,
        risk: risk(100_000, 120)?,
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    let frozen = policy.snapshot.clone();
    Ok(database
        .call("test_start_real_feed_session", move |store| {
            store.automation_begin_request(&start, Some(ACCOUNT), started_at)?;
            store.automation_write(&start, Some(frozen), Some(ACCOUNT.into()), started_at)
        })
        .await?
        .session
        .session_id)
}

/// Poll the session for up to 25 s until its cursor reaches `target` or it
/// leaves RUNNING.
async fn wait_for_cursor(
    database: &DatabaseHandle,
    session_id: &AutomationSessionId,
    target: UtcTimestamp,
) -> Result<AutomationSessionView, LabError> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(25);
    loop {
        let id = session_id.clone();
        let view = database
            .call("test_read_real_feed_session", move |store| {
                store.automation_get_session(&id, UtcTimestamp::now())
            })
            .await?;
        if tokio::time::Instant::now() >= deadline
            || view.state != AutomationSessionState::Running
            || view.last_finalized_candle_at == Some(target)
        {
            return Ok(view);
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
}

/// Leave room before the next minute boundary for a whole real-time journey.
async fn wait_for_minute_room() -> Result<(), std::num::TryFromIntError> {
    let second = chrono::Utc::now().timestamp().rem_euclid(60);
    if !(3..=25).contains(&second) {
        let wait = u64::try_from((63 - second).rem_euclid(60))?;
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
    }
    Ok(())
}
