//! Provider-confirmed absent bars and full-weight cash sizing in automation.

use super::admission::{PlannedOrder, fit_buy_to_unreserved_cash, plan_order};
use super::decision::{
    advance_position_checkpoint, apply_protection_breach, backlog_page_misses_cursor,
    catch_up_fetch,
};
use crate::contracts::{
    AssetQuantity, AutomationOrderKind, AutomationSide, CandleInterval, CandleObservation,
    CandleRecord, ContentHash, FrozenPolicyRevision, LabError, MarketId, ObservationId, PolicyId,
    PolicyOrigin, PolicyRevisionId, PolicyRevisionRef, PositionState, PriceKrw,
    ProviderAbsenceAnchor, ProviderAbsenceSnapshotRef, ProviderAbsenceSpan, QuoteAmount,
    RawObjectId, StrategyKind, UtcTimestamp, VerifiedProviderCoverage, Weight, observation_digest,
};
use backcraft_engine::automation::{AutomationAccountPosition, AutomationCheckpoint};
use backcraft_engine::engine::protection::{
    compute_position_protection, evaluate_protection_breached,
};
use rust_decimal::Decimal;

fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("fixture instant")
}

fn price(value: i64) -> PriceKrw {
    PriceKrw::new(Decimal::from(value)).expect("fixture price")
}

fn m1_bar(open: &str, low: i64, close: i64) -> CandleObservation {
    let open = time(open);
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::M1,
        open_time_utc: open,
        close_time_utc: UtcTimestamp(open.0 + CandleInterval::M1.duration()),
        open: price(100_000),
        high: price(100_000),
        low: price(low),
        close: price(close),
        volume: AssetQuantity::new(Decimal::ONE).expect("volume"),
        quote_turnover: QuoteAmount::new(Decimal::from(close)).expect("turnover"),
        completed: true,
    };
    let content_digest = observation_digest(&candle).expect("digest");
    CandleObservation {
        id: ObservationId::from_seed(content_digest.as_str()),
        candle,
        content_digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    }
}

/// Coverage as storage returns it after re-verifying both raw reads.
fn confirmed_absence(start: &str, end: &str) -> VerifiedProviderCoverage {
    let (start, end) = (time(start), time(end));
    let fetched = time("2026-01-01T00:03:01Z");
    VerifiedProviderCoverage::trust_storage_verified_spans(vec![ProviderAbsenceSpan {
        proof_id: ContentHash::of_bytes(b"absent-00:01"),
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        interval: CandleInterval::M1,
        start_utc: start,
        end_utc: end,
        pre_anchor: ProviderAbsenceAnchor {
            observation_id: ObservationId::from_seed("pre"),
            open_time_utc: UtcTimestamp(start.0 - CandleInterval::M1.duration()),
            content_digest: ContentHash::of_bytes(b"pre"),
        },
        post_anchor: ProviderAbsenceAnchor {
            observation_id: ObservationId::from_seed("post"),
            open_time_utc: end,
            content_digest: ContentHash::of_bytes(b"post"),
        },
        snapshots: [
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::from_seed("read-1"),
                fetched_at_utc: fetched,
                body_digest: ContentHash::of_bytes(b"page"),
            },
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::from_seed("read-2"),
                fetched_at_utc: UtcTimestamp(fetched.0 + chrono::Duration::seconds(1)),
                body_digest: ContentHash::of_bytes(b"page"),
            },
        ],
    }])
    .expect("verified fixture coverage")
}

fn buy_and_hold_checkpoint() -> Result<AutomationCheckpoint, LabError> {
    let mut definition =
        backcraft_engine::engine::test_support::always_long_policy("gap-policy").definition;
    definition.name = "gap-protection".into();
    let frozen = FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new("gap-policy")?,
            revision_id: PolicyRevisionId::new("gap-revision")?,
            definition_digest: ContentHash::of_value(&definition)?,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    };
    AutomationCheckpoint::compile(
        &frozen,
        MarketId::parse_upbit("KRW-BTC")?,
        CandleInterval::M1,
    )
}

