//! Paper sessions persisted through the store and the database owner: saved
//! traces and reviews, provider-absence recovery, lifecycle, feed-gap resume
//! across markets and source-market warm-up.

use super::{load_session_checkpoints, load_session_view};
use crate::storage::{Store, json_error, sql_error, u64_to_i64};
use backcraft_contracts::{
    AssetQuantity, BasisPoints, CandleInterval, CandleObservation, ContentHash, ExecutionPolicy,
    FrozenPolicyRevision, LabError, MarketId, ObservationId, PaperEventKind, PaperRecoveryCause,
    PaperSessionId, PaperVerificationStatus, PolicyProgram, PolicyRevisionRef, QuoteAmount,
    RequestId, SignalRecord, UtcTimestamp, Weight, observation_digest,
};
use backcraft_contracts::{
    BoolExpr, CompareOp, DeleteBlockerClass, DeleteResource, NumericExpr, PaperCommandOutcome,
    PaperMarketStart, PaperSessionState, PaperSessionWrite, PolicyId, PolicyIndicator,
    PolicyIndicatorKind, PolicyRevisionId, PolicyRule, PolicyTarget, PolicyWrite,
};
use backcraft_contracts::{PaperSessionEvent, PaperSessionView};
use backcraft_paper::paper::PaperMarketCheckpoint;
use backcraft_paper::paper::test_support::{
    PaperFeedTestRoot, btc_regime_filter_revision, candle_obs, candle_obs_at, constant_bars,
    contiguous_bars, dec, h1_history, mtf_checkpoint, mtf_rules_revision, mtf_start_write,
    paper_economic_snapshot, paper_start_write_for_interval, policy_value,
    rules_revision_with_indicators, simple_rules, source_ref_indicator, test_require,
    test_require_eq, ts, zero_cost_policy,
};
use backcraft_paper::paper::{PaperSourceCursor, shadow};
use rusqlite::params;
use rust_decimal::Decimal;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "real Store engine journeys verify full/partial order lifecycle, exact trace persistence and passive readback"
)]
fn engine_recorded_buy_trace_survives_store_and_passive_decision_readback()
-> Result<(), Box<dyn std::error::Error>> {
    for (cash, partial) in [("1000", false), ("100000", true)] {
        let root = PaperFeedTestRoot::new()?;
        let mut store = crate::storage::Store::open(&root.0)?;
        let started = ts("2025-01-02T00:00:00Z");
        let policy = crate::storage::test_support::create_always_long_policy_in_store(
            &mut store,
            &format!("engine-recorded-buy-{cash}"),
            started,
        )?
        .snapshot
        .reference;
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let created = store.paper_write(
            &PaperSessionWrite::Start {
                request_id: RequestId::new("engine-recorded-buy")?,
                policy_ref: policy,
                decision_interval: CandleInterval::H1,
                execution_resolution: CandleInterval::H1,
                latency_ms: 0,
                execution: ExecutionPolicy::NextBarOpen {
                    participation_cap: Weight::new(Decimal::ONE)?,
                },
                orderbook_execution: None,
                markets: vec![PaperMarketStart {
                    market: market.clone(),
                    initial_cash: QuoteAmount::new(dec(cash))?,
                    costs: zero_cost_policy(),
                    market_rules: simple_rules(),
                }],
            },
            started,
        )?;
        let id = &created.session.session_id;
        let mut bars = constant_bars("engine-recorded-buy", started, 3, CandleInterval::H1, "100");
        if partial {
            // Size against the previous 100-unit bar, then fill against ten units
            // on the next bar: the engine emits fill followed by cancellation.
            bars[1].candle.volume = AssetQuantity::new(dec("10"))?;
            let digest = observation_digest(&bars[1].candle)?;
            bars[1].id = ObservationId::from_seed(digest.as_str());
            bars[1].content_digest = digest;
        }
        let now = bars
            .last()
            .expect("three fixture bars")
            .candle
            .close_time_utc;
        reconcile_bars(
            &mut store,
            bars,
            now,
            &format!("engine-recorded-buy-{cash}"),
        )?;
        let before = store.paper_review_events(id, None, None, 100)?;
        let event = before
            .page
            .items
            .iter()
            .find(|event| !event.signals.is_empty())
            .expect("engine generated a strategy decision");
        let signal = &event.signals[0];
        assert_eq!(
            signal.actual_weight_at_decision,
            Some(Weight::new(Decimal::ZERO)?)
        );
        assert!(
            signal
                .policy_trace
                .as_ref()
                .and_then(|trace| trace.condition_trace.as_ref())
                .is_some_and(|trace| trace.iter().any(|condition| condition.evidence.is_some()))
        );
        let stored_json = serde_json::to_value(signal)?;
        assert_eq!(stored_json["actual_weight_at_decision"], "0");
        assert!(stored_json["policy_trace"]["condition_trace"][0]["evidence"].is_object());
        let review = store.paper_review_decision(&backcraft_contracts::PaperReviewSelection {
            session_id: id.clone(),
            event_sequence: event.sequence,
            as_of_sequence: before.as_of_sequence,
            signal_id: Some(signal.signal_id.clone()),
        })?;
        let explanation = review
            .recorded_decision
            .expect("passive saved-fact explanation");
        assert_eq!(
            explanation.strategy_action,
            backcraft_contracts::RecordedDecisionAction::Buy
        );
        assert_eq!(
            explanation.actual_weight_at_decision,
            Some(Weight::new(Decimal::ZERO)?)
        );
        assert_eq!(
            explanation.condition_trace_capture,
            backcraft_contracts::SavedFactCaptureStatus::Captured
        );
        assert!(!explanation.condition_trace.is_empty());
        assert!(!explanation.orders.is_empty());
        assert!(!explanation.fills.is_empty());
        if partial {
            assert!(
                explanation
                    .orders
                    .iter()
                    .any(|order| order.state == "CANCELLED")
            );
        } else {
            let (hold_event, hold_signal) = before
                .page
                .items
                .iter()
                .find_map(|event| {
                    event
                        .signals
                        .iter()
                        .find(|signal| {
                            signal.outcome == backcraft_contracts::SignalOutcome::NoAction
                        })
                        .map(|signal| (event, signal))
                })
                .expect("engine recorded the later no-rebalance decision");
            let hold = store
                .paper_review_decision(&backcraft_contracts::PaperReviewSelection {
                    session_id: id.clone(),
                    event_sequence: hold_event.sequence,
                    as_of_sequence: before.as_of_sequence,
                    signal_id: Some(hold_signal.signal_id.clone()),
                })?
                .recorded_decision
                .expect("saved no-buy explanation");
            assert_eq!(
                hold.strategy_action,
                backcraft_contracts::RecordedDecisionAction::Hold
            );
            assert_eq!(
                hold.execution_state,
                backcraft_contracts::RecordedExecutionState::NoOrder
            );
            assert!(!hold.reasons.is_empty());
        }
        let after = store.paper_review_events(id, None, Some(before.as_of_sequence), 100)?;
        assert_eq!(serde_json::to_value(after)?, serde_json::to_value(before)?);
        store.close()?;
    }
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one real Store journey checks deferred capture, dedup, cursor stability and later readiness"
)]
fn saved_preparation_deduplicates_without_advancing_evaluator_and_then_becomes_ready()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    // The first decision bar closes at 13:00, an H1 boundary whose source bar
    // has not arrived; the H1 EMA is warmed from the two bars before the start.
    let started = ts("2025-01-05T12:55:30Z");
    let definition = rules_revision_with_indicators(
        "preparation-policy",
        "preparation-revision",
        "preparation",
        vec![PolicyIndicator {
            id: "h1_ema".into(),
            indicator: PolicyIndicatorKind::Ema {
                window: 2,
                series: backcraft_contracts::PolicySeries::Close,
            },
            source_interval: Some(CandleInterval::H1),
            source_market: None,
        }],
    )
    .definition;
    let revision = store.write_policy(
        &PolicyWrite::Create {
            request_id: RequestId::new("preparation-policy-create")?,
            definition,
        },
        started,
    )?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let created = store.paper_write(
        &PaperSessionWrite::Start {
            request_id: RequestId::new("preparation-session-start")?,
            policy_ref: revision.snapshot.reference,
            decision_interval: CandleInterval::M5,
            execution_resolution: CandleInterval::M5,
            latency_ms: 0,
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
            orderbook_execution: None,
            markets: vec![PaperMarketStart {
                market: market.clone(),
                initial_cash: QuoteAmount::new(dec("100000"))?,
                costs: zero_cost_policy(),
                market_rules: simple_rules(),
            }],
        },
        started,
    )?;
    let id = &created.session.session_id;
    let prestart_sources = constant_bars(
        "preparation-source",
        ts("2025-01-05T10:00:00Z"),
        2,
        CandleInterval::H1,
        "100",
    );
    reconcile_bars(&mut store, prestart_sources, started, "preparation-warmup")?;
    let warmed = store.paper_get_session(id, started)?.session;
    let before = store.paper_checkpoint_digests_for_test(id)?;
    let bar = candle_obs(
        "preparation",
        "KRW-BTC",
        CandleInterval::M5,
        "2025-01-05T12:55:00Z",
        "100",
        "100",
    );
    let now = ts("2025-01-05T13:01:00Z");
    reconcile_bars(&mut store, vec![bar.clone()], now, "preparation-decision")?;
    let waiting = store.paper_get_session(id, now)?.session;
    assert_eq!(waiting.last_evaluated_at, warmed.last_evaluated_at);
    assert!(waiting.markets[0].last_finalized_candle_at.is_none());
    assert_eq!(
        waiting.markets[0].quantity,
        created.session.markets[0].quantity
    );
    assert_eq!(store.paper_checkpoint_digests_for_test(id)?, before);
    let pinned = store.paper_review_events(id, None, None, 100)?;
    assert_eq!(pinned.page.items.len(), 1);
    assert_eq!(pinned.page.items[0].kind, PaperEventKind::DecisionDeferred);
    assert!(pinned.page.items[0].signals.is_empty());
    assert!(pinned.page.items[0].orders.is_empty());
    assert_eq!(
        pinned.page.items[0]
            .preparation
            .as_ref()
            .map(|fact| fact.status),
        Some(backcraft_contracts::DecisionPreparationStatus::AwaitingPolicySources)
    );
    store.reconcile_running_paper_sessions(&[], now)?;
    let repeated = store.paper_get_session(id, now)?.session;
    assert_eq!(repeated.sequence, waiting.sequence);
    assert_eq!(store.paper_checkpoint_digests_for_test(id)?, before);
    let sources = constant_bars(
        "preparation-source-late",
        ts("2025-01-05T12:00:00Z"),
        1,
        CandleInterval::H1,
        "100",
    );
    reconcile_bars(&mut store, sources, now, "preparation-source")?;
    let ready = store.paper_get_session(id, now)?.session;
    assert_eq!(
        ready.markets[0].last_finalized_candle_at,
        Some(bar.candle.close_time_utc)
    );
    assert!(ready.sequence > waiting.sequence);
    let prefix = store.paper_review_events(id, None, Some(pinned.as_of_sequence), 100)?;
    assert_eq!(serde_json::to_value(prefix)?, serde_json::to_value(pinned)?);
    store.close()?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one isolated fixture verifies immutable reads across append and cursor failures"
)]
fn paper_review_pins_pages_without_changing_saved_facts() -> Result<(), Box<dyn std::error::Error>>
{
    use backcraft_contracts::{PaperSessionQuery, PaperSessionReviewPage};

    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let now = ts("2025-01-02T00:00:00Z");
    let first_policy = crate::storage::test_support::create_always_long_policy_in_store(
        &mut store,
        "review-pin-policy-0",
        now,
    )?
    .snapshot
    .reference;
    let second_policy = store
        .write_policy(
            &backcraft_contracts::PolicyWrite::Create {
                request_id: RequestId::new("review-pin-policy-1")?,
                definition: backcraft_engine::engine::test_support::donchian_rules_policy(
                    5,
                    3,
                    "review-pin-policy-1",
                )
                .definition,
            },
            now,
        )?
        .snapshot
        .reference;
    let policies = [first_policy, second_policy];
    assert_ne!(policies[0], policies[1]);
    for (index, policy) in policies.iter().enumerate() {
        let write = PaperSessionWrite::Start {
            request_id: RequestId::new(format!("review-fixture-{index}"))?,
            policy_ref: policy.clone(),
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
            orderbook_execution: None,
            markets: vec![PaperMarketStart {
                market: MarketId::parse_upbit("KRW-ADA")?,
                initial_cash: QuoteAmount::new(dec("100000"))?,
                costs: zero_cost_policy(),
                market_rules: simple_rules(),
            }],
        };
        let created = store.paper_write(&write, now)?;
        let session_id = &created.session.session_id;
        let market = MarketId::parse_upbit("KRW-ADA")?;
        // Hours before 0 are pre-start history a warm-up policy decides from.
        let bars = (-99..3)
            .map(|hour| {
                let (open, close) = if hour < 0 {
                    ("100", "100")
                } else {
                    ("100", "110")
                };
                candle_obs_at(
                    "review",
                    "KRW-ADA",
                    CandleInterval::H1,
                    UtcTimestamp(now.0 + chrono::Duration::hours(hour)),
                    open,
                    close,
                )
            })
            .collect::<Vec<_>>();
        let later = bars.last().expect("bars").candle.close_time_utc;
        reconcile_bars(&mut store, bars, later, &format!("review-{index}"))?;
        let before = paper_store_test_snapshot(&store, session_id, later)?;
        let first = store.paper_review_events(session_id, None, None, 1)?;
        let repeated = store.paper_review_events(session_id, None, None, 1)?;
        for event_sequence in 1..=3 {
            let selection = backcraft_contracts::PaperReviewSelection {
                session_id: session_id.clone(),
                event_sequence,
                as_of_sequence: 3,
                signal_id: None,
            };
            let review = store.paper_review_decision(&selection)?;
            assert_eq!(review.event.sequence, event_sequence);
            assert_eq!(review.policy.reference, *policy);
            assert_eq!(review.configuration.policy_ref, *policy);
            assert_eq!(review.data_quality.realtime_tradable, None);
            assert!(
                review
                    .source_observations
                    .iter()
                    .all(|source| source.provider_first_seen_at_utc.is_none())
            );
            assert_eq!(
                serde_json::to_value(&review)?,
                serde_json::to_value(store.paper_review_decision(&selection)?)?
            );
            // Missing retained inputs may only produce insufficient evidence;
            // the read path never creates observations or advances the engine.
            let _ = store.paper_rule_audit_input(&review)?;
            let _ = store.paper_indicator_audit_input(&review, 32)?;
        }
        assert!(
            store
                .paper_review_decision(&backcraft_contracts::PaperReviewSelection {
                    session_id: session_id.clone(),
                    event_sequence: 4,
                    as_of_sequence: 3,
                    signal_id: None,
                })
                .is_err()
        );
        assert_eq!(
            serde_json::to_value(&first)?,
            serde_json::to_value(repeated)?
        );
        let after = paper_store_test_snapshot(&store, session_id, later)?;
        assert_eq!(
            serde_json::to_value(before.view)?,
            serde_json::to_value(after.view)?
        );
        assert_eq!(
            serde_json::to_value(before.events)?,
            serde_json::to_value(after.events)?
        );
        assert_eq!(before.checkpoint_digests, after.checkpoint_digests);
        assert_eq!(first.configuration.policy_ref, *policy);
        assert_eq!(first.mode, backcraft_contracts::PaperSessionMode::Simulated);
        assert_eq!(first.configuration.markets[0].market, market);
        assert_eq!(first.page.total_count, 3);
        assert_eq!(first.as_of_sequence, 3);
        let value = serde_json::to_value(&first)?;
        let decoded: PaperSessionReviewPage = serde_json::from_value(value.clone())?;
        assert_eq!(serde_json::to_value(decoded)?, value);
        store.paper_write(
            &PaperSessionWrite::Pause {
                request_id: RequestId::new(format!("review-append-{index}"))?,
                session_id: session_id.clone(),
                expected_sequence: 3,
            },
            later,
        )?;
        let mut items = first.page.items;
        let mut cursor = first.page.next_cursor;
        while let Some(next) = cursor {
            let page = store.paper_review_events(session_id, Some(next.sequence), Some(3), 1)?;
            assert_eq!(page.page.total_count, 3);
            cursor = page.page.next_cursor;
            items.extend(page.page.items);
        }
        assert_eq!(
            items.iter().map(|e| e.sequence).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        let original = store.paper_list_events(session_id, None, 100)?;
        assert_eq!(
            serde_json::to_value(&items)?,
            serde_json::to_value(&original.items[..3])?
        );
        assert_eq!(original.total_count, 4);
        for limit in [0, 101] {
            assert!(
                store
                    .paper_review_events(session_id, None, None, limit)
                    .is_err()
            );
        }
        assert!(
            store
                .paper_review_events(session_id, Some(1), None, 1)
                .is_err()
        );
        assert!(
            store
                .paper_review_events(session_id, None, Some(5), 1)
                .is_err()
        );
        assert!(
            store
                .paper_review_events(session_id, Some(4), Some(3), 1)
                .is_err()
        );
        assert!(
            store
                .paper_review_events(session_id, Some(u64::MAX), Some(3), 1)
                .is_err()
        );
        let end = store.paper_review_events(session_id, Some(3), Some(3), 1)?;
        assert!(end.page.items.is_empty());
        assert!(end.page.next_cursor.is_none());
        let empty = store.paper_review_events(session_id, None, Some(0), 1)?;
        assert_eq!(empty.page.total_count, 0);
        assert!(empty.page.items.is_empty());
    }
    let query = serde_json::json!({"action":"events", "session_id":"fixture-session", "limit":1});
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<PaperSessionQuery>(query.clone())?)?,
        query
    );
    assert!(
        serde_json::from_value::<PaperSessionQuery>(serde_json::json!({
            "action":"review_events", "session_id":"fixture-session", "limit":1,"typo":true
        }))
        .is_err()
    );
    assert!(
        store
            .paper_review_events(&PaperSessionId::new("unknown-review")?, None, None, 1)
            .is_err()
    );
    // Corrupt only the isolated fixture's duplicate SQL header. A stale JSON
    // view must not silently redefine the latest review cutoff.
    let id = store.paper_list_sessions(None, 1, now)?.items[0]
        .session_id
        .clone();
    let fixture_connection = rusqlite::Connection::open(root.0.join("lab.sqlite"))?;
    fixture_connection.execute(
        "UPDATE paper_sessions SET sequence=sequence+1 WHERE session_id=?1",
        [id.as_str()],
    )?;
    assert!(matches!(
        store.paper_review_events(&id, None, None, 1),
        Err(LabError::DataCorrupt(_))
    ));
    drop(fixture_connection);
    store.close()?;
    Ok(())
}

