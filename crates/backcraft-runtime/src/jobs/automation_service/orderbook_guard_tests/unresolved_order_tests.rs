//! Orders without a venue effect, and exits that wait unsent.

use super::super::position_journey_tests::{flat, page, serve_feed};
use super::super::tests::{
    NOT_FOUND, backdate_events, last_reservation_state, past_the_recorded_second,
};
use super::*;

const SIBLING_MARKET: &str = "KRW-ETH";

/// Two RUNNING sessions of one account under a limit of one open order:
/// `sibling` on KRW-ETH holds its filled entry; `lost` on KRW-BTC never gets an
/// order of the given side through to the venue. The public feed is down, so
/// every decision is seeded.
struct TwoHolders {
    root: TempRoot,
    owner: DatabaseOwner,
    database: DatabaseHandle,
    control: TradingControlService,
    venue: GuardLiveVenue,
    service: JobService,
    lost: (AutomationSessionId, AutomationCheckpoint),
    sibling: (AutomationSessionId, AutomationCheckpoint),
    close_time: UtcTimestamp,
}

impl TwoHolders {
    async fn start(lost_side: AutomationSide) -> TestResult<Self> {
        let root = TempRoot::new()?;
        let owner = DatabaseOwner::open(root.0.clone())?;
        let database = owner.handle();
        let (risk_guard, risk_control) = RiskGuard::new();
        let control = start_trading_control(database.clone(), Arc::new(risk_control)).await?;
        let venue = GuardLiveVenue::new(Decimal::from(2_000_000), Decimal::ZERO);
        let service = build_live_service(
            database.clone(),
            root.0.clone(),
            Arc::new(venue.clone()),
            risk_guard,
        )?;
        let mut risk = carried_entry_risk()?;
        risk.max_orders_per_interval = 8;
        let (lost, policy, newest_close) = setup_live_session_with_baseline(
            &database,
            &service,
            rules_policy_with_threshold(0.2, 95_000.0),
            risk.clone(),
            Decimal::from(2_000_000),
            Decimal::ZERO,
        )
        .await?;
        let buy_close = UtcTimestamp(newest_close.0 - chrono::Duration::minutes(1));
        let sibling = start_guard_session(
            &database,
            &policy,
            "sibling-session-start",
            &MarketId::parse_upbit(SIBLING_MARKET)?,
            risk,
            UtcTimestamp(buy_close.0 - chrono::Duration::seconds(30)),
        )
        .await?
        .session_id;
        let mut checkpoints = Vec::new();
        for (session_id, market_code) in [(&sibling, SIBLING_MARKET), (&lost, TEST_MARKET)] {
            let through = market_code == SIBLING_MARKET || lost_side == AutomationSide::Ask;
            if !through {
                venue.leave_unbooked(lost_side, None);
            }
            service.seed_orderbook_for_test(book_for_market(market_code, UtcTimestamp::now())?);
            backdate_session_start(&database, session_id, buy_close).await?;
            let (_, checkpoint) = seed_causal_decision_for_market_with_checkpoint(
                &database,
                AutomationCheckpoint::compile(
                    &policy,
                    MarketId::parse_upbit(market_code)?,
                    CandleInterval::M1,
                )?,
                session_id,
                SeedDecisionSpec {
                    market_code,
                    close_time: buy_close,
                    close_price_krw: 100_000,
                    position: &backcraft_engine::strategy::PositionView::cash()?,
                    expected_action: "BUY",
                },
            )
            .await?;
            past_the_recorded_second().await;
            service
                .process_due_automation_sessions(UtcTimestamp::now())
                .await?;
            assert_eq!(
                session_orders(&service, session_id).await?[0]["state"],
                if through {
                    "FILLED"
                } else {
                    "SUBMITTED_UNKNOWN"
                }
            );
            checkpoints.push(checkpoint);
        }
        venue.leave_unbooked(lost_side, None);
        let [sibling_checkpoint, lost_checkpoint] = checkpoints
            .try_into()
            .map_err(|_| "two seeded checkpoints")?;
        Ok(Self {
            root,
            owner,
            database,
            control,
            venue,
            service,
            lost: (lost, lost_checkpoint),
            sibling: (sibling, sibling_checkpoint),
            close_time: newest_close,
        })
    }