fn holding(protection_bps: u32, observed_at: UtcTimestamp) -> AutomationAccountPosition {
    let entry = Some(price(100_000));
    AutomationAccountPosition {
        actual_qty: AssetQuantity::new(Decimal::ONE).expect("qty"),
        actual_weight: Weight::new(Decimal::ONE).expect("weight"),
        equity_krw: Some(QuoteAmount::new(Decimal::from(100_000)).expect("equity")),
        unreserved_krw: QuoteAmount::new(Decimal::ZERO).expect("cash"),
        episode_opened_at: Some(time("2026-01-01T00:00:30Z")),
        account_observed_at: observed_at,
        execution: None,
        accounting: None,
        protection: Some(compute_position_protection(
            AssetQuantity::new(Decimal::ONE).expect("qty"),
            entry,
            entry,
            Some(protection_bps),
            None,
        )),
    }
}

#[test]
fn stop_is_evaluated_on_the_first_real_bar_after_a_confirmed_absent_minute() -> Result<(), LabError>
{
    let mut checkpoint = buy_and_hold_checkpoint()?;
    let before = m1_bar("2026-01-01T00:00:00Z", 99_500, 100_000);
    let position = holding(300, before.candle.close_time_utc);
    let view = advance_position_checkpoint(
        &mut checkpoint,
        &position,
        before.candle.close_time_utc,
        CandleInterval::M1,
    )?;
    assert!(checkpoint.observe(&before, view)?.is_some());
    assert_eq!(checkpoint.held_decision_bars, 1);

    // 00:01 never existed at the provider; 00:02 breaches the 3% stop.
    let post_gap = m1_bar("2026-01-01T00:02:00Z", 96_000, 98_000);
    let position = holding(300, post_gap.candle.close_time_utc);
    let mut unexcused = checkpoint.clone();
    let view = advance_position_checkpoint(
        &mut unexcused,
        &position,
        post_gap.candle.close_time_utc,
        CandleInterval::M1,
    )?;
    assert!(matches!(
        unexcused.observe(&post_gap, view),
        Err(LabError::DataGap(_))
    ));

    let view = advance_position_checkpoint(
        &mut checkpoint,
        &position,
        post_gap.candle.close_time_utc,
        CandleInterval::M1,
    )?;
    // Held bars count actual bars only, as the backtest's decision marks do.
    assert_eq!(checkpoint.held_decision_bars, 2);
    let mut evaluation = checkpoint
        .observe_with_provider_coverage(
            &post_gap,
            view,
            &confirmed_absence("2026-01-01T00:01:00Z", "2026-01-01T00:02:00Z"),
        )?
        .expect("post-gap evaluation");
    assert_eq!(evaluation.indicators.completed_bars_seen, 2);
    let protection = position.protection.expect("armed protection");
    assert!(evaluate_protection_breached(
        &protection,
        post_gap.candle.low,
        post_gap.candle.close
    ));
    apply_protection_breach(&mut evaluation, &mut checkpoint)?;
    assert_eq!(evaluation.constrained_target_weight.get(), Decimal::ZERO);
    assert_eq!(evaluation.state_after, PositionState::Cash);
    Ok(())
}

#[test]
fn coverage_for_a_different_minute_does_not_excuse_the_gap() -> Result<(), LabError> {
    let mut checkpoint = buy_and_hold_checkpoint()?;
    let flat = advance_position_checkpoint(
        &mut checkpoint,
        &cash_account(100_000),
        time("2026-01-01T00:01:00Z"),
        CandleInterval::M1,
    )?;
    assert!(
        checkpoint
            .observe(&m1_bar("2026-01-01T00:00:00Z", 99_500, 100_000), flat)?
            .is_some()
    );
    let wrong = confirmed_absence("2026-01-01T00:05:00Z", "2026-01-01T00:06:00Z");
    assert!(matches!(
        checkpoint.observe_with_provider_coverage(
            &m1_bar("2026-01-01T00:02:00Z", 99_500, 100_000),
            flat,
            &wrong,
        ),
        Err(LabError::DataGap(_))
    ));
    Ok(())
}