#[test]
fn passive_review_envelope_preserves_fractional_money_and_additive_trace()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let now = ts("2025-01-02T00:00:00Z");
    let policy = crate::storage::test_support::create_always_long_policy_in_store(
        &mut store,
        "fractional-review-policy",
        now,
    )?
    .snapshot
    .reference;
    let created = store.paper_write(
        &PaperSessionWrite::Start {
            request_id: RequestId::new("fractional-review")?,
            policy_ref: policy,
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
            orderbook_execution: None,
            markets: vec![PaperMarketStart {
                market: MarketId::parse_upbit("KRW-ADA")?,
                initial_cash: QuoteAmount::new(dec("100000.123456789"))?,
                costs: zero_cost_policy(),
                market_rules: simple_rules(),
            }],
        },
        now,
    )?;
    let page = store.paper_review_events(&created.session.session_id, None, Some(0), 1)?;
    let value = serde_json::to_value(&page)?;
    assert_eq!(
        value["configuration"]["markets"][0]["initial_cash"],
        "100000.123456789"
    );
    let decoded: backcraft_contracts::PaperSessionReviewPage =
        serde_json::from_value(value.clone())?;
    assert_eq!(serde_json::to_value(decoded)?, value);
    let legacy: backcraft_contracts::PolicyTrace = serde_json::from_value(serde_json::json!({
        "matched_rule_id":null,"state_before":[],"state_after":[]
    }))?;
    assert!(legacy.condition_trace.is_none());
    assert!(legacy.source_provenance.is_none());
    let encoded = serde_json::to_value(legacy)?;
    assert!(encoded.get("condition_trace").is_none());
    assert!(encoded.get("source_provenance").is_none());
    store.close()?;
    Ok(())
}

fn provider_absence_page(
    store: &mut crate::storage::Store,
    fetched_at: UtcTimestamp,
) -> Result<(backcraft_contracts::RawObjectRef, Vec<CandleObservation>), LabError> {
    provider_page_at_opens(
        store,
        &[ts("2025-01-02T10:00:00Z"), ts("2025-01-02T11:00:00Z")],
        fetched_at,
    )
}

fn provider_page_at_opens(
    store: &mut crate::storage::Store,
    opens: &[UtcTimestamp],
    fetched_at: UtcTimestamp,
) -> Result<(backcraft_contracts::RawObjectRef, Vec<CandleObservation>), LabError> {
    let body = serde_json::to_vec(&opens.iter().rev().map(|open| {
        serde_json::json!({
            "market": "KRW-BTC", "candle_date_time_utc": open.0.format("%Y-%m-%dT%H:%M:%S").to_string(),
            "opening_price": 100, "high_price": 101, "low_price": 99,
            "trade_price": 100, "candle_acc_trade_volume": 1,
            "candle_acc_trade_price": 100,
        })
    }).collect::<Vec<_>>())?;
    let published = store.publish_raw(crate::storage::RawObjectInput {
        source_url: "https://api.upbit.com/v1/candles/minutes/5?market=KRW-BTC&count=200".into(),
        fetched_at,
        persisted_at: fetched_at,
        http_status: 200,
        remaining_req: None,
        origin: backcraft_contracts::MarketDataOrigin::ExchangeObserved,
        body,
    })?;
    store.catalog_raw(&published.object)?;
    let candles = backcraft_market::upbit_candles::decode_candles(
        &published.body,
        &MarketId::parse_upbit("KRW-BTC")?,
        CandleInterval::M5,
        fetched_at,
    )?;
    let rows = candles
        .into_iter()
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
    Ok((published.object, rows))
}

#[test]
fn confirmed_provider_absence_restores_same_session_without_rewriting_its_history()
-> Result<(), Box<dyn std::error::Error>> {
    for initially_halted in [false, true] {
        assert_provider_absence_restores_same_session(initially_halted, None)?;
    }
    Ok(())
}

#[test]
fn missing_or_corrupt_provider_absence_raw_cannot_reclassify_paper_history()
-> Result<(), Box<dyn std::error::Error>> {
    for damage in ["missing", "corrupt"] {
        assert_provider_absence_restores_same_session(false, Some(damage))?;
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "one isolated same-session fixture proves proof integrity, non-trading catch-up, restart and future normal decisions while preserving frozen history"
)]
fn assert_provider_absence_restores_same_session(
    initially_halted: bool,
    raw_damage: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let started_at = ts("2025-01-02T10:00:00Z");
    let policy = crate::storage::test_support::create_always_long_policy_in_store(
        &mut store,
        "provider-gap-policy",
        started_at,
    )?
    .snapshot
    .reference;
    let write = paper_start_write_for_interval(
        "provider-gap-start",
        policy.clone(),
        CandleInterval::M5,
        "KRW-BTC",
    )?;
    let created = store.paper_write(&write, started_at)?;
    let session_id = created.session.session_id;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let first_at = ts("2025-01-02T11:05:01Z");
    let (first_raw, first_rows) = provider_absence_page(&mut store, first_at)?;
    assert_eq!(first_rows[0].candle.open_time_utc, started_at);
    store.reconcile_running_paper_sessions(
        &[(first_raw.clone(), first_rows[..1].to_vec())],
        first_at,
    )?;
    if initially_halted {
        store.reconcile_running_paper_sessions(
            &[(first_raw.clone(), first_rows[1..].to_vec())],
            first_at,
        )?;
        let halted = store.paper_get_session(&session_id, first_at)?.session;
        assert_eq!(halted.recovery_cause, Some(PaperRecoveryCause::FeedGap));
    }
    let before = paper_store_test_snapshot(&store, &session_id, first_at)?;
    assert!(
        store
            .observe_provider_absence_snapshot(
                &first_raw,
                &market,
                CandleInterval::M5,
                &first_rows,
                first_at,
            )?
            .confirmed_spans
            .is_empty()
    );
    let second_at = ts("2025-01-02T11:05:02Z");
    let (second_raw, second_rows) = provider_absence_page(&mut store, second_at)?;
    let outcome = store.observe_provider_absence_snapshot(
        &second_raw,
        &market,
        CandleInterval::M5,
        &second_rows,
        second_at,
    )?;
    let spans = outcome.confirmed_spans;
    assert_eq!(spans.len(), 1);
    if let Some(damage) = raw_damage {
        let body_path = root.0.join(&second_raw.relative_path).join("body.json.gz");
        if damage == "missing" {
            std::fs::remove_file(body_path)?;
        } else {
            std::fs::write(body_path, b"damaged immutable evidence")?;
        }
        assert!(
            store
                .reconcile_running_paper_sessions(&[], second_at)
                .is_err()
        );
        let after = paper_store_test_snapshot(&store, &session_id, second_at)?;
        assert_eq!(after.view.sequence, before.view.sequence);
        assert_eq!(after.view.recovery_cause, before.view.recovery_cause);
        assert_eq!(after.checkpoint_digests, before.checkpoint_digests);
        assert_eq!(
            serde_json::to_value(after.events)?,
            serde_json::to_value(before.events)?
        );
        return Ok(());
    }
    store.reconcile_running_paper_sessions(&[(second_raw, second_rows)], second_at)?;
    let after = paper_store_test_snapshot(&store, &session_id, second_at)?;
    assert_eq!(after.view.state, PaperSessionState::Running);
    assert_eq!(after.view.recovery_cause, None);
    assert_eq!(after.view.recovery_detail, None);
    assert_eq!(after.view.policy_ref, policy);
    assert_eq!(after.view.session_id, session_id);
    assert_ne!(after.checkpoint_digests, before.checkpoint_digests);
    assert!(after.view.sequence > before.view.sequence);
    for (old, saved) in before.events.iter().zip(&after.events) {
        assert_eq!(serde_json::to_value(old)?, serde_json::to_value(saved)?);
    }
    let recovered = &after.events[before.events.len()..];
    assert!(recovered.iter().all(|event| event.signals.is_empty()
        && event.orders.is_empty()
        && event.fills.is_empty()));
    assert!(recovered.iter().all(|event| {
        event
            .provider_recovery
            .as_ref()
            .is_some_and(|meta| meta.proof_ids.contains(&spans[0].proof_id))
    }));
    assert_eq!(
        recovered
            .last()
            .and_then(|event| event.provider_recovery.as_ref())
            .map(|meta| meta.phase),
        Some(backcraft_contracts::PaperProviderRecoveryPhase::Completed)
    );
    assert_eq!(
        after.view.markets[0].last_finalized_candle_at,
        Some(ts("2025-01-02T11:05:00Z"))
    );
    assert_eq!(
        after.view.markets[0].signal_count,
        before.view.markets[0].signal_count
    );
    assert_eq!(
        after.view.markets[0].fill_count,
        before.view.markets[0].fill_count
    );
    assert_eq!(
        after.view.markets[0].verification.status,
        PaperVerificationStatus::Pass
    );
    drop(store);
    let mut reopened = crate::storage::Store::open(&root.0)?;
    reopened.reconcile_running_paper_sessions(&[], second_at)?;
    let readback = reopened.paper_get_session(&session_id, second_at)?.session;
    assert_eq!(
        readback.sequence, after.view.sequence,
        "restart must not re-feed recovered inputs"
    );
    assert_eq!(readback.state, PaperSessionState::Running);
    for open in ["2025-01-02T11:05:00Z", "2025-01-02T11:10:00Z"] {
        let open = ts(open);
        let fetched =
            UtcTimestamp(open.0 + CandleInterval::M5.duration() + chrono::Duration::seconds(1));
        let page = provider_page_at_opens(&mut reopened, &[open], fetched)?;
        reopened.reconcile_running_paper_sessions(&[page], fetched)?;
    }
    let live = paper_store_test_snapshot(&reopened, &session_id, ts("2025-01-02T11:15:01Z"))?;
    assert_eq!(live.view.state, PaperSessionState::Running);
    assert_eq!(live.view.policy_ref, policy);
    assert!(
        live.view.markets[0].signal_count > after.view.markets[0].signal_count,
        "future actual candles must produce normal decisions"
    );
    assert!(
        live.events
            .iter()
            .skip(after.events.len())
            .any(|event| !event.signals.is_empty() && event.provider_recovery.is_none())
    );
    assert_eq!(
        live.view.markets[0].verification.status,
        PaperVerificationStatus::Pass
    );

    Ok(())
}

fn synthetic_store_batch(
    store: &crate::storage::Store,
    mut bars: Vec<CandleObservation>,
    recorded_at: UtcTimestamp,
    label: &str,
) -> Result<(backcraft_contracts::RawObjectRef, Vec<CandleObservation>), LabError> {
    let published = store.publish_raw(crate::storage::RawObjectInput {
        source_url: "http://127.0.0.1/synthetic-paper-test".into(),
        fetched_at: recorded_at,
        persisted_at: recorded_at,
        http_status: 200,
        remaining_req: Some("synthetic fixture".into()),
        origin: backcraft_contracts::MarketDataOrigin::SyntheticTestOnly,
        body: format!("PAPER_SESSION_TEST_ONLY {label}").into_bytes(),
    })?;
    for bar in &mut bars {
        bar.raw_object_ids = vec![published.object.id.clone()];
    }
    Ok((published.object, bars))
}

/// Feed bars the way the shipped poller does: one owner batch, then reconcile
/// passes until the bounded per-pass catch-up has drained.
fn reconcile_bars(
    store: &mut crate::storage::Store,
    bars: Vec<CandleObservation>,
    now: UtcTimestamp,
    label: &str,
) -> Result<(), LabError> {
    let mut batches = vec![synthetic_store_batch(store, bars, now, label)?];
    for _ in 0..64 {
        if store.reconcile_running_paper_sessions(&batches, now)? == 0 {
            return Ok(());
        }
        batches.clear();
    }
    Err(LabError::Internal("paper reconcile did not drain".into()))
}

