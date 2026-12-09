use super::*;
use crate::contracts::{
    BoolExpr, CandleRecord, CompareOp, DeleteBlockerClass, DeleteResource, NumericExpr,
    PaperCommandOutcome, PaperMarketStart, PaperSessionState, PaperSessionView, PaperSessionWrite,
    PolicyDefinition, PolicyId, PolicyIndicator, PolicyIndicatorKind, PolicyOrigin, PolicyProgram,
    PolicyRevisionId, PolicyRule, PolicySignalExpiry, PolicyTarget, PolicyWrite, RulesProgram,
    StateParameters, StrategyKind, StrategySpec,
};

fn dec(value: &str) -> Decimal {
    value.parse().expect("valid decimal")
}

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
        store.seed_builtin_policies_once(
            &crate::contracts::builtin_policy_definitions()?,
            started,
        )?;
        let policy = store
            .paper_start_options()?
            .policy_options
            .into_iter()
            .find(|option| option.family == StrategyKind::BuyAndHold && option.supported)
            .expect("supported buy-and-hold fixture policy");
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let created = store.paper_write(
            &PaperSessionWrite::Start {
                request_id: RequestId::new("engine-recorded-buy")?,
                policy_ref: policy.reference,
                decision_interval: CandleInterval::H1,
                execution_resolution: CandleInterval::H1,
                latency_ms: 0,
                execution: ExecutionPolicy::NextBarOpen {
                    participation_cap: Weight::new(Decimal::ONE)?,
                },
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
        store.step_paper_session_bars(id, &market, &bars, &BTreeMap::new(), now)?;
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
                .decision_trace
                .as_ref()
                .is_some_and(|trace| trace.iter().any(|condition| condition.evidence.is_some()))
        );
        let stored_json = serde_json::to_value(signal)?;
        assert_eq!(stored_json["actual_weight_at_decision"], "0");
        assert!(stored_json["decision_trace"][0]["evidence"].is_object());
        let review = store.paper_review_decision(&crate::contracts::PaperReviewSelection {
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
            crate::contracts::RecordedDecisionAction::Buy
        );
        assert_eq!(
            explanation.actual_weight_at_decision,
            Some(Weight::new(Decimal::ZERO)?)
        );
        assert_eq!(
            explanation.condition_trace_capture,
            crate::contracts::SavedFactCaptureStatus::Captured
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
                        .find(|signal| signal.outcome == crate::contracts::SignalOutcome::NoAction)
                        .map(|signal| (event, signal))
                })
                .expect("engine recorded the later no-rebalance decision");
            let hold = store
                .paper_review_decision(&crate::contracts::PaperReviewSelection {
                    session_id: id.clone(),
                    event_sequence: hold_event.sequence,
                    as_of_sequence: before.as_of_sequence,
                    signal_id: Some(hold_signal.signal_id.clone()),
                })?
                .recorded_decision
                .expect("saved no-buy explanation");
            assert_eq!(
                hold.strategy_action,
                crate::contracts::RecordedDecisionAction::Hold
            );
            assert_eq!(
                hold.execution_state,
                crate::contracts::RecordedExecutionState::NoOrder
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
    let started = ts("2025-01-05T12:00:30Z");
    let definition = rules_revision_with_indicators(
        "preparation-policy",
        "preparation-revision",
        "preparation",
        vec![PolicyIndicator {
            id: "h1_ema".into(),
            indicator: PolicyIndicatorKind::Ema { window: 2 },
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
    let before = store.paper_checkpoint_digests_for_test(id)?;
    let bar = candle_obs(
        "preparation",
        "KRW-BTC",
        CandleInterval::M5,
        "2025-01-05T12:00:00Z",
        "100",
        "100",
    );
    let now = ts("2025-01-05T12:06:00Z");
    let waiting = store.step_paper_session_bars(
        id,
        &market,
        std::slice::from_ref(&bar),
        &BTreeMap::new(),
        now,
    )?;
    assert_eq!(waiting.last_evaluated_at, created.session.last_evaluated_at);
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
        Some(crate::contracts::DecisionPreparationStatus::AwaitingPolicySources)
    );
    let repeated = store.step_paper_session_bars(
        id,
        &market,
        std::slice::from_ref(&bar),
        &BTreeMap::new(),
        now,
    )?;
    assert_eq!(repeated.sequence, waiting.sequence);
    assert_eq!(store.paper_checkpoint_digests_for_test(id)?, before);
    let sources = btc_sources([(
        CandleInterval::H1,
        constant_bars(
            "preparation-source",
            ts("2025-01-05T10:00:00Z"),
            2,
            CandleInterval::H1,
            "100",
        ),
    )]);
    let ready =
        store.step_paper_session_bars(id, &market, std::slice::from_ref(&bar), &sources, now)?;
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
    use crate::contracts::{PaperSessionQuery, PaperSessionReviewPage};

    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let now = ts("2025-01-02T00:00:00Z");
    store.seed_builtin_policies_once(&crate::contracts::builtin_policy_definitions()?, now)?;
    let policies = store
        .paper_start_options()?
        .policy_options
        .into_iter()
        .filter(|p| p.supported)
        .take(2)
        .collect::<Vec<_>>();
    assert_eq!(policies.len(), 2);
    assert_ne!(policies[0].reference, policies[1].reference);
    for (index, policy) in policies.iter().enumerate() {
        let write = PaperSessionWrite::Start {
            request_id: RequestId::new(format!("review-fixture-{index}"))?,
            policy_ref: policy.reference.clone(),
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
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
        let bars = (0..3)
            .map(|hour| {
                candle_obs_at(
                    "review",
                    "KRW-ADA",
                    CandleInterval::H1,
                    UtcTimestamp(now.0 + chrono::Duration::hours(hour)),
                    "100",
                    "110",
                )
            })
            .collect::<Vec<_>>();
        let later = bars.last().expect("bars").candle.close_time_utc;
        store.step_paper_session_bars(session_id, &market, &bars, &BTreeMap::new(), later)?;
        let before = paper_store_test_snapshot(&store, session_id, later)?;
        let first = store.paper_review_events(session_id, None, None, 1)?;
        let repeated = store.paper_review_events(session_id, None, None, 1)?;
        for event_sequence in 1..=3 {
            let selection = crate::contracts::PaperReviewSelection {
                session_id: session_id.clone(),
                event_sequence,
                as_of_sequence: 3,
                signal_id: None,
            };
            let review = store.paper_review_decision(&selection)?;
            assert_eq!(review.event.sequence, event_sequence);
            assert_eq!(review.policy.reference, policy.reference);
            assert_eq!(review.configuration.policy_ref, policy.reference);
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
                .paper_review_decision(&crate::contracts::PaperReviewSelection {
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
        assert_eq!(first.configuration.policy_ref, policy.reference);
        assert_eq!(first.mode, crate::contracts::PaperSessionMode::Simulated);
        assert_eq!(first.configuration.markets[0].market, market);
        assert_eq!(first.page.total_count, 3);
        assert_eq!(first.as_of_sequence, 3);
        let value = serde_json::to_value(&first)?;
        let decoded: PaperSessionReviewPage = serde_json::from_value(value.clone())?;
        assert_eq!(serde_json::to_value(decoded)?, value);
        if index == 0
            && let Ok(path) = std::env::var("BACKCRAFT_REVIEW_FIXTURE_OUT")
        {
            let full = store.paper_review_events(session_id, None, Some(3), 100)?;
            std::fs::write(path, serde_json::to_vec_pretty(&full)?)?;
        }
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
    let legacy = serde_json::json!({"action":"events", "session_id":"fixture-session", "after_sequence":null,"limit":1});
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<PaperSessionQuery>(legacy.clone())?)?,
        legacy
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
    store.seed_builtin_policies_once(&crate::contracts::builtin_policy_definitions()?, now)?;
    let policy = store
        .paper_start_options()?
        .policy_options
        .into_iter()
        .find(|p| p.supported)
        .expect("policy");
    let created = store.paper_write(
        &PaperSessionWrite::Start {
            request_id: RequestId::new("fractional-review")?,
            policy_ref: policy.reference,
            decision_interval: CandleInterval::H1,
            execution_resolution: CandleInterval::H1,
            latency_ms: 0,
            execution: ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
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
    let decoded: crate::contracts::PaperSessionReviewPage = serde_json::from_value(value.clone())?;
    assert_eq!(serde_json::to_value(decoded)?, value);
    let legacy: crate::contracts::PolicyTrace = serde_json::from_value(serde_json::json!({
        "matched_rule_id":null,"state_before":[],"state_after":[],"evidence":null
    }))?;
    assert!(legacy.condition_trace.is_none());
    assert!(legacy.source_provenance.is_none());
    let encoded = serde_json::to_value(legacy)?;
    assert!(encoded.get("condition_trace").is_none());
    assert!(encoded.get("source_provenance").is_none());
    store.close()?;
    Ok(())
}

fn ts(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("valid timestamp")
}

fn candle_obs(
    _label: &str,
    market: &str,
    interval: CandleInterval,
    open_at: &str,
    open: &str,
    close: &str,
) -> CandleObservation {
    let open_time = ts(open_at);
    let close_time = UtcTimestamp(open_time.0 + interval.duration());
    let open_price = PriceKrw::new(dec(open)).expect("valid open");
    let close_price = PriceKrw::new(dec(close)).expect("valid close");
    let candle = CandleRecord {
        market: market.into(),
        interval,
        open_time_utc: open_time,
        close_time_utc: close_time,
        open: open_price,
        high: PriceKrw::new(open_price.get().max(close_price.get())).expect("valid high"),
        low: PriceKrw::new(open_price.get().min(close_price.get())).expect("valid low"),
        close: close_price,
        volume: AssetQuantity::new(dec("100")).expect("valid volume"),
        quote_turnover: QuoteAmount::new(dec("10000000")).expect("valid turnover"),
        completed: true,
    };
    let digest = observation_digest(&candle).expect("valid digest");
    CandleObservation {
        id: ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    }
}

fn candle_obs_at(
    id: &str,
    market: &str,
    interval: CandleInterval,
    open_at: UtcTimestamp,
    open: &str,
    close: &str,
) -> CandleObservation {
    let open_at = open_at.0.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    candle_obs(id, market, interval, &open_at, open, close)
}

#[test]
fn paper_recovery_rejects_a_finalized_cursor_without_its_actual_prior_bar()
-> Result<(), Box<dyn std::error::Error>> {
    let session = PaperSessionId::new("paper-lost-prior")?;
    let mut cp = s1_checkpoint(&session, ts("2025-01-02T10:00:00Z"))?;
    let bar = candle_obs(
        "prior",
        "KRW-BTC",
        CandleInterval::M1,
        "2025-01-02T10:00:00Z",
        "100",
        "100",
    );
    cp.step_bar(&bar, &BTreeMap::new(), None, bar.candle.close_time_utc)?;
    cp.verify_integrity(&session, &cp.market, &cp.policy_ref, cp.initial_cash)?;
    cp.prior_execution_bar = None;
    assert!(matches!(
        cp.verify_integrity(&session, &cp.market, &cp.policy_ref, cp.initial_cash),
        Err(LabError::DataCorrupt(_))
    ));
    Ok(())
}

#[test]
fn paper_catch_up_refuses_unresolved_pending_order_without_changing_checkpoint()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = ts("2025-01-02T00:00:00Z");
    let mut revision = rules_revision_with_indicators(
        "policy-pending-recovery",
        "revision-pending-recovery",
        "pending recovery",
        Vec::new(),
    );
    if let PolicyProgram::Rules { program } = &mut revision.definition.program {
        program.fallback = PolicyTarget::Weight {
            value: NumericExpr::Constant { value: 1.0 },
        };
    }
    revision.reference.definition_digest = ContentHash::of_value(&revision.definition)?;
    let mut checkpoint = PaperMarketCheckpoint::new(
        &PaperSessionId::new("paper-pending-catch-up")?,
        MarketId::parse_upbit("KRW-BTC")?,
        &revision,
        CandleInterval::H1,
        CandleInterval::H1,
        1,
        ExecutionPolicy::PassiveBuy {
            offset_bps: crate::contracts::BasisPoints::new(dec("100"))?,
            penetration_ticks: 1,
            fill_fraction: crate::contracts::PassiveFraction::Full,
            ttl_execution_bars: 1,
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("1000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )?;
    let sources = BTreeMap::new();
    let pre_bars = [
        candle_obs(
            "pre-1",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-01T21:00:00Z",
            "100",
            "100",
        ),
        candle_obs(
            "pre-2",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-01T22:00:00Z",
            "100",
            "100",
        ),
        candle_obs(
            "pre-3",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-01T23:00:00Z",
            "100",
            "110",
        ),
    ];
    checkpoint.warm_up_pre_start(&pre_bars, &sources, None, started_at)?;
    for (open_at, open, close) in [
        ("2025-01-02T00:00:00Z", "110", "115"),
        ("2025-01-02T01:00:00Z", "115", "120"),
    ] {
        let bar = candle_obs("live", "KRW-BTC", CandleInterval::H1, open_at, open, close);
        checkpoint.step_bar(&bar, &sources, None, bar.candle.close_time_utc)?;
    }
    assert!(
        checkpoint.pending.is_some(),
        "fixture must retain a real passive intent"
    );
    let before = checkpoint.checkpoint_digest()?;
    let catch_up = candle_obs(
        "catch-up",
        "KRW-BTC",
        CandleInterval::H1,
        "2025-01-02T02:00:00Z",
        "108",
        "108",
    );
    assert!(matches!(
        checkpoint.catch_up_paused_bars(
            std::slice::from_ref(&catch_up),
            &sources,
            None,
            catch_up.candle.close_time_utc
        ),
        Err(LabError::Conflict(_))
    ));
    assert_eq!(checkpoint.checkpoint_digest()?, before);
    Ok(())
}

fn provider_absence_page(
    store: &mut crate::storage::Store,
    fetched_at: UtcTimestamp,
) -> Result<(crate::contracts::RawObjectRef, Vec<CandleObservation>), LabError> {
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
) -> Result<(crate::contracts::RawObjectRef, Vec<CandleObservation>), LabError> {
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
        origin: crate::contracts::MarketDataOrigin::ExchangeObserved,
        body,
    })?;
    store.catalog_raw(&published.object)?;
    let candles = crate::market_data::decode_candles(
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
    store
        .seed_builtin_policies_once(&crate::contracts::builtin_policy_definitions()?, started_at)?;
    let policy = store
        .paper_start_options()?
        .policy_options
        .into_iter()
        .find(|policy| policy.reference.policy_id.as_str() == "builtin-buy-and-hold")
        .expect("existing builtin fixture")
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
    store.step_paper_session_bars(
        &session_id,
        &market,
        &first_rows[..1],
        &BTreeMap::new(),
        first_at,
    )?;
    if initially_halted {
        let halted = store.step_paper_session_bars(
            &session_id,
            &market,
            &first_rows[1..],
            &BTreeMap::new(),
            first_at,
        )?;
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
        Some(crate::contracts::PaperProviderRecoveryPhase::Completed)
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
        let (_, rows) = provider_page_at_opens(&mut reopened, &[open], fetched)?;
        reopened.step_paper_session_bars(&session_id, &market, &rows, &BTreeMap::new(), fetched)?;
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

fn sample_s1_revision() -> FrozenPolicyRevision {
    let strategy = StrategySpec::S1 {
        state: StateParameters {
            ema_length: 2,
            vol_length: 2,
            k: 0.0,
        },
    };
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "s1_paper_test".into(),
        description: "SYNTHETIC_PAPER_CONTINUATION_TEST".into(),
        program: PolicyProgram::Builtin { strategy },
    };
    let digest = ContentHash::of_value(&definition).expect("definition digest");
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new("policy-s1-paper").expect("policy id"),
            revision_id: PolicyRevisionId::new("policy-rev-s1-paper-r1").expect("rev id"),
            definition_digest: digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::S1,
        origin: PolicyOrigin::Builtin,
        definition,
    }
}

fn sample_s1_revision_with_warmup(ema_length: usize, vol_length: usize) -> FrozenPolicyRevision {
    let mut revision = sample_s1_revision();
    let PolicyProgram::Builtin {
        strategy: StrategySpec::S1 { state },
    } = &mut revision.definition.program
    else {
        unreachable!("sample policy is S1")
    };
    state.ema_length = ema_length;
    state.vol_length = vol_length;
    revision.reference.definition_digest =
        ContentHash::of_value(&revision.definition).expect("updated definition digest");
    revision
}

fn constant_bars(
    prefix: &str,
    start_open: UtcTimestamp,
    count: usize,
    interval: CandleInterval,
    price: &str,
) -> Vec<CandleObservation> {
    (0..count)
        .map(|index| {
            candle_obs_at(
                &format!("{prefix}-{index}"),
                "KRW-BTC",
                interval,
                UtcTimestamp(
                    start_open.0
                        + interval.duration()
                            * i32::try_from(index).expect("fixture count fits i32"),
                ),
                price,
                price,
            )
        })
        .collect()
}

fn synthetic_store_batch(
    store: &crate::storage::Store,
    mut bars: Vec<CandleObservation>,
    recorded_at: UtcTimestamp,
    label: &str,
) -> Result<(crate::contracts::RawObjectRef, Vec<CandleObservation>), LabError> {
    let published = store.publish_raw(crate::storage::RawObjectInput {
        source_url: "http://127.0.0.1/synthetic-paper-test".into(),
        fetched_at: recorded_at,
        persisted_at: recorded_at,
        http_status: 200,
        remaining_req: Some("synthetic fixture".into()),
        origin: crate::contracts::MarketDataOrigin::SyntheticTestOnly,
        body: format!("PAPER_SESSION_TEST_ONLY {label}").into_bytes(),
    })?;
    for bar in &mut bars {
        bar.raw_object_ids = vec![published.object.id.clone()];
    }
    Ok((published.object, bars))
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
    batches: Vec<(crate::contracts::RawObjectRef, Vec<CandleObservation>)>,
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
    view: crate::contracts::PaperSessionView,
    events: Vec<crate::contracts::PaperSessionEvent>,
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

fn zero_cost_policy() -> CostPolicy {
    let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps");
    CostPolicy {
        buy_fee_bps: zero,
        sell_fee_bps: zero,
        maker_fee_bps: zero,
        half_spread_bps: zero,
        slippage_bps: zero,
        impact_bps: zero,
        assumption_label: "zero cost test".into(),
        dynamic: None,
    }
}

fn simple_rules() -> PaperMarketRuleScenario {
    PaperMarketRuleScenario::SimulatedScenario {
        min_notional: QuoteAmount::new(dec("10")).expect("min notional"),
        quantity_step: AssetQuantity::new(dec("0.1")).expect("step"),
        ticks: vec![TickBand {
            lower_bound: QuoteAmount::new(dec("0")).expect("lower"),
            tick: PriceKrw::new(dec("1")).expect("tick"),
        }],
        assumption_label: "SIMULATED_SCENARIO test rules".into(),
    }
}

fn s1_checkpoint(
    session_id: &PaperSessionId,
    started_at: UtcTimestamp,
) -> Result<PaperMarketCheckpoint, LabError> {
    PaperMarketCheckpoint::new(
        session_id,
        MarketId::parse_upbit("KRW-BTC")?,
        &sample_s1_revision_with_warmup(100, 20),
        CandleInterval::M1,
        CandleInterval::M1,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("1000000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )
}

fn mtf_rules_revision() -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "paper_mtf_source_gate".into(),
        description: "SYNTHETIC_TEST_ONLY H1 source gate for M1 paper decisions".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![
                    PolicyIndicator {
                        id: "h1_fast".into(),
                        indicator: PolicyIndicatorKind::Ema { window: 2 },
                        source_interval: Some(CandleInterval::H1),
                        source_market: None,
                    },
                    PolicyIndicator {
                        id: "h1_slow".into(),
                        indicator: PolicyIndicatorKind::Ema { window: 3 },
                        source_interval: Some(CandleInterval::H1),
                        source_market: None,
                    },
                ],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "h1_gate".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator {
                            id: "h1_fast".into(),
                        },
                        right: NumericExpr::Indicator {
                            id: "h1_slow".into(),
                        },
                    },
                    target: PolicyTarget::Hold,
                }],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    };
    let definition_digest = ContentHash::of_value(&definition).expect("definition digest");
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new("policy-paper-mtf").expect("policy id"),
            revision_id: PolicyRevisionId::new("policy-paper-mtf-r1").expect("revision id"),
            definition_digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::S1,
        origin: PolicyOrigin::User,
        definition,
    }
}

fn mtf_buy_rules_revision() -> FrozenPolicyRevision {
    let mut revision = mtf_rules_revision();
    let PolicyProgram::Rules { program } = &mut revision.definition.program else {
        unreachable!("MTF fixture has a rules program");
    };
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

fn mtf_checkpoint(
    session_id: &PaperSessionId,
    started_at: UtcTimestamp,
) -> Result<PaperMarketCheckpoint, LabError> {
    PaperMarketCheckpoint::new(
        session_id,
        MarketId::parse_upbit("KRW-BTC")?,
        &mtf_rules_revision(),
        CandleInterval::M1,
        CandleInterval::M1,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("1000000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )
}

fn rules_revision_with_indicators(
    policy_id: &str,
    revision_id: &str,
    name: &str,
    indicators: Vec<PolicyIndicator>,
) -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: name.into(),
        description: "SYNTHETIC_TEST_ONLY paper source-feed fixture".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators,
                states: Vec::new(),
                rules: Vec::new(),
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    };
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new(policy_id).expect("policy id"),
            revision_id: PolicyRevisionId::new(revision_id).expect("revision id"),
            definition_digest: ContentHash::of_value(&definition).expect("definition digest"),
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::S1,
        origin: PolicyOrigin::User,
        definition,
    }
}

fn paper_checkpoint_for_rules_revision(
    session_id: &PaperSessionId,
    started_at: UtcTimestamp,
    revision: &FrozenPolicyRevision,
) -> Result<PaperMarketCheckpoint, LabError> {
    PaperMarketCheckpoint::new(
        session_id,
        MarketId::parse_upbit("KRW-BTC")?,
        revision,
        CandleInterval::M1,
        CandleInterval::M1,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("1000000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )
}

fn mtf_start_write(
    request_id: &str,
    policy_ref: PolicyRevisionRef,
) -> Result<PaperSessionWrite, LabError> {
    paper_start_write_for_interval(request_id, policy_ref, CandleInterval::M1, "KRW-BTC")
}

fn paper_start_write_for_interval(
    request_id: &str,
    policy_ref: PolicyRevisionRef,
    interval: CandleInterval,
    market: &str,
) -> Result<PaperSessionWrite, LabError> {
    Ok(PaperSessionWrite::Start {
        request_id: RequestId::new(request_id)?,
        policy_ref,
        decision_interval: interval,
        execution_resolution: interval,
        latency_ms: 0,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        markets: vec![PaperMarketStart {
            market: MarketId::parse_upbit(market)?,
            initial_cash: QuoteAmount::new(dec("1000000"))?,
            costs: zero_cost_policy(),
            market_rules: simple_rules(),
        }],
    })
}

/// Same-market source map for the KRW-BTC checkpoint fixtures.
fn btc_sources<const N: usize>(
    streams: [(CandleInterval, Vec<CandleObservation>); N],
) -> PaperSourceBars {
    let btc = MarketId::parse_upbit("KRW-BTC").expect("valid market");
    streams
        .into_iter()
        .map(|(interval, rows)| ((btc.clone(), interval), rows))
        .collect()
}

fn h1_history(prefix: &str, first_open: UtcTimestamp, closes: &[&str]) -> Vec<CandleObservation> {
    closes
        .iter()
        .enumerate()
        .map(|(index, close)| {
            candle_obs_at(
                &format!("{prefix}-{index}"),
                "KRW-BTC",
                CandleInterval::H1,
                UtcTimestamp(
                    first_open.0
                        + CandleInterval::H1.duration()
                            * i32::try_from(index).expect("fixture count fits i32"),
                ),
                close,
                close,
            )
        })
        .collect()
}

#[test]
#[allow(clippy::too_many_lines)]
fn paper_continuation_warmup_restart_equivalence_and_causal_guards()
-> Result<(), Box<dyn std::error::Error>> {
    let session_id = PaperSessionId::new("paper-test-continuation")?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let revision = sample_s1_revision();
    let started_at = ts("2025-01-02T00:00:00Z");
    let execution = ExecutionPolicy::NextBarOpen {
        participation_cap: Weight::new(Decimal::ONE)?,
    };
    let initial_cash = QuoteAmount::new(dec("1000"))?;

    let mut continuous = PaperMarketCheckpoint::new(
        &session_id,
        market.clone(),
        &revision,
        CandleInterval::H1,
        CandleInterval::H1,
        0,
        execution.clone(),
        initial_cash,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )?;
    let mut restarted = continuous.clone();

    let pre_bars = [
        candle_obs(
            "pre-1",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-01T21:00:00Z",
            "100",
            "100",
        ),
        candle_obs(
            "pre-2",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-01T22:00:00Z",
            "100",
            "100",
        ),
        candle_obs(
            "pre-3",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-01T23:00:00Z",
            "100",
            "110",
        ),
    ];
    let empty_sources = BTreeMap::new();
    continuous.warm_up_pre_start(&pre_bars, &empty_sources, None, started_at)?;
    restarted.warm_up_pre_start(&pre_bars, &empty_sources, None, started_at)?;

    // Warmup must never emit pre-start signals, fills, or marks.
    assert_eq!(continuous.signal_count, 0);
    assert_eq!(continuous.fill_count, 0);
    assert_eq!(continuous.market_event_count, 0);
    assert!(continuous.last_finalized_candle_at.is_none());
    assert_eq!(
        continuous.warmup_completed_bars,
        continuous.warmup_required_bars - 1
    );

    let live_bars = [
        candle_obs(
            "live-1",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-02T00:00:00Z",
            "110",
            "115",
        ),
        candle_obs(
            "live-2",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-02T01:00:00Z",
            "115",
            "120",
        ),
        candle_obs(
            "live-3",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-02T02:00:00Z",
            "120",
            "125",
        ),
    ];

    for (idx, bar) in live_bars.iter().enumerate() {
        let now = bar.candle.close_time_utc;
        let out_cont = continuous.step_bar(bar, &empty_sources, None, now)?;
        assert!(out_cont.did_advance);
        assert!(out_cont.recovery_required.is_none());

        // Simulate process restart by round-tripping `restarted` through JSON before & after each step.
        let encoded = serde_json::to_string(&restarted)?;
        restarted = serde_json::from_str(&encoded)?;
        let out_rest = restarted.step_bar(bar, &empty_sources, None, now)?;
        let seq = (idx as u64) + 1;
        let ev_cont = serde_json::to_value(materialize_candle_event(
            seq,
            out_cont.events.into_iter().next().expect("cont event"),
        ))?;
        let ev_rest = serde_json::to_value(materialize_candle_event(
            seq,
            out_rest.events.into_iter().next().expect("rest event"),
        ))?;
        assert_eq!(ev_cont, ev_rest);
        assert_eq!(
            continuous.checkpoint_digest()?,
            restarted.checkpoint_digest()?
        );
        assert_eq!(
            serde_json::to_value(continuous.to_market_snapshot()?)?,
            serde_json::to_value(restarted.to_market_snapshot()?)?
        );
    }
    assert_eq!(
        continuous.warmup_completed_bars,
        continuous.warmup_required_bars
    );

    let snap = continuous.to_market_snapshot()?;
    assert_eq!(snap.fill_count, 1);
    assert!(snap.quantity.get() > Decimal::ZERO);
    assert!(snap.equity.expect("marked equity").get() > dec("1000"));
    assert!(snap.benchmark.is_some());
    assert_eq!(
        snap.verification.status,
        PaperVerificationStatus::NotAvailable
    );
    assert_eq!(snap.verification.reason, "PAPER_VERIFICATION_PENDING_READ");

    // Duplicate bar idempotency: stepping the same last bar again does not advance or duplicate fills.
    let last_bar = &live_bars[2];
    let dup_now = UtcTimestamp(last_bar.candle.close_time_utc.0 + chrono::Duration::minutes(5));
    let dup = continuous.step_bar(last_bar, &empty_sources, None, dup_now)?;
    assert!(!dup.did_advance);
    assert!(dup.events.is_empty());
    assert_eq!(continuous.fill_count, 1);

    // Incomplete candle must be rejected.
    let mut incomplete = candle_obs(
        "live-4",
        "KRW-BTC",
        CandleInterval::H1,
        "2025-01-02T03:00:00Z",
        "125",
        "130",
    );
    incomplete.candle.completed = false;
    assert!(
        continuous
            .step_bar(
                &incomplete,
                &empty_sources,
                None,
                incomplete.candle.close_time_utc
            )
            .is_err()
    );

    // Future candle (close_time > now_utc) must be rejected.
    let future_bar = candle_obs(
        "live-4",
        "KRW-BTC",
        CandleInterval::H1,
        "2025-01-02T03:00:00Z",
        "125",
        "130",
    );
    assert!(
        continuous
            .step_bar(
                &future_bar,
                &empty_sources,
                None,
                ts("2025-01-02T03:30:00Z")
            )
            .is_err()
    );

    // Out-of-order candle (close_time < cursor) must be rejected.
    assert!(
        continuous
            .step_bar(&live_bars[0], &empty_sources, None, dup_now)
            .is_err()
    );

    // Conflicting digest at same close_time transitions to RecoveryRequired.
    let mut conflicting = last_bar.clone();
    conflicting.candle.close = PriceKrw::new(dec("999"))?;
    conflicting.content_digest = observation_digest(&conflicting.candle)?;
    let mut conflict_cp = continuous.clone();
    let conflict_out = conflict_cp.step_bar(&conflicting, &empty_sources, None, dup_now)?;
    assert!(conflict_out.recovery_required.is_some());
    assert_eq!(
        conflict_out.events[0].kind,
        PaperEventKind::RecoveryRequired
    );

    // Missing intermediate bar transitions to RecoveryRequired.
    let gapped = candle_obs(
        "live-gap",
        "KRW-BTC",
        CandleInterval::H1,
        "2025-01-02T04:00:00Z",
        "125",
        "130",
    );
    let mut gap_cp = continuous;
    let gap_out = gap_cp.step_bar(&gapped, &empty_sources, None, gapped.candle.close_time_utc)?;
    assert!(gap_out.recovery_required.is_some());
    assert_eq!(gap_out.events[0].kind, PaperEventKind::RecoveryRequired);

    Ok(())
}

#[test]
fn stale_pre_start_warmup_waits_for_fresh_seed_before_s1_evaluation()
-> Result<(), Box<dyn std::error::Error>> {
    let session_id = PaperSessionId::new("paper-stale-warmup-seed")?;
    let started_at = ts("2025-01-02T12:35:30Z");
    let boundary = crate::scheduling::latest_completed_boundary(started_at, CandleInterval::M1)?;
    let mut checkpoint = s1_checkpoint(&session_id, started_at)?;
    assert_eq!(checkpoint.warmup_required_bars, 100);

    let off_grid = constant_bars(
        "off-grid",
        UtcTimestamp(boundary.0 - chrono::Duration::minutes(99) + chrono::Duration::seconds(1)),
        99,
        CandleInterval::M1,
        "100",
    );
    checkpoint.warm_up_pre_start(&off_grid, &BTreeMap::new(), None, started_at)?;
    assert_eq!(checkpoint.warmup_completed_bars, 0);

    let stale_end = UtcTimestamp(boundary.0 - chrono::Duration::minutes(35));
    let stale = constant_bars(
        "stale",
        UtcTimestamp(stale_end.0 - chrono::Duration::minutes(99)),
        99,
        CandleInterval::M1,
        "100",
    );
    checkpoint.warm_up_pre_start(&stale, &BTreeMap::new(), None, started_at)?;
    assert_eq!(checkpoint.warmup_completed_bars, 0);
    assert_eq!(checkpoint.evaluator.completed_bars_seen(), 0);

    let fresh = constant_bars(
        "fresh",
        UtcTimestamp(boundary.0 - chrono::Duration::minutes(99)),
        99,
        CandleInterval::M1,
        "100",
    );
    checkpoint.warm_up_pre_start(&fresh, &BTreeMap::new(), None, started_at)?;
    assert_eq!(checkpoint.warmup_completed_bars, 99);
    assert_eq!(checkpoint.evaluator.completed_bars_seen(), 99);
    assert_eq!(checkpoint.signal_count, 0);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.signals.is_empty());
    assert!(checkpoint.engine_state.orders.is_empty());
    assert!(checkpoint.engine_state.fills.is_empty());
    assert!(checkpoint.last_finalized_candle_at.is_none());

    let first_live = candle_obs_at(
        "first-live",
        "KRW-BTC",
        CandleInterval::M1,
        boundary,
        "100",
        "101",
    );
    let second_live = candle_obs_at(
        "second-live",
        "KRW-BTC",
        CandleInterval::M1,
        UtcTimestamp(boundary.0 + chrono::Duration::minutes(1)),
        "101",
        "102",
    );
    let _ = checkpoint.step_bar(
        &first_live,
        &BTreeMap::new(),
        None,
        first_live.candle.close_time_utc,
    )?;
    let outcome = checkpoint.step_bar(
        &second_live,
        &BTreeMap::new(),
        None,
        second_live.candle.close_time_utc,
    )?;

    assert!(outcome.recovery_required.is_none());
    assert_eq!(checkpoint.warmup_completed_bars, 100);
    assert_eq!(checkpoint.signal_count, 1);
    assert!(
        outcome
            .events
            .iter()
            .flat_map(|event| &event.signals)
            .any(|signal| {
                signal.signal_time > started_at
                    && signal.signal_time == first_live.candle.close_time_utc
            })
    );
    assert!(checkpoint.fill_count <= 1);
    assert!(
        checkpoint
            .engine_state
            .fills
            .iter()
            .all(|fill| match &fill.timing {
                crate::contracts::FillTiming::Exact { at } => *at > started_at,
                crate::contracts::FillTiming::Interval { accounting_at, .. } => {
                    *accounting_at > started_at
                }
            })
    );
    Ok(())
}

#[test]
fn paper_mtf_cold_source_defers_without_partial_evaluation_or_cursor_mutation()
-> Result<(), Box<dyn std::error::Error>> {
    let session_id = PaperSessionId::new("paper-mtf-cold-source-defer")?;
    let started_at = ts("2025-01-02T10:00:30Z");
    let boundary = crate::scheduling::latest_completed_boundary(started_at, CandleInterval::M1)?;
    let mut checkpoint = mtf_checkpoint(&session_id, started_at)?;
    assert_eq!(checkpoint.warmup_required_bars, 1);

    let no_sources = BTreeMap::new();
    assert!(!checkpoint.feed_sources_until(&no_sources, ts("2025-01-02T10:01:00Z"))?);
    let incomplete_source =
        h1_history("mtf-incomplete-source", ts("2025-01-02T10:00:00Z"), &["82"]);
    let incomplete_sources = btc_sources([(CandleInterval::H1, incomplete_source)]);

    let no_source_id = PaperSessionId::new("paper-mtf-no-source-evaluation")?;
    let mut no_source_checkpoint = mtf_checkpoint(&no_source_id, started_at)?;
    let first_incomplete_live = candle_obs_at(
        "mtf-incomplete-live-1",
        "KRW-BTC",
        CandleInterval::M1,
        boundary,
        "100",
        "100",
    );
    let second_incomplete_live = candle_obs_at(
        "mtf-incomplete-live-2",
        "KRW-BTC",
        CandleInterval::M1,
        UtcTimestamp(boundary.0 + chrono::Duration::minutes(1)),
        "100",
        "100",
    );
    let no_source_before = no_source_checkpoint.checkpoint_digest()?;
    let first_deferred = no_source_checkpoint.step_bar(
        &first_incomplete_live,
        &incomplete_sources,
        None,
        first_incomplete_live.candle.close_time_utc,
    )?;
    assert!(!first_deferred.did_advance);
    assert!(first_deferred.events.is_empty());
    assert_eq!(
        first_deferred.preparation.as_ref().map(|fact| fact.status),
        Some(crate::contracts::DecisionPreparationStatus::AwaitingPolicySources)
    );
    let second_deferred = no_source_checkpoint.step_bar(
        &second_incomplete_live,
        &incomplete_sources,
        None,
        second_incomplete_live.candle.close_time_utc,
    )?;
    assert!(!second_deferred.did_advance);
    assert!(second_deferred.events.is_empty());
    assert_eq!(no_source_checkpoint.checkpoint_digest()?, no_source_before);
    assert!(no_source_checkpoint.last_finalized_candle_at.is_none());
    assert_eq!(no_source_checkpoint.signal_count, 0);
    assert_eq!(no_source_checkpoint.fill_count, 0);
    assert_eq!(no_source_checkpoint.evaluator.completed_bars_seen(), 0);
    assert!(no_source_checkpoint.engine_state.orders.is_empty());

    assert!(!checkpoint.feed_sources_until(&incomplete_sources, ts("2025-01-02T11:00:00Z"),)?);

    assert_eq!(checkpoint.signal_count, 0);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders.is_empty());
    assert!(checkpoint.evaluator.cross_last_close().is_empty());
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].last_bar_close_utc,
        None
    );
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].completed_bars,
        0
    );
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one causal fixture compares cold, warmed, reopened and replayed M5 state"
)]
fn paper_m5_first_bar_waits_for_prestart_h1_h4_warmup_and_reopens_idempotently()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = ts("2025-01-05T12:00:30Z");
    let revision = rules_revision_with_indicators(
        "policy-paper-m5-h1-h4-first-bar",
        "policy-paper-m5-h1-h4-first-bar-r1",
        "paper_m5_h1_h4_first_bar",
        vec![
            PolicyIndicator {
                id: "h1_prior_high20".into(),
                indicator: PolicyIndicatorKind::PriorHigh { window: 20 },
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            },
            PolicyIndicator {
                id: "h1_prior_low10".into(),
                indicator: PolicyIndicatorKind::PriorLow { window: 10 },
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            },
            PolicyIndicator {
                id: "h4_ema60".into(),
                indicator: PolicyIndicatorKind::Ema { window: 60 },
                source_interval: Some(CandleInterval::H4),
                source_market: None,
            },
        ],
    );
    let session_id = PaperSessionId::new("paper-m5-h1-h4-first-bar")?;
    let create_checkpoint = || {
        PaperMarketCheckpoint::new(
            &session_id,
            MarketId::parse_upbit("KRW-BTC")?,
            &revision,
            CandleInterval::M5,
            CandleInterval::M5,
            0,
            ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
            QuoteAmount::new(dec("1000000"))?,
            zero_cost_policy(),
            simple_rules(),
            started_at,
        )
    };
    let mut ready = create_checkpoint()?;
    let mut delayed = create_checkpoint()?;
    assert_eq!(ready.warmup_required_bars, 1);

    let history = |prefix: &str, interval: CandleInterval, count: usize| {
        let last_close = crate::scheduling::latest_completed_boundary(started_at, interval)
            .expect("aligned source boundary");
        (0..count)
            .map(|index| {
                let bars_back = i32::try_from(count - index - 1).expect("fixture count fits");
                let close = UtcTimestamp(last_close.0 - interval.duration() * bars_back);
                candle_obs_at(
                    &format!("{prefix}-{index}"),
                    "KRW-BTC",
                    interval,
                    UtcTimestamp(close.0 - interval.duration()),
                    "100",
                    "100",
                )
            })
            .collect::<Vec<_>>()
    };
    let source_bars = btc_sources([
        (
            CandleInterval::H1,
            history("first-h1", CandleInterval::H1, 21),
        ),
        (
            CandleInterval::H4,
            history("first-h4", CandleInterval::H4, 60),
        ),
    ]);
    let first_m5 = candle_obs_at(
        "first-m5",
        "KRW-BTC",
        CandleInterval::M5,
        ts("2025-01-05T12:00:00Z"),
        "100",
        "100",
    );
    let second_m5 = candle_obs_at(
        "second-m5",
        "KRW-BTC",
        CandleInterval::M5,
        ts("2025-01-05T12:05:00Z"),
        "100",
        "100",
    );

    ready.warm_up_pre_start(&[], &source_bars, None, started_at)?;
    assert!(ready.pre_start_source_history_ready(started_at)?);
    let before_partial = delayed.checkpoint_digest()?;
    assert!(!delayed.pre_start_source_history_ready(started_at)?);
    let cold = delayed.step_bar(
        &first_m5,
        &BTreeMap::new(),
        None,
        first_m5.candle.close_time_utc,
    )?;
    assert!(!cold.did_advance);
    assert!(cold.events.is_empty());
    assert_eq!(delayed.checkpoint_digest()?, before_partial);
    assert!(delayed.last_finalized_candle_at.is_none());
    assert_eq!(delayed.signal_count, 0);
    assert_eq!(delayed.fill_count, 0);

    delayed.warm_up_pre_start(&[], &source_bars, None, started_at)?;
    assert!(delayed.pre_start_source_history_ready(started_at)?);
    let ready_first = ready.step_bar(
        &first_m5,
        &source_bars,
        None,
        first_m5.candle.close_time_utc,
    )?;
    let delayed_first = delayed.step_bar(
        &first_m5,
        &source_bars,
        None,
        first_m5.candle.close_time_utc,
    )?;
    assert!(ready_first.did_advance && delayed_first.did_advance);
    assert_eq!(
        serde_json::to_value(materialize_candle_event(
            1,
            ready_first
                .events
                .into_iter()
                .next()
                .expect("first ready event"),
        ))?,
        serde_json::to_value(materialize_candle_event(
            1,
            delayed_first
                .events
                .into_iter()
                .next()
                .expect("first delayed event"),
        ))?
    );

    // Reopen the delayed checkpoint between bars; the first eligible M5 trace must match.
    delayed = serde_json::from_str(&serde_json::to_string(&delayed)?)?;
    let ready_second = ready.step_bar(
        &second_m5,
        &source_bars,
        None,
        second_m5.candle.close_time_utc,
    )?;
    let delayed_second = delayed.step_bar(
        &second_m5,
        &source_bars,
        None,
        second_m5.candle.close_time_utc,
    )?;
    assert_eq!(
        serde_json::to_value(materialize_candle_event(
            2,
            ready_second
                .events
                .into_iter()
                .next()
                .expect("ready decision event"),
        ))?,
        serde_json::to_value(materialize_candle_event(
            2,
            delayed_second
                .events
                .into_iter()
                .next()
                .expect("delayed decision event"),
        ))?
    );
    assert_eq!(ready.signal_count, delayed.signal_count);
    assert_eq!(ready.fill_count, 0);
    assert_eq!(delayed.fill_count, 0);
    assert!(ready.engine_state.orders.is_empty());
    assert!(delayed.engine_state.orders.is_empty());
    assert_eq!(ready.checkpoint_digest()?, delayed.checkpoint_digest()?);

    delayed = serde_json::from_str(&serde_json::to_string(&delayed)?)?;
    let before_replay = delayed.checkpoint_digest()?;
    let replay = delayed.step_bar(
        &second_m5,
        &source_bars,
        None,
        second_m5.candle.close_time_utc,
    )?;
    assert!(!replay.did_advance);
    assert!(replay.events.is_empty());
    assert_eq!(delayed.checkpoint_digest()?, before_replay);
    assert_eq!(delayed.market_event_count, 2);
    assert_eq!(delayed.fill_count, 0);
    Ok(())
}

#[test]
fn prestart_finer_source_cursor_at_decision_boundary_is_ready()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = ts("2025-01-05T03:17:30Z");
    let revision = rules_revision_with_indicators(
        "policy-paper-h1-m5-boundary",
        "policy-paper-h1-m5-boundary-r1",
        "paper_h1_m5_boundary",
        vec![
            PolicyIndicator {
                id: "h1_ema2".into(),
                indicator: PolicyIndicatorKind::Ema { window: 2 },
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            },
            PolicyIndicator {
                id: "m5_close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: Some(CandleInterval::M5),
                source_market: None,
            },
        ],
    );
    let session_id = PaperSessionId::new("paper-h1-m5-boundary")?;
    let mut checkpoint = PaperMarketCheckpoint::new(
        &session_id,
        MarketId::parse_upbit("KRW-BTC")?,
        &revision,
        CandleInterval::H1,
        CandleInterval::H1,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("1000000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )?;
    assert_eq!(checkpoint.warmup_required_bars, 2);

    let pre_start_decision = [candle_obs_at(
        "pre-start-h1",
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-05T02:00:00Z"),
        "100",
        "100",
    )];
    let pre_start_sources = btc_sources([(
        CandleInterval::M5,
        vec![candle_obs_at(
            "pre-start-m5",
            "KRW-BTC",
            CandleInterval::M5,
            ts("2025-01-05T02:55:00Z"),
            "100",
            "100",
        )],
    )]);
    checkpoint.warm_up_pre_start(&pre_start_decision, &pre_start_sources, None, started_at)?;

    let cursor = &checkpoint.source_cursors[&CandleInterval::M5];
    let latest_source_at_start =
        crate::scheduling::latest_completed_boundary(started_at, CandleInterval::M5)?;
    assert_eq!(cursor.last_bar_close_utc, Some(ts("2025-01-05T03:00:00Z")));
    assert!(
        cursor
            .last_bar_close_utc
            .is_some_and(|close| close < latest_source_at_start)
    );
    assert!(checkpoint.pre_start_source_history_ready(started_at)?);
    Ok(())
}

#[test]
fn paper_mtf_bootstraps_from_fresh_contiguous_suffix_before_first_decision()
-> Result<(), Box<dyn std::error::Error>> {
    let session_id = PaperSessionId::new("paper-mtf-cold-source-bootstrap")?;
    let started_at = ts("2025-01-02T10:00:30Z");
    let mut checkpoint = mtf_checkpoint(&session_id, started_at)?;
    let sufficient_sources = btc_sources([(
        CandleInterval::H1,
        h1_history(
            "mtf-fresh-source",
            ts("2025-01-02T10:00:00Z"),
            &["82", "84", "86"],
        ),
    )]);
    assert!(checkpoint.feed_sources_until(&sufficient_sources, ts("2025-01-02T13:00:00Z"))?);

    assert_eq!(checkpoint.signal_count, 0);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders.is_empty());
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].last_bar_close_utc,
        Some(ts("2025-01-02T13:00:00Z"))
    );
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].completed_bars,
        3
    );
    assert!(
        checkpoint
            .evaluator
            .cross_last_close()
            .values()
            .all(|close| *close == ts("2025-01-02T13:00:00Z"))
    );
    let first_live = candle_obs_at(
        "mtf-live-after-bootstrap-1",
        "KRW-BTC",
        CandleInterval::M1,
        ts("2025-01-02T13:00:00Z"),
        "100",
        "100",
    );
    let second_live = candle_obs_at(
        "mtf-live-after-bootstrap-2",
        "KRW-BTC",
        CandleInterval::M1,
        ts("2025-01-02T13:01:00Z"),
        "100",
        "100",
    );
    checkpoint.step_bar(
        &first_live,
        &sufficient_sources,
        None,
        first_live.candle.close_time_utc,
    )?;
    let outcome = checkpoint.step_bar(
        &second_live,
        &sufficient_sources,
        None,
        second_live.candle.close_time_utc,
    )?;
    assert!(outcome.recovery_required.is_none());
    assert_eq!(checkpoint.signal_count, 1);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders.is_empty());
    assert!(
        outcome
            .events
            .iter()
            .flat_map(|event| &event.signals)
            .any(|signal| { signal.signal_time == first_live.candle.close_time_utc })
    );
    Ok(())
}