/// Full pages after the cursor, as every healthy tick reads.
fn m1_page_after(cursor: UtcTimestamp, first: i64, len: i64) -> Vec<CandleObservation> {
    (first..first + len)
        .map(|minute| {
            let open = UtcTimestamp(cursor.0 + chrono::Duration::minutes(minute));
            m1_bar(&open.to_rfc3339(), 100_000, 100_000)
        })
        .collect()
}

#[test]
fn only_a_clamped_backlog_names_the_feed_page_for_an_unexplained_gap() -> Result<(), LabError> {
    let cursor = time("2026-01-01T00:10:00Z");
    // Three minutes due; the provider page lacks 00:10 and also holds 00:13,
    // which closed between the clock read and the fetch. A short-backlog gap.
    let fetch = catch_up_fetch(cursor, CandleInterval::M1, time("2026-01-01T00:13:59Z"))?;
    assert_eq!(fetch.count, 3);
    let short = m1_page_after(cursor, 1, 3);
    assert!(!backlog_page_misses_cursor(Some(cursor), fetch, &short));
    // 205 minutes due: the page is clamped and cannot reach the cursor.
    let fetch = catch_up_fetch(cursor, CandleInterval::M1, time("2026-01-01T03:35:00Z"))?;
    assert_eq!(fetch.count, 199);
    let clamped = m1_page_after(cursor, 6, 199);
    assert!(backlog_page_misses_cursor(Some(cursor), fetch, &clamped));
    // A clamped page that still reaches the cursor is not the backlog.
    let reaching = m1_page_after(cursor, -1, 199);
    assert!(!backlog_page_misses_cursor(Some(cursor), fetch, &reaching));
    Ok(())
}

fn cash_account(krw: i64) -> AutomationAccountPosition {
    AutomationAccountPosition {
        actual_qty: AssetQuantity::new(Decimal::ZERO).expect("qty"),
        actual_weight: Weight::new(Decimal::ZERO).expect("weight"),
        equity_krw: Some(QuoteAmount::new(Decimal::from(krw)).expect("equity")),
        unreserved_krw: QuoteAmount::new(Decimal::from(krw)).expect("cash"),
        episode_opened_at: None,
        account_observed_at: time("2026-01-01T00:00:00Z"),
        execution: None,
        accounting: None,
        protection: None,
    }
}

fn budget_of(plan: &PlannedOrder) -> Decimal {
    match &plan.order {
        AutomationOrderKind::MarketBuy { budget } => budget.get(),
        other => panic!("expected a market buy, got {other:?}"),
    }
}

#[test]
fn full_weight_buy_fits_notional_plus_upfront_fee_within_unreserved_krw() -> Result<(), LabError> {
    let fee = Decimal::new(5, 4);
    for (krw, fitted) in [(50_000, 49_975), (10_000_000, 9_995_002)] {
        let account = cash_account(krw);
        let raw = plan_order(Weight::new(Decimal::ONE)?, &account, price(100_000_000))?
            .expect("buy plan");
        // Root cause: the unfitted plan needs notional + fee > the cash it has.
        assert_eq!(budget_of(&raw), Decimal::from(krw));
        assert!(budget_of(&raw) * (Decimal::ONE + fee) > account.unreserved_krw.get());

        let plan = fit_buy_to_unreserved_cash(raw, account.unreserved_krw, fee)?;
        assert_eq!(plan.side, AutomationSide::Bid);
        assert_eq!(budget_of(&plan), Decimal::from(fitted));
        assert_eq!(plan.requested_notional.get(), Decimal::from(fitted));
        assert!(budget_of(&plan) * (Decimal::ONE + fee) <= account.unreserved_krw.get());
        // One more whole KRW would not fit.
        assert!(
            (budget_of(&plan) + Decimal::ONE) * (Decimal::ONE + fee) > account.unreserved_krw.get()
        );
    }
    Ok(())
}