fn multi_market_start_write(
    request_id: &str,
    policy_ref: PolicyRevisionRef,
) -> Result<PaperSessionWrite, LabError> {
    let mut costs = zero_cost_policy();
    costs.buy_fee_bps = BasisPoints::new(Decimal::from(10))?;
    costs.sell_fee_bps = BasisPoints::new(Decimal::from(10))?;
    costs.maker_fee_bps = BasisPoints::new(Decimal::from(5))?;
    let markets = ["KRW-BTC", "KRW-XRP"]
        .into_iter()
        .map(|market| {
            Ok(PaperMarketStart {
                market: MarketId::parse_upbit(market)?,
                initial_cash: QuoteAmount::new(dec("1000000"))?,
                costs: costs.clone(),
                market_rules: simple_rules(),
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    Ok(PaperSessionWrite::Start {
        request_id: RequestId::new(request_id)?,
        policy_ref,
        decision_interval: CandleInterval::M1,
        execution_resolution: CandleInterval::M1,
        latency_ms: 0,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        orderbook_execution: None,
        markets,
    })
}

fn multi_market_h1_history(
    market: &str,
    prefix: &str,
    first_open: UtcTimestamp,
    base_price: i64,
) -> Vec<CandleObservation> {
    (0..4_i64)
        .map(|index| {
            let open_at = UtcTimestamp(first_open.0 + chrono::Duration::hours(index));
            let price = (base_price + index * 100).to_string();
            candle_obs_at(
                &format!("{prefix}-{index}"),
                market,
                CandleInterval::H1,
                open_at,
                &price,
                &price,
            )
        })
        .collect()
}

fn multi_market_m1(
    label: &str,
    market: &str,
    open_at: UtcTimestamp,
    open_price: i64,
) -> CandleObservation {
    let open = open_price.to_string();
    let close = (open_price + 100).to_string();
    candle_obs_at(label, market, CandleInterval::M1, open_at, &open, &close)
}

struct MultiMarketRecoveryFetch {
    requirements: Vec<crate::storage::PaperPollRequirement>,
    batches: Vec<(backcraft_contracts::RawObjectRef, Vec<CandleObservation>)>,
}

fn multi_market_feed_gap_batches(
    store: &mut crate::storage::Store,
    session_id: &PaperSessionId,
    expected_sequence: u64,
    now: UtcTimestamp,
    leave_xrp_gap: bool,
    label: &str,
) -> Result<MultiMarketRecoveryFetch, LabError> {
    let requirements = store
        .paper_recovery_poll_requirements(session_id, expected_sequence)?
        .ok_or_else(|| LabError::Internal("feed-gap recovery requirements missing".into()))?;
    let started_at = ts("2024-01-01T04:00:00Z");
    let first_h1_open = UtcTimestamp(started_at.0 - chrono::Duration::hours(4));
    let m1_first_missing = UtcTimestamp(started_at.0 + chrono::Duration::minutes(3));
    let m1_after_gap = UtcTimestamp(started_at.0 + chrono::Duration::minutes(4));
    let m1_latest = UtcTimestamp(started_at.0 + chrono::Duration::minutes(5));
    let mut batches = Vec::with_capacity(requirements.len());
    for requirement in &requirements {
        let market = requirement.market.code();
        let bars = match (market.as_str(), requirement.interval) {
            ("KRW-BTC", CandleInterval::M1) => vec![
                multi_market_m1("btc-recovery-1", market.as_str(), m1_first_missing, 100_300),
                multi_market_m1("btc-recovery-2", market.as_str(), m1_after_gap, 100_400),
                multi_market_m1("btc-recovery-3", market.as_str(), m1_latest, 100_500),
            ],
            ("KRW-XRP", CandleInterval::M1) if leave_xrp_gap => vec![
                multi_market_m1("xrp-recovery-2", market.as_str(), m1_after_gap, 200_400),
                multi_market_m1("xrp-recovery-3", market.as_str(), m1_latest, 200_500),
            ],
            ("KRW-XRP", CandleInterval::M1) => vec![
                multi_market_m1("xrp-recovery-1", market.as_str(), m1_first_missing, 200_300),
                multi_market_m1("xrp-recovery-2", market.as_str(), m1_after_gap, 200_400),
                multi_market_m1("xrp-recovery-3", market.as_str(), m1_latest, 200_500),
            ],
            ("KRW-BTC", CandleInterval::H1) => {
                multi_market_h1_history(market.as_str(), "btc-recovery-h1", first_h1_open, 100_000)
            }
            ("KRW-XRP", CandleInterval::H1) => {
                multi_market_h1_history(market.as_str(), "xrp-recovery-h1", first_h1_open, 200_000)
            }
            _ => {
                return Err(LabError::Internal(format!(
                    "unexpected multi-market paper recovery requirement: {market} {:?}",
                    requirement.interval
                )));
            }
        };
        let batch_label = format!(
            "{label}-{}-{:?}",
            requirement.market.code(),
            requirement.interval
        );
        batches.push(synthetic_store_batch(store, bars, now, &batch_label)?);
    }
    Ok(MultiMarketRecoveryFetch {
        requirements,
        batches,
    })
}

struct PaperStoreTestSnapshot {
    view: backcraft_contracts::PaperSessionView,
    events: Vec<backcraft_contracts::PaperSessionEvent>,
    checkpoint_digests: Vec<ContentHash>,
}

fn paper_store_test_snapshot(
    store: &crate::storage::Store,
    session_id: &PaperSessionId,
    now: UtcTimestamp,
) -> Result<PaperStoreTestSnapshot, LabError> {
    let view = store.paper_get_session(session_id, now)?.session;
    let events = store.paper_list_events(session_id, None, 100)?.items;
    let checkpoint_digests = store.paper_checkpoint_digests_for_test(session_id)?;
    Ok(PaperStoreTestSnapshot {
        view,
        events,
        checkpoint_digests,
    })
}

fn mtf_buy_rules_revision() -> FrozenPolicyRevision {
    let mut revision = mtf_rules_revision();
    let PolicyProgram::Rules { program } = &mut revision.definition.program;
    program.indicators.push(PolicyIndicator {
        id: "m1_close".into(),
        indicator: PolicyIndicatorKind::Close,
        source_interval: Some(CandleInterval::M1),
        source_market: None,
    });
    program.rules[0].target = PolicyTarget::Weight {
        value: NumericExpr::Constant { value: 1.0 },
    };
    program.rules.insert(
        0,
        PolicyRule {
            id: "m1_partial_sell_after_h1_gate".into(),
            condition: BoolExpr::Compare {
                comparison: CompareOp::Gt,
                left: NumericExpr::Indicator {
                    id: "m1_close".into(),
                },
                right: NumericExpr::Sub {
                    left: Box::new(NumericExpr::Indicator {
                        id: "h1_fast".into(),
                    }),
                    right: Box::new(NumericExpr::Constant { value: 100.0 }),
                },
            },
            target: PolicyTarget::Weight {
                value: NumericExpr::Constant { value: 0.5 },
            },
        },
    );
    revision.reference.policy_id = PolicyId::new("policy-paper-mtf-buy").expect("policy id");
    revision.reference.revision_id =
        PolicyRevisionId::new("policy-paper-mtf-buy-r1").expect("revision id");
    revision.reference.definition_digest =
        ContentHash::of_value(&revision.definition).expect("definition digest");
    revision
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one DatabaseOwner path proves prestart H1 source bootstrap from the first published M1/H1 batch"
)]
fn first_owner_batch_uses_prestart_h1_source_for_first_m1_rules_decision()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "backcraft-paper-mtf-owner-bootstrap-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir(&root)?;
    let owner = crate::storage::owner::DatabaseOwner::open(root.clone())?;
    let database = owner.handle();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let started_at = ts("2025-01-02T10:00:30Z");
        let source_boundary = ts("2025-01-02T10:00:00Z");
        let definition = mtf_rules_revision().definition;
        let policy_request = PolicyWrite::Create {
            request_id: RequestId::new("paper-mtf-owner-policy")?,
            definition,
        };
        let policy_ref = database
            .call("paper_test_create_mtf_policy", move |store| {
                let revision = store.write_policy(&policy_request, started_at)?;
                let options = store.paper_start_options()?;
                let option = options
                    .policy_options
                    .iter()
                    .find(|option| option.reference == revision.snapshot.reference)
                    .ok_or_else(|| LabError::DataCorrupt("MTF paper option disappeared".into()))?;
                if !option.supported {
                    return Err(LabError::InvalidConfig(
                        "test RulesProgram is not supported for M1/H1 paper".into(),
                    ));
                }
                Ok(revision.snapshot.reference)
            })
            .await?;
        let started = database
            .call("paper_test_start_mtf_session", move |store| {
                store.paper_write(
                    &mtf_start_write("paper-mtf-owner-start", policy_ref)?,
                    started_at,
                )
            })
            .await?;
        assert_eq!(started.session.state, PaperSessionState::Running);
        assert_eq!(started.session.event_count, 0);
        assert_eq!(started.session.markets[0].signal_count, 0);

        let mut first_batch = h1_history(
            "owner-prestart-h1",
            ts("2025-01-02T07:00:00Z"),
            &["80", "82", "84"],
        );
        first_batch.extend([
            candle_obs_at(
                "owner-poststart-m1-1",
                "KRW-BTC",
                CandleInterval::M1,
                source_boundary,
                "100",
                "100",
            ),
            candle_obs_at(
                "owner-poststart-m1-2",
                "KRW-BTC",
                CandleInterval::M1,
                UtcTimestamp(source_boundary.0 + chrono::Duration::minutes(1)),
                "100",
                "100",
            ),
        ]);
        let reconciled_at = ts("2025-01-02T10:02:00Z");
        let session_id = started.session.session_id.clone();
        database
            .call("paper_test_publish_first_mtf_batch", move |store| {
                let batch = synthetic_store_batch(store, first_batch, reconciled_at, "M1 and H1")?;
                store.reconcile_running_paper_sessions(&[batch], reconciled_at)
            })
            .await?;
        let (view, events) = database
            .call("paper_test_read_first_mtf_result", move |store| {
                Ok((
                    store.paper_get_session(&session_id, reconciled_at)?.session,
                    store.paper_list_events(&session_id, None, 100)?,
                ))
            })
            .await?;
        assert_eq!(view.state, PaperSessionState::Running);
        assert_eq!(view.markets[0].signal_count, 1);
        assert_eq!(view.markets[0].fill_count, 0);
        assert!(events.items.iter().all(|event| {
            event.fills.is_empty()
                && event.orders.is_empty()
                && event
                    .signals
                    .iter()
                    .all(|signal| signal.signal_time > started_at)
        }));
        assert!(
            events
                .items
                .iter()
                .flat_map(|event| &event.signals)
                .any(|signal| {
                    signal.signal_time == ts("2025-01-02T10:01:00Z")
                        && signal.policy_trace.as_ref().is_some_and(|trace| {
                            trace.matched_rule_id.as_deref() == Some("h1_gate")
                        })
                        && signal
                            .indicators
                            .policy_values
                            .iter()
                            .any(|value| value.id == "h1_fast" && (value.value - 83.0).abs() < 1e-9)
                })
        );
        Ok::<(), LabError>(())
    });
    drop(runtime);
    let closed = owner.shutdown();
    std::fs::remove_dir_all(&root)?;
    result?;
    closed?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one storage-owner fixture follows stale start through fresh poll and first S1 decision"
)]
fn first_fresh_database_owner_batch_bootstraps_s1_before_post_start_evaluation()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "backcraft-paper-fresh-bootstrap-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir(&root)?;
    let owner = crate::storage::owner::DatabaseOwner::open(root.clone())?;
    let database = owner.handle();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let started_at = ts("2025-01-02T12:35:30Z");
        let boundary = backcraft_engine::scheduling::latest_completed_boundary(
            started_at,
            CandleInterval::M1,
        )?;
        let stale_end = UtcTimestamp(boundary.0 - chrono::Duration::minutes(35));
        let stale = constant_bars(
            "stale-owner",
            UtcTimestamp(stale_end.0 - chrono::Duration::minutes(99)),
            99,
            CandleInterval::M1,
            "100",
        );
        database
            .call("paper_test_insert_stale_owner_batch", move |store| {
                let stale_batch = synthetic_store_batch(store, stale, boundary, "stale bars")?;
                store.reconcile_running_paper_sessions(&[stale_batch], boundary)
            })
            .await?;

        let session = database
            .call("paper_test_start_stale_s1", move |store| {
                let created = store.write_policy(
                    &backcraft_contracts::PolicyWrite::Create {
                        request_id: RequestId::new("fresh-poll-s1-policy")?,
                        definition: backcraft_engine::engine::test_support::ema_vol_rules_policy(
                            100,
                            20,
                            "fresh-poll-s1",
                        )
                        .definition,
                    },
                    started_at,
                )?;
                let options = store.paper_start_options()?;
                let s1 = options
                    .policy_options
                    .iter()
                    .find(|option| {
                        option.reference == created.snapshot.reference && option.supported
                    })
                    .ok_or_else(|| LabError::InvalidConfig("S1 test policy unavailable".into()))?;
                if s1.decision_warmup_bars != 100 {
                    return Err(LabError::Internal(format!(
                        "fixture expects S1 100-bar warmup, got {}",
                        s1.decision_warmup_bars
                    )));
                }
                store.paper_write(
                    &PaperSessionWrite::Start {
                        request_id: RequestId::new("fresh-poll-s1-start")?,
                        policy_ref: s1.reference.clone(),
                        decision_interval: CandleInterval::M1,
                        execution_resolution: CandleInterval::M1,
                        latency_ms: 0,
                        execution: ExecutionPolicy::NextBarOpen {
                            participation_cap: Weight::new(Decimal::ONE)?,
                        },
                        orderbook_execution: None,
                        markets: vec![PaperMarketStart {
                            market: MarketId::parse_upbit("KRW-BTC")?,
                            initial_cash: QuoteAmount::new(dec("1000000"))?,
                            costs: zero_cost_policy(),
                            market_rules: simple_rules(),
                        }],
                    },
                    started_at,
                )
            })
            .await?;
        assert_eq!(session.session.markets[0].signal_count, 0);
        assert_eq!(session.session.markets[0].fill_count, 0);
        assert_eq!(session.session.markets[0].last_finalized_candle_at, None);

        let mut owner_batch = constant_bars(
            "fresh-owner",
            UtcTimestamp(boundary.0 - chrono::Duration::minutes(99)),
            99,
            CandleInterval::M1,
            "100",
        );
        owner_batch.extend([
            candle_obs_at(
                "post-start-1",
                "KRW-BTC",
                CandleInterval::M1,
                boundary,
                "100",
                "101",
            ),
            candle_obs_at(
                "post-start-2",
                "KRW-BTC",
                CandleInterval::M1,
                UtcTimestamp(boundary.0 + chrono::Duration::minutes(1)),
                "101",
                "102",
            ),
            candle_obs_at(
                "post-start-3",
                "KRW-BTC",
                CandleInterval::M1,
                UtcTimestamp(boundary.0 + chrono::Duration::minutes(2)),
                "102",
                "103",
            ),
        ]);
        let reconcile_at = owner_batch
            .last()
            .expect("post-start bars")
            .candle
            .close_time_utc;
        let session_id = session.session.session_id.clone();
        database
            .call("paper_test_reconcile_fresh_owner_batch", move |store| {
                let batch = synthetic_store_batch(store, owner_batch, reconcile_at, "fresh poll")?;
                store.reconcile_running_paper_sessions(&[batch], reconcile_at)
            })
            .await?;

        let session_id_for_read = session_id.clone();
        let (view, events) = database
            .call("paper_test_read_fresh_owner_result", move |store| {
                Ok((
                    store
                        .paper_get_session(&session_id_for_read, reconcile_at)?
                        .session,
                    store.paper_list_events(&session_id, None, 100)?,
                ))
            })
            .await?;
        assert_eq!(view.state, PaperSessionState::Running);
        assert!(view.markets[0].signal_count >= 1);
        let signals = events
            .items
            .iter()
            .flat_map(|event| &event.signals)
            .collect::<Vec<_>>();
        assert!(signals.iter().any(|signal| {
            signal.signal_time > started_at
                && signal.signal_time == UtcTimestamp(boundary.0 + chrono::Duration::minutes(1))
                && signal.indicators.completed_bars_seen == 100
        }));
        assert!(events.items.iter().all(|event| {
            event
                .signals
                .iter()
                .all(|signal| signal.signal_time > started_at)
                && event.fills.iter().all(|fill| match &fill.timing {
                    backcraft_contracts::FillTiming::Exact { at } => *at > started_at,
                    backcraft_contracts::FillTiming::Interval { accounting_at, .. } => {
                        *accounting_at > started_at
                    }
                })
        }));
        Ok::<(), LabError>(())
    });
    drop(runtime);
    let closed = owner.shutdown();
    std::fs::remove_dir_all(&root)?;
    result?;
    closed?;
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn paper_store_lifecycle_cas_idempotency_pause_resume_stop_and_delete_protection()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-paper-store-{}-{nonce}",
        std::process::id()
    ));
    let mut store = crate::storage::Store::open(&root)?;
    let outcome = (|| {
        let seeded_policy = store.write_policy(
            &backcraft_contracts::PolicyWrite::Create {
                request_id: RequestId::new("paper-store-rules-policy")?,
                definition: backcraft_engine::engine::test_support::ema_vol_rules_policy(
                    5,
                    5,
                    "paper-store-rules",
                )
                .definition,
            },
            ts("2025-01-01T00:00:00Z"),
        )?;
        let options = store.paper_start_options()?;
        assert!(!options.policy_options.is_empty());
        let s1_option = options
            .policy_options
            .iter()
            .find(|p| p.reference == seeded_policy.snapshot.reference)
            .unwrap_or(&options.policy_options[0])
            .clone();

        let start_now = ts("2025-01-02T00:00:00Z");
        let start_cmd = PaperSessionWrite::Start {
            request_id: RequestId::new("req-paper-start-001")?,
            policy_ref: s1_option.reference.clone(),
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
            orderbook_execution: None,
            markets: vec![
                PaperMarketStart {
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    initial_cash: QuoteAmount::new(dec("1000000"))?,
                    costs: zero_cost_policy(),
                    market_rules: simple_rules(),
                },
                PaperMarketStart {
                    market: MarketId::parse_upbit("KRW-ETH")?,
                    initial_cash: QuoteAmount::new(dec("500000"))?,
                    costs: zero_cost_policy(),
                    market_rules: simple_rules(),
                },
            ],
        };

        let created = store.paper_write(&start_cmd, start_now)?;
        assert_eq!(created.receipt.outcome, PaperCommandOutcome::Applied);
        assert_eq!(created.session.state, PaperSessionState::Running);
        assert_eq!(created.session.sequence, 0);
        assert_eq!(created.session.markets.len(), 2);

        // Idempotent replay with identical request_id and payload returns Replayed without mutating sequence.
        let replayed = store.paper_write(&start_cmd, start_now)?;
        assert_eq!(replayed.receipt.outcome, PaperCommandOutcome::Replayed);
        assert_eq!(replayed.session.session_id, created.session.session_id);
        assert_eq!(replayed.session.sequence, 0);

        // Unknown-outcome readback returns the durable receipt and current session.
        let readback =
            store.paper_readback_request(&RequestId::new("req-paper-start-001")?, start_now)?;
        assert!(readback.found);
        assert_eq!(
            readback.receipt.expect("receipt present").session_id,
            created.session.session_id
        );

        // Reusing request_id with a different payload must fail with Conflict.
        let mut mutated_cmd = start_cmd.clone();
        if let PaperSessionWrite::Start { latency_ms, .. } = &mut mutated_cmd {
            *latency_ms = 500;
        }
        assert!(matches!(
            store.paper_write(&mutated_cmd, start_now),
            Err(LabError::Conflict(_))
        ));

        // Policy deletion must be blocked while referenced by a paper session.
        let preview = store.delete_preview(
            &DeleteResource::Policy {
                policy_id: s1_option.reference.policy_id.clone(),
            },
            start_now,
        )?;
        let expected_blocker = format!("paper:{}", created.session.session_id.as_str());
        assert!(preview.blockers.iter().any(|b| {
            b.class == DeleteBlockerClass::ProtectedReference && b.reference == expected_blocker
        }));

        // Active (RUNNING) paper session must refuse direct deletion.
        let active_paper_preview = store.delete_preview(
            &DeleteResource::PaperSession {
                session_id: created.session.session_id.clone(),
            },
            start_now,
        )?;
        assert!(active_paper_preview.blockers.iter().any(|b| {
            b.class == DeleteBlockerClass::ActiveJob && b.reference == expected_blocker
        }));
        assert!(matches!(
            store.execute_hard_delete(
                &backcraft_contracts::HardDeleteRequest {
                    preview: active_paper_preview,
                    cascade: true,
                },
                start_now,
            ),
            Err(LabError::Conflict(_))
        ));

        let session_id = created.session.session_id.clone();
        // S1 decides only after 99 pre-start bars ending at the start; then
        // step bars until a buy signal creates a pending order or fill.
        let mut bars = constant_bars(
            "btc-prestart",
            UtcTimestamp(start_now.0 - chrono::Duration::hours(99)),
            99,
            CandleInterval::H1,
            "100",
        );
        bars.extend((0..35_i64).map(|idx| {
            let open_dt = start_now.0 + chrono::Duration::hours(idx);
            let open_str = open_dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let p = (100 + idx * 5).to_string();
            let next_p = (100 + (idx + 1) * 5).to_string();
            candle_obs(
                &format!("btc-bar-{idx}"),
                "KRW-BTC",
                CandleInterval::H1,
                &open_str,
                &p,
                &next_p,
            )
        }));
        let step_now = bars.last().expect("last bar").candle.close_time_utc;
        reconcile_bars(&mut store, bars, step_now, "lifecycle-btc")?;
        let stepped = store.paper_get_session(&session_id, step_now)?.session;
        assert_eq!(stepped.state, PaperSessionState::Running);
        assert!(stepped.sequence > 0);

        // Wrong expected_sequence on Pause must fail with Conflict.
        let bad_pause = PaperSessionWrite::Pause {
            request_id: RequestId::new("req-paper-pause-bad")?,
            session_id: session_id.clone(),
            expected_sequence: stepped.sequence + 99,
        };
        assert!(matches!(
            store.paper_write(&bad_pause, step_now),
            Err(LabError::Conflict(_))
        ));

        // Valid Pause transitions to Paused and increments sequence.
        let pause_cmd = PaperSessionWrite::Pause {
            request_id: RequestId::new("req-paper-pause-001")?,
            session_id: session_id.clone(),
            expected_sequence: stepped.sequence,
        };
        let paused = store.paper_write(&pause_cmd, step_now)?;
        assert_eq!(paused.session.state, PaperSessionState::Paused);
        assert_eq!(paused.session.sequence, stepped.sequence + 1);

        // Paused session must not appear in active_running_paper_polls or advance on reconcile.
        assert!(store.active_running_paper_polls()?.is_empty());
        assert_eq!(store.reconcile_running_paper_sessions(&[], step_now)?, 0);

        // Resume catches up paused bars without creating retroactive fills and returns to Running.
        let resume_now = UtcTimestamp(step_now.0 + chrono::Duration::hours(2));
        let resume_cmd = PaperSessionWrite::Resume {
            request_id: RequestId::new("req-paper-resume-001")?,
            session_id: session_id.clone(),
            expected_sequence: paused.session.sequence,
        };
        let resumed = store.paper_write(&resume_cmd, resume_now)?;
        assert_eq!(resumed.session.state, PaperSessionState::Running);
        assert_eq!(resumed.session.sequence, paused.session.sequence + 1);

        // Stop preserves held positions and ledger and transitions to Stopped.
        let halt_now = UtcTimestamp(resume_now.0 + chrono::Duration::minutes(10));
        let stop_cmd = PaperSessionWrite::Stop {
            request_id: RequestId::new("req-paper-stop-001")?,
            session_id: session_id.clone(),
            expected_sequence: resumed.session.sequence,
        };
        let halted = store.paper_write(&stop_cmd, halt_now)?;
        assert_eq!(halted.session.state, PaperSessionState::Stopped);
        assert_eq!(halted.session.sequence, resumed.session.sequence + 1);

        // The lifecycle events follow the stepped bar events.
        let events_page = store.paper_list_events(&session_id, Some(stepped.sequence), 100)?;
        assert!(!events_page.items.is_empty());
        assert!(
            events_page
                .items
                .iter()
                .any(|ev| ev.kind == PaperEventKind::Pause)
        );
        assert!(
            events_page
                .items
                .iter()
                .any(|ev| ev.kind == PaperEventKind::Resume)
        );
        assert!(
            events_page
                .items
                .iter()
                .any(|ev| ev.kind == PaperEventKind::Stop)
        );

        // Stopped paper session can now be previewed and hard-deleted cleanly, unblocking policy deletion.
        let stopped_paper_preview = store.delete_preview(
            &DeleteResource::PaperSession {
                session_id: session_id.clone(),
            },
            halt_now,
        )?;
        assert!(stopped_paper_preview.blockers.is_empty());
        let deleted_paper = store.execute_hard_delete(
            &backcraft_contracts::HardDeleteRequest {
                preview: stopped_paper_preview,
                cascade: false,
            },
            halt_now,
        )?;
        assert!(deleted_paper.deleted_db_rows >= 4);
        assert!(matches!(
            store.paper_get_session(&session_id, halt_now),
            Err(LabError::InvalidConfig(_))
        ));
        let unblocked_policy_preview = store.delete_preview(
            &DeleteResource::Policy {
                policy_id: s1_option.reference.policy_id.clone(),
            },
            halt_now,
        )?;
        assert!(
            !unblocked_policy_preview
                .blockers
                .iter()
                .any(|b| b.reference == expected_blocker)
        );

        Ok::<(), LabError>(())
    })();
    store.close()?;
    std::fs::remove_dir_all(root)?;
    outcome?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the two-market regression binds atomic refusal, rollback, success, and receipt replay"
)]
fn paper_feed_gap_resume_is_atomic_across_markets() -> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let owner = crate::storage::owner::DatabaseOwner::open(root.0.clone())?;
    let database = owner.handle();
    let started_at = ts("2024-01-01T04:00:00Z");
    let session_id = database.call_blocking("paper_multi_market_start", move |store| {
        let policy = PolicyWrite::Create {
            request_id: RequestId::new("paper-multi-market-policy")?,
            definition: mtf_buy_rules_revision().definition,
        };
        let revision = store.write_policy(&policy, started_at)?;
        let write =
            multi_market_start_write("paper-multi-market-start", revision.snapshot.reference)?;
        Ok(store.paper_write(&write, started_at)?.session.session_id)
    })?;

    let seed_now = ts("2024-01-01T04:06:00Z");
    let seed_session_id = session_id.clone();
    database.call_blocking("paper_multi_market_seed_gap", move |store| {
        let first_h1_open = UtcTimestamp(started_at.0 - chrono::Duration::hours(4));
        let mut btc =
            multi_market_h1_history("KRW-BTC", "paper-multi-btc-seed-h1", first_h1_open, 100_000);
        btc.extend([
            multi_market_m1("paper-multi-btc-m1-0", "KRW-BTC", started_at, 100_000),
            multi_market_m1(
                "paper-multi-btc-m1-1",
                "KRW-BTC",
                UtcTimestamp(started_at.0 + chrono::Duration::minutes(1)),
                100_100,
            ),
            multi_market_m1(
                "paper-multi-btc-m1-2",
                "KRW-BTC",
                UtcTimestamp(started_at.0 + chrono::Duration::minutes(2)),
                100_200,
            ),
        ]);
        let btc_batch = synthetic_store_batch(store, btc, seed_now, "multi BTC prefix")?;

        let mut xrp =
            multi_market_h1_history("KRW-XRP", "paper-multi-xrp-seed-h1", first_h1_open, 200_000);
        xrp.extend([
            multi_market_m1("paper-multi-xrp-m1-0", "KRW-XRP", started_at, 200_000),
            multi_market_m1(
                "paper-multi-xrp-m1-1",
                "KRW-XRP",
                UtcTimestamp(started_at.0 + chrono::Duration::minutes(1)),
                200_100,
            ),
            multi_market_m1(
                "paper-multi-xrp-m1-2",
                "KRW-XRP",
                UtcTimestamp(started_at.0 + chrono::Duration::minutes(2)),
                200_200,
            ),
            multi_market_m1(
                "paper-multi-xrp-after-gap",
                "KRW-XRP",
                UtcTimestamp(started_at.0 + chrono::Duration::minutes(4)),
                200_400,
            ),
        ]);
        let xrp_batch = synthetic_store_batch(store, xrp, seed_now, "multi XRP gap")?;
        store.reconcile_running_paper_sessions(&[btc_batch, xrp_batch], seed_now)?;
        let session = store.paper_get_session(&seed_session_id, seed_now)?.session;
        if session.state != PaperSessionState::RecoveryRequired
            || session.recovery_cause != Some(PaperRecoveryCause::FeedGap)
            || session.markets.len() != 2
            || session.markets.iter().any(|market| market.fill_count == 0)
        {
            return Err(LabError::DataCorrupt(
                "multi-market fixture did not create a filled FEED_GAP session".into(),
            ));
        }
        Ok(())
    })?;

    let before_session_id = session_id.clone();
    let before = database.call_blocking("paper_multi_market_before_resume", move |store| {
        paper_store_test_snapshot(store, &before_session_id, seed_now)
    })?;
    test_require_eq(
        &PaperSessionState::RecoveryRequired,
        &before.view.state,
        "second market gap blocks the session before explicit recovery",
    )?;
    test_require_eq(&2, &before.view.markets.len(), "fixture has both markets")?;
    test_require(
        before
            .view
            .markets
            .iter()
            .all(|market| market.fill_count > 0),
        "distinct-price markets hold pre-gap positions so mark and equity changes are measurable",
    )?;

    let batch_session_id = session_id.clone();
    let expected_sequence = before.view.sequence;
    let partial_fetch =
        database.call_blocking("paper_multi_market_partial_batches", move |store| {
            multi_market_feed_gap_batches(
                store,
                &batch_session_id,
                expected_sequence,
                seed_now,
                true,
                "partial-multi-market",
            )
        })?;
    let partial_write = PaperSessionWrite::Resume {
        request_id: RequestId::new("paper-multi-market-partial")?,
        session_id: session_id.clone(),
        expected_sequence: before.view.sequence,
    };
    let partial_write_for_store = partial_write.clone();
    let partial = database.call_blocking("paper_multi_market_partial_resume", move |store| {
        store.paper_write_for_feed_gap_resume(
            &partial_write_for_store,
            &partial_fetch.requirements,
            &partial_fetch.batches,
            seed_now,
        )
    })?;
    let after_partial_session_id = session_id.clone();
    let after_partial = database
        .call_blocking("paper_multi_market_after_partial", move |store| {
            paper_store_test_snapshot(store, &after_partial_session_id, seed_now)
        })?;

    test_require_eq(
        &PaperSessionState::RecoveryRequired,
        &partial.session.state,
        "a missing later-market boundary remains blocked",
    )?;
    test_require_eq(
        &Some(PaperRecoveryCause::FeedGap),
        &partial.session.recovery_cause,
        "partial multi-market recovery retains the typed feed-gap cause",
    )?;
    test_require_eq(
        &before.checkpoint_digests,
        &after_partial.checkpoint_digests,
        "later-market gap preserves every original checkpoint digest",
    )?;
    test_require_eq(
        &serde_json::to_value(&before.view.markets)?,
        &serde_json::to_value(&after_partial.view.markets)?,
        "later-market gap leaves all market cursors and economics unchanged",
    )?;
    test_require_eq(
        &(before.view.sequence + 1),
        &after_partial.view.sequence,
        "failed multi-market recovery commits only its control sequence",
    )?;
    test_require_eq(
        &(before.view.event_count + 1),
        &after_partial.view.event_count,
        "failed multi-market recovery commits only its control event",
    )?;
    let new_partial_events = after_partial
        .events
        .iter()
        .filter(|event| event.sequence > before.view.sequence)
        .collect::<Vec<_>>();
    test_require_eq(
        &1,
        &new_partial_events.len(),
        "failed multi-market recovery emits one session-level acknowledgement",
    )?;
    test_require(
        new_partial_events.iter().all(|event| {
            event.kind == PaperEventKind::RecoveryRequired
                && event.market.is_none()
                && event.control.as_ref().is_some_and(|control| {
                    control.action == backcraft_contracts::PaperSessionCommandAction::Resume
                })
                && event.signals.is_empty()
                && event.orders.is_empty()
                && event.order_events.is_empty()
                && event.fills.is_empty()
                && event.account_marks.is_empty()
        }),
        "failed multi-market recovery stores no partial market event",
    )?;

    let complete_session_id = session_id.clone();
    let complete_sequence = after_partial.view.sequence;
    let complete_fetch =
        database.call_blocking("paper_multi_market_complete_batches", move |store| {
            multi_market_feed_gap_batches(
                store,
                &complete_session_id,
                complete_sequence,
                seed_now,
                false,
                "complete-multi-market",
            )
        })?;
    let successful_write = PaperSessionWrite::Resume {
        request_id: RequestId::new("paper-multi-market-success")?,
        session_id: session_id.clone(),
        expected_sequence: after_partial.view.sequence,
    };
    let fault_write = successful_write.clone();
    let fault_requirements = complete_fetch.requirements.clone();
    let fault_batches = complete_fetch.batches.clone();
    let fault_message =
        database.call_blocking("paper_multi_market_resume_fault", move |store| {
            store.paper_resume_event_fault_for_test(true)?;
            let result = store.paper_write_for_feed_gap_resume(
                &fault_write,
                &fault_requirements,
                &fault_batches,
                seed_now,
            );
            store.paper_resume_event_fault_for_test(false)?;
            match result {
                Ok(_) => Err(LabError::Internal(
                    "synthetic resume event fault unexpectedly committed".into(),
                )),
                Err(error) => Ok(error.to_string()),
            }
        })?;
    test_require(
        fault_message.contains("synthetic paper resume transaction fault"),
        "success transaction fault is the injected SQLite event abort",
    )?;
    let after_fault_session_id = session_id.clone();
    let after_fault = database.call_blocking("paper_multi_market_after_fault", move |store| {
        paper_store_test_snapshot(store, &after_fault_session_id, seed_now)
    })?;
    test_require_eq(
        &serde_json::to_value(&after_partial.view)?,
        &serde_json::to_value(&after_fault.view)?,
        "multi-market transaction fault preserves session projection",
    )?;
    test_require_eq(
        &serde_json::to_value(&after_partial.events)?,
        &serde_json::to_value(&after_fault.events)?,
        "multi-market transaction fault preserves event rows",
    )?;
    test_require_eq(
        &after_partial.checkpoint_digests,
        &after_fault.checkpoint_digests,
        "multi-market transaction fault rolls back every checkpoint",
    )?;

    let replay_write = successful_write.clone();
    let successful =
        database.call_blocking("paper_multi_market_complete_resume", move |store| {
            store.paper_write_for_feed_gap_resume(
                &successful_write,
                &complete_fetch.requirements,
                &complete_fetch.batches,
                seed_now,
            )
        })?;
    let after_success_session_id = session_id.clone();
    let after_success = database
        .call_blocking("paper_multi_market_after_success", move |store| {
            paper_store_test_snapshot(store, &after_success_session_id, seed_now)
        })?;
    test_require_eq(
        &PaperSessionState::Running,
        &successful.session.state,
        "all-market complete catch-up resumes the session",
    )?;
    test_require_eq(
        &None,
        &successful.session.recovery_cause,
        "complete catch-up clears the typed recovery cause",
    )?;
    test_require_eq(
        &(after_partial.view.event_count + 7),
        &after_success.view.event_count,
        "complete catch-up commits six candle events and one control event",
    )?;
    let catch_up_events = after_success
        .events
        .iter()
        .filter(|event| {
            event.sequence > after_partial.view.sequence
                && event.kind == PaperEventKind::CandleProcessed
        })
        .collect::<Vec<_>>();
    test_require_eq(
        &6,
        &catch_up_events.len(),
        "complete catch-up emits all six market candles after the gap",
    )?;
    test_require(
        catch_up_events.iter().all(|event| {
            event.signals.is_empty()
                && event.orders.is_empty()
                && event.order_events.is_empty()
                && event.fills.is_empty()
                && event.episodes.is_empty()
        }),
        "successful historical catch-up has no retroactive economic effects",
    )?;
    for (market, expected_mark) in [("KRW-BTC", "100600"), ("KRW-XRP", "200600")] {
        let before_market = before
            .view
            .markets
            .iter()
            .find(|snapshot| snapshot.market.code() == market)
            .ok_or("before market snapshot missing")?;
        let after_market = after_success
            .view
            .markets
            .iter()
            .find(|snapshot| snapshot.market.code() == market)
            .ok_or("after market snapshot missing")?;
        let before_projection = serde_json::to_value(before_market)?;
        let after_projection = serde_json::to_value(after_market)?;
        test_require(
            before_projection["mark_price"] != after_projection["mark_price"]
                && before_projection["equity"] != after_projection["equity"],
            format!("{market} held-position mark and equity advance only after full catch-up"),
        )?;
        test_require_eq(
            &serde_json::Value::String(expected_mark.into()),
            &after_projection["mark_price"],
            "successful full catch-up reaches each distinct market mark",
        )?;
        test_require_eq(
            &paper_economic_snapshot(before_market)?,
            &paper_economic_snapshot(after_market)?,
            "successful catch-up preserves cash, quantity, signals, and fills",
        )?;
        test_require_eq(
            &before_market.fill_count,
            &after_market.fill_count,
            "catch-up does not add a retroactive fill",
        )?;
        test_require_eq(
            &before_market.signal_count,
            &after_market.signal_count,
            "catch-up does not add a retroactive signal",
        )?;
    }

    let replayed = database.call_blocking("paper_multi_market_replay", move |store| {
        store.paper_write(&replay_write, seed_now)
    })?;
    test_require_eq(
        &backcraft_contracts::PaperCommandOutcome::Replayed,
        &replayed.receipt.outcome,
        "committed multi-market request replays its durable receipt",
    )?;
    let after_replay = database.call_blocking("paper_multi_market_after_replay", move |store| {
        paper_store_test_snapshot(store, &replayed.session.session_id, seed_now)
    })?;
    test_require_eq(
        &serde_json::to_value(&after_success.view)?,
        &serde_json::to_value(&after_replay.view)?,
        "successful request replay does not change the session projection",
    )?;
    test_require_eq(
        &serde_json::to_value(&after_success.events)?,
        &serde_json::to_value(&after_replay.events)?,
        "successful request replay does not duplicate catch-up events",
    )?;
    test_require_eq(
        &after_success.checkpoint_digests,
        &after_replay.checkpoint_digests,
        "successful request replay does not change checkpoints",
    )?;
    test_require(
        after_success.view.markets.iter().all(|market| {
            market.verification.status == backcraft_contracts::PaperVerificationStatus::Pass
                && market.total_fees.get() > Decimal::ZERO
                && market.realized_pnl.get() > Decimal::ZERO
                && market.cash_reserved.get().is_zero()
                && market
                    .verification
                    .reason
                    .contains("VERIFIED=ACCOUNTING+EVENT+REFERENCES+FACT_IDEMPOTENCE")
        }),
        "Store read projection independently verifies the persisted multi-market ledger",
    )?;
    for market in &after_success.view.markets {
        let mut bought = Decimal::ZERO;
        let mut sold = Decimal::ZERO;
        for fill in after_success
            .events
            .iter()
            .flat_map(|event| &event.fills)
            .filter(|fill| fill.context.market == market.market)
        {
            let total = match fill.side {
                backcraft_contracts::Side::Buy => &mut bought,
                backcraft_contracts::Side::Sell => &mut sold,
            };
            *total = total
                .checked_add(fill.qty.get())
                .ok_or("fixture fill quantity total overflow")?;
        }
        test_require(
            bought > Decimal::ZERO && sold > Decimal::ZERO && sold < bought,
            format!(
                "{} fixture includes a fee-bearing partial position sale",
                market.market.code()
            ),
        )?;
    }
    let first_fill = after_success
        .events
        .iter()
        .flat_map(|event| &event.fills)
        .next()
        .ok_or("fee fixture has no fill")?;
    test_require_eq(
        &Decimal::from(10),
        &first_fill.fee_bps.get(),
        "fee fixture uses its explicit 10-bps taker assumption",
    )?;
    let expected_fee = first_fill
        .notional
        .get()
        .checked_mul(first_fill.fee_bps.get())
        .and_then(|notional_fee| notional_fee.checked_div(Decimal::from(10_000_u32)))
        .ok_or("fee fixture arithmetic overflow")?;
    test_require_eq(
        &expected_fee,
        &first_fill.fee.get(),
        "stored nonzero fill fee equals hand-computed notional times 10 bps",
    )?;

    let tampered_session_id = session_id.clone();
    let (stored_before, tampered_projection, stored_after) =
        database.call_blocking("paper_multi_market_projection_tamper", move |store| {
            store.paper_tamper_market_cash_total_for_test(
                &tampered_session_id,
                &MarketId::parse_upbit("KRW-BTC")?,
            )?;
            let stored_before = store.paper_stored_view_json_for_test(&tampered_session_id)?;
            let projection = store
                .paper_get_session(&tampered_session_id, seed_now)?
                .session;
            let stored_after = store.paper_stored_view_json_for_test(&tampered_session_id)?;
            Ok((stored_before, projection, stored_after))
        })?;
    let tampered_market = tampered_projection
        .markets
        .iter()
        .find(|market| market.market.code() == "KRW-BTC")
        .ok_or("tampered market projection missing")?;
    test_require_eq(
        &backcraft_contracts::PaperVerificationStatus::Fail,
        &tampered_market.verification.status,
        "tampered snapshot cash fails the independent replay",
    )?;
    test_require(
        tampered_market
            .verification
            .reason
            .contains("SNAPSHOT_CASH_TOTAL"),
        "cash tamper failure identifies the independently recomputed field",
    )?;
    test_require_eq(
        &stored_before,
        &stored_after,
        "derived verification never rewrites the durable view_json",
    )?;

    let restore_session_id = session_id.clone();
    let restore_view = after_success.view.clone();
    database.call_blocking("paper_multi_market_restore_view", move |store| {
        store.paper_restore_session_view_for_test(&restore_session_id, &restore_view)
    })?;
    let fee_session_id = session_id.clone();
    let (fee_market, fee_tamper) =
        database.call_blocking("paper_multi_market_fee_tamper", move |store| {
            let market = store.paper_tamper_first_fill_fee_for_test(&fee_session_id)?;
            let view = store.paper_get_session(&fee_session_id, seed_now)?.session;
            Ok((market, view))
        })?;
    let fee_tampered_market = fee_tamper
        .markets
        .iter()
        .find(|market| market.market == fee_market)
        .ok_or("fee-tampered market projection missing")?;
    test_require_eq(
        &backcraft_contracts::PaperVerificationStatus::Fail,
        &fee_tampered_market.verification.status,
        "tampered exact fee fails the independent accounting fold",
    )?;
    test_require(
        fee_tampered_market
            .verification
            .reason
            .contains("FILL_FEE_MISMATCH"),
        "fee tamper reports its independently recomputed exact-fee mismatch",
    )?;

    let restore_session_id = session_id.clone();
    let baseline_events = after_success.events.clone();
    database.call_blocking(
        "paper_multi_market_restore_events_after_fee",
        move |store| store.paper_restore_events_for_test(&restore_session_id, &baseline_events),
    )?;
    let source_session_id = session_id.clone();
    let (source_market, source_tamper) =
        database.call_blocking("paper_multi_market_source_tamper", move |store| {
            let market = store.paper_tamper_first_fill_source_for_test(&source_session_id)?;
            let view = store
                .paper_get_session(&source_session_id, seed_now)?
                .session;
            Ok((market, view))
        })?;
    let source_tampered_market = source_tamper
        .markets
        .iter()
        .find(|market| market.market == source_market)
        .ok_or("source-tampered market projection missing")?;
    test_require_eq(
        &backcraft_contracts::PaperVerificationStatus::NotAvailable,
        &source_tampered_market.verification.status,
        "missing exact source ID cannot pass through a slot/latest fallback",
    )?;
    test_require(
        source_tampered_market
            .verification
            .reason
            .contains("FILL_LIQUIDITY_NOT_CAPTURED"),
        "unresolved exact source ID is identified as unsupported evidence",
    )?;

    let restore_session_id = session_id.clone();
    let baseline_events = after_success.events.clone();
    database.call_blocking(
        "paper_multi_market_restore_events_after_source",
        move |store| store.paper_restore_events_for_test(&restore_session_id, &baseline_events),
    )?;
    let sequence_session_id = session_id.clone();
    let sequence_tamper =
        database.call_blocking("paper_multi_market_event_sequence_tamper", move |store| {
            store.paper_tamper_first_event_sequence_for_test(&sequence_session_id)?;
            store.paper_get_session(&sequence_session_id, seed_now)
        })?;
    test_require(
        sequence_tamper.session.markets.iter().all(|market| {
            market.verification.status == backcraft_contracts::PaperVerificationStatus::Fail
                && market
                    .verification
                    .reason
                    .contains("EVENT_SQL_JSON_SEQUENCE")
        }),
        "SQL/JSON event sequence mismatch fails every affected market projection",
    )?;
    let restore_session_id = session_id.clone();
    let baseline_events = after_success.events.clone();
    database.call_blocking(
        "paper_multi_market_restore_events_after_sequence",
        move |store| store.paper_restore_events_for_test(&restore_session_id, &baseline_events),
    )?;

    owner.shutdown()?;
    Ok(())
}