#[test]
fn provider_coverage_accounts_for_source_suffix_without_advancing_actual_cursor()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{
        ProviderAbsenceAnchor, ProviderAbsenceSnapshotRef, ProviderAbsenceSpan, RawObjectId,
    };
    let mut cp = mtf_checkpoint(
        &PaperSessionId::new("paper-proof-source-suffix")?,
        ts("2025-01-02T10:00:30Z"),
    )?;
    let history = btc_sources([(
        CandleInterval::H1,
        h1_history("pre-gap", ts("2025-01-02T07:00:00Z"), &["80", "82", "84"]),
    )]);
    cp.feed_sources_until(&history, ts("2025-01-02T10:00:00Z"))?;
    let cursor_before = cp.source_cursors[&CandleInterval::H1].clone();
    let coverage =
        VerifiedProviderCoverage::trust_storage_verified_spans(vec![ProviderAbsenceSpan {
            proof_id: ContentHash::of_bytes(b"synthetic source omission"),
            market: cp.market.clone(),
            interval: CandleInterval::H1,
            start_utc: ts("2025-01-02T10:00:00Z"),
            end_utc: ts("2025-01-02T12:00:00Z"),
            pre_anchor: ProviderAbsenceAnchor {
                observation_id: ObservationId::new("synthetic-pre")?,
                open_time_utc: ts("2025-01-02T09:00:00Z"),
                content_digest: ContentHash::of_bytes(b"pre"),
            },
            post_anchor: ProviderAbsenceAnchor {
                observation_id: ObservationId::new("synthetic-post")?,
                open_time_utc: ts("2025-01-02T12:00:00Z"),
                content_digest: ContentHash::of_bytes(b"post"),
            },
            snapshots: [
                ProviderAbsenceSnapshotRef {
                    raw_object_id: RawObjectId::new("synthetic-first")?,
                    fetched_at_utc: ts("2025-01-02T13:00:01Z"),
                    body_digest: ContentHash::of_bytes(b"identical"),
                },
                ProviderAbsenceSnapshotRef {
                    raw_object_id: RawObjectId::new("synthetic-second")?,
                    fetched_at_utc: ts("2025-01-02T13:00:02Z"),
                    body_digest: ContentHash::of_bytes(b"identical"),
                },
            ],
        }])?;
    let future = btc_sources([(
        CandleInterval::H1,
        vec![candle_obs(
            "post",
            "KRW-BTC",
            CandleInterval::H1,
            "2025-01-02T12:00:00Z",
            "90",
            "90",
        )],
    )]);
    let before = cp.checkpoint_digest()?;
    let mut dense = PreparedPaperSourceFrame::new(&cp.evaluator, &future);
    assert!(!cp.feed_sources_until_prepared(&mut dense, ts("2025-01-02T12:59:00Z"))?);
    assert_eq!(cp.checkpoint_digest()?, before);
    // The later row is not causal at 12:59. Once it closes, the unproved
    // missing slots are an interior gap and still fail closed.
    assert!(matches!(
        cp.feed_sources_until_prepared(&mut dense, ts("2025-01-02T13:00:00Z")),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(cp.checkpoint_digest()?, before);
    let mut sparse =
        PreparedPaperSourceFrame::new(&cp.evaluator, &future).with_provider_coverage(&coverage);
    assert!(cp.feed_sources_until_prepared(&mut sparse, ts("2025-01-02T11:30:00Z"))?);
    assert!(cp.feed_sources_until_prepared(&mut sparse, ts("2025-01-02T12:59:00Z"))?);
    assert_eq!(cp.source_cursors[&CandleInterval::H1], cursor_before);
    assert_eq!(
        cp.checkpoint_digest()?,
        before,
        "absence cannot update an indicator or actual cursor"
    );
    assert!(cp.feed_sources_until_prepared(&mut sparse, ts("2025-01-02T13:00:00Z"))?);
    let after = &cp.source_cursors[&CandleInterval::H1];
    assert_eq!(after.last_bar_close_utc, Some(ts("2025-01-02T13:00:00Z")));
    assert_eq!(after.completed_bars, cursor_before.completed_bars + 1);
    Ok(())
}

fn verified_h1_omission_10_to_11(market: &MarketId) -> Result<VerifiedProviderCoverage, LabError> {
    use crate::contracts::{
        ProviderAbsenceAnchor, ProviderAbsenceSnapshotRef, ProviderAbsenceSpan, RawObjectId,
    };

    VerifiedProviderCoverage::trust_storage_verified_spans(vec![ProviderAbsenceSpan {
        proof_id: ContentHash::of_bytes(b"synthetic H1 omission 10-11"),
        market: market.clone(),
        interval: CandleInterval::H1,
        start_utc: ts("2025-01-02T10:00:00Z"),
        end_utc: ts("2025-01-02T11:00:00Z"),
        pre_anchor: ProviderAbsenceAnchor {
            observation_id: ObservationId::new("synthetic-h1-pre")?,
            open_time_utc: ts("2025-01-02T09:00:00Z"),
            content_digest: ContentHash::of_bytes(b"synthetic H1 pre anchor"),
        },
        post_anchor: ProviderAbsenceAnchor {
            observation_id: ObservationId::new("synthetic-h1-post")?,
            open_time_utc: ts("2025-01-02T11:00:00Z"),
            content_digest: ContentHash::of_bytes(b"synthetic H1 post anchor"),
        },
        snapshots: [
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::new("synthetic-h1-first")?,
                fetched_at_utc: ts("2025-01-02T13:00:01Z"),
                body_digest: ContentHash::of_bytes(b"same admitted response"),
            },
            ProviderAbsenceSnapshotRef {
                raw_object_id: RawObjectId::new("synthetic-h1-second")?,
                fetched_at_utc: ts("2025-01-02T13:00:02Z"),
                body_digest: ContentHash::of_bytes(b"same admitted response"),
            },
        ],
    }])
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture preserves real reserved intent state across source wait, arrival and exact replay"
)]
fn paper_mtf_wait_preserves_pending_and_replays_same_bar_after_h1_arrives()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = ts("2025-01-02T10:00:30Z");
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let mut checkpoint = PaperMarketCheckpoint::new(
        &PaperSessionId::new("paper-mtf-source-wait")?,
        market.clone(),
        &mtf_rules_revision(),
        CandleInterval::M1,
        CandleInterval::M1,
        0,
        ExecutionPolicy::PassiveBuy {
            offset_bps: crate::contracts::BasisPoints::new(dec("100"))?,
            penetration_ticks: 1,
            fill_fraction: crate::contracts::PassiveFraction::Full,
            ttl_execution_bars: 1,
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("1000000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )?;

    let mut source_history = btc_sources([(
        CandleInterval::H1,
        h1_history("wait-h1", ts("2025-01-02T07:00:00Z"), &["80", "82", "84"]),
    )]);
    assert!(checkpoint.feed_sources_until(&source_history, ts("2025-01-02T10:00:00Z"))?);
    let coverage = verified_h1_omission_10_to_11(&market)?;

    // Model an existing persisted pending passive intent at the H1 boundary. The order
    // reserves cash and is due to expire when the next M1 bar opens at 12:01.
    let signal_bar = candle_obs_at(
        "wait-signal-bar",
        "KRW-BTC",
        CandleInterval::M1,
        ts("2025-01-02T11:59:00Z"),
        "100",
        "100",
    );
    let target = Weight::new(dec("0.5"))?;
    let evaluation = crate::strategy::StrategyEvaluation {
        decision_trace: None,
        decision_time: signal_bar.candle.close_time_utc,
        state_before: crate::contracts::PositionState::Cash,
        state_after: crate::contracts::PositionState::Cash,
        raw_target_weight: target,
        constrained_target_weight: target,
        reasons: Vec::new(),
        indicators: crate::contracts::IndicatorSnapshot {
            version: crate::contracts::INDICATOR_VERSION.into(),
            ema: None,
            bar_sigma: None,
            annual_vol: None,
            rsi: None,
            entry_high: None,
            exit_low: None,
            completed_bars_seen: 1,
            policy_values: Vec::new(),
        },
        evidence_effect: None,
        policy_ref: None,
        policy_trace: None,
        base_state_before: None,
        base_state_after: None,
    };
    let signal_index = checkpoint.engine_state.push_signal(
        &signal_bar,
        &evaluation,
        Weight::new(Decimal::ZERO)?,
        ts("2025-01-02T13:00:00Z"),
    )?;
    checkpoint.pending = checkpoint.engine_state.create_pending(
        signal_index,
        target,
        &signal_bar,
        &signal_bar,
        dec("500000"),
        signal_bar.candle.close_time_utc,
        ts("2025-01-02T12:00:30Z"),
        &checkpoint.plan,
    )?;
    assert!(checkpoint.pending.is_some());

    let prior = candle_obs_at(
        "wait-prior-at-h1-boundary",
        "KRW-BTC",
        CandleInterval::M1,
        ts("2025-01-02T12:00:00Z"),
        "100",
        "100",
    );
    checkpoint.prior_passive_liquidity_bar = Some(signal_bar);
    checkpoint.prior_execution_bar = Some(prior.clone());
    checkpoint.prior_bar_evaluated = false;
    checkpoint.last_finalized_candle_at = Some(prior.candle.close_time_utc);
    checkpoint.last_finalized_candle_digest = Some(prior.content_digest.clone());
    let next_bar = candle_obs_at(
        "wait-next-m1",
        "KRW-BTC",
        CandleInterval::M1,
        ts("2025-01-02T12:01:00Z"),
        "100",
        "100",
    );

    let before = serde_json::to_value(&checkpoint)?;
    let account_before = serde_json::to_value(checkpoint.engine_state.account.state()?)?;
    let mut unavailable = PreparedPaperSourceFrame::new(&checkpoint.evaluator, &source_history)
        .with_provider_coverage(&coverage);
    let waiting = checkpoint.step_bar_with_prepared_sources(
        &next_bar,
        &mut unavailable,
        None,
        next_bar.candle.close_time_utc,
    )?;
    assert!(!waiting.did_advance);
    assert!(waiting.events.is_empty());
    assert!(waiting.recovery_required.is_none());
    assert_eq!(serde_json::to_value(&checkpoint)?, before);
    assert_eq!(
        serde_json::to_value(checkpoint.engine_state.account.state()?)?,
        account_before,
        "reserved cash and pending expiry remain untouched while H1 is incomplete"
    );

    source_history
        .get_mut(&(MarketId::parse_upbit("KRW-BTC")?, CandleInterval::H1))
        .expect("H1 history exists")
        .push(candle_obs_at(
            "wait-h1-post-absence",
            "KRW-BTC",
            CandleInterval::H1,
            ts("2025-01-02T11:00:00Z"),
            "86",
            "86",
        ));
    let mut available = PreparedPaperSourceFrame::new(&checkpoint.evaluator, &source_history)
        .with_provider_coverage(&coverage);
    let advanced = checkpoint.step_bar_with_prepared_sources(
        &next_bar,
        &mut available,
        None,
        next_bar.candle.close_time_utc,
    )?;
    assert!(advanced.did_advance);
    assert!(advanced.recovery_required.is_none());
    assert_eq!(
        checkpoint.last_finalized_candle_at,
        Some(next_bar.candle.close_time_utc)
    );
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].last_bar_close_utc,
        Some(ts("2025-01-02T12:00:00Z"))
    );
    assert!(checkpoint.pending.is_none());
    assert_eq!(
        checkpoint.engine_state.account.state()?.cash_reserved.get(),
        Decimal::ZERO
    );

    let events_after_advance = checkpoint.market_event_count;
    let signals_after_advance = checkpoint.engine_state.signals.len();
    let fills_after_advance = checkpoint.engine_state.fills.len();
    let mut replay = PreparedPaperSourceFrame::new(&checkpoint.evaluator, &source_history)
        .with_provider_coverage(&coverage);
    let duplicate = checkpoint.step_bar_with_prepared_sources(
        &next_bar,
        &mut replay,
        None,
        next_bar.candle.close_time_utc,
    )?;
    assert!(!duplicate.did_advance);
    assert!(duplicate.events.is_empty());
    assert_eq!(checkpoint.market_event_count, events_after_advance);
    assert_eq!(checkpoint.engine_state.signals.len(), signals_after_advance);
    assert_eq!(checkpoint.engine_state.fills.len(), fills_after_advance);
    Ok(())
}