    async fn decide_exit(
        &self,
        holder: &(AutomationSessionId, AutomationCheckpoint),
        market_code: &str,
    ) -> TestResult {
        self.seed_exit(holder, market_code).await?;
        self.pass().await
    }

    async fn seed_exit(
        &self,
        (session_id, checkpoint): &(AutomationSessionId, AutomationCheckpoint),
        market_code: &str,
    ) -> TestResult {
        seed_causal_decision_for_market_with_checkpoint(
            &self.database,
            checkpoint.clone(),
            session_id,
            SeedDecisionSpec {
                market_code,
                close_time: self.close_time,
                close_price_krw: 90_000,
                position: &backcraft_engine::strategy::PositionView::basic(
                    AssetQuantity::new(Decimal::from(4))?,
                    Weight::new(Decimal::new(2, 1))?,
                    Some(UtcTimestamp(
                        self.close_time.0 - chrono::Duration::minutes(1),
                    )),
                    Some(1),
                ),
                expected_action: "SELL",
            },
        )
        .await?;
        Ok(())
    }

    /// One coordinator cycle of this session alone; an order that may not go
    /// out yet ends it as blocked, and a candle due since the start (a minute
    /// boundary) as unavailable: there is no feed here.
    async fn cycle(
        &self,
        (session_id, _): &(AutomationSessionId, AutomationCheckpoint),
    ) -> TestResult {
        let mut record = self
            .service
            .load_runtime_record(session_id, UtcTimestamp::now())
            .await?;
        match Box::pin(self.service.process_automation_record(&mut record)).await {
            Ok(()) | Err(LabError::BlockedEvidence(_) | LabError::NetworkUnavailable(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// `lost` has an unresolved sell and `sibling` a reserved one behind it.
    async fn with_both_exits_decided() -> TestResult<Self> {
        let fx = Self::start(AutomationSide::Ask).await?;
        fx.decide_exit(&fx.lost, TEST_MARKET).await?;
        assert_eq!(fx.exit(&fx.lost).await?["state"], "SUBMITTED_UNKNOWN");
        fx.decide_exit(&fx.sibling, SIBLING_MARKET).await?;
        // Misses twice, both long before the wait is over.
        fx.pass().await?;
        assert_eq!(fx.exit(&fx.lost).await?["state"], "NEEDS_RECONCILIATION");
        assert_eq!(
            fx.view(&fx.lost).await?.recovery_reason.as_deref(),
            Some("ORDER_READBACK_REQUIRED")
        );
        assert_eq!(fx.exit(&fx.sibling).await?["state"], "RESERVED");
        assert_eq!(fx.venue.submit_count(), 3, "two entries and the lost sell");
        Ok(fx)
    }

    async fn pass(&self) -> TestResult {
        past_the_recorded_second().await;
        self.service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        Ok(())
    }

    /// The unresolved order of `lost` as the venue would report it filled,
    /// with the KRW and coins it moved. It was the third order sent.
    async fn lost_order_at_venue(&self) -> TestResult<(VenueOrderDetail, Decimal, Decimal)> {
        let request = self
            .service
            .load_pending_orders(&self.lost.0)
            .await?
            .pop()
            .ok_or("the unresolved order")?
            .request;
        Ok(fill_detail_for_request(
            &request,
            price("100000")?,
            3,
            UtcTimestamp::now(),
        ))
    }

    /// The venue shows the unresolved order of `lost` filled, and the session's
    /// own cycle books it: traded now, or in the second of the last account
    /// read.
    async fn book_lost_order(&self, traded_with_the_last_read: bool) -> TestResult {
        past_the_recorded_second().await;
        let (mut filled, quote_delta, base_delta) = self.lost_order_at_venue().await?;
        if traded_with_the_last_read {
            let read = self
                .view(&self.lost)
                .await?
                .last_balance_observed_at
                .ok_or("an account read")?
                .to_rfc3339();
            filled.created_at.clone_from(&read);
            filled.trades[0]["created_at"] = read.into();
        }
        {
            let mut venue = self.venue.state();
            venue.quote_free += quote_delta;
            *venue.base_free.entry("BTC".into()).or_default() += base_delta;
            let identifier = filled.identifier.clone().ok_or("identifier")?;
            venue.orders.insert(identifier, filled);
        }
        self.cycle(&self.lost).await?;
        assert_eq!(self.exit(&self.lost).await?["state"], "FILLED");
        assert_eq!(self.view(&self.lost).await?.recovery_reason, None);
        Ok(())
    }

    async fn exit(
        &self,
        (session_id, _): &(AutomationSessionId, AutomationCheckpoint),
    ) -> TestResult<serde_json::Value> {
        Ok(session_orders(&self.service, session_id).await?[1].clone())
    }

    async fn view(
        &self,
        (session_id, _): &(AutomationSessionId, AutomationCheckpoint),
    ) -> TestResult<AutomationSessionView> {
        Ok(self
            .service
            .load_runtime_record(session_id, UtcTimestamp::now())
            .await?
            .view)
    }

    fn finish(self) -> TestResult {
        drop(self.service);
        drop(self.control);
        drop(self.database);
        self.owner.shutdown()?;
        drop(self.root);
        Ok(())
    }
}

/// The reason stored with the session's newest order.
async fn last_order_reason(
    database: &DatabaseHandle,
    session_id: &AutomationSessionId,
) -> TestResult<String> {
    let session_id = session_id.clone();
    Ok(database
        .call("test_last_order_reason", move |store| {
            store
                .connection
                .query_row(
                    "SELECT json_extract(detail_json,'$.reason') FROM automation_orders \
                     WHERE session_id=?1 ORDER BY rowid DESC LIMIT 1",
                    [session_id.as_str()],
                    |row| row.get(0),
                )
                .map_err(|err| LabError::Internal(err.to_string()))
        })
        .await?)
}

/// Each decision's action, intent state, evaluation and rejection reason.
async fn intent_outcomes(
    database: &DatabaseHandle,
    session_id: &AutomationSessionId,
) -> TestResult<Vec<(String, String, serde_json::Value, Option<String>)>> {
    let session_id = session_id.clone();
    Ok(database
        .call("test_intent_outcomes", move |store| {
            store.automation_test_intent_outcomes(&session_id)
        })
        .await?)
}

/// Owner decision 2026-12-22: a sell that never reached the venue is released
/// once the venue has denied it for long enough, not before; the read-back
/// fence then clears, and the sibling's exit that waited behind it goes out.
#[tokio::test]
async fn a_sell_the_venue_never_got_is_released_after_the_wait_and_frees_the_siblings_exit()
-> TestResult {
    let fx = Box::pin(TwoHolders::with_both_exits_decided()).await?;
    // An old claim proves nothing: the first "not found" is seconds old.
    backdate_events(&fx.database, "ORDER_SEND_CLAIMED", None).await?;
    fx.pass().await?;
    assert_eq!(fx.exit(&fx.lost).await?["state"], "NEEDS_RECONCILIATION");
    assert_eq!(
        last_reservation_state(&fx.database, &fx.lost.0).await?,
        "ACTIVE"
    );
    backdate_events(&fx.database, "NEEDS_RECONCILIATION", Some(NOT_FOUND)).await?;
    for _ in 0..4 {
        fx.pass().await?;
    }
    let released = fx.exit(&fx.lost).await?;
    assert_eq!(released["state"], "CANCELLED", "{released}");
    assert_eq!(
        last_reservation_state(&fx.database, &fx.lost.0).await?,
        "RELEASED"
    );
    assert_eq!(
        last_order_reason(&fx.database, &fx.lost.0).await?,
        "VENUE_ORDER_NOT_FOUND_RELEASED"
    );
    let lost = fx.view(&fx.lost).await?;
    assert_eq!(
        (lost.state, lost.recovery_reason.as_deref()),
        (AutomationSessionState::Running, None)
    );
    assert_eq!(fx.exit(&fx.sibling).await?["state"], "FILLED");
    assert_eq!(fx.venue.submit_count(), 4, "the sibling's exit, once");
    fx.finish()
}

/// The venue has shown the order, in an acknowledgement that leaves its
/// identifier out or in a readback that cannot be booked: however long the
/// lookups miss it, it is not released.
#[tokio::test]
async fn an_order_the_venue_has_shown_is_never_released_as_not_found() -> TestResult {
    for acknowledged in [true, false] {
        let fx = Box::pin(TwoHolders::start(AutomationSide::Ask)).await?;
        fx.venue
            .leave_unbooked(AutomationSide::Ask, acknowledged.then_some(201));
        fx.decide_exit(&fx.lost, TEST_MARKET).await?;
        if !acknowledged {
            let (mut unbookable, ..) = fx.lost_order_at_venue().await?;
            unbookable.created_at =
                UtcTimestamp(UtcTimestamp::now().0 + chrono::Duration::hours(1)).to_rfc3339();
            let identifier = unbookable.identifier.clone().ok_or("identifier")?;
            fx.venue
                .state()
                .orders
                .insert(identifier.clone(), unbookable);
            fx.pass().await?;
            fx.venue.state().orders.remove(&identifier);
        }
        fx.pass().await?;
        backdate_events(&fx.database, "NEEDS_RECONCILIATION", Some(NOT_FOUND)).await?;
        for _ in 0..2 {
            fx.pass().await?;
        }
        let held = fx.exit(&fx.lost).await?;
        assert_eq!(held["state"], "NEEDS_RECONCILIATION", "{held}");
        assert_eq!(held["venue_order_uuid"], "guard-venue-order-3", "{held}");
        assert_eq!(held["executed_volume"], "0", "nothing booked from it");
        assert_eq!(
            last_reservation_state(&fx.database, &fx.lost.0).await?,
            "ACTIVE"
        );
        fx.finish()?;
    }
    Ok(())
}

/// The way out for an acknowledged order the identifier lookup keeps missing:
/// its venue UUID finds it, its fill is booked once and the account goes on.
#[tokio::test]
async fn an_acknowledged_order_is_settled_through_its_venue_uuid() -> TestResult {
    let fx = Box::pin(TwoHolders::start(AutomationSide::Ask)).await?;
    fx.venue.leave_unbooked(AutomationSide::Ask, Some(201));
    fx.decide_exit(&fx.lost, TEST_MARKET).await?;
    fx.pass().await?;
    assert_eq!(fx.exit(&fx.lost).await?["state"], "NEEDS_RECONCILIATION");

    let (mut filled, quote_delta, base_delta) = fx.lost_order_at_venue().await?;
    let sold = filled.executed_volume.ok_or("sold volume")?;
    filled.identifier = None;
    {
        let mut venue = fx.venue.state();
        venue.quote_free += quote_delta;
        *venue.base_free.entry("BTC".into()).or_default() += base_delta;
        venue.known_by_uuid = Some(filled);
    }
    for _ in 0..4 {
        fx.pass().await?;
    }
    let settled = fx.exit(&fx.lost).await?;
    assert_eq!(settled["state"], "FILLED", "{settled}");
    assert_eq!(settled["executed_volume"], sold.to_string());
    assert_eq!(
        last_reservation_state(&fx.database, &fx.lost.0).await?,
        "RELEASED"
    );
    let lost = fx.view(&fx.lost).await?;
    assert_eq!(
        (lost.state, lost.recovery_reason.as_deref(), lost.fill_count),
        (AutomationSessionState::Running, None, 2)
    );
    fx.decide_exit(&fx.sibling, SIBLING_MARKET).await?;
    assert_eq!(fx.exit(&fx.sibling).await?["state"], "FILLED");
    assert_eq!(fx.venue.submit_count(), 4, "the sibling's exit, once");
    fx.finish()
}

/// The unknown order is found filled, and the exit waiting behind it is
/// claimed right after, on an account read older than that booking but still
/// fresh by age: it stays reserved, has the account read again and goes out
/// once. A fill that traded in the second of that read is refused for its fee.
#[tokio::test]
async fn an_exit_behind_an_order_just_booked_waits_for_a_newer_account_read() -> TestResult {
    for traded_with_the_last_read in [false, true] {
        let fx = Box::pin(TwoHolders::start(AutomationSide::Ask)).await?;
        fx.decide_exit(&fx.lost, TEST_MARKET).await?;
        fx.seed_exit(&fx.sibling, SIBLING_MARKET).await?;
        fx.cycle(&fx.sibling).await?;
        assert_eq!(fx.exit(&fx.lost).await?["state"], "SUBMITTED_UNKNOWN");
        assert_eq!(fx.exit(&fx.sibling).await?["state"], "RESERVED");

        fx.book_lost_order(traded_with_the_last_read).await?;
        fx.cycle(&fx.sibling).await?;
        assert_eq!(fx.exit(&fx.sibling).await?["state"], "RESERVED");
        assert_eq!(fx.venue.submit_count(), 3, "not sent on the old read");
        for _ in 0..3 {
            fx.pass().await?;
        }
        assert_eq!(fx.exit(&fx.sibling).await?["state"], "FILLED");
        assert_eq!(fx.venue.submit_count(), 4, "the sibling's exit, once");
        fx.finish()?;
    }
    Ok(())
}

/// The same at admission, for an exit decided just before that booking: it is
/// not given up either, but admitted on the next read and sent once.
#[tokio::test]
async fn an_exit_decided_beside_a_booking_is_admitted_on_the_next_account_read() -> TestResult {
    for traded_with_the_last_read in [false, true] {
        let fx = Box::pin(TwoHolders::start(AutomationSide::Ask)).await?;
        fx.decide_exit(&fx.lost, TEST_MARKET).await?;
        fx.seed_exit(&fx.sibling, SIBLING_MARKET).await?;

        fx.book_lost_order(traded_with_the_last_read).await?;
        fx.cycle(&fx.sibling).await?;
        let outcomes = intent_outcomes(&fx.database, &fx.sibling.0).await?;
        let exit = outcomes.last().ok_or("the exit intent")?;
        assert_eq!((exit.0.as_str(), exit.1.as_str()), ("SELL", "PENDING"));
        assert_eq!(fx.exit(&fx.sibling).await?, serde_json::Value::Null);
        for _ in 0..3 {
            fx.pass().await?;
        }
        assert_eq!(fx.exit(&fx.sibling).await?["state"], "FILLED");
        assert_eq!(fx.venue.submit_count(), 4, "the sibling's exit, once");
        fx.finish()?;
    }
    Ok(())
}

/// A lookup that failed says nothing about the order: the wait starts at the
/// first real "not found", however old the failure is.
#[tokio::test]
async fn a_failed_lookup_does_not_start_the_wait() -> TestResult {
    let fx = Box::pin(TwoHolders::start(AutomationSide::Ask)).await?;
    fx.decide_exit(&fx.lost, TEST_MARKET).await?;
    fx.venue.state().lookups_fail = true;
    fx.pass().await?;
    assert_eq!(fx.exit(&fx.lost).await?["state"], "NEEDS_RECONCILIATION");
    backdate_events(&fx.database, "NEEDS_RECONCILIATION", None).await?;
    fx.venue.state().lookups_fail = false;
    for _ in 0..2 {
        fx.pass().await?;
    }
    assert_eq!(fx.exit(&fx.lost).await?["state"], "NEEDS_RECONCILIATION");
    backdate_events(&fx.database, "NEEDS_RECONCILIATION", Some(NOT_FOUND)).await?;
    fx.pass().await?;
    assert_eq!(fx.exit(&fx.lost).await?["state"], "CANCELLED");
    fx.finish()
}

/// With one open order allowed, an exit is still reserved beside an unknown
/// buy, and sent once that buy is known, even while it stays open.
#[tokio::test]
async fn an_exit_is_not_held_by_the_open_order_count() -> TestResult {
    let fx = Box::pin(TwoHolders::start(AutomationSide::Bid)).await?;
    fx.decide_exit(&fx.sibling, SIBLING_MARKET).await?;
    assert_eq!(fx.exit(&fx.sibling).await?["state"], "RESERVED");
    assert_eq!(fx.venue.submit_count(), 2, "both buys");

    let buy = fx
        .service
        .load_pending_orders(&fx.lost.0)
        .await?
        .pop()
        .ok_or("the unknown buy")?
        .request;
    let (mut detail, ..) = fill_detail_for_request(&buy, price("100000")?, 9, UtcTimestamp::now());
    detail.state = "wait".into();
    detail.executed_volume = Some(Decimal::ZERO);
    detail.trades_count = Some(0);
    detail.trades.clear();
    detail.remaining_fee = detail.reserved_fee;
    detail.paid_fee = Some(Decimal::ZERO);
    detail.locked = detail
        .price
        .zip(detail.reserved_fee)
        .map(|(budget, fee)| budget + fee);
    fx.venue
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .orders
        .insert(buy.client_identifier.as_str().to_owned(), detail);
    for _ in 0..3 {
        fx.pass().await?;
    }
    assert_eq!(
        session_orders(&fx.service, &fx.lost.0).await?[0]["state"],
        "OPEN"
    );
    assert_eq!(fx.exit(&fx.sibling).await?["state"], "FILLED");
    assert_eq!(fx.venue.submit_count(), 3, "the exit, once");
    fx.finish()
}

/// A session fenced for its candles while its ordinary exit is RESERVED can
/// neither send nor keep it: released in that pass, it no longer holds the
/// order recovery of its sibling.
#[tokio::test]
async fn an_order_reserved_under_a_candle_fence_is_released_and_unblocks_the_siblings_recovery()
-> TestResult {
    let fx = Box::pin(TwoHolders::with_both_exits_decided()).await?;
    let sequence = fx.view(&fx.sibling).await?.sequence;
    let fenced = fx.sibling.0.clone();
    fx.database
        .call("test_fence_source_gap", move |store| {
            store.automation_hold_source_gap(
                &fenced,
                sequence,
                "SOURCE_COVERAGE_GAP",
                UtcTimestamp::now(),
            )
        })
        .await?;
    fx.pass().await?;
    assert_eq!(fx.exit(&fx.sibling).await?["state"], "REJECTED");
    assert_eq!(
        last_order_reason(&fx.database, &fx.sibling.0).await?,
        "SESSION_FENCED_BEFORE_SEND"
    );

    backdate_events(&fx.database, "NEEDS_RECONCILIATION", Some(NOT_FOUND)).await?;
    for _ in 0..3 {
        fx.pass().await?;
    }
    let lost = fx.view(&fx.lost).await?;
    assert_eq!(
        (lost.state, lost.recovery_reason.as_deref()),
        (AutomationSessionState::Running, None)
    );
    assert_eq!(
        fx.venue.submit_count(),
        3,
        "the released exit is never sent"
    );
    fx.finish()
}

/// The venue's own refusal ends the order at once under its name; a conflict,
/// or a server failure, with the same body keeps the outcome unknown.
#[tokio::test]
async fn only_an_explicit_venue_refusal_ends_a_sent_order() -> TestResult {
    for (status, state) in [
        (400, "REJECTED"),
        (409, "SUBMITTED_UNKNOWN"),
        (500, "SUBMITTED_UNKNOWN"),
    ] {
        let (carried, first, _) =
            CarriedEntry::reserve(carried_entry_risk()?, None, offline_upbit()?, 0).await?;
        drop(first);
        carried
            .venue
            .leave_unbooked(AutomationSide::Bid, Some(status));
        let service = carried.reopened(offline_upbit()?)?;
        service.seed_orderbook_for_test(hand_computed_book(UtcTimestamp::now())?);
        service
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        assert_eq!(carried.venue.submit_count(), 1);
        assert_eq!(carried.order_state(&service).await?, state);
        if state == "REJECTED" {
            assert_eq!(
                last_order_reason(&carried.database, &carried.session_id).await?,
                "VENUE_REJECTED:insufficient_funds_bid"
            );
        }
        drop(service);
        carried.finish()?;
    }
    Ok(())
}

/// An exit waiting for the private account no longer stops the candles: each
/// due bar is saved without a decision, the newest included, and the exit is
/// sent once when the account is back, however old its own bar is by then. A
/// dip in those bars stays noted for the next judged bar's hard stop.
#[tokio::test]
async fn candles_are_saved_while_an_exit_waits_and_the_exit_is_sent_once() -> TestResult {
    let served = Arc::new(Mutex::new(None));
    let (_stop_feed, feed_stopped) = tokio::sync::oneshot::channel();
    let feed = serve_feed(Arc::clone(&served), feed_stopped).await?;
    let upbit = || UpbitClient::synthetic_local(&format!("http://{feed}"));
    let (carried, closed, newest_close) = CarriedEntry::reserve_exit(upbit()?, 40).await?;
    // 40 bars of 60 s: the exit's own bar is long past the feed age.
    carried.set_max_feed_age(600).await?;
    let newest = newest_close.0.timestamp();
    // Each of these bars asks for the exit again.
    let mut bars: Vec<_> = (1..=40)
        .map(|age| flat(newest - age * 60, 90_000))
        .collect();
    bars[20].low = 40_000;
    *served
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(page(&bars));

    for _ in 0..3 {
        closed
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
        assert_eq!(carried.exit_state(&closed).await?, "RESERVED");
    }
    let view = closed
        .load_runtime_record(&carried.session_id, UtcTimestamp::now())
        .await?
        .view;
    assert_eq!(view.last_finalized_candle_at, Some(newest_close));
    assert_eq!(view.state, AutomationSessionState::Running);
    let outcomes = intent_outcomes(&carried.database, &carried.session_id).await?;
    let actions: Vec<_> = outcomes
        .iter()
        .map(|(action, ..)| action.as_str())
        .collect();
    assert_eq!(&actions[..2], ["BUY", "SELL"]);
    assert_eq!(actions[2..], ["HOLD"; 40]);
    assert!(outcomes[2..].iter().all(|(_, _, evaluation, _)| {
        evaluation["recovery_disposition"] == "RESERVED_EXIT_AWAITING_SEND"
    }));
    let session_id = carried.session_id.clone();
    let (checkpoint, _) = carried
        .database
        .call("test_read_waiting_checkpoint", move |store| {
            store.automation_test_checkpoint_and_events(&session_id, "RECOVERY_BLOCKED")
        })
        .await?;
    assert_eq!(checkpoint["catch_up_low"], "40000", "{checkpoint}");
    drop(closed);

    let reopened = carried.reopened(upbit()?)?;
    for _ in 0..3 {
        past_the_recorded_second().await;
        reopened
            .process_due_automation_sessions(UtcTimestamp::now())
            .await?;
    }
    assert_eq!(carried.exit_state(&reopened).await?, "FILLED");
    assert_eq!(carried.venue.submit_count(), 2, "the entry and one exit");
    drop(reopened);
    carried.finish()
}