#[test]
fn paper_shadow_rejects_external_source_market_baseline_or_candidate()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let started_at = ts("2025-01-02T00:00:00Z");
    let policy_ref = crate::storage::test_support::create_always_long_policy_in_store(
        &mut store,
        "paper-shadow-xmarket-policy",
        started_at,
    )?
    .snapshot
    .reference;
    let write = mtf_start_write("paper-shadow-xmarket", policy_ref)?;
    let session = store.paper_write(&write, started_at)?.session;
    let PaperSessionWrite::Start {
        request_id,
        policy_ref,
        decision_interval,
        execution_resolution,
        latency_ms,
        execution,
        orderbook_execution: _,
        markets,
    } = write
    else {
        unreachable!("start fixture is a start write");
    };
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let same_market = mtf_rules_revision();
    let external = rules_revision_with_indicators(
        "paper-shadow-eth-reference",
        "paper-shadow-eth-reference-r1",
        "eth_h1_reference",
        vec![source_ref_indicator(
            "eth_h1_close",
            PolicyIndicatorKind::Close,
            Some(CandleInterval::H1),
            Some("KRW-ETH"),
        )],
    );
    let context = |baseline: &FrozenPolicyRevision, candidate: &FrozenPolicyRevision| {
        Ok::<_, LabError>(shadow::PaperShadowContext {
            request: backcraft_contracts::PaperShadowRequest {
                session_id: session.session_id.clone(),
                market: btc.clone(),
                expected_session_sequence: session.sequence,
                expected_baseline_policy_ref: baseline.reference.clone(),
                candidate_policy_ref: candidate.reference.clone(),
                cutoff: started_at,
            },
            session: session.clone(),
            configuration: backcraft_contracts::PaperSessionStartRequest {
                request_id: request_id.clone(),
                policy_ref: policy_ref.clone(),
                decision_interval,
                execution_resolution,
                latency_ms,
                execution: execution.clone(),
                markets: markets.clone(),
            },
            baseline_market: mtf_checkpoint(&session.session_id, started_at)?
                .to_market_snapshot()?,
            baseline_policy: baseline.clone(),
            candidate_policy: candidate.clone(),
            baseline_events: Vec::new(),
            decision_bars: Vec::new(),
        })
    };

    assert!(shadow::prepare(context(&same_market, &same_market)?).is_ok());
    for (baseline, candidate) in [(&external, &same_market), (&same_market, &external)] {
        let rejected = shadow::prepare(context(baseline, candidate)?);
        assert!(
            matches!(rejected, Err(LabError::InvalidConfig(ref message)) if message.contains("same-market")),
            "external source market must be rejected before shadow replay"
        );
    }
    store.close()?;
    Ok(())
}

