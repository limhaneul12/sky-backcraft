//! Paper feed-gap resume driven through the job runtime against a loopback
//! public feed, including restart safety.

use crate::contracts::{
    CandleInterval, ContentHash, LabError, MarketId, PaperEventKind, PaperRecoveryCause,
    PaperSessionId, RequestId, UtcTimestamp,
};
use crate::contracts::{PaperSessionState, PaperSessionWrite, PolicyWrite};
use backcraft_paper::paper::test_support::{
    PaperFeedTestRoot, mtf_rules_revision, mtf_start_write, paper_economic_snapshot, test_require,
    test_require_eq,
};

#[derive(Debug, Clone)]
struct SyntheticPaperFeedRequest {
    path: String,
    authorization_present: bool,
}

#[derive(Default)]
struct SyntheticPaperFeedData {
    rows: Vec<serde_json::Value>,
    h1_rows: Vec<serde_json::Value>,
    requests: Vec<SyntheticPaperFeedRequest>,
}

#[derive(Clone)]
struct SyntheticPaperFeed {
    inner: std::sync::Arc<std::sync::Mutex<SyntheticPaperFeedData>>,
}

impl SyntheticPaperFeed {
    fn new(rows: Vec<serde_json::Value>, h1_rows: Vec<serde_json::Value>) -> Self {
        let data = SyntheticPaperFeedData {
            rows,
            h1_rows,
            ..SyntheticPaperFeedData::default()
        };
        Self {
            inner: std::sync::Arc::new(std::sync::Mutex::new(data)),
        }
    }

    fn publish_late_bar(&self, row: serde_json::Value) {
        let mut data = self.inner.lock().expect("paper feed state lock");
        data.rows.push(row);
        data.rows.sort_by(|left, right| {
            right["candle_date_time_utc"]
                .as_str()
                .cmp(&left["candle_date_time_utc"].as_str())
        });
    }

    fn request_count(&self) -> usize {
        self.inner
            .lock()
            .expect("paper feed state lock")
            .requests
            .len()
    }

    fn requests(&self) -> Vec<SyntheticPaperFeedRequest> {
        self.inner
            .lock()
            .expect("paper feed state lock")
            .requests
            .clone()
    }
}

async fn synthetic_paper_feed_response(
    axum::extract::State(feed): axum::extract::State<SyntheticPaperFeed>,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> (
    axum::http::StatusCode,
    [(&'static str, &'static str); 1],
    Vec<u8>,
) {
    let body = {
        let mut data = feed.inner.lock().expect("paper feed state lock");
        data.requests.push(SyntheticPaperFeedRequest {
            path: uri.path().to_owned(),
            authorization_present: headers.contains_key(axum::http::header::AUTHORIZATION),
        });
        let rows = if uri.path().ends_with("/minutes/60") {
            &data.h1_rows
        } else {
            &data.rows
        };
        serde_json::to_vec(rows).expect("synthetic candle wire rows")
    };
    (
        axum::http::StatusCode::OK,
        [("Remaining-Req", "group=candle; min=1800; sec=9")],
        body,
    )
}

struct SyntheticPaperFeedServer {
    base_url: String,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<Result<(), std::io::Error>>>,
}

impl SyntheticPaperFeedServer {
    async fn start(feed: SyntheticPaperFeed) -> Result<Self, std::io::Error> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let app = axum::Router::new()
            .fallback(synthetic_paper_feed_response)
            .with_state(feed);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ignored = stopped.await;
                })
                .await
        });
        Ok(Self {
            base_url: format!("http://{address}"),
            stop: Some(stop),
            task: Some(task),
        })
    }

    async fn shutdown(mut self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(stop) = self.stop.take() {
            let _ignored = stop.send(());
        }
        if let Some(task) = self.task.take() {
            task.await??;
        }
        Ok(())
    }
}

impl Drop for SyntheticPaperFeedServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ignored = stop.send(());
        }
    }
}

struct SyntheticPaperWireFixture {
    initial_rows: Vec<serde_json::Value>,
    h1_rows: Vec<serde_json::Value>,
    late_rows: Vec<serde_json::Value>,
    missing_close: UtcTimestamp,
    latest_close: UtcTimestamp,
    started_at: UtcTimestamp,
}