#[test]
fn buys_that_already_fit_and_sells_are_unchanged() -> Result<(), LabError> {
    let fee = Decimal::new(5, 4);
    let account = cash_account(10_000_000);
    let half = plan_order(
        Weight::new(Decimal::new(5, 1))?,
        &account,
        price(100_000_000),
    )?
    .expect("buy plan");
    let half = fit_buy_to_unreserved_cash(half, account.unreserved_krw, fee)?;
    assert_eq!(budget_of(&half), Decimal::from(5_000_000));

    let mut long = cash_account(0);
    long.actual_qty = AssetQuantity::new(Decimal::new(1, 1))?;
    long.actual_weight = Weight::new(Decimal::ONE)?;
    long.equity_krw = Some(QuoteAmount::new(Decimal::from(10_000_000))?);
    let sell =
        plan_order(Weight::new(Decimal::ZERO)?, &long, price(100_000_000))?.expect("sell plan");
    let reserve = sell.asset_reserve;
    let sell = fit_buy_to_unreserved_cash(sell, long.unreserved_krw, fee)?;
    assert_eq!(sell.side, AutomationSide::Ask);
    assert_eq!(sell.asset_reserve, reserve);

    let empty = cash_account(0);
    let mut buy = plan_order(Weight::new(Decimal::ONE)?, &long, price(100_000_000))?;
    assert!(buy.is_none());
    buy = Some(PlannedOrder {
        side: AutomationSide::Bid,
        order: AutomationOrderKind::MarketBuy {
            budget: QuoteAmount::new(Decimal::from(5_000))?,
        },
        requested_notional: QuoteAmount::new(Decimal::from(5_000))?,
        asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
    });
    assert!(matches!(
        fit_buy_to_unreserved_cash(buy.expect("buy"), empty.unreserved_krw, fee),
        Err(LabError::Conflict(_))
    ));
    Ok(())
}

mod journey {
    use super::super::tests::make_service_with_mock_override;
    use crate::contracts::{
        AutomationRiskPolicy, AutomationSessionId, AutomationSessionMode, AutomationSessionState,
        AutomationSessionView, AutomationSessionWrite, BoolExpr, CandleInterval, CandleObservation,
        CompareOp, LabError, MarketDataOrigin, MarketId, NumericExpr, ObservationId,
        PolicyDefinition, PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyRule,
        PolicySignalExpiry, PolicyTarget, PolicyWrite, QuoteAmount, RequestId, RulesProgram,
        UtcTimestamp, observation_digest,
    };
    use crate::jobs::mock_venue::PersistentMockVenue;
    use backcraft_market::market_data::UpbitClient;
    use backcraft_storage::storage::RawObjectInput;
    use backcraft_storage::storage::owner::{DatabaseHandle, DatabaseOwner};
    use rust_decimal::Decimal;
    use std::sync::{Arc, Mutex};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn row(open: i64) -> serde_json::Value {
        let open = chrono::DateTime::from_timestamp(open, 0).expect("fixture open");
        serde_json::json!({
            "market": "KRW-BTC",
            "candle_date_time_utc": open.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "opening_price": 10000,
            "high_price": 10000,
            "low_price": 10000,
            "trade_price": 10000,
            "candle_acc_trade_volume": 1,
            "candle_acc_trade_price": 10000
        })
    }

    /// Provider page, newest first, as Upbit returns it.
    fn page(opens: &[i64]) -> String {
        let mut opens = opens.to_vec();
        opens.sort_unstable_by(|left, right| right.cmp(left));
        serde_json::Value::Array(opens.into_iter().map(row).collect()).to_string()
    }

    /// One independent provider read recorded through the public-feed
    /// evidence owner, exactly as the realtime feed's recovery records it.
    async fn record_absence_read(
        database: &DatabaseHandle,
        opens: &[i64],
        fetched_at: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let body = page(opens).into_bytes();
        database
            .call("test_record_provider_absence_read", move |store| {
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
            })
            .await
    }