/// Persist the KRW-BTC H1 regime filter so a store session can freeze it.
fn stored_btc_regime_filter(
    store: &mut crate::storage::Store,
    at: UtcTimestamp,
) -> Result<PolicyRevisionRef, LabError> {
    Ok(store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("paper-xmarket-store-policy")?,
                definition: btc_regime_filter_revision().definition,
            },
            at,
        )?
        .snapshot
        .reference)
}

/// Publish bars through the owner path and keep the batch for replay.
fn reconcile_published(
    store: &mut crate::storage::Store,
    batches: &mut Vec<(backcraft_contracts::RawObjectRef, Vec<CandleObservation>)>,
    bars: Vec<CandleObservation>,
    at: UtcTimestamp,
) -> Result<u32, LabError> {
    let batch = synthetic_store_batch(store, bars, at, "paper external source fixture")?;
    batches.push(batch.clone());
    store.reconcile_running_paper_sessions(&[batch], at)
}

fn store_signals(
    store: &crate::storage::Store,
    session_id: &PaperSessionId,
    market: &MarketId,
) -> Result<Vec<(UtcTimestamp, f64, Decimal)>, LabError> {
    Ok(store
        .paper_list_events(session_id, None, 100)?
        .items
        .iter()
        .filter(|event| event.market.as_ref() == Some(market))
        .flat_map(|event| &event.signals)
        .map(|signal| {
            (
                signal.signal_time,
                policy_value(signal, "btc_h1_sma2"),
                signal.raw_target_weight.get(),
            )
        })
        .collect())
}

/// Source-indicator audit report for the last signal saved for `market`.
fn last_signal_source_audit(
    store: &crate::storage::Store,
    session_id: &PaperSessionId,
    market: &MarketId,
) -> Result<
    (
        backcraft_contracts::SourceIndicatorAuditInput,
        backcraft_contracts::ReviewAuditReport,
    ),
    LabError,
> {
    let as_of_sequence = store
        .paper_get_session(session_id, ts("2025-01-02T00:00:00Z"))?
        .session
        .sequence;
    let (event_sequence, signal_id) = store
        .paper_list_events(session_id, None, 100)?
        .items
        .iter()
        .rev()
        .filter(|event| event.market.as_ref() == Some(market))
        .find_map(|event| {
            event
                .signals
                .last()
                .map(|signal| (event.sequence, signal.signal_id.clone()))
        })
        .ok_or_else(|| LabError::DataGap(format!("no saved {market} signal")))?;
    let review = store.paper_review_decision(&backcraft_contracts::PaperReviewSelection {
        session_id: session_id.clone(),
        event_sequence,
        as_of_sequence,
        signal_id: Some(signal_id),
    })?;
    let input = store
        .paper_indicator_audit_input(&review, 64)?
        .ok_or_else(|| LabError::DataGap(format!("no {market} source audit input")))?;
    let report = backcraft_reporting::reporting::review_audit::audit_source_indicators(&input)?;
    Ok((input, report))
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one store journey proves stored-source warmup, late-source deferral, trading, replay, verification and audit"
)]
fn store_external_source_session_warms_defers_late_source_trades_and_verifies()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let xrp = MarketId::parse_upbit("KRW-XRP")?;
    let btc_h1 = contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-01T00:00:00Z"),
        &["100", "100", "200", "300"],
    );
    // Decisions close 02:15..04:45; the last one stays pending.
    let xrp_m15 = contiguous_bars(
        "KRW-XRP",
        CandleInterval::M15,
        ts("2025-01-01T02:00:00Z"),
        &["1000"; 11],
    );
    let mut batches = Vec::new();

    // KRW-BTC history is stored before the KRW-XRP session exists.
    assert_eq!(
        reconcile_published(
            &mut store,
            &mut batches,
            btc_h1[..2].to_vec(),
            ts("2025-01-01T02:00:01Z")
        )?,
        0
    );
    let started_at = ts("2025-01-01T02:00:30Z");
    let policy_ref = stored_btc_regime_filter(&mut store, started_at)?;
    let session_id = store
        .paper_write(
            &paper_start_write_for_interval(
                "paper-xmarket-store",
                policy_ref,
                CandleInterval::M15,
                "KRW-XRP",
            )?,
            started_at,
        )?
        .session
        .session_id;
    let started = &store.paper_checkpoints_for_test(&session_id)?[0];
    assert!(started.source_cursors.is_empty());
    let warmed = &started.external_source_cursors[&btc][&CandleInterval::H1];
    assert_eq!(warmed.last_bar_close_utc, Some(ts("2025-01-01T02:00:00Z")));
    assert_eq!(warmed.completed_bars, 2);

    reconcile_published(
        &mut store,
        &mut batches,
        xrp_m15[..4].to_vec(),
        ts("2025-01-01T03:00:01Z"),
    )?;
    assert_eq!(
        store_signals(&store, &session_id, &xrp)?,
        [
            (ts("2025-01-01T02:15:00Z"), 100.0, Decimal::ZERO),
            (ts("2025-01-01T02:30:00Z"), 100.0, Decimal::ZERO),
            (ts("2025-01-01T02:45:00Z"), 100.0, Decimal::ZERO),
        ]
    );

    // The next decision bar arrives before the KRW-BTC bar its pending 03:00
    // decision needs: the session stays RUNNING and unadvanced.
    let before_late = paper_store_test_snapshot(&store, &session_id, ts("2025-01-01T03:15:01Z"))?;
    reconcile_published(
        &mut store,
        &mut batches,
        xrp_m15[4..5].to_vec(),
        ts("2025-01-01T03:15:01Z"),
    )?;
    let waiting = paper_store_test_snapshot(&store, &session_id, ts("2025-01-01T03:15:01Z"))?;
    assert_eq!(waiting.view.state, PaperSessionState::Running);
    assert_eq!(waiting.checkpoint_digests, before_late.checkpoint_digests);
    assert_eq!(
        waiting.view.markets[0].last_finalized_candle_at,
        before_late.view.markets[0].last_finalized_candle_at
    );
    assert_eq!(store_signals(&store, &session_id, &xrp)?.len(), 3);

    // Once it is published the pending decision is evaluated exactly once.
    reconcile_published(
        &mut store,
        &mut batches,
        btc_h1[2..3].to_vec(),
        ts("2025-01-01T03:15:02Z"),
    )?;
    let signals = store_signals(&store, &session_id, &xrp)?;
    assert_eq!(signals.len(), 4);
    assert_eq!(
        signals[3],
        (ts("2025-01-01T03:00:00Z"), 150.0, Decimal::ZERO)
    );

    let mut rest = xrp_m15[5..].to_vec();
    rest.push(btc_h1[3].clone());
    let finished_at = ts("2025-01-01T04:45:01Z");
    reconcile_published(&mut store, &mut batches, rest, finished_at)?;
    let signals = store_signals(&store, &session_id, &xrp)?;
    assert_eq!(
        signals[4..],
        [
            (ts("2025-01-01T03:15:00Z"), 150.0, Decimal::ZERO),
            (ts("2025-01-01T03:30:00Z"), 150.0, Decimal::ZERO),
            (ts("2025-01-01T03:45:00Z"), 150.0, Decimal::ZERO),
            (ts("2025-01-01T04:00:00Z"), 250.0, Decimal::ONE),
            (ts("2025-01-01T04:15:00Z"), 250.0, Decimal::ONE),
            (ts("2025-01-01T04:30:00Z"), 250.0, Decimal::ONE),
        ]
    );
    let finished = paper_store_test_snapshot(&store, &session_id, finished_at)?;
    assert_eq!(finished.view.state, PaperSessionState::Running);
    assert!(finished.view.markets[0].fill_count > 0);
    let cursor = &store.paper_checkpoints_for_test(&session_id)?[0].external_source_cursors[&btc]
        [&CandleInterval::H1];
    assert_eq!(cursor.last_bar_close_utc, Some(ts("2025-01-01T04:00:00Z")));
    assert_eq!(cursor.completed_bars, 4);

    // Replaying every published batch advances nothing.
    assert_eq!(
        store.reconcile_running_paper_sessions(&batches, finished_at)?,
        0
    );
    let replayed = paper_store_test_snapshot(&store, &session_id, finished_at)?;
    assert_eq!(replayed.checkpoint_digests, finished.checkpoint_digests);
    assert_eq!(
        serde_json::to_value(&replayed.events)?,
        serde_json::to_value(&finished.events)?
    );

    // Signals record only the decision bar, so the independent verifier passes.
    assert_eq!(
        finished.view.markets[0].verification.status,
        PaperVerificationStatus::Pass,
        "{:?}",
        finished.view.markets[0].verification
    );
    // KRW-BTC bars are never loaded as KRW-XRP sources; the audit says so.
    let (input, report) = last_signal_source_audit(&store, &session_id, &xrp)?;
    assert!(input.source_series.is_empty());
    assert_eq!(
        report.status,
        backcraft_contracts::ReviewAuditStatus::Unsupported
    );
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one two-market store session proves same-market and external streams of one reference side by side"
)]
fn store_two_market_session_reads_one_reference_as_same_market_and_external()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let eth = MarketId::parse_upbit("KRW-ETH")?;
    let mut batches = Vec::new();
    let btc_h1 = contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-01T00:00:00Z"),
        &["100", "100", "200"],
    );
    reconcile_published(
        &mut store,
        &mut batches,
        btc_h1[..2].to_vec(),
        ts("2025-01-01T02:00:01Z"),
    )?;
    let started_at = ts("2025-01-01T02:00:30Z");
    let policy_ref = stored_btc_regime_filter(&mut store, started_at)?;
    let mut start = paper_start_write_for_interval(
        "paper-xmarket-pair",
        policy_ref,
        CandleInterval::M15,
        "KRW-BTC",
    )?;
    let PaperSessionWrite::Start { markets, .. } = &mut start else {
        unreachable!("start fixture is a start write");
    };
    let mut eth_start = markets[0].clone();
    eth_start.market = eth.clone();
    markets.push(eth_start);
    let session_id = store.paper_write(&start, started_at)?.session.session_id;

    let checkpoints = store.paper_checkpoints_for_test(&session_id)?;
    assert_eq!(checkpoints[0].market, btc);
    assert!(checkpoints[0].external_source_cursors.is_empty());
    assert_eq!(
        checkpoints[0].source_cursors[&CandleInterval::H1].last_bar_close_utc,
        Some(ts("2025-01-01T02:00:00Z"))
    );
    assert_eq!(checkpoints[1].market, eth);
    assert!(checkpoints[1].source_cursors.is_empty());
    assert_eq!(
        checkpoints[1].external_source_cursors[&btc][&CandleInterval::H1].last_bar_close_utc,
        Some(ts("2025-01-01T02:00:00Z"))
    );
    let polls = store
        .active_running_paper_polls()?
        .into_iter()
        .map(|poll| (poll.market, poll.interval, poll.last_bar_close_utc))
        .collect::<Vec<_>>();
    assert_eq!(
        polls,
        vec![
            (btc.clone(), CandleInterval::M15, None),
            (
                btc.clone(),
                CandleInterval::H1,
                Some(ts("2025-01-01T02:00:00Z"))
            ),
            (eth.clone(), CandleInterval::M15, None),
        ]
    );

    let mut bars = contiguous_bars(
        "KRW-BTC",
        CandleInterval::M15,
        ts("2025-01-01T02:00:00Z"),
        &["1000"; 5],
    );
    bars.extend(contiguous_bars(
        "KRW-ETH",
        CandleInterval::M15,
        ts("2025-01-01T02:00:00Z"),
        &["1000"; 5],
    ));
    bars.push(btc_h1[2].clone());
    let at = ts("2025-01-01T03:15:01Z");
    reconcile_published(&mut store, &mut batches, bars, at)?;
    let expected = [
        (ts("2025-01-01T02:15:00Z"), 100.0, Decimal::ZERO),
        (ts("2025-01-01T02:30:00Z"), 100.0, Decimal::ZERO),
        (ts("2025-01-01T02:45:00Z"), 100.0, Decimal::ZERO),
        (ts("2025-01-01T03:00:00Z"), 150.0, Decimal::ZERO),
    ];
    assert_eq!(store_signals(&store, &session_id, &btc)?, expected);
    assert_eq!(store_signals(&store, &session_id, &eth)?, expected);
    let checkpoints = store.paper_checkpoints_for_test(&session_id)?;
    for checkpoint in &checkpoints {
        assert_eq!(
            checkpoint.last_finalized_candle_at,
            Some(ts("2025-01-01T03:15:00Z")),
            "{} advances",
            checkpoint.market
        );
    }
    assert_eq!(
        checkpoints[0].source_cursors[&CandleInterval::H1],
        checkpoints[1].external_source_cursors[&btc][&CandleInterval::H1]
    );
    let view = store.paper_get_session(&session_id, at)?.session;
    assert_eq!(view.state, PaperSessionState::Running);
    for market in &view.markets {
        assert_eq!(
            market.verification.status,
            PaperVerificationStatus::Pass,
            "{:?}",
            market.verification
        );
    }

    // Bars that close while paused are caught up from the store on resume,
    // each source stream read from its own market, without new decisions.
    let paused = store.paper_write(
        &PaperSessionWrite::Pause {
            request_id: RequestId::new("paper-xmarket-pair-pause")?,
            session_id: session_id.clone(),
            expected_sequence: view.sequence,
        },
        ts("2025-01-01T03:15:02Z"),
    )?;
    let mut paused_bars = Vec::new();
    for code in ["KRW-BTC", "KRW-ETH"] {
        paused_bars.extend(contiguous_bars(
            code,
            CandleInterval::M15,
            ts("2025-01-01T03:15:00Z"),
            &["1000"; 4],
        ));
    }
    paused_bars.extend(contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-01T03:00:00Z"),
        &["300"],
    ));
    reconcile_published(
        &mut store,
        &mut batches,
        paused_bars,
        ts("2025-01-01T04:15:01Z"),
    )?;
    store.paper_write(
        &PaperSessionWrite::Resume {
            request_id: RequestId::new("paper-xmarket-pair-resume")?,
            session_id: session_id.clone(),
            expected_sequence: paused.session.sequence,
        },
        ts("2025-01-01T04:15:02Z"),
    )?;
    let resumed = store.paper_checkpoints_for_test(&session_id)?;
    for checkpoint in &resumed {
        assert_eq!(
            checkpoint.last_finalized_candle_at,
            Some(ts("2025-01-01T04:15:00Z")),
            "{} catches up",
            checkpoint.market
        );
    }
    let btc_cursor = &resumed[0].source_cursors[&CandleInterval::H1];
    assert_eq!(
        btc_cursor.last_bar_close_utc,
        Some(ts("2025-01-01T04:00:00Z"))
    );
    assert_eq!(btc_cursor.completed_bars, 4);
    assert_eq!(
        &resumed[1].external_source_cursors[&btc][&CandleInterval::H1],
        btc_cursor
    );
    assert_eq!(store_signals(&store, &session_id, &btc)?, expected);
    assert_eq!(store_signals(&store, &session_id, &eth)?, expected);

    // The same reference is audited on its own market and reported unsupported
    // where it is a cross-market feed.
    let (btc_input, btc_report) = last_signal_source_audit(&store, &session_id, &btc)?;
    assert!(!btc_input.source_series.is_empty());
    assert_eq!(
        btc_report.status,
        backcraft_contracts::ReviewAuditStatus::Verified,
        "{:?}",
        btc_report.diagnostics
    );
    let (eth_input, eth_report) = last_signal_source_audit(&store, &session_id, &eth)?;
    assert!(eth_input.source_series.is_empty());
    assert_eq!(
        eth_report.status,
        backcraft_contracts::ReviewAuditStatus::Unsupported
    );
    Ok(())
}