fn synthetic_paper_wire_candle(open_at: UtcTimestamp, index: i64) -> serde_json::Value {
    let price = 100_000_i64 + index * 25;
    serde_json::json!({
        "market": "KRW-BTC",
        "candle_date_time_utc": open_at.0.naive_utc().format("%Y-%m-%dT%H:%M:%S").to_string(),
        "opening_price": price,
        "high_price": price + 2,
        "low_price": price - 2,
        "trade_price": price + 1,
        "candle_acc_trade_volume": 10,
        "candle_acc_trade_price": (price + 1) * 10,
    })
}

fn synthetic_paper_wire_fixture(now: UtcTimestamp) -> Result<SyntheticPaperWireFixture, LabError> {
    let latest_close =
        backcraft_engine::scheduling::latest_completed_boundary(now, CandleInterval::M1)?;
    let first_open = UtcTimestamp(latest_close.0 - chrono::Duration::minutes(199));
    let started_at = UtcTimestamp(first_open.0 + chrono::Duration::minutes(100));
    let missing_index = 138_i64;
    let second_missing_index = missing_index + 1;
    let missing_open = UtcTimestamp(first_open.0 + chrono::Duration::minutes(missing_index));
    let missing_close = UtcTimestamp(missing_open.0 + CandleInterval::M1.duration());
    let mut initial_rows = Vec::with_capacity(197);
    let mut late_rows = Vec::with_capacity(2);
    for index in 0..199_i64 {
        let open_at = UtcTimestamp(first_open.0 + chrono::Duration::minutes(index));
        let row = synthetic_paper_wire_candle(open_at, index);
        if index == missing_index || index == second_missing_index {
            late_rows.push(row);
        } else {
            initial_rows.push(row);
        }
    }
    initial_rows.sort_by(|left, right| {
        right["candle_date_time_utc"]
            .as_str()
            .cmp(&left["candle_date_time_utc"].as_str())
    });
    let latest_h1_close =
        backcraft_engine::scheduling::latest_completed_boundary(now, CandleInterval::H1)?;
    let first_h1_open = UtcTimestamp(latest_h1_close.0 - chrono::Duration::hours(6));
    let mut h1_rows = (0..6_i64)
        .map(|index| {
            let open_at = UtcTimestamp(first_h1_open.0 + chrono::Duration::hours(index));
            synthetic_paper_wire_candle(open_at, 5_000 + index * 500)
        })
        .collect::<Vec<_>>();
    h1_rows.sort_by(|left, right| {
        right["candle_date_time_utc"]
            .as_str()
            .cmp(&left["candle_date_time_utc"].as_str())
    });
    Ok(SyntheticPaperWireFixture {
        initial_rows,
        h1_rows,
        late_rows,
        missing_close,
        latest_close,
        started_at,
    })
}

struct PaperDurableTestSnapshot {
    view: serde_json::Value,
    receipt: Option<serde_json::Value>,
    events: serde_json::Value,
    checkpoint_digests: Vec<ContentHash>,
    observation_count: u64,
}