#[test]
fn paper_mtf_trailing_source_suffix_waits_but_later_actual_bar_keeps_interior_gap_error()
-> Result<(), Box<dyn std::error::Error>> {
    let mut checkpoint = mtf_checkpoint(
        &PaperSessionId::new("paper-mtf-trailing-vs-interior")?,
        ts("2025-01-02T10:00:30Z"),
    )?;
    let history = btc_sources([(
        CandleInterval::H1,
        h1_history(
            "trailing-h1",
            ts("2025-01-02T07:00:00Z"),
            &["80", "82", "84"],
        ),
    )]);
    assert!(checkpoint.feed_sources_until(&history, ts("2025-01-02T10:00:00Z"))?);
    let before = serde_json::to_value(&checkpoint)?;
    let mut no_new_source = PreparedPaperSourceFrame::new(&checkpoint.evaluator, &history);
    assert!(
        !checkpoint.feed_sources_until_prepared(&mut no_new_source, ts("2025-01-02T11:00:00Z"))?
    );
    assert_eq!(serde_json::to_value(&checkpoint)?, before);

    let coverage = verified_h1_omission_10_to_11(&checkpoint.market)?;
    let later_h1 = btc_sources([(
        CandleInterval::H1,
        vec![candle_obs_at(
            "interior-gap-later-h1",
            "KRW-BTC",
            CandleInterval::H1,
            ts("2025-01-02T12:00:00Z"),
            "90",
            "90",
        )],
    )]);
    let mut interior = PreparedPaperSourceFrame::new(&checkpoint.evaluator, &later_h1)
        .with_provider_coverage(&coverage);
    assert!(matches!(
        checkpoint.feed_sources_until_prepared(&mut interior, ts("2025-01-02T13:00:00Z")),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(serde_json::to_value(&checkpoint)?, before);
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one chronological fixture proves source reuse, boundary wait and same-row retry without resetting state"
)]
fn paper_mtf_reuses_source_then_waits_and_retries_missing_completed_boundary()
-> Result<(), Box<dyn std::error::Error>> {
    let session_id = PaperSessionId::new("paper-mtf-source-boundary-gap")?;
    let started_at = ts("2025-01-02T10:00:30Z");
    let boundary = crate::scheduling::latest_completed_boundary(started_at, CandleInterval::M1)?;
    let mut checkpoint = mtf_checkpoint(&session_id, started_at)?;
    let h1_sources = btc_sources([(
        CandleInterval::H1,
        h1_history(
            "mtf-boundary-source",
            ts("2025-01-02T07:00:00Z"),
            &["80", "82", "84"],
        ),
    )]);
    checkpoint.feed_sources_until(&h1_sources, boundary)?;
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].last_bar_close_utc,
        Some(boundary)
    );

    let no_new_h1 = BTreeMap::new();
    let first_live = candle_obs_at(
        "mtf-boundary-live-1",
        "KRW-BTC",
        CandleInterval::M1,
        boundary,
        "100",
        "100",
    );
    checkpoint.step_bar(
        &first_live,
        &no_new_h1,
        None,
        first_live.candle.close_time_utc,
    )?;
    let second_live = candle_obs_at(
        "mtf-boundary-live-2",
        "KRW-BTC",
        CandleInterval::M1,
        UtcTimestamp(boundary.0 + chrono::Duration::minutes(1)),
        "100",
        "100",
    );
    let valid_intrahour = checkpoint.step_bar(
        &second_live,
        &no_new_h1,
        None,
        second_live.candle.close_time_utc,
    )?;
    assert!(valid_intrahour.recovery_required.is_none());
    assert_eq!(checkpoint.signal_count, 1);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders.is_empty());

    for minute in 2..60_i64 {
        let open_at = UtcTimestamp(boundary.0 + chrono::Duration::minutes(minute));
        let bar = candle_obs_at(
            &format!("mtf-valid-intrahour-{minute}"),
            "KRW-BTC",
            CandleInterval::M1,
            open_at,
            "100",
            "100",
        );
        let outcome = checkpoint.step_bar(&bar, &no_new_h1, None, bar.candle.close_time_utc)?;
        assert!(outcome.recovery_required.is_none());
    }

    let signals_before_gap = checkpoint.signal_count;
    let missing_h1_boundary = candle_obs_at(
        "mtf-boundary-gap-decision",
        "KRW-BTC",
        CandleInterval::M1,
        UtcTimestamp(boundary.0 + chrono::Duration::hours(1)),
        "100",
        "100",
    );
    let before = checkpoint.checkpoint_digest()?;
    let gap = checkpoint.step_bar(
        &missing_h1_boundary,
        &no_new_h1,
        None,
        missing_h1_boundary.candle.close_time_utc,
    )?;
    assert!(!gap.did_advance);
    assert!(gap.events.is_empty());
    assert!(gap.recovery_required.is_none());
    assert_eq!(checkpoint.checkpoint_digest()?, before);
    assert_eq!(checkpoint.signal_count, signals_before_gap);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders.is_empty());
    let arrived = btc_sources([(
        CandleInterval::H1,
        h1_history("mtf-late-source", boundary, &["86"]),
    )]);
    let resumed = checkpoint.step_bar(
        &missing_h1_boundary,
        &arrived,
        None,
        missing_h1_boundary.candle.close_time_utc,
    )?;
    assert!(resumed.did_advance);
    assert_eq!(checkpoint.signal_count, signals_before_gap + 1);
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].completed_bars,
        4
    );
    let after = checkpoint.checkpoint_digest()?;
    let duplicate = checkpoint.step_bar(
        &missing_h1_boundary,
        &arrived,
        None,
        missing_h1_boundary.candle.close_time_utc,
    )?;
    assert!(!duplicate.did_advance);
    assert_eq!(checkpoint.checkpoint_digest()?, after);
    Ok(())
}