/// Start a KRW-XRP M15 session over 150 stored KRW-BTC H1 bars whose filter
/// needs 100 of them, with `decision_window` setting the decision warmup, and
/// return the warmed KRW-BTC cursor and the signals after two decision bars.
/// With `history_after_start` the KRW-BTC history is published only after the
fn xmarket_sma100_policy_definition(
    decision_window: usize,
) -> backcraft_contracts::PolicyDefinition {
    let mut definition = btc_regime_filter_revision().definition;
    let PolicyProgram::Rules { program } = &mut definition.program;
    let close = backcraft_contracts::PolicySeries::Close;
    if decision_window > 1 {
        program.indicators[0].indicator = PolicyIndicatorKind::Sma {
            window: decision_window,
            series: close,
        };
    }
    // Keep the fixture's indicator id; only its window outgrows the
    // decision-stream pre-start limit of 64 rows.
    program.indicators[1].indicator = PolicyIndicatorKind::Sma {
        window: 100,
        series: close,
    };
    definition
}

/// session starts, so only the reconcile pre-start warmup can seed it.
fn first_decision_after_long_source_window(
    decision_window: usize,
    history_after_start: bool,
) -> Result<(PaperSourceCursor, Vec<SignalRecord>), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let xrp = MarketId::parse_upbit("KRW-XRP")?;
    let btc_h1 = contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-01T00:00:00Z"),
        &["100"; 150],
    );
    let started_at = ts("2025-01-07T06:00:30Z");
    assert_eq!(
        btc_h1[149].candle.close_time_utc,
        ts("2025-01-07T06:00:00Z")
    );
    let mut batches = Vec::new();
    let btc_h1 = if history_after_start {
        Some(btc_h1)
    } else {
        reconcile_published(&mut store, &mut batches, btc_h1, ts("2025-01-07T06:00:01Z"))?;
        None
    };
    // Pre-start decision bars ending at the started boundary for the warmup.
    let pre_start = decision_window.saturating_sub(1);
    if pre_start > 0 {
        let first_open = UtcTimestamp(
            ts("2025-01-07T06:00:00Z").0
                - chrono::Duration::minutes(15 * i64::try_from(pre_start)?),
        );
        reconcile_published(
            &mut store,
            &mut batches,
            contiguous_bars(
                "KRW-XRP",
                CandleInterval::M15,
                first_open,
                &vec!["1000"; pre_start],
            ),
            ts("2025-01-07T06:00:02Z"),
        )?;
    }
    let definition = xmarket_sma100_policy_definition(decision_window);
    let policy_ref = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("paper-xmarket-sma100-policy")?,
                definition,
            },
            started_at,
        )?
        .snapshot
        .reference;
    let session_id = store
        .paper_write(
            &paper_start_write_for_interval(
                "paper-xmarket-sma100",
                policy_ref,
                CandleInterval::M15,
                "KRW-XRP",
            )?,
            started_at,
        )?
        .session
        .session_id;
    if let Some(btc_h1) = btc_h1 {
        reconcile_published(&mut store, &mut batches, btc_h1, ts("2025-01-07T06:00:40Z"))?;
    }
    reconcile_published(
        &mut store,
        &mut batches,
        contiguous_bars(
            "KRW-XRP",
            CandleInterval::M15,
            ts("2025-01-07T06:00:00Z"),
            &["1000"; 2],
        ),
        ts("2025-01-07T06:30:01Z"),
    )?;
    let cursor = store.paper_checkpoints_for_test(&session_id)?[0].external_source_cursors[&btc]
        [&CandleInterval::H1]
        .clone();
    let signals = store
        .paper_list_events(&session_id, None, 100)?
        .items
        .iter()
        .filter(|event| event.market.as_ref() == Some(&xrp))
        .flat_map(|event| event.signals.clone())
        .collect::<Vec<_>>();
    Ok((cursor, signals))
}

#[test]
fn store_external_long_window_source_warms_from_stored_history_before_first_decision()
-> Result<(), Box<dyn std::error::Error>> {
    // Decision warmup 1 seeds sources at the start time.
    let (cursor, signals) = first_decision_after_long_source_window(1, false)?;
    assert_eq!(cursor.last_bar_close_utc, Some(ts("2025-01-07T06:00:00Z")));
    // A cold stream seeds from exactly its required contiguous suffix.
    assert_eq!(cursor.completed_bars, 100);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].signal_time, ts("2025-01-07T06:15:00Z"));
    assert!((policy_value(&signals[0], "btc_h1_sma2") - 100.0).abs() < 1e-9);

    // Decision warmup 3 seeds sources at the first warmup bar (05:45), whose
    // KRW-BTC boundary is one H1 bar before the start boundary.
    let (cursor, signals) = first_decision_after_long_source_window(3, false)?;
    assert_eq!(cursor.last_bar_close_utc, Some(ts("2025-01-07T06:00:00Z")));
    assert_eq!(cursor.completed_bars, 101);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].signal_time, ts("2025-01-07T06:15:00Z"));

    // History published after the start finds the stream cold, so only the
    // reconcile pre-start warmup can seed it.
    let (cursor, signals) = first_decision_after_long_source_window(1, true)?;
    assert_eq!(cursor.last_bar_close_utc, Some(ts("2025-01-07T06:00:00Z")));
    assert_eq!(cursor.completed_bars, 100);
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].signal_time, ts("2025-01-07T06:15:00Z"));
    Ok(())
}

/// KRW-BTC M5 closes `opens_from` onward, skipping any open in `without`.
fn btc_m5_bars(
    opens_from: UtcTimestamp,
    count: usize,
    without: &[UtcTimestamp],
) -> Vec<CandleObservation> {
    contiguous_bars(
        "KRW-BTC",
        CandleInterval::M5,
        opens_from,
        &vec!["100"; count],
    )
    .into_iter()
    .filter(|bar| !without.contains(&bar.candle.open_time_utc))
    .collect()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one store journey proves a source-market feed gap, its exact recovery reads and an idempotent explicit resume"
)]
fn store_source_market_feed_gap_resumes_explicitly_with_exact_source_reads()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let xrp = MarketId::parse_upbit("KRW-XRP")?;
    let missing = ts("2025-01-01T10:20:00Z");
    let mut batches = Vec::new();

    // KRW-XRP H1 decisions read KRW-BTC M5 closes.
    reconcile_published(
        &mut store,
        &mut batches,
        btc_m5_bars(ts("2025-01-01T09:55:00Z"), 1, &[]),
        ts("2025-01-01T10:00:01Z"),
    )?;
    let started_at = ts("2025-01-01T10:00:30Z");
    let policy_ref = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("paper-source-feed-gap-policy")?,
                definition: rules_revision_with_indicators(
                    "xrp-btc-m5",
                    "xrp-btc-m5-rev1",
                    "xrp_with_btc_m5_close",
                    vec![source_ref_indicator(
                        "btc_m5_close",
                        PolicyIndicatorKind::Close,
                        Some(CandleInterval::M5),
                        Some("KRW-BTC"),
                    )],
                )
                .definition,
            },
            started_at,
        )?
        .snapshot
        .reference;
    let session_id = store
        .paper_write(
            &paper_start_write_for_interval(
                "paper-source-feed-gap",
                policy_ref,
                CandleInterval::H1,
                "KRW-XRP",
            )?,
            started_at,
        )?
        .session
        .session_id;

    // The KRW-BTC 10:20 bar is missing while later bars before the first
    // decision close are present: the session stops on the source market.
    let gap_at = ts("2025-01-01T12:00:05Z");
    let mut rows = contiguous_bars(
        "KRW-XRP",
        CandleInterval::H1,
        ts("2025-01-01T10:00:00Z"),
        &["1000", "1000"],
    );
    rows.extend(btc_m5_bars(ts("2025-01-01T10:00:00Z"), 12, &[missing]));
    reconcile_published(&mut store, &mut batches, rows, gap_at)?;
    let before = paper_store_test_snapshot(&store, &session_id, gap_at)?;
    assert_eq!(before.view.state, PaperSessionState::RecoveryRequired);
    assert_eq!(
        before.view.recovery_cause,
        Some(PaperRecoveryCause::FeedGap)
    );
    assert!(
        before
            .view
            .recovery_detail
            .as_deref()
            .is_some_and(|detail| detail.contains("paper source gap for KRW-BTC M5")),
        "{:?}",
        before.view.recovery_detail
    );
    assert_eq!(before.view.markets[0].last_finalized_candle_at, None);

    // Recovery reads cover the external stream at its own cursor.
    let requirements = store
        .paper_recovery_poll_requirements(&session_id, before.view.sequence)?
        .ok_or("feed-gap session has recovery reads")?;
    assert_eq!(
        requirements
            .iter()
            .map(|item| (item.market.clone(), item.interval, item.last_bar_close_utc))
            .collect::<Vec<_>>(),
        vec![
            (
                btc.clone(),
                CandleInterval::M5,
                Some(ts("2025-01-01T10:00:00Z"))
            ),
            (xrp.clone(), CandleInterval::H1, None),
        ]
    );
    let fetch = |store: &crate::storage::Store, fill_gap: bool, label: &str| {
        requirements
            .iter()
            .map(|requirement| {
                let bars = if requirement.market == btc {
                    let without: &[UtcTimestamp] = if fill_gap { &[] } else { &[missing] };
                    btc_m5_bars(ts("2025-01-01T10:00:00Z"), 24, without)
                } else {
                    contiguous_bars(
                        "KRW-XRP",
                        CandleInterval::H1,
                        ts("2025-01-01T10:00:00Z"),
                        &["1000", "1000"],
                    )
                };
                synthetic_store_batch(store, bars, ts("2025-01-01T12:00:09Z"), label)
            })
            .collect::<Result<Vec<_>, _>>()
    };

    // A fetch that still lacks the KRW-BTC bar leaves every checkpoint as it was.
    let resume_at = ts("2025-01-01T12:00:10Z");
    let partial = store.paper_write_for_feed_gap_resume(
        &PaperSessionWrite::Resume {
            request_id: RequestId::new("paper-source-feed-gap-partial")?,
            session_id: session_id.clone(),
            expected_sequence: before.view.sequence,
        },
        &requirements,
        &fetch(&store, false, "source gap still open")?,
        resume_at,
    )?;
    assert_eq!(partial.session.state, PaperSessionState::RecoveryRequired);
    assert_eq!(
        partial.session.recovery_cause,
        Some(PaperRecoveryCause::FeedGap)
    );
    let after_partial = paper_store_test_snapshot(&store, &session_id, resume_at)?;
    assert_eq!(after_partial.checkpoint_digests, before.checkpoint_digests);

    // The fetched KRW-BTC bar closes the gap; the explicit resume catches up.
    let requirements = store
        .paper_recovery_poll_requirements(&session_id, partial.session.sequence)?
        .ok_or("still a feed-gap session")?;
    let resume = PaperSessionWrite::Resume {
        request_id: RequestId::new("paper-source-feed-gap-resume")?,
        session_id: session_id.clone(),
        expected_sequence: partial.session.sequence,
    };
    let fetched = fetch(&store, true, "source gap filled")?;
    let resumed =
        store.paper_write_for_feed_gap_resume(&resume, &requirements, &fetched, resume_at)?;
    assert_eq!(resumed.session.state, PaperSessionState::Running);
    assert_eq!(resumed.session.recovery_cause, None);
    assert_eq!(
        resumed.session.markets[0].last_finalized_candle_at,
        Some(ts("2025-01-01T12:00:00Z"))
    );
    let checkpoint = &store.paper_checkpoints_for_test(&session_id)?[0];
    assert!(checkpoint.source_cursors.is_empty());
    let cursor = &checkpoint.external_source_cursors[&btc][&CandleInterval::M5];
    assert_eq!(cursor.last_bar_close_utc, Some(ts("2025-01-01T12:00:00Z")));

    // Replaying the same request returns the committed outcome unchanged.
    let after_resume = paper_store_test_snapshot(&store, &session_id, resume_at)?;
    let replayed =
        store.paper_write_for_feed_gap_resume(&resume, &requirements, &fetched, resume_at)?;
    assert_eq!(replayed.session.sequence, resumed.session.sequence);
    let after_replay = paper_store_test_snapshot(&store, &session_id, resume_at)?;
    assert_eq!(
        after_replay.checkpoint_digests,
        after_resume.checkpoint_digests
    );
    assert_eq!(
        serde_json::to_value(&after_replay.events)?,
        serde_json::to_value(&after_resume.events)?
    );
    Ok(())
}