async fn paper_durable_test_snapshot(
    database: &backcraft_storage::storage::owner::DatabaseHandle,
    session_id: PaperSessionId,
    request_id: RequestId,
) -> Result<PaperDurableTestSnapshot, LabError> {
    database
        .call("paper_recovery_durable_snapshot", move |store| {
            let view = store
                .paper_get_session(&session_id, UtcTimestamp::now())?
                .session;
            let readback = store.paper_readback_request(&request_id, UtcTimestamp::now())?;
            let mut events = Vec::new();
            let mut after_sequence = None;
            loop {
                let page = store.paper_list_events(&session_id, after_sequence, 100)?;
                events.extend(page.items);
                after_sequence = page.next_cursor.map(|cursor| cursor.sequence);
                if after_sequence.is_none() {
                    break;
                }
            }
            Ok(PaperDurableTestSnapshot {
                view: serde_json::to_value(view)?,
                receipt: readback.receipt.map(serde_json::to_value).transpose()?,
                events: serde_json::to_value(events)?,
                checkpoint_digests: store.paper_checkpoint_digests_for_test(&session_id)?,
                observation_count: store.paper_candle_observation_count_for_test(
                    &MarketId::parse_upbit("KRW-BTC")?,
                    CandleInterval::M1,
                )?,
            })
        })
        .await
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one synthetic runner journey binds late feed, partial refusal, transaction rollback, CAS races, replay and reopen"
)]
fn paper_feed_gap_resume_is_explicit_idempotent_nonretroactive_and_restart_safe()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let fixture = synthetic_paper_wire_fixture(UtcTimestamp::now())?;
    let feed = SyntheticPaperFeed::new(fixture.initial_rows.clone(), fixture.h1_rows.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let server = runtime.block_on(SyntheticPaperFeedServer::start(feed.clone()))?;
    let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let started_at = fixture.started_at;
    let (session_id, start_response) = runtime.block_on(database.call(
        "paper_feed_recovery_test_start",
        move |store| {
            let policy_write = PolicyWrite::Create {
                request_id: RequestId::new("paper-feed-gap-policy")?,
                definition: mtf_rules_revision().definition,
            };
            let revision = store.write_policy(&policy_write, started_at)?;
            let write =
                mtf_start_write("paper-feed-gap-start", revision.snapshot.reference.clone())?;
            let response = store.paper_write(&write, started_at)?;
            Ok((response.session.session_id.clone(), response))
        },
    ))?;

    let mut legacy_session_json = serde_json::to_value(&start_response.session)?;
    legacy_session_json
        .as_object_mut()
        .ok_or("serialized session view was not an object")?
        .remove("recovery_cause");
    let legacy_session: crate::contracts::PaperSessionView =
        serde_json::from_value(legacy_session_json)?;
    test_require_eq(
        &None,
        &legacy_session.recovery_cause,
        "old PaperSessionView without recovery_cause remains readable",
    )?;

    let client = backcraft_market::market_data::UpbitClient::synthetic_local(&server.base_url)?;
    let jobs = runtime.block_on(crate::jobs::JobRuntime::start(
        database.clone(),
        client.clone(),
        root.0.clone(),
        None,
    ))?;
    let service = jobs.service();
    let journey: Result<
        (PaperSessionId, RequestId, PaperDurableTestSnapshot),
        Box<dyn std::error::Error>,
    > = runtime.block_on(async {
        let initial_value = service
            .paper_session_query(crate::contracts::PaperSessionQuery::Get {
                session_id: session_id.clone(),
            })
            .await?;
        let initial: crate::contracts::PaperSessionGetResponse =
            serde_json::from_value(initial_value)?;
        test_require_eq(
            &PaperSessionState::RecoveryRequired,
            &initial.session.state,
            "missing finalized boundary moves RUNNING session into recovery",
        )?;
        test_require_eq(
            &Some(PaperRecoveryCause::FeedGap),
            &initial.session.recovery_cause,
            "only the typed feed-gap cause is recoverable",
        )?;
        test_require(!feed.requests().is_empty(), "runner used synthetic feed")?;

        let initial_request = RequestId::new("paper-feed-gap-start")?;
        let before_resume = paper_durable_test_snapshot(
            &database,
            session_id.clone(),
            initial_request,
        )
        .await?;
        let before_view: crate::contracts::PaperSessionView =
            serde_json::from_value(before_resume.view.clone())?;
        let before_market = before_view
            .markets
            .first()
            .ok_or("paper market snapshot missing before resume")?;
        let before_economic = paper_economic_snapshot(before_market)?;
        test_require(
            before_market.last_finalized_candle_at.is_some_and(|last| {
                last < fixture.missing_close
            }),
            "checkpoint remained before the withheld candle",
        )?;
        let before_events: Vec<crate::contracts::PaperSessionEvent> =
            serde_json::from_value(before_resume.events.clone())?;
        test_require(
            before_events.iter().any(|event| {
                event.kind == PaperEventKind::CandleProcessed
                    && event.finalized_at.is_some_and(|at| at < fixture.missing_close)
            }),
            "contiguous prefix was durably processed before the gap",
        )?;
        test_require(
            !before_events.iter().any(|event| {
                event.kind == PaperEventKind::CandleProcessed
                    && event.finalized_at.is_some_and(|at| at >= fixture.missing_close)
            }),
            "no candle after the gap mutated the prefix",
        )?;
        let partial_request = RequestId::new("paper-feed-gap-partial-resume")?;
        let partial_write = PaperSessionWrite::Resume {
            request_id: partial_request.clone(),
            session_id: session_id.clone(),
            expected_sequence: initial.session.sequence,
        };
        let partial = service.paper_session_write(partial_write).await?;
        test_require_eq(
            &PaperSessionState::RecoveryRequired,
            &partial.session.state,
            "a still-incomplete bounded batch stays recovery-required",
        )?;
        test_require_eq(
            &Some(PaperRecoveryCause::FeedGap),
            &partial.session.recovery_cause,
            "remaining feed gap retains its typed cause",
        )?;
        let after_partial = paper_durable_test_snapshot(
            &database,
            session_id.clone(),
            partial_request.clone(),
        )
        .await?;
        let partial_view: crate::contracts::PaperSessionView =
            serde_json::from_value(after_partial.view.clone())?;
        let partial_market = partial_view
            .markets
            .first()
            .ok_or("paper market snapshot missing after partial recovery")?;
        test_require_eq(
            &before_economic,
            &paper_economic_snapshot(partial_market)?,
            "partial gap retry does not advance economic state",
        )?;
        test_require_eq(
            &before_market.last_finalized_candle_at,
            &partial_market.last_finalized_candle_at,
            "partial gap retry does not advance the candle cursor",
        )?;
        test_require_eq(
            &before_resume.observation_count,
            &after_partial.observation_count,
            "duplicate prefix rows remain idempotent while the gap is absent",
        )?;
        let partial_events: Vec<crate::contracts::PaperSessionEvent> =
            serde_json::from_value(after_partial.events.clone())?;
        test_require(
            !partial_events.iter().any(|event| {
                event.kind == PaperEventKind::CandleProcessed
                    && event.finalized_at.is_some_and(|at| at >= fixture.missing_close)
            }),
            "partial recovery emits no economic candle event beyond the gap",
        )?;

        feed.publish_late_bar(fixture.late_rows[0].clone());

        let intermediate_request = RequestId::new("paper-feed-gap-second-boundary-resume")?;
        let intermediate_write = PaperSessionWrite::Resume {
            request_id: intermediate_request.clone(),
            session_id: session_id.clone(),
            expected_sequence: partial.session.sequence,
        };
        let intermediate = service.paper_session_write(intermediate_write).await?;
        test_require_eq(
            &PaperSessionState::RecoveryRequired,
            &intermediate.session.state,
            "a later gap after a contiguous prefix still blocks the whole market catch-up",
        )?;
        let after_intermediate = paper_durable_test_snapshot(
            &database,
            session_id.clone(),
            intermediate_request,
        )
        .await?;
        let intermediate_view: crate::contracts::PaperSessionView =
            serde_json::from_value(after_intermediate.view.clone())?;
        let intermediate_market = intermediate_view
            .markets
            .first()
            .ok_or("paper market snapshot missing after second-boundary refusal")?;
        test_require_eq(
            &after_partial.checkpoint_digests,
            &after_intermediate.checkpoint_digests,
            "same-market later gap preserves the exact pre-resume checkpoint digest",
        )?;
        test_require_eq(
            &serde_json::to_value(partial_market)?,
            &serde_json::to_value(intermediate_market)?,
            "same-market later gap preserves every market projection",
        )?;
        test_require_eq(
            &(partial_view.sequence + 1),
            &intermediate_view.sequence,
            "failed catch-up records only the new session control sequence",
        )?;
        test_require_eq(
            &(partial_view.event_count + 1),
            &intermediate_view.event_count,
            "failed catch-up records only its truthful control event",
        )?;
        let intermediate_events: Vec<crate::contracts::PaperSessionEvent> =
            serde_json::from_value(after_intermediate.events.clone())?;
        test_require(
            !intermediate_events.iter().any(|event| {
                event.kind == PaperEventKind::CandleProcessed
                    && event.finalized_at.is_some_and(|at| at >= fixture.missing_close)
            }),
            "same-market later gap emits no prefix CandleProcessed event",
        )?;

        feed.publish_late_bar(fixture.late_rows[1].clone());

        database
            .call("install_paper_resume_fault", |store| {
                store.paper_resume_event_fault_for_test(true)
            })
            .await?;
        let retry_request = RequestId::new("paper-feed-gap-transaction-retry")?;
        let retry_write = PaperSessionWrite::Resume {
            request_id: retry_request.clone(),
            session_id: session_id.clone(),
            expected_sequence: intermediate.session.sequence,
        };
        let faulted = service.paper_session_write(retry_write.clone()).await;
        test_require(faulted.is_err(), "synthetic event trigger aborts recovery transaction")?;
        database
            .call("remove_paper_resume_fault", |store| {
                store.paper_resume_event_fault_for_test(false)
            })
            .await?;
        let after_fault = paper_durable_test_snapshot(
            &database,
            session_id.clone(),
            retry_request.clone(),
        )
        .await?;
        test_require(after_fault.receipt.is_none(), "rolled back recovery wrote no receipt")?;
        test_require_eq(
            &after_intermediate.view,
            &after_fault.view,
            "transaction fault preserved prior session view",
        )?;
        test_require_eq(
            &after_intermediate.events,
            &after_fault.events,
            "transaction fault preserved event rows and sequences",
        )?;
        test_require_eq(
            &after_intermediate.checkpoint_digests,
            &after_fault.checkpoint_digests,
            "transaction fault rolled back checkpoint changes",
        )?;
        test_require_eq(
            &after_intermediate.observation_count,
            &after_fault.observation_count,
            "transaction fault rolled back newly inserted observations",
        )?;

        let distinct_request = RequestId::new("paper-feed-gap-distinct-racer")?;
        let distinct_write = PaperSessionWrite::Resume {
            request_id: distinct_request.clone(),
            session_id: session_id.clone(),
            expected_sequence: intermediate.session.sequence,
        };
        let same_one = retry_write.clone();
        let same_two = retry_write.clone();
        // The same-RequestId pair races; the distinct request runs after it
        // settles, so it always meets the sequence the winner committed.
        let (same_result_one, same_result_two) = tokio::join!(
            service.paper_session_write(same_one),
            service.paper_session_write(same_two),
        );
        let distinct_result = service.paper_session_write(distinct_write).await;
        let same_results = [&same_result_one, &same_result_two];
        let applied_count = same_results
            .iter()
            .filter(|result| {
                matches!(result, Ok(response) if response.receipt.outcome == crate::contracts::PaperCommandOutcome::Applied)
            })
            .count();
        let replayed_count = same_results
            .iter()
            .filter(|result| {
                matches!(result, Ok(response) if response.receipt.outcome == crate::contracts::PaperCommandOutcome::Replayed)
            })
            .count();
        test_require_eq(&1, &applied_count, "same RequestId has one applied recovery")?;
        test_require_eq(&1, &replayed_count, "concurrent same RequestId reads the winning receipt")?;
        test_require(
            matches!(distinct_result, Err(LabError::Conflict(_))),
            "distinct stale RequestId loses the expected-sequence CAS",
        )?;

        let applied_response = same_results
            .iter()
            .find_map(|result| {
                result.as_ref().ok().filter(|response| {
                    response.receipt.outcome == crate::contracts::PaperCommandOutcome::Applied
                })
            })
            .ok_or("applied same-RequestId response missing")?;
        test_require_eq(
            &PaperSessionState::Running,
            &applied_response.session.state,
            "explicit feed-gap resume returns to RUNNING after contiguous catch-up",
        )?;
        test_require_eq(
            &None,
            &applied_response.session.recovery_cause,
            "successful recovery clears typed cause",
        )?;

        let request_count_before_retry = feed.request_count();
        let replay = service.paper_session_write(retry_write.clone()).await?;
        let request_count_after_retry = feed.request_count();
        test_require_eq(
            &crate::contracts::PaperCommandOutcome::Replayed,
            &replay.receipt.outcome,
            "committed recovery retry returns its durable receipt",
        )?;
        test_require_eq(
            &request_count_before_retry,
            &request_count_after_retry,
            "committed RequestId retry performs no additional feed GET",
        )?;

        let recovered_snapshot = paper_durable_test_snapshot(
            &database,
            session_id.clone(),
            retry_request.clone(),
        )
        .await?;
        let recovered_view: crate::contracts::PaperSessionView =
            serde_json::from_value(recovered_snapshot.view.clone())?;
        let recovered_market = recovered_view
            .markets
            .first()
            .ok_or("paper market snapshot missing after recovery")?;
        test_require_eq(
            &Some(fixture.latest_close),
            &recovered_market.last_finalized_candle_at,
            "recovery cursor reaches the fixture's newest finalized boundary",
        )?;
        test_require_eq(
            &before_economic,
            &paper_economic_snapshot(recovered_market)?,
            "historical catch-up creates no retroactive signals, fills or orders",
        )?;
        test_require(
            recovered_market.last_account_mark_at.is_some(),
            "catch-up projection contains a current account mark",
        )?;

        let recovered_events: Vec<crate::contracts::PaperSessionEvent> =
            serde_json::from_value(recovered_snapshot.events.clone())?;
        let sequences = recovered_events
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>();
        let unique_sequences = sequences.iter().copied().collect::<std::collections::BTreeSet<_>>();
        test_require_eq(
            &sequences.len(),
            &unique_sequences.len(),
            "durable event sequences are unique",
        )?;
        test_require(
            sequences.windows(2).all(|pair| pair[0] < pair[1]),
            "durable event sequences are monotone",
        )?;
        test_require_eq(
            &u64::try_from(recovered_events.len()).unwrap_or(u64::MAX),
            &recovered_view.event_count,
            "event rows reconcile with session event_count",
        )?;
        let market_events = recovered_events
            .iter()
            .filter(|event| event.market.as_ref().is_some_and(|market| market == &recovered_market.market))
            .count();
        test_require_eq(
            &u64::try_from(market_events).unwrap_or(u64::MAX),
            &recovered_market.event_count,
            "market event rows reconcile with checkpoint event_count",
        )?;
        let catch_up_events = recovered_events
            .iter()
            .filter(|event| {
                event.kind == PaperEventKind::CandleProcessed
                    && event.candle.as_ref().is_some_and(|candle| {
                        candle.close_time >= fixture.missing_close
                    })
            })
            .collect::<Vec<_>>();
        let expected_catch_up_count = usize::try_from(
            (fixture.latest_close.0 - fixture.missing_close.0).num_minutes() + 1,
        )
        .map_err(std::io::Error::other)?;
        test_require_eq(
            &expected_catch_up_count,
            &catch_up_events.len(),
            "catch-up records each late and successor candle exactly once",
        )?;
        test_require(
            catch_up_events.iter().all(|event| {
                event.signals.is_empty()
                    && event.orders.is_empty()
                    && event.order_events.is_empty()
                    && event.fills.is_empty()
                    && event.episodes.is_empty()
            }),
            "catch-up candle rows contain marks but no retroactive economic effects",
        )?;
        let latest_mark_time = catch_up_events
            .iter()
            .flat_map(|event| event.account_marks.iter())
            .map(|mark| mark.context.accounting_event_time)
            .max();
        test_require_eq(
            &latest_mark_time,
            &recovered_market.last_account_mark_at,
            "catch-up account-mark rows reconcile with the market projection",
        )?;
        recovered_snapshot
            .receipt
            .as_ref()
            .ok_or("successful recovery receipt missing")?;
        test_require_eq(
            &request_count_before_retry,
            &request_count_after_retry,
            "readback kept fetch count unchanged",
        )?;
        let requests = feed.requests();
        let paths = requests
            .iter()
            .map(|request| request.path.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        test_require(
            requests.iter().all(|request| {
                matches!(request.path.as_str(), "/v1/candles/minutes/1" | "/v1/candles/minutes/60")
                    && !request.authorization_present
            }) && paths.contains("/v1/candles/minutes/1")
                && paths.contains("/v1/candles/minutes/60"),
            "synthetic feed used both unauthenticated M1/H1 public candle paths",
        )?;
        Ok((session_id.clone(), retry_request.clone(), recovered_snapshot))
    });
    drop(service);
    let job_shutdown = runtime.block_on(jobs.shutdown());
    let server_shutdown = runtime.block_on(server.shutdown());
    drop(runtime);
    let owner_shutdown = owner.shutdown();
    let (session_id, receipt_id, before_reopen) = journey?;
    job_shutdown?;
    server_shutdown?;
    owner_shutdown?;

    let reopened_owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let reopened_runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let reopened = reopened_runtime.block_on(paper_durable_test_snapshot(
        &reopened_owner.handle(),
        session_id,
        receipt_id,
    ))?;
    test_require_eq(
        &before_reopen.view,
        &reopened.view,
        "session projection survived reopen",
    )?;
    test_require_eq(
        &before_reopen.receipt,
        &reopened.receipt,
        "receipt survived reopen",
    )?;
    test_require_eq(
        &before_reopen.events,
        &reopened.events,
        "event rows survived reopen",
    )?;
    test_require_eq(
        &before_reopen.checkpoint_digests,
        &reopened.checkpoint_digests,
        "checkpoint digest survived reopen",
    )?;
    test_require_eq(
        &before_reopen.observation_count,
        &reopened.observation_count,
        "observation rows survived reopen",
    )?;
    drop(reopened_runtime);
    reopened_owner.shutdown()?;
    Ok(())
}