#[test]
fn paper_mtf_source_rows_validate_lazily_and_preserve_duplicate_semantics()
-> Result<(), Box<dyn std::error::Error>> {
    let session_id = PaperSessionId::new("paper-mtf-source-validation")?;
    let started_at = ts("2025-01-02T10:00:30Z");
    let base = mtf_checkpoint(&session_id, started_at)?;
    let source_boundary = ts("2025-01-02T10:00:00Z");
    let valid_history = h1_history(
        "mtf-source-validation",
        ts("2025-01-02T07:00:00Z"),
        &["80", "82", "84"],
    );

    let mut future_row = candle_obs(
        "mtf-future-source-with-bad-digest",
        "KRW-BTC",
        CandleInterval::H1,
        "2025-01-02T10:00:00Z",
        "84",
        "86",
    );
    future_row.content_digest = ContentHash::of_bytes(b"intentionally incorrect future digest");
    let mut with_future_rows = valid_history.clone();
    with_future_rows.push(future_row);

    let mut lazy = base.clone();
    let mut without_future = base.clone();
    let future_sources = btc_sources([(CandleInterval::H1, with_future_rows)]);
    let historical_sources = btc_sources([(CandleInterval::H1, valid_history.clone())]);
    assert!(lazy.feed_sources_until(&future_sources, source_boundary)?);
    assert!(without_future.feed_sources_until(&historical_sources, source_boundary)?);
    assert_eq!(
        lazy.checkpoint_digest()?,
        without_future.checkpoint_digest()?
    );
    assert_eq!(
        lazy.source_cursors[&CandleInterval::H1].last_bar_close_utc,
        Some(source_boundary)
    );

    let before_future_becomes_eligible = lazy.checkpoint_digest()?;
    assert!(matches!(
        lazy.feed_sources_until(&future_sources, ts("2025-01-02T11:00:00Z")),
        Err(LabError::InputHashMismatch(_))
    ));
    assert_eq!(lazy.checkpoint_digest()?, before_future_becomes_eligible);

    let mut identical_rows = valid_history.clone();
    identical_rows.push(
        identical_rows
            .last()
            .expect("history has a final source row")
            .clone(),
    );
    let mut identical_checkpoint = base.clone();
    let identical_sources = btc_sources([(CandleInterval::H1, identical_rows)]);
    assert!(identical_checkpoint.feed_sources_until(&identical_sources, source_boundary)?);
    assert_eq!(
        identical_checkpoint.source_cursors[&CandleInterval::H1].completed_bars,
        3
    );

    let mut conflicting_rows = valid_history;
    let mut conflicting_duplicate = conflicting_rows
        .last()
        .expect("history has a final source row")
        .clone();
    conflicting_duplicate.candle.close = PriceKrw::new(dec("85"))?;
    conflicting_duplicate.candle.high = PriceKrw::new(dec("85"))?;
    conflicting_duplicate.content_digest = observation_digest(&conflicting_duplicate.candle)?;
    conflicting_duplicate.id =
        crate::contracts::ObservationId::from_seed(conflicting_duplicate.content_digest.as_str());
    conflicting_rows.push(conflicting_duplicate);
    let mut conflicting_checkpoint = base;
    let before_conflicting_duplicate = conflicting_checkpoint.checkpoint_digest()?;
    let conflicting_sources = btc_sources([(CandleInterval::H1, conflicting_rows)]);
    assert!(matches!(
        conflicting_checkpoint.feed_sources_until(&conflicting_sources, source_boundary),
        Err(LabError::DataCorrupt(_))
    ));
    assert_eq!(
        conflicting_checkpoint.checkpoint_digest()?,
        before_conflicting_duplicate
    );
    Ok(())
}