#[test]
fn store_start_rejects_a_source_warmup_above_the_pre_start_bound_atomically()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let started_at = ts("2025-01-10T00:00:30Z");
    // On KRW-BTC the D1 SMA9 is the decision stream, so its eight pre-start
    // warmup closes span 7 days of KRW-BTC M1 bars, plus up to 1439 more for a
    // start late in the day: 1 + 7 * 1440 + 1439 = 11,520.
    // On KRW-XRP it is an external source and the M1 stream needs one bar.
    let policy_ref = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("paper-pre-start-bound-policy")?,
                definition: rules_revision_with_indicators(
                    "btc-d1-m1",
                    "btc-d1-m1-rev1",
                    "btc_d1_sma_with_m1_close",
                    vec![
                        source_ref_indicator(
                            "btc_d1_sma9",
                            PolicyIndicatorKind::Sma {
                                window: 9,
                                series: backcraft_contracts::PolicySeries::Close,
                            },
                            None,
                            Some("KRW-BTC"),
                        ),
                        source_ref_indicator(
                            "btc_m1_close",
                            PolicyIndicatorKind::Close,
                            Some(CandleInterval::M1),
                            Some("KRW-BTC"),
                        ),
                    ],
                )
                .definition,
            },
            started_at,
        )?
        .snapshot
        .reference;
    let mut write = paper_start_write_for_interval(
        "paper-pre-start-bound",
        policy_ref.clone(),
        CandleInterval::D1,
        "KRW-BTC",
    )?;
    let PaperSessionWrite::Start { markets, .. } = &mut write else {
        unreachable!("start fixture");
    };
    let mut xrp = markets[0].clone();
    xrp.market = MarketId::parse_upbit("KRW-XRP")?;
    // The KRW-XRP market fits and is prepared first; nothing of it may persist.
    markets.insert(0, xrp);

    for _ in 0..2 {
        let Err(LabError::ResourceLimit(message)) = store.paper_write(&write, started_at) else {
            panic!("a never-warmable source stream must be rejected at start");
        };
        assert_eq!(
            message,
            "paper source KRW-BTC M1 needs up to 11520 completed pre-start bars at the \
             latest start time in a decision interval, above the 10000-bar bound"
        );
        assert_eq!(
            store.paper_list_sessions(None, 10, started_at)?.total_count,
            0
        );
    }

    // The same policy within the bound still starts.
    let started = store.paper_write(
        &paper_start_write_for_interval(
            "paper-pre-start-bound-xrp",
            policy_ref,
            CandleInterval::D1,
            "KRW-XRP",
        )?,
        started_at,
    )?;
    assert_eq!(started.session.state, PaperSessionState::Running);
    Ok(())
}

#[test]
fn store_decision_warmup_above_the_former_row_limit_warms_before_first_decision()
-> Result<(), Box<dyn std::error::Error>> {
    // SMA(1502) needs 1,501 pre-start decision closes, one more than the
    // former 1,500-row decision-stream load: the smallest warmup that stalled.
    // History published after the start reaches only the reconcile warmup.
    let start_boundary = ts("2025-03-01T00:00:00Z");
    let pre_start = 1_501_usize;
    let history = contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        UtcTimestamp(start_boundary.0 - chrono::Duration::hours(i64::try_from(pre_start)?)),
        &vec!["100"; pre_start],
    );
    let started_at = ts("2025-03-01T00:00:30Z");
    for history_after_start in [false, true] {
        let root = PaperFeedTestRoot::new()?;
        let mut store = crate::storage::Store::open(&root.0)?;
        let mut batches = Vec::new();
        if !history_after_start {
            reconcile_published(
                &mut store,
                &mut batches,
                history.clone(),
                ts("2025-03-01T00:00:01Z"),
            )?;
        }
        let policy_ref = store
            .write_policy(
                &PolicyWrite::Create {
                    request_id: RequestId::new("paper-long-decision-warmup-policy")?,
                    definition: rules_revision_with_indicators(
                        "btc-h1-sma1502",
                        "btc-h1-sma1502-rev1",
                        "btc_h1_sma1502",
                        vec![source_ref_indicator(
                            "btc_h1_sma1502",
                            PolicyIndicatorKind::Sma {
                                window: 1_502,
                                series: backcraft_contracts::PolicySeries::Close,
                            },
                            None,
                            None,
                        )],
                    )
                    .definition,
                },
                started_at,
            )?
            .snapshot
            .reference;
        let session_id = store
            .paper_write(
                &paper_start_write_for_interval(
                    "paper-long-decision-warmup",
                    policy_ref,
                    CandleInterval::H1,
                    "KRW-BTC",
                )?,
                started_at,
            )?
            .session
            .session_id;
        if history_after_start {
            reconcile_published(
                &mut store,
                &mut batches,
                history.clone(),
                ts("2025-03-01T00:00:40Z"),
            )?;
        }
        assert_eq!(
            store.paper_checkpoints_for_test(&session_id)?[0].warmup_completed_bars,
            1_501,
            "history_after_start={history_after_start}"
        );

        let decided_at = ts("2025-03-01T01:00:01Z");
        reconcile_published(
            &mut store,
            &mut batches,
            contiguous_bars("KRW-BTC", CandleInterval::H1, start_boundary, &["100"]),
            decided_at,
        )?;
        let session = store.paper_get_session(&session_id, decided_at)?.session;
        assert_eq!(session.state, PaperSessionState::Running);
        assert_eq!(
            session.markets[0].last_finalized_candle_at,
            Some(ts("2025-03-01T01:00:00Z")),
            "history_after_start={history_after_start}"
        );
    }
    Ok(())
}

#[test]
fn store_start_judges_the_source_pre_start_bound_independent_of_the_time_of_day()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    // D1 SMA(7) seeds the same-market M1 stream at the sixth-latest decision
    // close. A start in the last minute of the day adds 5 * 1440 + 1439 = 8639
    // later M1 bars, so an M1 window of 1361 meets the 10,000-row bound exactly
    // and 1362 exceeds it, whatever the start time.
    for (window, expected) in [
        (1_361, None),
        (
            1_362,
            Some(
                "paper source KRW-BTC M1 needs up to 10001 completed pre-start bars at the \
                 latest start time in a decision interval, above the 10000-bar bound",
            ),
        ),
    ] {
        let policy_ref = store
            .write_policy(
                &PolicyWrite::Create {
                    request_id: RequestId::new(format!("paper-bound-clock-policy-{window}"))?,
                    definition: rules_revision_with_indicators(
                        &format!("btc-d1-m1-{window}"),
                        &format!("btc-d1-m1-{window}-rev1"),
                        "btc_d1_sma_with_m1_sma",
                        vec![
                            source_ref_indicator(
                                "btc_d1_sma7",
                                PolicyIndicatorKind::Sma {
                                    window: 7,
                                    series: backcraft_contracts::PolicySeries::Close,
                                },
                                None,
                                None,
                            ),
                            source_ref_indicator(
                                "btc_m1_sma",
                                PolicyIndicatorKind::Sma {
                                    window,
                                    series: backcraft_contracts::PolicySeries::Close,
                                },
                                Some(CandleInterval::M1),
                                None,
                            ),
                        ],
                    )
                    .definition,
                },
                ts("2025-01-10T00:00:00Z"),
            )?
            .snapshot
            .reference;
        for started_at in [ts("2025-01-10T00:00:30Z"), ts("2025-01-10T23:59:30Z")] {
            let write = paper_start_write_for_interval(
                &format!("paper-bound-clock-{window}-{}", started_at.0.timestamp()),
                policy_ref.clone(),
                CandleInterval::D1,
                "KRW-BTC",
            )?;
            match (store.paper_write(&write, started_at), expected) {
                (Ok(started), None) => {
                    assert_eq!(started.session.state, PaperSessionState::Running);
                }
                (Err(LabError::ResourceLimit(message)), Some(expected)) => {
                    assert_eq!(message, expected);
                }
                (outcome, expected) => panic!(
                    "window {window} at {started_at:?}: expected {expected:?}, got {:?}",
                    outcome.map(|response| response.session.state)
                ),
            }
        }
    }
    Ok(())
}

/// A rules session that buys, then exits by rule `exit_net_stop` once the close
/// falls under 90; returns its id after the exit fill is saved.
fn closed_by_rule_session(
    store: &mut crate::storage::Store,
) -> Result<PaperSessionId, Box<dyn std::error::Error>> {
    let started = ts("2025-01-02T00:00:00Z");
    let mut definition = rules_revision_with_indicators(
        "exit-rule-policy",
        "exit-rule-policy-r1",
        "exit_rule",
        vec![source_ref_indicator(
            "close",
            PolicyIndicatorKind::Close,
            None,
            None,
        )],
    )
    .definition;
    let PolicyProgram::Rules { program } = &mut definition.program;
    let close_below = |rule: &str, limit: f64, weight: f64| PolicyRule {
        id: rule.into(),
        condition: BoolExpr::Compare {
            comparison: if weight == 0.0 {
                CompareOp::Lt
            } else {
                CompareOp::Gt
            },
            left: NumericExpr::Indicator { id: "close".into() },
            right: NumericExpr::Constant { value: limit },
        },
        target: PolicyTarget::Weight {
            value: NumericExpr::Constant { value: weight },
        },
    };
    program.rules = vec![
        close_below("exit_net_stop", 90.0, 0.0),
        close_below("enter_trend", 0.0, 1.0),
    ];
    let policy_ref = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("exit-rule-policy-create")?,
                definition,
            },
            started,
        )?
        .snapshot
        .reference;
    let created = store.paper_write(
        &paper_start_write_for_interval(
            "exit-rule-session",
            policy_ref,
            CandleInterval::H1,
            "KRW-BTC",
        )?,
        started,
    )?;
    let id = created.session.session_id;
    let bars = h1_history(
        "exit-rule",
        started,
        &["100", "100", "100", "80", "80", "80", "80", "80"],
    );
    let now = bars.last().expect("fixture bars").candle.close_time_utc;
    reconcile_bars(store, bars, now, "exit-rule")?;
    Ok(id)
}

#[test]
fn review_page_names_the_exit_rule_of_each_closed_episode() -> Result<(), Box<dyn std::error::Error>>
{
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let id = closed_by_rule_session(&mut store)?;
    let full = store.paper_review_events_with_exits(&id, None, None, 100)?;
    let (close_event, episode) = full
        .page
        .items
        .iter()
        .find_map(|event| {
            event
                .episodes
                .iter()
                .find(|episode| episode.status == backcraft_contracts::EpisodeStatus::Closed)
                .map(|episode| (event, episode))
        })
        .ok_or("fixture closes an episode")?;
    // The core read stays exit-free for internal callers.
    assert!(
        store
            .paper_review_events(&id, None, None, 100)?
            .episode_exits
            .is_empty()
    );
    assert_eq!(full.episode_exits.len(), 1);
    assert_eq!(full.episode_exits[0].episode_id, episode.episode_id);
    assert_eq!(
        full.episode_exits[0].strategy_exit_rule_id.as_deref(),
        Some("exit_net_stop")
    );
    // The engine saves a decision with its order and fills in one event, so a
    // page cut cannot split them; prove the read does not lean on the page anyway.
    let mut stripped = full.page.clone();
    for event in &mut stripped.items {
        event.signals.clear();
        event.orders.clear();
        event.order_events.clear();
        event.fills.clear();
    }
    assert_eq!(
        super::review::paper_episode_exits(&store.connection, &id, &stripped)?,
        full.episode_exits
    );
    // A page without the closing event carries no exit.
    let early =
        store.paper_review_events_with_exits(&id, None, Some(close_event.sequence - 1), 100)?;
    assert!(early.episode_exits.is_empty());
    let single = store.paper_review_events_with_exits(
        &id,
        Some(close_event.sequence - 1),
        Some(full.as_of_sequence),
        1,
    )?;
    assert_eq!(single.episode_exits, full.episode_exits);
    // A missing signal row omits the entry; the page itself still reads.
    let signal_id = full.episode_exits[0]
        .closing_signal_id
        .clone()
        .ok_or("closing signal")?;
    let signal_event: String = store.connection.query_row(
        "SELECT event_json FROM paper_session_events WHERE session_id=?1 AND sequence=?2",
        rusqlite::params![id.as_str(), i64::try_from(close_event.sequence)?],
        |row| row.get(0),
    )?;
    let mut event: serde_json::Value = serde_json::from_str(&signal_event)?;
    event["signals"]
        .as_array_mut()
        .ok_or("signals")?
        .retain(|signal| signal["signal_id"] != signal_id.as_str());
    store.connection.execute(
        "UPDATE paper_session_events SET event_json=?3 WHERE session_id=?1 AND sequence=?2",
        rusqlite::params![
            id.as_str(),
            i64::try_from(close_event.sequence)?,
            event.to_string()
        ],
    )?;
    let degraded =
        store.paper_review_events_with_exits(&id, None, Some(full.as_of_sequence), 100)?;
    assert!(degraded.episode_exits.is_empty());
    assert_eq!(degraded.page.items.len(), full.page.items.len());
    store.close()?;
    Ok(())
}

#[test]
fn review_cursor_alone_continues_the_fenced_view_after_an_append()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let id = closed_by_rule_session(&mut store)?;
    let fenced = store.paper_review_events(&id, None, None, 100)?;
    let first = store.paper_review_events(&id, None, None, 2)?;
    let cursor = first.page.next_cursor.clone().ok_or("cursor")?;
    assert_eq!(cursor.as_of_sequence, Some(fenced.as_of_sequence));
    // New events land after the fence was taken.
    let bars = h1_history("exit-rule-late", ts("2025-01-02T08:00:00Z"), &["80", "80"]);
    let now = bars.last().expect("late bars").candle.close_time_utc;
    reconcile_bars(&mut store, bars, now, "exit-rule-late")?;
    assert!(
        store
            .paper_review_events(&id, None, None, 1)?
            .as_of_sequence
            > fenced.as_of_sequence
    );
    let mut seen = first
        .page
        .items
        .iter()
        .map(|e| e.sequence)
        .collect::<Vec<_>>();
    let mut next = Some(cursor);
    while let Some(cursor) = next {
        // Only what the cursor itself carries.
        let page =
            store.paper_review_events(&id, Some(cursor.sequence), cursor.as_of_sequence, 2)?;
        assert_eq!(page.as_of_sequence, fenced.as_of_sequence);
        seen.extend(page.page.items.iter().map(|e| e.sequence));
        next = page.page.next_cursor;
    }
    assert_eq!(
        seen,
        fenced
            .page
            .items
            .iter()
            .map(|e| e.sequence)
            .collect::<Vec<_>>()
    );
    store.close()?;
    Ok(())
}

#[test]
fn review_exits_resolve_across_thousands_of_events() -> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let started = ts("2025-01-02T00:00:00Z");
    let mut definition = rules_revision_with_indicators(
        "exit-many-policy",
        "exit-many-policy-r1",
        "exit_many",
        vec![source_ref_indicator(
            "close",
            PolicyIndicatorKind::Close,
            None,
            None,
        )],
    )
    .definition;
    let PolicyProgram::Rules { program } = &mut definition.program;
    let rule = |id: &str, comparison, limit, weight| PolicyRule {
        id: id.into(),
        condition: BoolExpr::Compare {
            comparison,
            left: NumericExpr::Indicator { id: "close".into() },
            right: NumericExpr::Constant { value: limit },
        },
        target: PolicyTarget::Weight {
            value: NumericExpr::Constant { value: weight },
        },
    };
    program.rules = vec![
        rule("exit_net_stop", CompareOp::Lt, 90.0, 0.0),
        rule("enter_trend", CompareOp::Gt, 0.0, 1.0),
    ];
    let policy_ref = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("exit-many-policy-create")?,
                definition,
            },
            started,
        )?
        .snapshot
        .reference;
    let id = store
        .paper_write(
            &paper_start_write_for_interval(
                "exit-many-session",
                policy_ref,
                CandleInterval::H1,
                "KRW-BTC",
            )?,
            started,
        )?
        .session
        .session_id;
    let cycle = ["100", "100", "100", "80", "80", "80", "80", "80"];
    let prices = cycle.repeat(400);
    let bars = h1_history("exit-many", started, &prices);
    let now = bars.last().expect("fixture bars").candle.close_time_utc;
    reconcile_bars(&mut store, bars, now, "exit-many")?;
    let fence = store
        .paper_review_events(&id, None, None, 1)?
        .as_of_sequence;
    assert!(fence >= 3000, "events: {fence}");
    let (mut closed, mut exits, mut after) = (0_usize, 0_usize, None);
    loop {
        let page = store.paper_review_events_with_exits(&id, after, Some(fence), 100)?;
        let closed_here = page
            .page
            .items
            .iter()
            .flat_map(|event| &event.episodes)
            .filter(|episode| episode.status == backcraft_contracts::EpisodeStatus::Closed)
            .count();
        assert_eq!(page.episode_exits.len(), closed_here);
        assert!(page.episode_exits.iter().all(|exit| {
            exit.closing_signal_id.is_some()
                && exit.strategy_exit_rule_id.as_deref() == Some("exit_net_stop")
        }));
        closed += closed_here;
        exits += page.episode_exits.len();
        match page.page.next_cursor {
            Some(next) => after = Some(next.sequence),
            None => break,
        }
    }
    assert!(closed >= 100, "closed episodes: {closed}");
    assert_eq!(closed, exits);
    store.close()?;
    Ok(())
}

/// Warm-up digests depend on which revision of a slot is read, and in what order.
#[test]
fn bars_up_to_returns_revisions_of_one_slot_in_insertion_order()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = Store::open(&root.0)?;
    let revisions = ["101", "102", "103"].map(|close| {
        let open_at = "2026-10-01T00:00:00Z";
        candle_obs("r", "KRW-BTC", CandleInterval::M1, open_at, "100", close)
    });
    let transaction = store.connection.transaction()?;
    for revision in &revisions {
        crate::storage::market::observation::insert_observation(&transaction, revision)?;
    }
    transaction.commit()?;
    for limit in [1, 2, 3] {
        let bars = super::load_completed_bars_up_to(
            &store.connection,
            &MarketId::parse_upbit("KRW-BTC")?,
            CandleInterval::M1,
            None,
            ts("2026-10-01T00:01:00Z"),
            limit,
        )?;
        assert_eq!(bars, revisions[..limit]);
    }
    store.close()?;
    Ok(())
}

/// Row readback and tamper hooks the session tests above use to corrupt and
/// restore persisted paper state.
impl Store {
    fn paper_checkpoints_for_test(
        &self,
        session_id: &PaperSessionId,
    ) -> Result<Vec<PaperMarketCheckpoint>, LabError> {
        load_session_checkpoints(&self.connection, session_id)
    }