    async fn session(
        database: &DatabaseHandle,
        session_id: &AutomationSessionId,
    ) -> Result<AutomationSessionView, LabError> {
        let session_id = session_id.clone();
        database
            .call("test_read_gap_session", move |store| {
                store.automation_get_session(&session_id, UtcTimestamp::now())
            })
            .await
    }

    fn ts(epoch: i64) -> UtcTimestamp {
        UtcTimestamp(chrono::DateTime::from_timestamp(epoch, 0).expect("fixture instant"))
    }

    /// A never-firing rule: every decision is HOLD, so no order is planned.
    fn hold_only_policy() -> PolicyDefinition {
        PolicyDefinition {
            schema_version: "1.0".into(),
            name: "gap-journey-hold".into(),
            description: "SYNTHETIC_TEST_ONLY hold-only gap journey".into(),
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
                        id: "never".into(),
                        condition: BoolExpr::Compare {
                            comparison: CompareOp::Lt,
                            left: NumericExpr::Indicator { id: "close".into() },
                            right: NumericExpr::Constant { value: 0.0 },
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 1.0 },
                        },
                    }],
                    fallback: PolicyTarget::Hold,
                    signal_expiry: PolicySignalExpiry::EndOfRange,
                },
            },
        }
    }

    /// Bars: warmup W, first post-start bar A, `gap_slots` provider-absent
    /// minutes, then B and C (C closes one minute before the current minute).
    #[expect(
        clippy::too_many_lines,
        reason = "one local-only journey drives wait, confirmation and the step"
    )]
    fn run_journey(gap_slots: i64, max_feed_age_seconds: u32) -> TestResult {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "backcraft-automation-gap-journey-{}-{gap_slots}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&root)?;
        let owner = DatabaseOwner::open(root.clone())?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let outcome = runtime.block_on(async {
            let base = chrono::Utc::now().timestamp().div_euclid(60) * 60;
            let c_open = base - 120;
            let b_open = c_open - 60;
            let a_close = b_open - 60 * gap_slots;
            let a_open = a_close - 60;
            let w_open = a_open - 60;
            let body = Arc::new(Mutex::new(page(&[a_open, w_open])));
            let served = body.clone();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let address = listener.local_addr()?;
            let app = axum::Router::new().fallback(move || {
                let body = served.lock().expect("fixture body").clone();
                async move {
                    (
                        axum::http::StatusCode::OK,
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

            let database = owner.handle();
            let mock_venue = PersistentMockVenue::new(database.clone());
            mock_venue.initialize(ts(w_open)).await?;
            let upbit = UpbitClient::synthetic_local(&format!("http://{address}"))?;
            let service = make_service_with_mock_override(
                database.clone(),
                upbit,
                mock_venue,
                root.clone(),
                None,
            );
            let policy_write = PolicyWrite::Create {
                request_id: RequestId::new("gap-journey-policy")?,
                definition: hold_only_policy(),
            };
            let policy = database
                .call("test_create_gap_policy", move |store| {
                    store.write_policy(&policy_write, UtcTimestamp::now())
                })
                .await?;
            let started_at = ts(a_close - 1);
            let start = AutomationSessionWrite::Start {
                request_id: RequestId::new("gap-journey-start")?,
                policy_ref: policy.snapshot.reference.clone(),
                market: MarketId::parse_upbit("KRW-BTC")?,
                decision_interval: CandleInterval::M1,
                mode: AutomationSessionMode::Mock,
                risk: AutomationRiskPolicy {
                    max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
                    max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
                    max_asset_exposure_krw: QuoteAmount::new(Decimal::from(100_000))?,
                    max_daily_loss_krw: QuoteAmount::new(Decimal::from(100_000))?,
                    activation_loss_limit_krw: None,
                    hard_stop_loss_bps: None,
                    reentry_cooldown_bars: None,
                    max_open_orders: 1,
                    max_orders_per_interval: 1,
                    max_balance_age_seconds: 3_600,
                    max_feed_age_seconds,
                    max_spread_bps: None,
                    max_estimated_slippage_bps: None,
                    max_orderbook_age_seconds: None,
                    block_warning_market_entries: false,
                    trailing_stop_bps: None,
                    breakeven_trigger_bps: None,
                    breakeven_offset_bps: None,
                },
                active_from: None,
                active_until: None,
                approval_id: None,
            };
            let frozen = policy.snapshot.clone();
            let session_id = database
                .call("test_start_gap_session", move |store| {
                    store.automation_begin_request(
                        &start,
                        Some("mock:upbit-default"),
                        started_at,
                    )?;
                    store.automation_write(
                        &start,
                        Some(frozen),
                        Some("mock:upbit-default".into()),
                        started_at,
                    )
                })
                .await?
                .session
                .session_id;

            service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await?;
            let first = session(&database, &session_id).await?;
            assert_eq!(first.state, AutomationSessionState::Running);
            assert_eq!(first.last_finalized_candle_at, Some(ts(a_close)));

            // The provider now serves B and C; one read of the absence is not
            // yet evidence: the session waits with its cursor unchanged, also
            // when B is already older than the feed-age limit.
            *body.lock().expect("fixture body") = page(&[c_open, b_open, a_open, w_open]);
            let opens = [c_open, b_open, a_open, w_open];
            let now = UtcTimestamp::now();
            assert!(
                !record_absence_read(
                    &database,
                    &opens,
                    UtcTimestamp(now.0 - chrono::Duration::seconds(2))
                )
                .await?
            );
            service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await?;
            let waiting = session(&database, &session_id).await?;
            assert_eq!(waiting.state, AutomationSessionState::Running);
            assert_eq!(waiting.recovery_reason, None);
            assert_eq!(waiting.last_finalized_candle_at, Some(ts(a_close)));

            // An independent confirming read lets the runtime step across.
            assert!(
                record_absence_read(
                    &database,
                    &opens,
                    UtcTimestamp(now.0 - chrono::Duration::seconds(1))
                )
                .await?
            );
            service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await?;
            let stepped = session(&database, &session_id).await?;
            assert_eq!(
                stepped.state,
                AutomationSessionState::Running,
                "{stepped:?}"
            );
            assert_eq!(stepped.recovery_reason, None);
            assert_eq!(stepped.last_finalized_candle_at, Some(ts(c_open + 60)));
            let decisions = {
                let session_id = session_id.clone();
                database
                    .call("test_gap_decisions", move |store| {
                        store.automation_test_intent_actions(&session_id)
                    })
                    .await?
            };
            let _ = stop_http.send(());
            http_server.await??;
            Ok::<_, Box<dyn std::error::Error>>(decisions)
        });
        drop(runtime);
        let closed = owner.shutdown();
        std::fs::remove_dir_all(root)?;
        let decisions = outcome?;
        closed?;
        // A, B and C each carry exactly one decision; the absent minutes none.
        assert_eq!(decisions.len(), 3, "{decisions:?}");
        assert!(decisions.iter().all(|(action, _)| action == "HOLD"));
        let stale = i64::from(max_feed_age_seconds) < 60;
        let c_reason = decisions
            .last()
            .map(|(_, reason)| reason.clone())
            .unwrap_or_default();
        assert_eq!(
            c_reason.as_deref() == Some("FEED_STALE"),
            stale,
            "{decisions:?}"
        );
        Ok(())
    }

    /// One minute, then 240 slots (past the 199-candle bound that used to fail
    /// the fetch outright: the bounded page is read and verified absence
    /// connects its first new bar to the cursor), then the same long absence
    /// with the stale gate on the first bar after it.
    #[test]
    fn service_waits_for_then_steps_a_confirmed_absence() -> TestResult {
        for (gap_slots, max_feed_age_seconds) in [(1, 3_600), (240, 3_600), (240, 30)] {
            run_journey(gap_slots, max_feed_age_seconds).map_err(|error| {
                format!(
                    "gap_slots={gap_slots} max_feed_age_seconds={max_feed_age_seconds}: {error}"
                )
            })?;
        }
        Ok(())
    }
}