#[test]
fn paper_mtf_multi_interval_cold_source_defers_after_ready_plan_without_mutation()
-> Result<(), Box<dyn std::error::Error>> {
    let revision = rules_revision_with_indicators(
        "policy-paper-multi-source-cold",
        "policy-paper-multi-source-cold-r1",
        "paper_mtf_multi_source_cold",
        vec![
            PolicyIndicator {
                id: "m5_close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: Some(CandleInterval::M5),
                source_market: None,
            },
            PolicyIndicator {
                id: "h1_close".into(),
                indicator: PolicyIndicatorKind::Close,
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            },
        ],
    );
    let session_id = PaperSessionId::new("paper-mtf-two-source-cold")?;
    let started_at = ts("2025-01-02T10:00:30Z");
    let mut checkpoint = paper_checkpoint_for_rules_revision(&session_id, started_at, &revision)?;
    let decision_close = ts("2025-01-02T11:00:00Z");
    let ready_m5 = candle_obs(
        "paper-mtf-ready-m5",
        "KRW-BTC",
        CandleInterval::M5,
        "2025-01-02T10:55:00Z",
        "100",
        "100",
    );
    let sources = btc_sources([(CandleInterval::M5, vec![ready_m5])]);
    let before = checkpoint.checkpoint_digest()?;

    assert!(!checkpoint.feed_sources_until(&sources, decision_close)?);
    assert_eq!(checkpoint.checkpoint_digest()?, before);
    assert!(checkpoint.evaluator.cross_last_close().is_empty());
    for interval in [CandleInterval::M5, CandleInterval::H1] {
        let cursor = &checkpoint.source_cursors[&interval];
        assert_eq!(cursor.last_bar_close_utc, None);
        assert_eq!(cursor.completed_bars, 0);
    }
    Ok(())
}

#[test]
fn paused_mtf_source_suffix_wait_preserves_prior_observation_until_arrival()
-> Result<(), Box<dyn std::error::Error>> {
    let session_id = PaperSessionId::new("paper-mtf-paused-source-gap")?;
    let started_at = ts("2025-01-02T10:00:30Z");
    let mut checkpoint = mtf_checkpoint(&session_id, started_at)?;
    let source_history = btc_sources([(
        CandleInterval::H1,
        h1_history(
            "mtf-paused-source",
            ts("2025-01-02T07:00:00Z"),
            &["80", "82", "84"],
        ),
    )]);
    assert!(checkpoint.feed_sources_until(&source_history, ts("2025-01-02T10:00:00Z"))?);

    let prior = candle_obs_at(
        "mtf-paused-gap-prior",
        "KRW-BTC",
        CandleInterval::M1,
        ts("2025-01-02T10:59:00Z"),
        "100",
        "100",
    );
    checkpoint.prior_execution_bar = Some(prior);
    checkpoint.prior_bar_evaluated = false;
    let before = checkpoint.checkpoint_digest()?;
    let seen = checkpoint.evaluator.completed_bars_seen();
    let outcome =
        checkpoint.catch_up_paused_bars(&[], &BTreeMap::new(), None, ts("2025-01-02T11:00:30Z"))?;

    assert!(!outcome.did_advance);
    assert!(outcome.events.is_empty());
    assert!(outcome.recovery_required.is_none());
    assert_eq!(checkpoint.checkpoint_digest()?, before);
    assert!(!checkpoint.prior_bar_evaluated);
    let arrived = btc_sources([(
        CandleInterval::H1,
        h1_history(
            "mtf-paused-late-source",
            ts("2025-01-02T10:00:00Z"),
            &["86"],
        ),
    )]);
    checkpoint.catch_up_paused_bars(&[], &arrived, None, ts("2025-01-02T11:00:30Z"))?;
    assert!(checkpoint.prior_bar_evaluated);
    assert_eq!(checkpoint.evaluator.completed_bars_seen(), seen + 1);
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].completed_bars,
        4
    );
    checkpoint.catch_up_paused_bars(&[], &arrived, None, ts("2025-01-02T11:00:30Z"))?;
    assert_eq!(checkpoint.evaluator.completed_bars_seen(), seen + 1);
    assert_eq!(checkpoint.signal_count, 0);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders.is_empty());
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one DatabaseOwner path proves prestart H1 source bootstrap from the first published M1/H1 batch"
)]
fn first_owner_batch_uses_prestart_h1_source_for_first_m1_rules_decision()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "spot-lab-paper-mtf-owner-bootstrap-{}-{}",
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
        "spot-lab-paper-fresh-bootstrap-{}-{}",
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
        let boundary =
            crate::scheduling::latest_completed_boundary(started_at, CandleInterval::M1)?;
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
                let options = store.paper_start_options()?;
                let s1 = options
                    .policy_options
                    .iter()
                    .find(|option| option.family == StrategyKind::S1 && option.supported)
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
                    crate::contracts::FillTiming::Exact { at } => *at > started_at,
                    crate::contracts::FillTiming::Interval { accounting_at, .. } => {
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
        "spot-lab-paper-store-{}-{nonce}",
        std::process::id()
    ));
    let mut store = crate::storage::Store::open(&root)?;
    let outcome = (|| {
        let builtins = crate::contracts::builtin_policy_definitions()?;
        store.seed_builtin_policies_once(&builtins, ts("2025-01-01T00:00:00Z"))?;
        let options = store.paper_start_options()?;
        assert!(!options.policy_options.is_empty());
        let s1_option = options
            .policy_options
            .iter()
            .find(|p| p.family == StrategyKind::S1)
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
                &crate::contracts::HardDeleteRequest {
                    preview: active_paper_preview,
                    cascade: true,
                },
                start_now,
            ),
            Err(LabError::Conflict(_))
        ));

        let session_id = created.session.session_id.clone();
        let btc = MarketId::parse_upbit("KRW-BTC")?;

        // Step bars until a buy signal creates a pending order or fill.
        let bars = (0..35_i64)
            .map(|idx| {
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
            })
            .collect::<Vec<_>>();
        let step_now = bars.last().expect("last bar").candle.close_time_utc;
        let stepped =
            store.step_paper_session_bars(&session_id, &btc, &bars, &BTreeMap::new(), step_now)?;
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

        let events_page = store.paper_list_events(&session_id, None, 100)?;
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
            &crate::contracts::HardDeleteRequest {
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

struct PaperFeedTestRoot(std::path::PathBuf);

impl PaperFeedTestRoot {
    fn new() -> Result<Self, std::io::Error> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(std::io::Error::other)?
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "spot-lab-paper-feed-recovery-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&root)?;
        Ok(Self(root))
    }
}

impl Drop for PaperFeedTestRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
struct SyntheticPaperFeedRequest {
    stage: String,
    path: String,
    served_at: UtcTimestamp,
    authorization_present: bool,
}

#[derive(Debug, Clone)]
struct SyntheticPaperFeedPublication {
    stage: String,
    candle_close: UtcTimestamp,
    available_at: UtcTimestamp,
}

#[derive(Default)]
struct SyntheticPaperFeedData {
    stage: String,
    rows: Vec<serde_json::Value>,
    h1_rows: Vec<serde_json::Value>,
    requests: Vec<SyntheticPaperFeedRequest>,
    publications: Vec<SyntheticPaperFeedPublication>,
}

#[derive(Clone)]
struct SyntheticPaperFeed {
    inner: std::sync::Arc<std::sync::Mutex<SyntheticPaperFeedData>>,
}

impl SyntheticPaperFeed {
    fn new(
        rows: Vec<serde_json::Value>,
        h1_rows: Vec<serde_json::Value>,
        initial_available_at: UtcTimestamp,
    ) -> Self {
        let mut data = SyntheticPaperFeedData {
            stage: "GAP_WITHHELD".into(),
            rows,
            h1_rows,
            ..SyntheticPaperFeedData::default()
        };
        data.publications.push(SyntheticPaperFeedPublication {
            stage: "GAP_WITHHELD".into(),
            candle_close: UtcTimestamp(initial_available_at.0 - chrono::Duration::minutes(30)),
            available_at: initial_available_at,
        });
        Self {
            inner: std::sync::Arc::new(std::sync::Mutex::new(data)),
        }
    }

    fn publish_late_bar(
        &self,
        row: serde_json::Value,
        candle_close: UtcTimestamp,
        available_at: UtcTimestamp,
    ) {
        let mut data = self.inner.lock().expect("paper feed state lock");
        let stage = "LATE_BAR_PUBLISHED".to_owned();
        data.stage = stage.clone();
        data.rows.push(row);
        data.rows.sort_by(|left, right| {
            right["candle_date_time_utc"]
                .as_str()
                .cmp(&left["candle_date_time_utc"].as_str())
        });
        data.publications.push(SyntheticPaperFeedPublication {
            stage,
            candle_close,
            available_at,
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

    fn publications(&self) -> Vec<SyntheticPaperFeedPublication> {
        self.inner
            .lock()
            .expect("paper feed state lock")
            .publications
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
        let stage = data.stage.clone();
        data.requests.push(SyntheticPaperFeedRequest {
            stage,
            path: uri.path().to_owned(),
            served_at: UtcTimestamp::now(),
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
    second_missing_close: UtcTimestamp,
    latest_close: UtcTimestamp,
    started_at: UtcTimestamp,
    initial_available_at: UtcTimestamp,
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
    let latest_close = crate::scheduling::latest_completed_boundary(now, CandleInterval::M1)?;
    let first_open = UtcTimestamp(latest_close.0 - chrono::Duration::minutes(199));
    let started_at = UtcTimestamp(first_open.0 + chrono::Duration::minutes(100));
    let missing_index = 138_i64;
    let second_missing_index = missing_index + 1;
    let missing_open = UtcTimestamp(first_open.0 + chrono::Duration::minutes(missing_index));
    let missing_close = UtcTimestamp(missing_open.0 + CandleInterval::M1.duration());
    let second_missing_open =
        UtcTimestamp(first_open.0 + chrono::Duration::minutes(second_missing_index));
    let second_missing_close = UtcTimestamp(second_missing_open.0 + CandleInterval::M1.duration());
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
    let latest_h1_close = crate::scheduling::latest_completed_boundary(now, CandleInterval::H1)?;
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
        second_missing_close,
        latest_close,
        started_at,
        initial_available_at: UtcTimestamp(missing_close.0 + chrono::Duration::minutes(30)),
    })
}

fn test_require(
    condition: bool,
    message: impl Into<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    if condition {
        Ok(())
    } else {
        Err(std::io::Error::other(message.into()).into())
    }
}

fn test_require_eq<T: std::fmt::Debug + PartialEq>(
    expected: &T,
    actual: &T,
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if expected == actual {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("{label}: expected {expected:?}, got {actual:?}")).into())
    }
}

fn paper_economic_snapshot(
    market: &PaperMarketSnapshot,
) -> Result<serde_json::Value, serde_json::Error> {
    serde_json::to_value((
        market.cash_total,
        market.cash_free,
        market.cash_reserved,
        market.quantity,
        market.realized_pnl,
        market.total_fees,
        market.signal_count,
        market.fill_count,
    ))
}

struct PaperDurableTestSnapshot {
    view: serde_json::Value,
    receipt: Option<serde_json::Value>,
    events: serde_json::Value,
    checkpoint_digests: Vec<ContentHash>,
    observation_count: u64,
}

async fn paper_durable_test_snapshot(
    database: &crate::storage::owner::DatabaseHandle,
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

fn export_paper_recovery_projections_if_requested(
    export_root: Option<&std::path::Path>,
    before: &PaperSessionView,
    after: &PaperSessionView,
    fixture: &SyntheticPaperWireFixture,
    feed: &SyntheticPaperFeed,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(export_root) = export_root else {
        return Ok(());
    };
    if !export_root.is_absolute()
        || !export_root.is_dir()
        || std::fs::read_dir(export_root)?
            .next()
            .transpose()?
            .is_some()
    {
        return Err(
            "paper recovery projection export root must be an existing empty directory".into(),
        );
    }
    let before_bytes = serde_json::to_vec_pretty(before)?;
    let after_bytes = serde_json::to_vec_pretty(after)?;
    let before_path = export_root.join("paper-session-before-resume.json");
    let after_path = export_root.join("paper-session-after-resume.json");
    if !before_path.starts_with(export_root) || !after_path.starts_with(export_root) {
        return Err("paper recovery projection path escaped its export root".into());
    }
    std::fs::write(&before_path, &before_bytes)?;
    std::fs::write(&after_path, &after_bytes)?;
    let requests = feed.requests();
    let publications = feed.publications();
    let late = publications
        .get(1)
        .ok_or("synthetic late-bar publication receipt missing")?;
    let initial = publications
        .first()
        .ok_or("synthetic initial feed publication receipt missing")?;
    let receipt = serde_json::json!({
        "fixture_input_class": "SYNTHETIC_TEST_ONLY",
        "feed_endpoint": "loopback http via UpbitClient::synthetic_local",
        "request_count": requests.len(),
        "request_paths": requests.iter().map(|request| &request.path).collect::<Vec<_>>(),
        "request_stages": requests.iter().map(|request| &request.stage).collect::<Vec<_>>(),
        "request_served_at_utc": requests.iter().map(|request| request.served_at).collect::<Vec<_>>(),
        "authorization_header_present": requests.iter().any(|request| request.authorization_present),
        "candle_model_missing_close_utc": fixture.missing_close,
        "fixture_initial_publication_at_utc": initial.available_at,
        "fixture_late_available_at_utc": late.available_at,
        "fixture_late_available_lag_ms": (late.available_at.0 - late.candle_close.0).num_milliseconds(),
        "fixture_latest_close_utc": fixture.latest_close,
        "synthetic_first_availability_only": true,
        "not_actual_upbit_first_seen_or_fillability": true,
        "before_projection_sha256": ContentHash::of_bytes(&before_bytes),
        "after_projection_sha256": ContentHash::of_bytes(&after_bytes),
    });
    let receipt_bytes = serde_json::to_vec_pretty(&receipt)?;
    std::fs::write(export_root.join("fixture-receipt.json"), &receipt_bytes)?;
    let files = [
        before_path,
        after_path,
        export_root.join("fixture-receipt.json"),
    ];
    for path in files {
        let metadata = std::fs::symlink_metadata(&path)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(format!(
                "paper recovery projection is not a regular file: {}",
                path.display()
            )
            .into());
        }
    }
    Ok(())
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
    let feed = SyntheticPaperFeed::new(
        fixture.initial_rows.clone(),
        fixture.h1_rows.clone(),
        fixture.initial_available_at,
    );
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let server = runtime.block_on(SyntheticPaperFeedServer::start(feed.clone()))?;
    let owner = crate::storage::owner::DatabaseOwner::open(root.0.clone())?;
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

    let client = crate::market_data::UpbitClient::synthetic_local(&server.base_url)?;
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

        let late_available_at = fixture.latest_close;
        feed.publish_late_bar(
            fixture.late_rows[0].clone(),
            fixture.missing_close,
            late_available_at,
        );
        test_require_eq(
            &3_600_000_i64,
            &(late_available_at.0 - fixture.missing_close.0).num_milliseconds(),
            "synthetic fixture withholds the bar for exactly one hour",
        )?;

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

        feed.publish_late_bar(
            fixture.late_rows[1].clone(),
            fixture.second_missing_close,
            late_available_at,
        );
        test_require_eq(
            &3_540_000_i64,
            &(late_available_at.0 - fixture.second_missing_close.0).num_milliseconds(),
            "second synthetic boundary becomes available after its modeled 59-minute lag",
        )?;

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
        let (same_result_one, same_result_two, distinct_result) = tokio::join!(
            service.paper_session_write(same_one),
            service.paper_session_write(same_two),
            service.paper_session_write(distinct_write),
        );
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
        let successful_receipt = recovered_snapshot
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
        let publications = feed.publications();
        let late_publication = publications
            .get(1)
            .ok_or("first late fixture publication receipt missing")?;
        test_require_eq(
            &fixture.missing_close,
            &late_publication.candle_close,
            "late fixture publication is bound to the missing candle",
        )?;
        test_require_eq(
            &fixture.latest_close,
            &late_publication.available_at,
            "fixture first-availability time remains separate from candle model time",
        )?;
        test_require(
            late_publication.stage == "LATE_BAR_PUBLISHED",
            "fixture records its late-bar publication stage",
        )?;
        let second_late_publication = publications
            .get(2)
            .ok_or("second late fixture publication receipt missing")?;
        test_require_eq(
            &fixture.second_missing_close,
            &second_late_publication.candle_close,
            "second late fixture publication is bound to the later gap",
        )?;
        let export_root = std::env::var_os("BACKCRAFT_PAPER_RECOVERY_EXPORT_ROOT")
            .map(std::path::PathBuf::from);
        export_paper_recovery_projections_if_requested(
            export_root.as_deref(),
            &initial.session,
            &recovered_view,
            &fixture,
            &feed,
        )?;
        let _ = successful_receipt;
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

    let reopened_owner = crate::storage::owner::DatabaseOwner::open(root.0.clone())?;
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
                    control.action == crate::contracts::PaperSessionCommandAction::Resume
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
        &crate::contracts::PaperCommandOutcome::Replayed,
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
            market.verification.status == crate::contracts::PaperVerificationStatus::Pass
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
                crate::contracts::Side::Buy => &mut bought,
                crate::contracts::Side::Sell => &mut sold,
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
        &crate::contracts::PaperVerificationStatus::Fail,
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
        &crate::contracts::PaperVerificationStatus::Fail,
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
        &crate::contracts::PaperVerificationStatus::NotAvailable,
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
            market.verification.status == crate::contracts::PaperVerificationStatus::Fail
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

struct P13GeneratedSourceRoot(std::path::PathBuf);

impl Drop for P13GeneratedSourceRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

fn p13_fixture_destination() -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
    use std::path::Path;

    let destination = std::path::PathBuf::from(std::env::var("BACKCRAFT_P13_FIXTURE_EXPORT_ROOT")?);
    if !destination.is_absolute()
        || destination.parent() != Some(Path::new("/private/tmp"))
        || !destination
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|name| name.starts_with("backcraft-p13-fixture-"))
    {
        return Err("export root must be /private/tmp/backcraft-p13-fixture-*".into());
    }
    let mut ancestor = Some(destination.as_path());
    while let Some(path) = ancestor {
        if std::fs::symlink_metadata(path)?.file_type().is_symlink() {
            return Err(
                format!("fixture export path contains a symlink: {}", path.display()).into(),
            );
        }
        ancestor = path.parent();
    }
    if !std::fs::symlink_metadata(&destination)?.is_dir()
        || std::fs::read_dir(&destination)?
            .next()
            .transpose()?
            .is_some()
    {
        return Err("fixture export root must be an existing empty directory".into());
    }
    Ok(destination)
}

fn p13_fixture_as_of() -> Result<UtcTimestamp, Box<dyn std::error::Error>> {
    let requested = match std::env::var("BACKCRAFT_P13_FIXTURE_AS_OF") {
        Ok(value) => UtcTimestamp::parse_rfc3339(&value)?,
        Err(std::env::VarError::NotPresent) => UtcTimestamp::now(),
        Err(error) => return Err(error.into()),
    };
    Ok(crate::scheduling::latest_completed_boundary(
        requested,
        CandleInterval::H1,
    )?)
}

fn copy_new_regular_file(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    use std::io;
    use std::io::Write;

    let metadata = std::fs::symlink_metadata(source)?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err(format!("fixture source is not a regular file: {}", source.display()).into());
    }
    let mut input = std::fs::File::open(source)?;
    let mut output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    io::copy(&mut input, &mut output)?;
    output.flush()?;
    output.sync_all()?;
    Ok(())
}