    fn paper_tamper_market_cash_total_for_test(
        &self,
        session_id: &PaperSessionId,
        market: &MarketId,
    ) -> Result<(), LabError> {
        let mut view = load_session_view(&self.connection, session_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("unknown paper session: {}", session_id.as_str()))
        })?;
        let snapshot = view
            .markets
            .iter_mut()
            .find(|snapshot| &snapshot.market == market)
            .ok_or_else(|| LabError::InvalidConfig(format!("unknown market: {}", market.code())))?;
        let changed = snapshot
            .cash_total
            .get()
            .checked_add(rust_decimal::Decimal::ONE)
            .ok_or_else(|| LabError::ResourceLimit("test cash tamper overflow".into()))?;
        snapshot.cash_total = backcraft_contracts::QuoteAmount::new(changed)?;
        let json = serde_json::to_string(&view).map_err(json_error)?;
        self.connection
            .execute(
                "UPDATE paper_sessions SET view_json=?1 WHERE session_id=?2",
                params![json, session_id.as_str()],
            )
            .map_err(sql_error)?;
        Ok(())
    }

    fn paper_restore_session_view_for_test(
        &self,
        session_id: &PaperSessionId,
        view: &PaperSessionView,
    ) -> Result<(), LabError> {
        let mut view = view.clone();
        for market in &mut view.markets {
            market.verification = backcraft_paper::paper::default_paper_verification();
        }
        let json = serde_json::to_string(&view).map_err(json_error)?;
        self.connection
            .execute(
                "UPDATE paper_sessions SET view_json=?1 WHERE session_id=?2",
                params![json, session_id.as_str()],
            )
            .map_err(sql_error)?;
        Ok(())
    }

    fn paper_restore_events_for_test(
        &self,
        session_id: &PaperSessionId,
        events: &[PaperSessionEvent],
    ) -> Result<(), LabError> {
        for event in events {
            let json = serde_json::to_string(event).map_err(json_error)?;
            let changed = self
                .connection
                .execute(
                    "UPDATE paper_session_events SET event_json=?1 \
                     WHERE session_id=?2 AND sequence=?3",
                    params![json, session_id.as_str(), u64_to_i64(event.sequence)?],
                )
                .map_err(sql_error)?;
            if changed != 1 {
                return Err(LabError::DataCorrupt(
                    "test event restore did not find exactly one SQL row".into(),
                ));
            }
        }
        Ok(())
    }

    fn paper_tamper_first_fill_fee_for_test(
        &self,
        session_id: &PaperSessionId,
    ) -> Result<MarketId, LabError> {
        let event = self.mutate_first_event_for_test(session_id, |event| {
            let Some(fill) = event.fills.first_mut() else {
                return Ok(false);
            };
            let changed = fill
                .fee
                .get()
                .checked_add(rust_decimal::Decimal::ONE)
                .ok_or_else(|| LabError::ResourceLimit("test fee tamper overflow".into()))?;
            fill.fee = backcraft_contracts::QuoteAmount::new(changed)?;
            Ok(true)
        })?;
        event
            .fills
            .first()
            .map(|fill| fill.context.market.clone())
            .ok_or_else(|| LabError::DataCorrupt("fee tamper did not alter a fill".into()))
    }

    fn paper_tamper_first_fill_source_for_test(
        &self,
        session_id: &PaperSessionId,
    ) -> Result<MarketId, LabError> {
        let event = self.mutate_first_event_for_test(session_id, |event| {
            let Some(fill) = event.fills.first_mut() else {
                return Ok(false);
            };
            fill.liquidity_source_bar_id = ObservationId::new("obs-missing-from-test-db")?;
            Ok(true)
        })?;
        event
            .fills
            .first()
            .map(|fill| fill.context.market.clone())
            .ok_or_else(|| LabError::DataCorrupt("source tamper did not alter a fill".into()))
    }

    fn paper_tamper_first_event_sequence_for_test(
        &self,
        session_id: &PaperSessionId,
    ) -> Result<(), LabError> {
        self.mutate_first_event_for_test(session_id, |event| {
            event.sequence = event
                .sequence
                .checked_add(1_000_000)
                .ok_or_else(|| LabError::ResourceLimit("test sequence tamper overflow".into()))?;
            Ok(true)
        })?;
        Ok(())
    }

    fn mutate_first_event_for_test(
        &self,
        session_id: &PaperSessionId,
        mut mutate: impl FnMut(&mut PaperSessionEvent) -> Result<bool, LabError>,
    ) -> Result<PaperSessionEvent, LabError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT sequence, event_json FROM paper_session_events \
                 WHERE session_id=?1 ORDER BY sequence ASC",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map([session_id.as_str()], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        drop(statement);
        for (sql_sequence, json) in rows {
            let mut event: PaperSessionEvent = serde_json::from_str(&json).map_err(|error| {
                LabError::DataCorrupt(format!("test event JSON is invalid: {error}"))
            })?;
            if !mutate(&mut event)? {
                continue;
            }
            let json = serde_json::to_string(&event).map_err(json_error)?;
            let changed = self
                .connection
                .execute(
                    "UPDATE paper_session_events SET event_json=?1 \
                     WHERE session_id=?2 AND sequence=?3",
                    params![json, session_id.as_str(), sql_sequence],
                )
                .map_err(sql_error)?;
            if changed != 1 {
                return Err(LabError::DataCorrupt(
                    "test event mutation did not find exactly one SQL row".into(),
                ));
            }
            return Ok(event);
        }
        Err(LabError::DataCorrupt(
            "test fixture has no event matching requested mutation".into(),
        ))
    }
}

fn create_orderbook_vwap_test_policy(
    store: &mut Store,
    started_at: UtcTimestamp,
) -> Result<PolicyRevisionRef, Box<dyn std::error::Error>> {
    use backcraft_contracts::{
        PolicyDefinition, PolicyRule, PolicySignalExpiry, PolicyTarget, RulesProgram,
    };
    let definition = PolicyDefinition {
        schema_version: backcraft_contracts::POLICY_SCHEMA_VERSION.into(),
        name: "orderbook_vwap_test_policy".into(),
        description: "Buy when close >= 10000, exit when close < 10000".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                indicators: vec![PolicyIndicator {
                    id: "px".into(),
                    indicator: PolicyIndicatorKind::Close,
                    source_interval: None,
                    source_market: None,
                }],
                states: Vec::new(),
                rules: vec![
                    PolicyRule {
                        id: "enter".into(),
                        condition: BoolExpr::Compare {
                            comparison: CompareOp::Gte,
                            left: NumericExpr::Indicator { id: "px".into() },
                            right: NumericExpr::Constant { value: 10_000.0 },
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 1.0 },
                        },
                    },
                    PolicyRule {
                        id: "exit".into(),
                        condition: BoolExpr::Compare {
                            comparison: CompareOp::Lt,
                            left: NumericExpr::Indicator { id: "px".into() },
                            right: NumericExpr::Constant { value: 10_000.0 },
                        },
                        target: PolicyTarget::Weight {
                            value: NumericExpr::Constant { value: 0.0 },
                        },
                    },
                ],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
                condition_roles: Vec::new(),
            },
        },
    };
    Ok(store
        .write_policy(
            &backcraft_contracts::PolicyWrite::Create {
                request_id: RequestId::new("paper-ob-vwap-policy")?,
                definition,
            },
            started_at,
        )?
        .snapshot
        .reference)
}

fn synthetic_orderbook_snapshot(
    market: &MarketId,
    now: UtcTimestamp,
    levels: &[(i64, i64, i64, i64)],
) -> Result<backcraft_contracts::OrderbookSnapshot, Box<dyn std::error::Error>> {
    use backcraft_contracts::{MarketDataOrigin, OrderbookSnapshot, OrderbookUnit, PriceKrw};
    let total_ask: i64 = levels.iter().map(|(_, _, a, _)| *a).sum();
    let total_bid: i64 = levels.iter().map(|(_, _, _, b)| *b).sum();
    let units = levels
        .iter()
        .map(|(ap, bp, asz, bsz)| {
            Ok(OrderbookUnit {
                ask_price: PriceKrw::new(Decimal::from(*ap))?,
                bid_price: PriceKrw::new(Decimal::from(*bp))?,
                ask_size: AssetQuantity::new(Decimal::from(*asz))?,
                bid_size: AssetQuantity::new(Decimal::from(*bsz))?,
            })
        })
        .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;
    Ok(OrderbookSnapshot::build_validated(
        market.clone(),
        now,
        now,
        AssetQuantity::new(Decimal::from(total_ask))?,
        AssetQuantity::new(Decimal::from(total_bid))?,
        units,
        MarketDataOrigin::SyntheticTestOnly,
    )?)
}

fn start_orderbook_paper_session(
    store: &mut Store,
    request_id: &str,
    policy_ref: PolicyRevisionRef,
    market: &MarketId,
    realistic: &backcraft_contracts::PaperScenarioPreset,
    orderbook_execution: backcraft_contracts::PaperOrderbookExecutionPolicy,
    started_at: UtcTimestamp,
) -> Result<backcraft_contracts::PaperSessionId, Box<dyn std::error::Error>> {
    Ok(store
        .paper_write(
            &PaperSessionWrite::Start {
                request_id: RequestId::new(request_id)?,
                policy_ref,
                decision_interval: CandleInterval::H1,
                execution_resolution: CandleInterval::H1,
                latency_ms: 0,
                execution: realistic.execution.clone(),
                orderbook_execution: Some(orderbook_execution),
                markets: vec![PaperMarketStart {
                    market: market.clone(),
                    initial_cash: realistic.initial_cash,
                    costs: realistic.costs.clone(),
                    market_rules: realistic.market_rules.clone(),
                }],
            },
            started_at,
        )?
        .session
        .session_id)
}

fn assert_upbit_realistic_preset(
    options: &backcraft_contracts::PaperSessionStartOptions,
) -> &backcraft_contracts::PaperScenarioPreset {
    assert_eq!(options.scenario_presets.len(), 2);
    assert_eq!(
        options.scenario_presets[0].preset_id,
        "repository-synthetic-baseline"
    );
    assert!(options.scenario_presets[0].orderbook_execution.is_none());
    let realistic = &options.scenario_presets[1];
    assert_eq!(realistic.preset_id, "upbit-krw-spot-realistic");
    assert_eq!(realistic.initial_cash.get(), Decimal::from(1_000_000));
    assert_eq!(realistic.costs.buy_fee_bps.get(), Decimal::from(5));
    assert_eq!(realistic.costs.sell_fee_bps.get(), Decimal::from(5));
    assert!(realistic.orderbook_execution.is_some());
    let backcraft_contracts::PaperMarketRuleScenario::SimulatedScenario {
        min_notional,
        quantity_step,
        ticks,
        ..
    } = &realistic.market_rules;
    assert_eq!(min_notional.get(), Decimal::from(5_000));
    assert_eq!(quantity_step.get(), Decimal::new(1, 8));
    assert_eq!(ticks.len(), 11);
    realistic
}

#[test]
fn paper_realistic_upbit_preset_and_orderbook_vwap_buy_sell_fills()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_contracts::PaperOrderbookExecutionPolicy;
    use std::collections::BTreeMap;

    let root = crate::storage::test_support::TempRoot::new("paper-orderbook-vwap");
    let mut store = Store::open(&root.0)?;

    // 1. Verify start_options exposes both repository-synthetic-baseline[0] and upbit-krw-spot-realistic[1].
    let options = store.paper_start_options()?;
    let realistic = assert_upbit_realistic_preset(&options);

    let started_at = ts("2025-02-01T09:00:00Z");
    let policy_ref = create_orderbook_vwap_test_policy(&mut store, started_at)?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let session_id = start_orderbook_paper_session(
        &mut store,
        "paper-ob-vwap-start",
        policy_ref,
        &market,
        realistic,
        PaperOrderbookExecutionPolicy {
            max_orderbook_age_seconds: 15,
            max_spread_bps: Some(BasisPoints::new(Decimal::from(150))?),
            max_estimated_slippage_bps: Some(BasisPoints::new(Decimal::from(300))?),
        },
        started_at,
    )?;
    assert_eq!(
        store.active_orderbook_paper_markets()?,
        vec![market.clone()]
    );

    // Bar 1 closes at 10:00Z with close = 10_000; reconcile at 10:00:05Z with 2-level ask book.
    let bar1 = candle_obs_at(
        "paper-ob-bar1",
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-02-01T09:00:00Z"),
        "10000",
        "10000",
    );
    let now1 = ts("2025-02-01T10:00:05Z");
    let batch1 = synthetic_store_batch(&store, vec![bar1.clone()], now1, "ob bar 1")?;
    let book1 = synthetic_orderbook_snapshot(
        &market,
        now1,
        &[(10_100, 10_000, 50, 50), (10_300, 9_800, 100, 100)],
    )?;
    store.reconcile_running_paper_sessions_with_orderbooks(
        &[batch1],
        &BTreeMap::from([(market.clone(), book1)]),
        now1,
    )?;
    let after_buy = store.paper_get_session(&session_id, now1)?.session;
    assert_eq!(after_buy.markets[0].fill_count, 1);
    assert!(after_buy.markets[0].quantity.get() > Decimal::ZERO);
    assert_eq!(
        after_buy.markets[0].verification.status,
        PaperVerificationStatus::Pass
    );
    let buy_events = store.paper_list_events(&session_id, None, 20)?;
    let buy_fill = buy_events
        .items
        .iter()
        .flat_map(|e| e.fills.iter())
        .next()
        .ok_or("expected immediate buy fill")?;
    assert_eq!(
        buy_fill.context.accounting_event_time,
        bar1.candle.close_time_utc
    );
    assert!(
        buy_fill.price.get() > Decimal::from(10_100)
            && buy_fill.price.get() < Decimal::from(10_300)
    );
    assert_eq!(
        buy_fill.liquidity_role_assumption,
        "TAKER_REALTIME_ORDERBOOK_VWAP"
    );

    // Bar 2 closes at 11:00Z with close = 9_000 (triggers Sell exit); wide spread must NOT block Sell exit.
    let bar2 = candle_obs_at(
        "paper-ob-bar2",
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-02-01T10:00:00Z"),
        "9000",
        "9000",
    );
    let now2 = ts("2025-02-01T11:00:05Z");
    let batch2 = synthetic_store_batch(&store, vec![bar2], now2, "ob bar 2")?;
    let wide_sell_book = synthetic_orderbook_snapshot(
        &market,
        now2,
        &[(12_000, 9_000, 50, 50), (12_500, 8_800, 100, 100)],
    )?;
    store.reconcile_running_paper_sessions_with_orderbooks(
        &[batch2],
        &BTreeMap::from([(market, wide_sell_book)]),
        now2,
    )?;
    let after_sell = store.paper_get_session(&session_id, now2)?.session;
    assert_eq!(after_sell.markets[0].fill_count, 2);
    assert_eq!(after_sell.markets[0].quantity.get(), Decimal::ZERO);
    assert_eq!(
        after_sell.markets[0].verification.status,
        PaperVerificationStatus::Pass
    );
    Ok(())
}

#[test]
fn paper_orderbook_spread_guard_and_catchup_causality_fail_closed()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_contracts::PaperOrderbookExecutionPolicy;
    use std::collections::BTreeMap;

    let root = crate::storage::test_support::TempRoot::new("paper-orderbook-guards");
    let mut store = Store::open(&root.0)?;
    let options = store.paper_start_options()?;
    let realistic = &options.scenario_presets[1];
    let started_at = ts("2025-02-01T11:00:00Z");
    let policy_ref = create_orderbook_vwap_test_policy(&mut store, started_at)?;
    let market = MarketId::parse_upbit("KRW-BTC")?;

    // Strict max_spread_bps = 10 rejects wide-spread Buy entry.
    let strict_id = start_orderbook_paper_session(
        &mut store,
        "paper-ob-strict-spread",
        policy_ref.clone(),
        &market,
        realistic,
        PaperOrderbookExecutionPolicy {
            max_orderbook_age_seconds: 15,
            max_spread_bps: Some(BasisPoints::new(Decimal::from(10))?),
            max_estimated_slippage_bps: None,
        },
        started_at,
    )?;
    let bar3 = candle_obs_at(
        "paper-ob-bar3",
        "KRW-BTC",
        CandleInterval::H1,
        started_at,
        "10000",
        "10000",
    );
    let now3 = ts("2025-02-01T12:00:05Z");
    let batch3 = synthetic_store_batch(&store, vec![bar3], now3, "ob bar 3")?;
    let wide_buy_book = synthetic_orderbook_snapshot(&market, now3, &[(10_200, 10_000, 100, 100)])?;
    store.reconcile_running_paper_sessions_with_orderbooks(
        &[batch3],
        &BTreeMap::from([(market.clone(), wide_buy_book)]),
        now3,
    )?;
    let strict_after = store.paper_get_session(&strict_id, now3)?.session;
    assert_eq!(strict_after.markets[0].fill_count, 0);
    assert_eq!(
        strict_after.markets[0].verification.status,
        PaperVerificationStatus::Pass
    );

    // Historical catch-up bar (closed 10 minutes ago) ignores live orderbook and awaits causal NextBarOpen.
    let catchup_id = start_orderbook_paper_session(
        &mut store,
        "paper-ob-catchup",
        policy_ref,
        &market,
        realistic,
        PaperOrderbookExecutionPolicy::default(),
        ts("2025-02-01T12:00:00Z"),
    )?;
    let bar4 = candle_obs_at(
        "paper-ob-bar4",
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-02-01T12:00:00Z"),
        "10000",
        "10000",
    );
    let late_now = ts("2025-02-01T13:10:00Z");
    let batch4 = synthetic_store_batch(&store, vec![bar4], late_now, "ob catchup bar 4")?;
    let fresh_late_book =
        synthetic_orderbook_snapshot(&market, late_now, &[(10_010, 10_000, 100, 100)])?;
    store.reconcile_running_paper_sessions_with_orderbooks(
        &[batch4],
        &BTreeMap::from([(market, fresh_late_book)]),
        late_now,
    )?;
    let catchup_after = store.paper_get_session(&catchup_id, late_now)?.session;
    assert_eq!(
        catchup_after.markets[0].fill_count, 0,
        "historical catch-up bar must never leak current live orderbook backward into past bar"
    );
    Ok(())
}