fn copy_new_regular_tree(
    source: &std::path::Path,
    destination: &std::path::Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let metadata = std::fs::symlink_metadata(source)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(format!(
            "fixture source is not a regular directory: {}",
            source.display()
        )
        .into());
    }
    std::fs::create_dir(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let entry_metadata = std::fs::symlink_metadata(&source_path)?;
        if entry_metadata.file_type().is_symlink() {
            return Err(format!(
                "fixture raw tree contains a symlink: {}",
                source_path.display()
            )
            .into());
        }
        if entry_metadata.is_dir() {
            copy_new_regular_tree(&source_path, &destination_path)?;
        } else if entry_metadata.is_file() {
            copy_new_regular_file(&source_path, &destination_path)?;
        } else {
            return Err(format!(
                "fixture raw tree contains a special file: {}",
                source_path.display()
            )
            .into());
        }
    }
    Ok(())
}

fn collect_p13_fixture_hashes(
    root: &std::path::Path,
) -> Result<Vec<(String, ContentHash)>, Box<dyn std::error::Error>> {
    fn collect_files(
        root: &std::path::Path,
        current: &std::path::Path,
        paths: &mut Vec<std::path::PathBuf>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        for entry in std::fs::read_dir(current)? {
            let entry = entry?;
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            if metadata.file_type().is_symlink() {
                return Err(
                    format!("fixture export contains a symlink: {}", path.display()).into(),
                );
            }
            if metadata.is_dir() {
                collect_files(root, &path, paths)?;
            } else if metadata.is_file() {
                paths.push(path);
            } else {
                return Err(
                    format!("fixture export contains a special file: {}", path.display()).into(),
                );
            }
        }
        let _ = root;
        Ok(())
    }

    let mut paths = Vec::new();
    collect_files(root, root, &mut paths)?;
    paths.sort();
    paths
        .into_iter()
        .map(|path| {
            let relative = path.strip_prefix(root)?.to_string_lossy().into_owned();
            let digest = ContentHash::of_bytes(&std::fs::read(&path)?);
            Ok((relative, digest))
        })
        .collect()
}

fn p13_state_label(state: PaperSessionState) -> &'static str {
    match state {
        PaperSessionState::Running => "RUNNING",
        PaperSessionState::Paused => "PAUSED",
        PaperSessionState::Stopped => "STOPPED",
        PaperSessionState::RecoveryRequired => "RECOVERY_REQUIRED",
    }
}

fn p13_freshness_label(freshness: PaperFreshness) -> &'static str {
    match freshness {
        PaperFreshness::Live => "LIVE",
        PaperFreshness::Delayed => "DELAYED",
        PaperFreshness::Stale => "STALE",
        PaperFreshness::Offline => "OFFLINE",
    }
}

fn p13_start_mtf_pair_and_seed(
    database: &crate::storage::owner::DatabaseHandle,
    policy_ref: &PolicyRevisionRef,
    as_of: UtcTimestamp,
) -> Result<(PaperSessionId, PaperSessionId, UtcTimestamp), LabError> {
    let gap_boundary = UtcTimestamp(as_of.0 - chrono::Duration::hours(2));
    let first_m1_open = UtcTimestamp(gap_boundary.0 - chrono::Duration::minutes(1));
    let started_at = first_m1_open;
    let prior_h1_boundary = UtcTimestamp(gap_boundary.0 - chrono::Duration::hours(1));
    let source_first_open = UtcTimestamp(prior_h1_boundary.0 - chrono::Duration::hours(3));
    let recovery_policy = policy_ref.clone();
    let sibling_policy = policy_ref.clone();
    let (recovery_id, sibling_id) =
        database.call_blocking("p13_fixture_start_mtf_sessions", move |store| {
            let recovery = store.paper_write(
                &mtf_start_write("p13-mtf-recovery-start", recovery_policy)?,
                started_at,
            )?;
            let sibling = store.paper_write(
                &mtf_start_write("p13-mtf-paused-sibling-start", sibling_policy)?,
                started_at,
            )?;
            Ok((recovery.session.session_id, sibling.session.session_id))
        })?;

    let mut first_batch = h1_history(
        "p13-mtf-prestart-h1",
        source_first_open,
        &["100", "100", "100"],
    );
    first_batch.push(candle_obs_at(
        "p13-mtf-first-m1",
        "KRW-BTC",
        CandleInterval::M1,
        first_m1_open,
        "100",
        "100",
    ));
    database.call_blocking("p13_fixture_publish_mtf_seed", move |store| {
        let batch = synthetic_store_batch(store, first_batch, gap_boundary, "M1 H1 seed")?;
        store.reconcile_running_paper_sessions(&[batch], gap_boundary)?;
        Ok(())
    })?;
    Ok((recovery_id, sibling_id, gap_boundary))
}

fn p13_create_mtf_gap_and_paused_sibling(
    database: &crate::storage::owner::DatabaseHandle,
    policy_ref: &PolicyRevisionRef,
    as_of: UtcTimestamp,
) -> Result<serde_json::Value, LabError> {
    let (recovery_id, sibling_id, gap_boundary) =
        p13_start_mtf_pair_and_seed(database, policy_ref, as_of)?;
    let sibling_id_for_pause = sibling_id.clone();
    let sibling_pause = database.call_blocking("p13_fixture_pause_mtf_sibling", move |store| {
        let view = store
            .paper_get_session(&sibling_id_for_pause, gap_boundary)?
            .session;
        store.paper_write(
            &PaperSessionWrite::Pause {
                request_id: RequestId::new("p13-mtf-paused-sibling-pause")?,
                session_id: sibling_id_for_pause,
                expected_sequence: view.sequence,
            },
            gap_boundary,
        )
    })?;
    if sibling_pause.session.state != PaperSessionState::Paused {
        return Err(LabError::Internal(
            "P13 fixture sibling did not persist PAUSED".into(),
        ));
    }

    let second_m1 = candle_obs_at(
        "p13-mtf-missing-h1-successor",
        "KRW-BTC",
        CandleInterval::M1,
        gap_boundary,
        "100",
        "100",
    );
    let gap_observed_at = second_m1.candle.close_time_utc;
    database.call_blocking("p13_fixture_publish_missing_mtf_successor", move |store| {
        let batch = synthetic_store_batch(
            store,
            vec![second_m1],
            gap_observed_at,
            "missing H1 successor",
        )?;
        store.reconcile_running_paper_sessions(&[batch], gap_observed_at)?;
        Ok(())
    })?;

    let recovery_id_for_read = recovery_id.clone();
    let sibling_id_for_read = sibling_id.clone();
    database.call_blocking("p13_fixture_verify_mtf_recovery", move |store| {
        let recovery = store
            .paper_get_session(&recovery_id_for_read, as_of)?
            .session;
        let sibling = store
            .paper_get_session(&sibling_id_for_read, as_of)?
            .session;
        let recovery_events = store.paper_list_events(&recovery_id_for_read, None, 100)?;
        if recovery.state != PaperSessionState::RecoveryRequired
            || recovery.markets[0].signal_count != 0
            || recovery.markets[0].fill_count != 0
            || sibling.state != PaperSessionState::Paused
            || sibling.markets[0].signal_count != 0
            || sibling.markets[0].fill_count != 0
            || recovery_events
                .items
                .iter()
                .all(|event| event.kind != crate::contracts::PaperEventKind::RecoveryRequired)
            || recovery_events.items.iter().any(|event| {
                !event.signals.is_empty()
                    || !event.orders.is_empty()
                    || !event.order_events.is_empty()
                    || !event.fills.is_empty()
            })
        {
            return Err(LabError::DataCorrupt(
                "P13 MTF recovery fixture failed its durable flat-state contract".into(),
            ));
        }
        Ok(serde_json::json!({
            "recovery_session_id": recovery_id_for_read.as_str(),
            "recovery_state": p13_state_label(recovery.state),
            "recovery_signals": recovery.markets[0].signal_count,
            "recovery_fills": recovery.markets[0].fill_count,
            "paused_sibling_session_id": sibling_id_for_read.as_str(),
            "paused_sibling_state": p13_state_label(sibling.state),
            "paused_sibling_signals": sibling.markets[0].signal_count,
            "paused_sibling_fills": sibling.markets[0].fill_count,
            "source_boundary_missing": gap_observed_at,
            "fixture_input_class": "SYNTHETIC_TEST_ONLY"
        }))
    })
}

fn p13_create_paused_freshness_snapshot(
    database: &crate::storage::owner::DatabaseHandle,
    buy_hold_policy_ref: &PolicyRevisionRef,
    as_of: UtcTimestamp,
    label: &'static str,
    age_hours: i64,
    market: &'static str,
    expected_freshness: PaperFreshness,
) -> Result<serde_json::Value, LabError> {
    let finalized_at = UtcTimestamp(as_of.0 - chrono::Duration::hours(age_hours));
    let opened_at = UtcTimestamp(finalized_at.0 - CandleInterval::H1.duration());
    let observed_at = UtcTimestamp(finalized_at.0 + chrono::Duration::hours(1));
    let request_id = format!("p13-{label}-start");
    let policy_ref = buy_hold_policy_ref.clone();
    database.call_blocking("p13_fixture_create_paused_snapshot", move |store| {
        let started = store.paper_write(
            &paper_start_write_for_interval(
                &request_id,
                policy_ref,
                CandleInterval::H1,
                market,
            )?,
            opened_at,
        )?;
        let session_id = started.session.session_id;
        if started.session.state != PaperSessionState::Running {
            return Err(LabError::DataCorrupt(format!(
                "P13 {label} start returned {}",
                p13_state_label(started.session.state)
            )));
        }
        let bar = candle_obs_at(
            &format!("p13-{label}-flat-h1"),
            market,
            CandleInterval::H1,
            opened_at,
            "100",
            "100",
        );
        let batch = synthetic_store_batch(store, vec![bar], observed_at, "flat H1 marker")?;
        let advanced = store.reconcile_running_paper_sessions(&[batch], observed_at)?;
        let current = store.paper_get_session(&session_id, as_of)?.session;
        if current.markets[0].last_finalized_candle_at != Some(finalized_at) {
            return Err(LabError::DataCorrupt(format!(
                "P13 {label} candle was not reconciled: advanced={advanced}, state={}, sequence={}, events={}, last_finalized={:?}, started_at={opened_at}, observed_at={observed_at}, as_of={as_of}",
                p13_state_label(current.state),
                current.sequence,
                current.event_count,
                current.markets[0].last_finalized_candle_at,
            )));
        }
        let paused = store.paper_write(
            &PaperSessionWrite::Pause {
                request_id: RequestId::new(format!("p13-{label}-pause"))?,
                session_id: session_id.clone(),
                expected_sequence: current.sequence,
            },
            as_of,
        )?;
        let events = store.paper_list_events(&session_id, None, 100)?;
        let market_view = &paused.session.markets[0];
        if paused.session.state != PaperSessionState::Paused
            || market_view.freshness != expected_freshness
            || market_view.last_finalized_candle_at != Some(finalized_at)
            || market_view.last_source_event_at != Some(observed_at)
            || observed_at.0 - finalized_at.0 != chrono::Duration::hours(1)
            || market_view.signal_count != 0
            || market_view.fill_count != 0
            || events.items.iter().any(|event| {
                !event.signals.is_empty()
                    || !event.orders.is_empty()
                    || !event.order_events.is_empty()
                    || !event.fills.is_empty()
            })
        {
            return Err(LabError::DataCorrupt(format!(
                "P13 {label} snapshot mismatch: state={}, freshness={}, expected_freshness={}, finalized={:?}/{finalized_at:?}, source={:?}/{observed_at:?}, signals={}, fills={}, age_seconds={}",
                p13_state_label(paused.session.state),
                p13_freshness_label(market_view.freshness),
                p13_freshness_label(expected_freshness),
                market_view.last_finalized_candle_at,
                market_view.last_source_event_at,
                market_view.signal_count,
                market_view.fill_count,
                (as_of.0 - finalized_at.0).num_seconds(),
            )));
        }
        Ok(serde_json::json!({
            "label": label,
            "session_id": session_id.as_str(),
            "state": p13_state_label(paused.session.state),
            "freshness": p13_freshness_label(market_view.freshness),
            "decision_interval": "H1",
            "age_seconds_at_as_of": (as_of.0 - finalized_at.0).num_seconds(),
            "last_finalized_candle_at": finalized_at,
            "last_source_event_at": observed_at,
            "source_lag_seconds": 3600,
            "signals": market_view.signal_count,
            "fills": market_view.fill_count,
            "fixture_input_class": "SYNTHETIC_TEST_ONLY"
        }))
    })
}

fn export_p13_paper_fixture(
    destination: &std::path::Path,
    as_of: UtcTimestamp,
) -> Result<(), Box<dyn std::error::Error>> {
    let source_root = std::env::temp_dir().join(format!(
        "spot-lab-p13-fixture-source-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir(&source_root)?;
    let _source_guard = P13GeneratedSourceRoot(source_root.clone());
    let scenarios = p13_generate_closed_source_root(&source_root, as_of)?;
    p13_copy_closed_source_root(&source_root, destination, as_of, &scenarios)
}

fn p13_generate_closed_source_root(
    source_root: &std::path::Path,
    as_of: UtcTimestamp,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let owner = crate::storage::owner::DatabaseOwner::open(source_root.to_path_buf())?;
    let database = owner.handle();
    let policy_created_at = UtcTimestamp(as_of.0 - chrono::Duration::hours(10));
    let policy_request = PolicyWrite::Create {
        request_id: RequestId::new("p13-export-mtf-policy")?,
        definition: mtf_rules_revision().definition,
    };
    let policy_ref = database.call_blocking("p13_fixture_create_policy", move |store| {
        let revision = store.write_policy(&policy_request, policy_created_at)?;
        let option = store
            .paper_start_options()?
            .policy_options
            .into_iter()
            .find(|option| option.reference == revision.snapshot.reference)
            .ok_or_else(|| LabError::DataCorrupt("P13 MTF policy option missing".into()))?;
        if !option.supported {
            return Err(LabError::InvalidConfig(
                "P13 MTF fixture policy is not supported".into(),
            ));
        }
        Ok(revision.snapshot.reference)
    })?;
    let mtf = p13_create_mtf_gap_and_paused_sibling(&database, &policy_ref, as_of)?;
    let buy_hold_policy_ref = database.call_blocking("p13_fixture_find_buy_hold", |store| {
        store
            .paper_start_options()?
            .policy_options
            .into_iter()
            .find(|option| option.family == StrategyKind::BuyAndHold && option.supported)
            .map(|option| option.reference)
            .ok_or_else(|| {
                LabError::InvalidConfig("P13 Buy-and-hold fixture policy unavailable".into())
            })
    })?;
    let freshness = [
        ("live", 1, "KRW-ETH", PaperFreshness::Live),
        ("delayed", 2, "KRW-XRP", PaperFreshness::Delayed),
        ("stale", 3, "KRW-ADA", PaperFreshness::Stale),
        ("offline", 5, "KRW-DOGE", PaperFreshness::Offline),
    ]
    .into_iter()
    .map(|(label, age_hours, market, expected)| {
        p13_create_paused_freshness_snapshot(
            &database,
            &buy_hold_policy_ref,
            as_of,
            label,
            age_hours,
            market,
            expected,
        )
    })
    .collect::<Result<Vec<_>, _>>()?;

    drop(database);
    owner.shutdown()?;
    let wal_path = source_root.join("lab.sqlite-wal");
    if wal_path.exists() && std::fs::metadata(&wal_path)?.len() != 0 {
        return Err(
            "DatabaseOwner shutdown left a nonempty WAL; refusing incomplete export".into(),
        );
    }
    Ok(serde_json::json!({
        "mtf": mtf,
        "paused_freshness_sessions": freshness
    }))
}

fn p13_copy_closed_source_root(
    source_root: &std::path::Path,
    destination: &std::path::Path,
    as_of: UtcTimestamp,
    scenarios: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    if std::fs::read_dir(destination)?
        .next()
        .transpose()?
        .is_some()
    {
        return Err("fixture export destination changed after validation".into());
    }
    copy_new_regular_file(
        &source_root.join("lab.sqlite"),
        &destination.join("lab.sqlite"),
    )?;
    copy_new_regular_tree(&source_root.join("raw"), &destination.join("raw"))?;
    let file_hashes = collect_p13_fixture_hashes(destination)?;
    let database_sha256 = file_hashes
        .iter()
        .find(|(path, _)| path == "lab.sqlite")
        .map(|(_, digest)| digest.clone())
        .ok_or("fixture export omitted lab.sqlite")?;
    let fixture_sha256 = ContentHash::of_value(&file_hashes)?;
    let raw_object_count = file_hashes
        .iter()
        .filter(|(path, _)| path.ends_with("metadata.json"))
        .count();
    let mtf = scenarios
        .get("mtf")
        .cloned()
        .ok_or("fixture scenario receipt omitted MTF status")?;
    let freshness = scenarios
        .get("paused_freshness_sessions")
        .cloned()
        .ok_or("fixture scenario receipt omitted freshness snapshots")?;
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "fixture": "P13_SYNTHETIC_PAPER_MTF_ACCEPTANCE",
            "fixture_input_class": "SYNTHETIC_TEST_ONLY",
            "as_of_utc": as_of,
            "owner_shutdown_before_copy": true,
            "destination": destination,
            "mtf": mtf,
            "paused_freshness_sessions": freshness,
            "raw_object_count": raw_object_count,
            "database_sha256": database_sha256,
            "fixture_files_sha256": fixture_sha256,
            "fixture_file_count": file_hashes.len()
        }))?
    );
    Ok(())
}

#[test]
#[ignore = "explicit synthetic P13 fixture export; requires BACKCRAFT_P13_FIXTURE_EXPORT_ROOT"]
fn export_p13_paper_mtf_fixture_for_native_acceptance() -> Result<(), Box<dyn std::error::Error>> {
    let destination = p13_fixture_destination()?;
    let as_of = p13_fixture_as_of()?;
    export_p13_paper_fixture(&destination, as_of)
}

#[test]
fn same_market_checkpoint_json_is_byte_stable_without_external_source_cursors()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = ts("2025-01-02T00:00:00Z");
    let mut checkpoint = mtf_checkpoint(&PaperSessionId::new("paper-compat-pin")?, started_at)?;
    let sources = btc_sources([(
        CandleInterval::H1,
        h1_history(
            "compat-h1",
            ts("2025-01-01T21:00:00Z"),
            &["100", "101", "102"],
        ),
    )]);
    checkpoint.warm_up_pre_start(&[], &sources, None, started_at)?;
    let decision = candle_obs(
        "compat-m1",
        "KRW-BTC",
        CandleInterval::M1,
        "2025-01-02T00:00:00Z",
        "102",
        "103",
    );
    let outcome = checkpoint.step_bar(&decision, &sources, None, ts("2025-01-02T00:01:00Z"))?;
    assert!(outcome.did_advance);

    assert_eq!(
        checkpoint
            .source_cursors
            .get(&CandleInterval::H1)
            .map(|cursor| cursor.completed_bars),
        Some(3)
    );

    // Pinned from the stored-row encoding (`serde_json::to_string` + `of_bytes`)
    // before external source cursors existed.
    let json = serde_json::to_string(&checkpoint)?;
    assert_eq!(
        ContentHash::of_bytes(json.as_bytes()).as_str(),
        "a93f747f3a80fafd104829c870cc1cb3bb9d7cea4531c095d55750a95a0896d4"
    );
    assert!(!json.contains("external_source_cursors"));
    let reparsed: PaperMarketCheckpoint = serde_json::from_str(&json)?;
    assert_eq!(serde_json::to_string(&reparsed)?, json);
    Ok(())
}

fn source_ref_indicator(
    id: &str,
    indicator: PolicyIndicatorKind,
    source_interval: Option<CandleInterval>,
    source_market: Option<&str>,
) -> PolicyIndicator {
    PolicyIndicator {
        id: id.into(),
        indicator,
        source_interval,
        source_market: source_market.map(|code| MarketId::parse_upbit(code).expect("valid market")),
    }
}

/// KRW-XRP M15 decisions gated by KRW-BTC H1 SMA(2) > 150, the fixture of
/// `policy_engine::tests::cross_market_backtest_enforces_strict_causality_pit_invariance_and_fail_closed_admission`.
fn btc_regime_filter_revision() -> FrozenPolicyRevision {
    let mut revision = rules_revision_with_indicators(
        "xrp-btc-filter",
        "xrp-btc-filter-rev1",
        "xrp_with_btc_h1_filter",
        vec![
            source_ref_indicator("xrp_close", PolicyIndicatorKind::Close, None, None),
            source_ref_indicator(
                "btc_h1_sma2",
                PolicyIndicatorKind::Sma { window: 2 },
                Some(CandleInterval::H1),
                Some("KRW-BTC"),
            ),
        ],
    );
    let PolicyProgram::Rules { program } = &mut revision.definition.program else {
        unreachable!("cross-market fixture has a rules program");
    };
    program.rules = vec![PolicyRule {
        id: "btc_regime_long".into(),
        condition: BoolExpr::Compare {
            comparison: CompareOp::Gt,
            left: NumericExpr::Indicator {
                id: "btc_h1_sma2".into(),
            },
            right: NumericExpr::Constant { value: 150.0 },
        },
        target: PolicyTarget::Weight {
            value: NumericExpr::Constant { value: 1.0 },
        },
    }];
    program.fallback = PolicyTarget::Weight {
        value: NumericExpr::Constant { value: 0.0 },
    };
    revision.family = StrategyKind::Other;
    revision.reference.definition_digest =
        ContentHash::of_value(&revision.definition).expect("definition digest");
    revision
}

fn rules_checkpoint_on(
    session_id: &str,
    market: &str,
    interval: CandleInterval,
    started_at: UtcTimestamp,
    revision: &FrozenPolicyRevision,
) -> Result<PaperMarketCheckpoint, LabError> {
    PaperMarketCheckpoint::new(
        &PaperSessionId::new(session_id)?,
        MarketId::parse_upbit(market)?,
        revision,
        interval,
        interval,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(Decimal::from(100_000))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )
}

fn contiguous_bars(
    market: &str,
    interval: CandleInterval,
    first_open: UtcTimestamp,
    closes: &[&str],
) -> Vec<CandleObservation> {
    closes
        .iter()
        .enumerate()
        .map(|(index, close)| {
            let offset =
                interval.duration() * i32::try_from(index).expect("fixture count fits i32");
            candle_obs_at(
                &format!("{market}-{interval:?}-{index}"),
                market,
                interval,
                UtcTimestamp(first_open.0 + offset),
                close,
                close,
            )
        })
        .collect()
}

/// Step each actual decision bar at its close and collect the emitted signals.
fn step_signals(
    checkpoint: &mut PaperMarketCheckpoint,
    bars: &[CandleObservation],
    sources: &PaperSourceBars,
) -> Result<Vec<SignalRecord>, LabError> {
    let mut signals = Vec::new();
    for bar in bars {
        let outcome = checkpoint.step_bar(bar, sources, None, bar.candle.close_time_utc)?;
        assert!(
            outcome.did_advance,
            "decision bar closing {} must advance",
            bar.candle.close_time_utc
        );
        signals.extend(outcome.events.into_iter().flat_map(|event| event.signals));
    }
    Ok(signals)
}

fn policy_value(signal: &SignalRecord, id: &str) -> f64 {
    signal
        .indicators
        .policy_values
        .iter()
        .find(|value| value.id == id)
        .unwrap_or_else(|| panic!("signal at {} lacks {id}", signal.signal_time))
        .value
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture drives the paper checkpoint and the historical engine over identical bars"
)]
fn paper_external_source_market_matches_hand_computed_backtest_without_lookahead()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{
        CollectRequest, DatasetManifest, DatasetSnapshot, DatasetStatus, MarketDataOrigin,
    };
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let xrp = MarketId::parse_upbit("KRW-XRP")?;
    let revision = btc_regime_filter_revision();
    // KRW-BTC H1 closes from 00:00; the 04:00..05:00 bar and the 05:00..06:00
    // suffix close after the last decision (04:45) and must not leak into it.
    let btc_h1 = contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-01T00:00:00Z"),
        &["100", "100", "200", "300", "50", "9999"],
    );
    let xrp_m15 = contiguous_bars(
        "KRW-XRP",
        CandleInterval::M15,
        ts("2025-01-01T01:00:00Z"),
        &["1000"; 20],
    );
    // Session-market H1 bars are not a stream of this policy and must stay unread.
    let xrp_h1 = contiguous_bars(
        "KRW-XRP",
        CandleInterval::H1,
        ts("2025-01-01T00:00:00Z"),
        &["1000000"; 6],
    );
    let sources: PaperSourceBars = BTreeMap::from([
        ((btc.clone(), CandleInterval::H1), btc_h1.clone()),
        ((xrp.clone(), CandleInterval::H1), xrp_h1),
    ]);

    let eval_start = ts("2025-01-01T02:00:00Z");
    let mut checkpoint = rules_checkpoint_on(
        "paper-xmarket-parity",
        "KRW-XRP",
        CandleInterval::M15,
        eval_start,
        &revision,
    )?;
    // Bars closing 02:00..04:45 are decisions; the 04:45..05:00 bar evaluates the last one.
    let signals = step_signals(&mut checkpoint, &xrp_m15[3..=15], &sources)?;
    let paper = signals
        .iter()
        .map(|signal| {
            (
                signal.signal_time,
                policy_value(signal, "btc_h1_sma2"),
                signal.raw_target_weight.get(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(paper.len(), 12);
    for (signal_time, btc_sma, raw_target) in &paper {
        let (expected_sma, expected_target) = if *signal_time < ts("2025-01-01T03:00:00Z") {
            (100.0, Decimal::ZERO)
        } else if *signal_time < ts("2025-01-01T04:00:00Z") {
            (150.0, Decimal::ZERO)
        } else {
            (250.0, Decimal::ONE)
        };
        assert!(
            (btc_sma - expected_sma).abs() < 1e-9,
            "at {signal_time} expected KRW-BTC H1 SMA {expected_sma}, got {btc_sma}"
        );
        assert_eq!(*raw_target, expected_target, "raw target at {signal_time}");
    }
    // The bar closing at 03:00 is in the map for the 02:45 decision but closes
    // after it; the 03:00 decision closes exactly with it and uses it.
    assert_eq!(paper[3].0, ts("2025-01-01T02:45:00Z"));
    assert!((paper[3].1 - 100.0).abs() < 1e-9);
    assert_eq!(paper[4].0, ts("2025-01-01T03:00:00Z"));
    assert!((paper[4].1 - 150.0).abs() < 1e-9);

    assert!(checkpoint.source_cursors.is_empty());
    let cursor = &checkpoint.external_source_cursors[&btc][&CandleInterval::H1];
    assert_eq!(cursor.last_bar_close_utc, Some(ts("2025-01-01T04:00:00Z")));
    assert_eq!(cursor.completed_bars, 4);
    let json = serde_json::to_string(&checkpoint)?;
    let reparsed: PaperMarketCheckpoint = serde_json::from_str(&json)?;
    assert_eq!(
        reparsed.external_source_cursors,
        checkpoint.external_source_cursors
    );
    assert_eq!(serde_json::to_string(&reparsed)?, json);

    // The historical engine over the same bars yields the same decision sequence.
    let eval_range = UtcRange::new(eval_start, ts("2025-01-01T05:00:00Z"))?;
    let snapshot = |id: &str,
                    market: &MarketId,
                    interval: CandleInterval,
                    observations: Vec<CandleObservation>|
     -> Result<DatasetSnapshot, LabError> {
        let coverage = UtcRange::new(
            observations[0].candle.open_time_utc,
            observations[observations.len() - 1].candle.close_time_utc,
        )?;
        Ok(DatasetSnapshot {
            manifest: DatasetManifest {
                schema_version: "1.0".into(),
                id: DatasetId::new(id)?,
                request: CollectRequest {
                    request_id: RequestId::new(format!("req-{id}"))?,
                    markets: vec![market.clone()],
                    range: coverage,
                    data_resolution: interval,
                    warmup_bars: 0,
                    completed_only: true,
                },
                coverage,
                status: DatasetStatus::Ready,
                row_count: u64::try_from(observations.len()).expect("fixture count fits u64"),
                normalizer_version: "fixture-v1".into(),
                gap_policy: "FAIL_CLOSED".into(),
                semantic_digest: ContentHash::of_value(&observations)?,
                provenance_digest: ContentHash::of_bytes(id.as_bytes()),
                raw_objects: Vec::new(),
                quality_issues: Vec::new(),
                reuse: None,
                origin: MarketDataOrigin::SyntheticTestOnly,
            },
            observations,
        })
    };
    let datasets = vec![
        snapshot("ds-xrp-m15", &xrp, CandleInterval::M15, xrp_m15)?,
        snapshot("ds-btc-h1", &btc, CandleInterval::H1, btc_h1)?,
    ];
    let spec = ExperimentSpec {
        schema_version: "3.0".into(),
        dataset_ids: datasets
            .iter()
            .map(|dataset| dataset.manifest.id.clone())
            .collect(),
        markets: vec![xrp],
        range: eval_range,
        strategies: Vec::new(),
        policy_selections: vec![revision.reference.clone()],
        causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
        capital_mode: None,
        decision_interval: CandleInterval::M15,
        execution_resolution: CandleInterval::M15,
        latency_ms: 0,
        initial_cash: QuoteAmount::new(Decimal::from(100_000))?,
        costs: zero_cost_policy(),
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        protection: None,
        market_rules: MarketRuleSnapshot {
            id: RuleSnapshotId::new("cross-market-rules")?,
            provenance: RuleProvenance::ExplicitScenario,
            valid_range: eval_range,
            observed_at: eval_start,
            source_refs: vec!["synthetic://cross-market".into()],
            assumption_label: "fixture".into(),
            min_notional: QuoteAmount::new(Decimal::ONE)?,
            quantity_step: AssetQuantity::new(Decimal::new(1, 4))?,
            ticks: vec![TickBand {
                lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                tick: PriceKrw::new(Decimal::ONE)?,
            }],
            fee_schedule: None,
            trading_state: None,
            maintenance_windows: Vec::new(),
        },
        market_rules_history: Vec::new(),
        terminal_policy: TerminalPolicy::LiquidateScenario,
        evidence_snapshot_id: None,
        pit_policy: PitPolicy::StrictPit,
        evidence_unavailable: EvidenceUnavailablePolicy::CashWithMatchedControl,
        report_clock: ReportClock {
            timezone: "UTC".into(),
            min_annualization_days: 1,
            risk_free_annual: 0.0,
        },
        seed: 7,
    };
    let plan = crate::planning::resolve_with_policies(
        &spec,
        &datasets,
        None,
        std::slice::from_ref(&revision),
    )?;
    assert_eq!(plan.admissions[0].status, AdmissionStatus::Eligible);
    let ledger = crate::engine::run_model_with_cache(
        &plan,
        &datasets,
        None,
        &RunId::new("paper-xmarket-parity-backtest")?,
        &plan.admissions[0],
        0,
        &|| false,
        None,
    )?;
    let backtest = ledger
        .signals
        .iter()
        .filter(|signal| !signal.reasons.contains(&ReasonCode::ArtificialTerminalExit))
        .map(|signal| {
            (
                signal.signal_time,
                policy_value(signal, "btc_h1_sma2"),
                signal.raw_target_weight.get(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(paper, backtest);
    Ok(())
}

#[test]
fn paper_defers_on_late_external_bar_then_evaluates_the_decision_once()
-> Result<(), Box<dyn std::error::Error>> {
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let btc_h1 = contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-01T00:00:00Z"),
        &["100", "100", "200"],
    );
    let xrp_m15 = contiguous_bars(
        "KRW-XRP",
        CandleInterval::M15,
        ts("2025-01-01T01:45:00Z"),
        &["1000"; 6],
    );
    let published = BTreeMap::from([((btc.clone(), CandleInterval::H1), btc_h1[..2].to_vec())]);
    let mut checkpoint = rules_checkpoint_on(
        "paper-xmarket-late-source",
        "KRW-XRP",
        CandleInterval::M15,
        ts("2025-01-01T02:00:00Z"),
        &btc_regime_filter_revision(),
    )?;
    // Decisions 02:00..02:45 need KRW-BTC only through its 02:00 close.
    assert_eq!(
        step_signals(&mut checkpoint, &xrp_m15[..5], &published)?.len(),
        4
    );

    // The 03:15 decision bar is published before the KRW-BTC bar closing at
    // 03:00 that the pending 03:00 decision needs.
    let next = &xrp_m15[5];
    let before = checkpoint.checkpoint_digest()?;
    let waiting = checkpoint.step_bar(next, &published, None, next.candle.close_time_utc)?;
    assert!(!waiting.did_advance);
    assert!(waiting.events.is_empty());
    assert_eq!(
        waiting.preparation.map(|preparation| preparation.status),
        Some(crate::contracts::DecisionPreparationStatus::AwaitingPolicySources)
    );
    assert_eq!(checkpoint.checkpoint_digest()?, before);

    let arrived = BTreeMap::from([((btc.clone(), CandleInterval::H1), btc_h1)]);
    let signals = step_signals(&mut checkpoint, std::slice::from_ref(next), &arrived)?;
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].signal_time, ts("2025-01-01T03:00:00Z"));
    assert!((policy_value(&signals[0], "btc_h1_sma2") - 150.0).abs() < 1e-9);

    // Re-delivering the same decision bar does not evaluate it again.
    let replay = checkpoint.step_bar(next, &arrived, None, ts("2025-01-01T03:16:00Z"))?;
    assert!(!replay.did_advance);
    assert!(replay.events.is_empty());
    assert_eq!(checkpoint.signal_count, 5);
    assert_eq!(
        checkpoint.external_source_cursors[&btc][&CandleInterval::H1].completed_bars,
        3
    );
    Ok(())
}

#[test]
fn paper_external_source_interior_gap_needs_coverage_for_the_source_market()
-> Result<(), Box<dyn std::error::Error>> {
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let xrp = MarketId::parse_upbit("KRW-XRP")?;
    let mut checkpoint = rules_checkpoint_on(
        "paper-xmarket-gap",
        "KRW-XRP",
        CandleInterval::M15,
        ts("2025-01-02T10:00:00Z"),
        &btc_regime_filter_revision(),
    )?;
    let mut rows = contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-02T08:00:00Z"),
        &["100", "100"],
    );
    let warm = BTreeMap::from([((btc.clone(), CandleInterval::H1), rows.clone())]);
    assert!(checkpoint.feed_sources_until(&warm, ts("2025-01-02T10:00:00Z"))?);

    // KRW-BTC has no 10:00..11:00 bar before the 11:00..12:00 bar.
    rows.push(candle_obs(
        "btc-after-hole",
        "KRW-BTC",
        CandleInterval::H1,
        "2025-01-02T11:00:00Z",
        "200",
        "200",
    ));
    let holed = BTreeMap::from([((btc.clone(), CandleInterval::H1), rows)]);
    let decision_close = ts("2025-01-02T12:00:00Z");
    let before = checkpoint.checkpoint_digest()?;
    assert!(matches!(
        checkpoint.feed_sources_until(&holed, decision_close),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(checkpoint.checkpoint_digest()?, before);

    let session_market_proof = verified_h1_omission_10_to_11(&xrp)?;
    let mut frame = PreparedPaperSourceFrame::new(&checkpoint.evaluator, &holed)
        .with_provider_coverage(&session_market_proof);
    assert!(matches!(
        checkpoint.feed_sources_until_prepared(&mut frame, decision_close),
        Err(LabError::DataGap(_))
    ));
    assert_eq!(checkpoint.checkpoint_digest()?, before);

    let source_market_proof = verified_h1_omission_10_to_11(&btc)?;
    let mut frame = PreparedPaperSourceFrame::new(&checkpoint.evaluator, &holed)
        .with_provider_coverage(&source_market_proof);
    assert!(checkpoint.feed_sources_until_prepared(&mut frame, decision_close)?);
    let cursor = &checkpoint.external_source_cursors[&btc][&CandleInterval::H1];
    assert_eq!(cursor.last_bar_close_utc, Some(decision_close));
    assert_eq!(cursor.completed_bars, 3);
    Ok(())
}

#[test]
fn paper_same_interval_streams_on_two_markets_read_only_their_own_bars()
-> Result<(), Box<dyn std::error::Error>> {
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let xrp = MarketId::parse_upbit("KRW-XRP")?;
    let revision = rules_revision_with_indicators(
        "paper-two-market-h1",
        "paper-two-market-h1-r1",
        "two_market_h1_close",
        vec![
            source_ref_indicator(
                "xrp_h1_close",
                PolicyIndicatorKind::Close,
                Some(CandleInterval::H1),
                None,
            ),
            source_ref_indicator(
                "btc_h1_close",
                PolicyIndicatorKind::Close,
                Some(CandleInterval::H1),
                Some("KRW-BTC"),
            ),
        ],
    );
    let started_at = ts("2025-01-02T10:00:00Z");
    let mut checkpoint = rules_checkpoint_on(
        "paper-two-market-h1",
        "KRW-XRP",
        CandleInterval::M15,
        started_at,
        &revision,
    )?;
    assert!(checkpoint.source_cursors.contains_key(&CandleInterval::H1));
    assert!(checkpoint.external_source_cursors[&btc].contains_key(&CandleInterval::H1));

    let xrp_h1 = contiguous_bars(
        "KRW-XRP",
        CandleInterval::H1,
        ts("2025-01-02T09:00:00Z"),
        &["10"],
    );
    let btc_h1 = contiguous_bars(
        "KRW-BTC",
        CandleInterval::H1,
        ts("2025-01-02T09:00:00Z"),
        &["1000"],
    );
    let sources = BTreeMap::from([
        ((xrp.clone(), CandleInterval::H1), xrp_h1.clone()),
        ((btc.clone(), CandleInterval::H1), btc_h1.clone()),
    ]);
    let decisions = contiguous_bars("KRW-XRP", CandleInterval::M15, started_at, &["5", "5"]);
    let signals = step_signals(&mut checkpoint, &decisions, &sources)?;
    assert_eq!(signals.len(), 1);
    assert!((policy_value(&signals[0], "xrp_h1_close") - 10.0).abs() < 1e-9);
    assert!((policy_value(&signals[0], "btc_h1_close") - 1000.0).abs() < 1e-9);
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].last_bar_digest,
        Some(xrp_h1[0].content_digest.clone())
    );
    assert_eq!(
        checkpoint.external_source_cursors[&btc][&CandleInterval::H1].last_bar_digest,
        Some(btc_h1[0].content_digest.clone())
    );

    // A session-market bar filed under the KRW-BTC stream fails closed.
    let misfiled = BTreeMap::from([
        ((xrp, CandleInterval::H1), xrp_h1.clone()),
        ((btc, CandleInterval::H1), xrp_h1),
    ]);
    let mut fresh = rules_checkpoint_on(
        "paper-two-market-h1-misfiled",
        "KRW-XRP",
        CandleInterval::M15,
        started_at,
        &revision,
    )?;
    assert!(matches!(
        fresh.feed_sources_until(&misfiled, started_at),
        Err(LabError::DataCorrupt(_))
    ));
    Ok(())
}

#[test]
fn paper_external_stream_at_the_decision_interval_reaches_the_decision_close()
-> Result<(), Box<dyn std::error::Error>> {
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let revision = rules_revision_with_indicators(
        "paper-btc-m15-reference",
        "paper-btc-m15-reference-r1",
        "btc_m15_reference",
        vec![source_ref_indicator(
            "btc_close",
            PolicyIndicatorKind::Close,
            None,
            Some("KRW-BTC"),
        )],
    );
    let mut checkpoint = rules_checkpoint_on(
        "paper-btc-m15-reference",
        "KRW-ETH",
        CandleInterval::M15,
        ts("2025-01-02T10:00:00Z"),
        &revision,
    )?;
    assert!(checkpoint.source_cursors.is_empty());
    assert!(checkpoint.external_source_cursors[&btc].contains_key(&CandleInterval::M15));

    let decisions = contiguous_bars(
        "KRW-ETH",
        CandleInterval::M15,
        ts("2025-01-02T10:00:00Z"),
        &["5", "5"],
    );
    let btc_m15 = contiguous_bars(
        "KRW-BTC",
        CandleInterval::M15,
        ts("2025-01-02T09:45:00Z"),
        &["100", "200", "300"],
    );
    let first = &decisions[0];
    let before = checkpoint.checkpoint_digest()?;
    let early = BTreeMap::from([((btc.clone(), CandleInterval::M15), btc_m15[..1].to_vec())]);
    let waiting = checkpoint.step_bar(first, &early, None, first.candle.close_time_utc)?;
    assert!(!waiting.did_advance);
    assert_eq!(checkpoint.checkpoint_digest()?, before);

    // The bar closing at 10:30 is published but closes after the 10:15 decision.
    let sources = BTreeMap::from([((btc.clone(), CandleInterval::M15), btc_m15)]);
    let signals = step_signals(&mut checkpoint, &decisions, &sources)?;
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].signal_time, first.candle.close_time_utc);
    assert!((policy_value(&signals[0], "btc_close") - 200.0).abs() < 1e-9);
    assert_eq!(
        checkpoint.external_source_cursors[&btc][&CandleInterval::M15].last_bar_close_utc,
        Some(first.candle.close_time_utc)
    );
    Ok(())
}

#[test]
fn paper_shadow_rejects_external_source_market_baseline_or_candidate()
-> Result<(), Box<dyn std::error::Error>> {
    let root = PaperFeedTestRoot::new()?;
    let mut store = crate::storage::Store::open(&root.0)?;
    let started_at = ts("2025-01-02T00:00:00Z");
    store
        .seed_builtin_policies_once(&crate::contracts::builtin_policy_definitions()?, started_at)?;
    let policy_ref = store
        .paper_start_options()?
        .policy_options
        .into_iter()
        .find(|option| option.family == StrategyKind::BuyAndHold && option.supported)
        .expect("supported buy-and-hold fixture policy")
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
            request: crate::contracts::PaperShadowRequest {
                session_id: session.session_id.clone(),
                market: btc.clone(),
                expected_session_sequence: session.sequence,
                expected_baseline_policy_ref: baseline.reference.clone(),
                candidate_policy_ref: candidate.reference.clone(),
                cutoff: started_at,
            },
            session: session.clone(),
            configuration: crate::contracts::PaperSessionStartRequest {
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

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture family pins checkpoint streams and both option stream lists against the probe market"
)]
fn paper_checkpoint_accepts_external_source_market_policy_and_lists_its_feeds()
-> Result<(), Box<dyn std::error::Error>> {
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let eth = MarketId::parse_upbit("KRW-ETH")?;
    let revision = btc_regime_filter_revision();
    let started_at = ts("2025-01-01T00:00:00Z");
    let on_xrp = rules_checkpoint_on(
        "paper-cross-market-session",
        "KRW-XRP",
        CandleInterval::M15,
        started_at,
        &revision,
    )?;
    assert!(on_xrp.source_cursors.is_empty());
    assert_eq!(
        on_xrp.external_source_cursors,
        BTreeMap::from([(
            btc.clone(),
            BTreeMap::from([(
                CandleInterval::H1,
                PaperSourceCursor::empty(CandleInterval::H1)
            )])
        )])
    );
    // The same reference on its own market is a same-market stream.
    let on_btc = rules_checkpoint_on(
        "paper-cross-market-on-btc",
        "KRW-BTC",
        CandleInterval::M15,
        started_at,
        &revision,
    )?;
    assert!(on_btc.external_source_cursors.is_empty());
    assert!(on_btc.source_cursors.contains_key(&CandleInterval::H1));

    // The option lists explicit feeds from the definition, including the
    // KRW-BTC feed that the KRW-BTC support probe sees as same-market.
    let option = policy_option_from_revision(&revision);
    assert!(option.supported);
    assert_eq!(option.unavailable_reason, None);
    assert_eq!(
        option.external_source_feeds,
        vec![PaperExternalSourceFeed {
            market: btc,
            interval: Some(CandleInterval::H1),
        }]
    );
    let mut eth_revision = revision;
    let PolicyProgram::Rules { program } = &mut eth_revision.definition.program else {
        unreachable!("cross-market fixture has a rules program");
    };
    program.indicators[1].source_market = Some(eth.clone());
    eth_revision.reference.definition_digest = ContentHash::of_value(&eth_revision.definition)?;
    let eth_option = policy_option_from_revision(&eth_revision);
    assert!(eth_option.supported);
    assert_eq!(
        eth_option.external_source_feeds,
        vec![PaperExternalSourceFeed {
            market: eth,
            interval: Some(CandleInterval::H1),
        }]
    );

    let same_market = policy_option_from_revision(&mtf_rules_revision());
    assert!(same_market.external_source_feeds.is_empty());
    assert!(
        serde_json::to_value(&same_market)?
            .get("external_source_feeds")
            .is_none()
    );

    // `source_intervals` lists only streams without an explicit market, so it
    // does not depend on whether the feed names the KRW-BTC probe market.
    let m15_feeds = |source_market: Option<&str>, session_m15: bool| {
        let mut indicators = vec![source_ref_indicator(
            "reference_m15",
            PolicyIndicatorKind::Close,
            Some(CandleInterval::M15),
            source_market,
        )];
        if session_m15 {
            indicators.push(source_ref_indicator(
                "session_m15",
                PolicyIndicatorKind::Close,
                Some(CandleInterval::M15),
                None,
            ));
        }
        policy_option_from_revision(&rules_revision_with_indicators(
            "paper-option-m15",
            "paper-option-m15-r1",
            "option_m15_feeds",
            indicators,
        ))
    };
    for (code, session_m15, source_intervals) in [
        ("KRW-BTC", false, vec![]),
        ("KRW-ETH", false, vec![]),
        ("KRW-BTC", true, vec![CandleInterval::M15]),
    ] {
        let option = m15_feeds(Some(code), session_m15);
        assert!(option.supported, "{code} reference must be supported");
        assert_eq!(
            option.source_intervals, source_intervals,
            "{code} {session_m15}"
        );
        assert_eq!(
            option.external_source_feeds,
            vec![PaperExternalSourceFeed {
                market: MarketId::parse_upbit(code)?,
                interval: Some(CandleInterval::M15),
            }]
        );
    }
    // Without any explicit market the listing is the probe's same-market streams.
    let unmarketed = policy_option_from_revision(&rules_revision_with_indicators(
        "paper-option-unmarketed",
        "paper-option-unmarketed-r1",
        "option_unmarketed",
        vec![
            source_ref_indicator(
                "h4_close",
                PolicyIndicatorKind::Close,
                Some(CandleInterval::H4),
                None,
            ),
            source_ref_indicator(
                "m15_close",
                PolicyIndicatorKind::Close,
                Some(CandleInterval::M15),
                None,
            ),
            source_ref_indicator(
                "h1_close",
                PolicyIndicatorKind::Close,
                Some(CandleInterval::H1),
                None,
            ),
        ],
    ));
    assert_eq!(
        unmarketed.source_intervals,
        vec![CandleInterval::M15, CandleInterval::H4]
    );
    assert!(unmarketed.external_source_feeds.is_empty());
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
    batches: &mut Vec<(crate::contracts::RawObjectRef, Vec<CandleObservation>)>,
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
        crate::contracts::SourceIndicatorAuditInput,
        crate::contracts::ReviewAuditReport,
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
    let review = store.paper_review_decision(&crate::contracts::PaperReviewSelection {
        session_id: session_id.clone(),
        event_sequence,
        as_of_sequence,
        signal_id: Some(signal_id),
    })?;
    let input = store
        .paper_indicator_audit_input(&review, 64)?
        .ok_or_else(|| LabError::DataGap(format!("no {market} source audit input")))?;
    let report = crate::reporting::review_audit::audit_source_indicators(&input)?;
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
        crate::contracts::ReviewAuditStatus::Unsupported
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
        crate::contracts::ReviewAuditStatus::Verified,
        "{:?}",
        btc_report.diagnostics
    );
    let (eth_input, eth_report) = last_signal_source_audit(&store, &session_id, &eth)?;
    assert!(eth_input.source_series.is_empty());
    assert_eq!(
        eth_report.status,
        crate::contracts::ReviewAuditStatus::Unsupported
    );
    Ok(())
}

/// Start a KRW-XRP M15 session over 150 stored KRW-BTC H1 bars whose filter
/// needs 100 of them, with `decision_window` setting the decision warmup, and
/// return the warmed KRW-BTC cursor and the signals after two decision bars.
/// With `history_after_start` the KRW-BTC history is published only after the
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
    let mut definition = btc_regime_filter_revision().definition;
    let PolicyProgram::Rules { program } = &mut definition.program else {
        unreachable!("cross-market fixture has a rules program");
    };
    if decision_window > 1 {
        program.indicators[0].indicator = PolicyIndicatorKind::Sma {
            window: decision_window,
        };
    }
    // Keep the fixture's indicator id; only its window outgrows the
    // decision-stream pre-start limit of 64 rows.
    program.indicators[1].indicator = PolicyIndicatorKind::Sma { window: 100 };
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
                            PolicyIndicatorKind::Sma { window: 9 },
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
                            PolicyIndicatorKind::Sma { window: 1_502 },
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
                                PolicyIndicatorKind::Sma { window: 7 },
                                None,
                                None,
                            ),
                            source_ref_indicator(
                                "btc_m1_sma",
                                PolicyIndicatorKind::Sma { window },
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
