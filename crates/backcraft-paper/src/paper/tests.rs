use super::test_support::{
    btc_regime_filter_revision, btc_sources, candle_obs, candle_obs_at, constant_bars,
    contiguous_bars, dec, h1_history, mtf_checkpoint, mtf_rules_revision, policy_value,
    rules_revision_with_indicators, simple_rules, source_ref_indicator, ts, zero_cost_policy,
};
use super::*;
use backcraft_contracts::{
    NumericExpr, PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyTarget,
    VerifiedProviderCoverage,
};
use backcraft_engine::engine::test_support::ema_vol_rules_policy;

impl PaperMarketCheckpoint {
    fn feed_sources_until(
        &mut self,
        source_bars: &PaperSourceBars,
        decision_close: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let mut source_frame = PreparedPaperSourceFrame::new(&self.evaluator, source_bars);
        self.feed_sources_until_prepared(&mut source_frame, decision_close)
    }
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
    cp.step_bar(&bar, &BTreeMap::new(), bar.candle.close_time_utc)?;
    cp.verify_integrity(&session, &cp.market, &cp.policy_ref, cp.initial_cash)?;
    cp.prior_execution_bar = None;
    assert!(matches!(
        cp.verify_integrity(&session, &cp.market, &cp.policy_ref, cp.initial_cash),
        Err(LabError::DataCorrupt(_))
    ));
    Ok(())
}

#[test]
fn paper_checkpoint_with_another_embedded_engine_version_is_rejected()
-> Result<(), Box<dyn std::error::Error>> {
    let session = PaperSessionId::new("paper-engine-version")?;
    let cp = s1_checkpoint(&session, ts("2025-01-02T10:00:00Z"))?;
    cp.verify_integrity(&session, &cp.market, &cp.policy_ref, cp.initial_cash)?;

    let mut json = serde_json::to_value(&cp)?;
    json["engine_version"] = serde_json::Value::String(format!("{ENGINE_VERSION}-other"));
    let restored: PaperMarketCheckpoint = serde_json::from_value(json)?;
    let error = restored
        .verify_integrity(&session, &cp.market, &cp.policy_ref, cp.initial_cash)
        .err()
        .ok_or("a checkpoint from another engine version passed integrity")?;
    assert!(matches!(
        &error,
        LabError::DataCorrupt(message)
            if message.starts_with("paper checkpoint engine version mismatch")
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
    let PolicyProgram::Rules { program } = &mut revision.definition.program;
    program.fallback = PolicyTarget::Weight {
        value: NumericExpr::Constant { value: 1.0 },
    };
    revision.reference.definition_digest = ContentHash::of_value(&revision.definition)?;
    let mut checkpoint = PaperMarketCheckpoint::new(
        &PaperSessionId::new("paper-pending-catch-up")?,
        MarketId::parse_upbit("KRW-BTC")?,
        &revision,
        CandleInterval::H1,
        CandleInterval::H1,
        1,
        ExecutionPolicy::PassiveBuy {
            offset_bps: backcraft_contracts::BasisPoints::new(dec("100"))?,
            penetration_ticks: 1,
            fill_fraction: backcraft_contracts::PassiveFraction::Full,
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
    checkpoint.warm_up_pre_start(&pre_bars, &sources, started_at)?;
    for (open_at, open, close) in [
        ("2025-01-02T00:00:00Z", "110", "115"),
        ("2025-01-02T01:00:00Z", "115", "120"),
    ] {
        let bar = candle_obs("live", "KRW-BTC", CandleInterval::H1, open_at, open, close);
        checkpoint.step_bar(&bar, &sources, bar.candle.close_time_utc)?;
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
            catch_up.candle.close_time_utc
        ),
        Err(LabError::Conflict(_))
    ));
    assert_eq!(checkpoint.checkpoint_digest()?, before);
    Ok(())
}

fn sample_s1_revision() -> FrozenPolicyRevision {
    ema_vol_rules_policy(2, 2, "s1-paper")
}

fn sample_s1_revision_with_warmup(ema_length: usize, vol_length: usize) -> FrozenPolicyRevision {
    ema_vol_rules_policy(ema_length, vol_length, "s1-paper")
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
    continuous.warm_up_pre_start(&pre_bars, &empty_sources, started_at)?;
    restarted.warm_up_pre_start(&pre_bars, &empty_sources, started_at)?;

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
        let out_cont = continuous.step_bar(bar, &empty_sources, now)?;
        assert!(out_cont.did_advance);
        assert!(out_cont.recovery_required.is_none());

        // Simulate process restart by round-tripping `restarted` through JSON before & after each step.
        let encoded = serde_json::to_string(&restarted)?;
        restarted = serde_json::from_str(&encoded)?;
        let out_rest = restarted.step_bar(bar, &empty_sources, now)?;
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
    let dup = continuous.step_bar(last_bar, &empty_sources, dup_now)?;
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
            .step_bar(&future_bar, &empty_sources, ts("2025-01-02T03:30:00Z"))
            .is_err()
    );

    // Out-of-order candle (close_time < cursor) must be rejected.
    assert!(
        continuous
            .step_bar(&live_bars[0], &empty_sources, dup_now)
            .is_err()
    );

    // Conflicting digest at same close_time transitions to RecoveryRequired.
    let mut conflicting = last_bar.clone();
    conflicting.candle.close = PriceKrw::new(dec("999"))?;
    conflicting.content_digest = observation_digest(&conflicting.candle)?;
    let mut conflict_cp = continuous.clone();
    let conflict_out = conflict_cp.step_bar(&conflicting, &empty_sources, dup_now)?;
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
    let gap_out = gap_cp.step_bar(&gapped, &empty_sources, gapped.candle.close_time_utc)?;
    assert!(gap_out.recovery_required.is_some());
    assert_eq!(gap_out.events[0].kind, PaperEventKind::RecoveryRequired);

    Ok(())
}

#[test]
fn stale_pre_start_warmup_waits_for_fresh_seed_before_s1_evaluation()
-> Result<(), Box<dyn std::error::Error>> {
    let session_id = PaperSessionId::new("paper-stale-warmup-seed")?;
    let started_at = ts("2025-01-02T12:35:30Z");
    let boundary =
        backcraft_engine::scheduling::latest_completed_boundary(started_at, CandleInterval::M1)?;
    let mut checkpoint = s1_checkpoint(&session_id, started_at)?;
    assert_eq!(checkpoint.warmup_required_bars, 100);

    let off_grid = constant_bars(
        "off-grid",
        UtcTimestamp(boundary.0 - chrono::Duration::minutes(99) + chrono::Duration::seconds(1)),
        99,
        CandleInterval::M1,
        "100",
    );
    checkpoint.warm_up_pre_start(&off_grid, &BTreeMap::new(), started_at)?;
    assert_eq!(checkpoint.warmup_completed_bars, 0);

    let stale_end = UtcTimestamp(boundary.0 - chrono::Duration::minutes(35));
    let stale = constant_bars(
        "stale",
        UtcTimestamp(stale_end.0 - chrono::Duration::minutes(99)),
        99,
        CandleInterval::M1,
        "100",
    );
    checkpoint.warm_up_pre_start(&stale, &BTreeMap::new(), started_at)?;
    assert_eq!(checkpoint.warmup_completed_bars, 0);
    assert_eq!(checkpoint.evaluator.completed_bars_seen(), 0);

    let fresh = constant_bars(
        "fresh",
        UtcTimestamp(boundary.0 - chrono::Duration::minutes(99)),
        99,
        CandleInterval::M1,
        "100",
    );
    checkpoint.warm_up_pre_start(&fresh, &BTreeMap::new(), started_at)?;
    assert_eq!(checkpoint.warmup_completed_bars, 99);
    assert_eq!(checkpoint.evaluator.completed_bars_seen(), 99);
    assert_eq!(checkpoint.signal_count, 0);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.signals().is_empty());
    assert!(checkpoint.engine_state.orders().is_empty());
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
        first_live.candle.close_time_utc,
    )?;
    let outcome = checkpoint.step_bar(
        &second_live,
        &BTreeMap::new(),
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
                backcraft_contracts::FillTiming::Exact { at } => *at > started_at,
                backcraft_contracts::FillTiming::Interval { accounting_at, .. } => {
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
    let boundary =
        backcraft_engine::scheduling::latest_completed_boundary(started_at, CandleInterval::M1)?;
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
        first_incomplete_live.candle.close_time_utc,
    )?;
    assert!(!first_deferred.did_advance);
    assert!(first_deferred.events.is_empty());
    assert_eq!(
        first_deferred.preparation.as_ref().map(|fact| fact.status),
        Some(backcraft_contracts::DecisionPreparationStatus::AwaitingPolicySources)
    );
    let second_deferred = no_source_checkpoint.step_bar(
        &second_incomplete_live,
        &incomplete_sources,
        second_incomplete_live.candle.close_time_utc,
    )?;
    assert!(!second_deferred.did_advance);
    assert!(second_deferred.events.is_empty());
    assert_eq!(no_source_checkpoint.checkpoint_digest()?, no_source_before);
    assert!(no_source_checkpoint.last_finalized_candle_at.is_none());
    assert_eq!(no_source_checkpoint.signal_count, 0);
    assert_eq!(no_source_checkpoint.fill_count, 0);
    assert_eq!(no_source_checkpoint.evaluator.completed_bars_seen(), 0);
    assert!(no_source_checkpoint.engine_state.orders().is_empty());

    assert!(!checkpoint.feed_sources_until(&incomplete_sources, ts("2025-01-02T11:00:00Z"),)?);

    assert_eq!(checkpoint.signal_count, 0);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders().is_empty());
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
                indicator: PolicyIndicatorKind::PriorHigh {
                    window: 20,
                    series: backcraft_contracts::PolicySeries::High,
                },
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            },
            PolicyIndicator {
                id: "h1_prior_low10".into(),
                indicator: PolicyIndicatorKind::PriorLow {
                    window: 10,
                    series: backcraft_contracts::PolicySeries::Low,
                },
                source_interval: Some(CandleInterval::H1),
                source_market: None,
            },
            PolicyIndicator {
                id: "h4_ema60".into(),
                indicator: PolicyIndicatorKind::Ema {
                    window: 60,
                    series: backcraft_contracts::PolicySeries::Close,
                },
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
        let last_close =
            backcraft_engine::scheduling::latest_completed_boundary(started_at, interval)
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

    ready.warm_up_pre_start(&[], &source_bars, started_at)?;
    assert!(ready.pre_start_warmup_gap(started_at)?.is_none());
    let before_partial = delayed.checkpoint_digest()?;
    assert!(matches!(
        delayed.pre_start_warmup_gap(started_at)?,
        Some(PreStartWarmupGap::SourceHistory { .. })
    ));
    let cold = delayed.step_bar(&first_m5, &BTreeMap::new(), first_m5.candle.close_time_utc)?;
    assert!(!cold.did_advance);
    assert!(cold.events.is_empty());
    assert_eq!(delayed.checkpoint_digest()?, before_partial);
    assert!(delayed.last_finalized_candle_at.is_none());
    assert_eq!(delayed.signal_count, 0);
    assert_eq!(delayed.fill_count, 0);

    delayed.warm_up_pre_start(&[], &source_bars, started_at)?;
    assert!(delayed.pre_start_warmup_gap(started_at)?.is_none());
    let ready_first = ready.step_bar(&first_m5, &source_bars, first_m5.candle.close_time_utc)?;
    let delayed_first =
        delayed.step_bar(&first_m5, &source_bars, first_m5.candle.close_time_utc)?;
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
    let ready_second = ready.step_bar(&second_m5, &source_bars, second_m5.candle.close_time_utc)?;
    let delayed_second =
        delayed.step_bar(&second_m5, &source_bars, second_m5.candle.close_time_utc)?;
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
    assert!(ready.engine_state.orders().is_empty());
    assert!(delayed.engine_state.orders().is_empty());
    assert_eq!(ready.checkpoint_digest()?, delayed.checkpoint_digest()?);

    delayed = serde_json::from_str(&serde_json::to_string(&delayed)?)?;
    let before_replay = delayed.checkpoint_digest()?;
    let replay = delayed.step_bar(&second_m5, &source_bars, second_m5.candle.close_time_utc)?;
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
                indicator: PolicyIndicatorKind::Ema {
                    window: 2,
                    series: backcraft_contracts::PolicySeries::Close,
                },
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
    checkpoint.warm_up_pre_start(&pre_start_decision, &pre_start_sources, started_at)?;

    let cursor = &checkpoint.source_cursors[&CandleInterval::M5];
    let latest_source_at_start =
        backcraft_engine::scheduling::latest_completed_boundary(started_at, CandleInterval::M5)?;
    assert_eq!(cursor.last_bar_close_utc, Some(ts("2025-01-05T03:00:00Z")));
    assert!(
        cursor
            .last_bar_close_utc
            .is_some_and(|close| close < latest_source_at_start)
    );
    assert!(checkpoint.pre_start_warmup_gap(started_at)?.is_none());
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
    assert!(checkpoint.engine_state.orders().is_empty());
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
        first_live.candle.close_time_utc,
    )?;
    let outcome = checkpoint.step_bar(
        &second_live,
        &sufficient_sources,
        second_live.candle.close_time_utc,
    )?;
    assert!(outcome.recovery_required.is_none());
    assert_eq!(checkpoint.signal_count, 1);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders().is_empty());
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
    use backcraft_contracts::{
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
    use backcraft_contracts::{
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
            offset_bps: backcraft_contracts::BasisPoints::new(dec("100"))?,
            penetration_ticks: 1,
            fill_fraction: backcraft_contracts::PassiveFraction::Full,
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
    let evaluation = backcraft_engine::strategy::StrategyEvaluation {
        decision_time: signal_bar.candle.close_time_utc,
        state_before: backcraft_contracts::PositionState::Cash,
        state_after: backcraft_contracts::PositionState::Cash,
        raw_target_weight: target,
        constrained_target_weight: target,
        reasons: Vec::new(),
        indicators: backcraft_contracts::IndicatorSnapshot {
            version: backcraft_contracts::INDICATOR_VERSION.into(),
            ema: None,
            bar_sigma: None,
            annual_vol: None,
            rsi: None,
            entry_high: None,
            exit_low: None,
            completed_bars_seen: 1,
            policy_values: Vec::new(),
        },
        policy_ref: None,
        policy_trace: None,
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
    let signals_after_advance = checkpoint.engine_state.signals().len();
    let fills_after_advance = checkpoint.engine_state.fills.len();
    let mut replay = PreparedPaperSourceFrame::new(&checkpoint.evaluator, &source_history)
        .with_provider_coverage(&coverage);
    let duplicate = checkpoint.step_bar_with_prepared_sources(
        &next_bar,
        &mut replay,
        next_bar.candle.close_time_utc,
    )?;
    assert!(!duplicate.did_advance);
    assert!(duplicate.events.is_empty());
    assert_eq!(checkpoint.market_event_count, events_after_advance);
    assert_eq!(
        checkpoint.engine_state.signals().len(),
        signals_after_advance
    );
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
    let boundary =
        backcraft_engine::scheduling::latest_completed_boundary(started_at, CandleInterval::M1)?;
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
    checkpoint.step_bar(&first_live, &no_new_h1, first_live.candle.close_time_utc)?;
    let second_live = candle_obs_at(
        "mtf-boundary-live-2",
        "KRW-BTC",
        CandleInterval::M1,
        UtcTimestamp(boundary.0 + chrono::Duration::minutes(1)),
        "100",
        "100",
    );
    let valid_intrahour =
        checkpoint.step_bar(&second_live, &no_new_h1, second_live.candle.close_time_utc)?;
    assert!(valid_intrahour.recovery_required.is_none());
    assert_eq!(checkpoint.signal_count, 1);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders().is_empty());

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
        let outcome = checkpoint.step_bar(&bar, &no_new_h1, bar.candle.close_time_utc)?;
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
        missing_h1_boundary.candle.close_time_utc,
    )?;
    assert!(!gap.did_advance);
    assert!(gap.events.is_empty());
    assert!(gap.recovery_required.is_none());
    assert_eq!(checkpoint.checkpoint_digest()?, before);
    assert_eq!(checkpoint.signal_count, signals_before_gap);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders().is_empty());
    let arrived = btc_sources([(
        CandleInterval::H1,
        h1_history("mtf-late-source", boundary, &["86"]),
    )]);
    let resumed = checkpoint.step_bar(
        &missing_h1_boundary,
        &arrived,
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
    conflicting_duplicate.id = backcraft_contracts::ObservationId::from_seed(
        conflicting_duplicate.content_digest.as_str(),
    );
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
        checkpoint.catch_up_paused_bars(&[], &BTreeMap::new(), ts("2025-01-02T11:00:30Z"))?;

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
    checkpoint.catch_up_paused_bars(&[], &arrived, ts("2025-01-02T11:00:30Z"))?;
    assert!(checkpoint.prior_bar_evaluated);
    assert_eq!(checkpoint.evaluator.completed_bars_seen(), seen + 1);
    assert_eq!(
        checkpoint.source_cursors[&CandleInterval::H1].completed_bars,
        4
    );
    checkpoint.catch_up_paused_bars(&[], &arrived, ts("2025-01-02T11:00:30Z"))?;
    assert_eq!(checkpoint.evaluator.completed_bars_seen(), seen + 1);
    assert_eq!(checkpoint.signal_count, 0);
    assert_eq!(checkpoint.fill_count, 0);
    assert!(checkpoint.engine_state.orders().is_empty());
    Ok(())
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
    checkpoint.warm_up_pre_start(&[], &sources, started_at)?;
    let decision = candle_obs(
        "compat-m1",
        "KRW-BTC",
        CandleInterval::M1,
        "2025-01-02T00:00:00Z",
        "102",
        "103",
    );
    let outcome = checkpoint.step_bar(&decision, &sources, ts("2025-01-02T00:01:00Z"))?;
    assert!(outcome.did_advance);

    assert_eq!(
        checkpoint
            .source_cursors
            .get(&CandleInterval::H1)
            .map(|cursor| cursor.completed_bars),
        Some(3)
    );

    // Pinned from the stored-row encoding (`serde_json::to_string` + `of_bytes`)
    // before external source cursors existed; re-pinned only for the engine v3
    // label the checkpoint carries.
    let json = serde_json::to_string(&checkpoint)?;
    assert_eq!(
        ContentHash::of_bytes(json.as_bytes()).as_str(),
        "f9e1989e4001ca409fcccc77866d53db53e967019f5c577cc14652985c6e8868"
    );
    assert!(!json.contains("external_source_cursors"));
    let reparsed: PaperMarketCheckpoint = serde_json::from_str(&json)?;
    assert_eq!(serde_json::to_string(&reparsed)?, json);
    Ok(())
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

/// Step each actual decision bar at its close and collect the emitted signals.
fn step_signals(
    checkpoint: &mut PaperMarketCheckpoint,
    bars: &[CandleObservation],
    sources: &PaperSourceBars,
) -> Result<Vec<SignalRecord>, LabError> {
    let mut signals = Vec::new();
    for bar in bars {
        let outcome = checkpoint.step_bar(bar, sources, bar.candle.close_time_utc)?;
        assert!(
            outcome.did_advance,
            "decision bar closing {} must advance",
            bar.candle.close_time_utc
        );
        signals.extend(outcome.events.into_iter().flat_map(|event| event.signals));
    }
    Ok(signals)
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture drives the paper checkpoint and the historical engine over identical bars"
)]
fn paper_external_source_market_matches_hand_computed_backtest_without_lookahead()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_contracts::{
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
        report_clock: ReportClock {
            timezone: "UTC".into(),
            min_annualization_days: 1,
            risk_free_annual: 0.0,
        },
        seed: 7,
    };
    let plan = backcraft_research::planning::resolve_with_policies(
        &spec,
        &datasets,
        std::slice::from_ref(&revision),
    )?;
    assert_eq!(plan.admissions[0].status, AdmissionStatus::Eligible);
    let ledger = backcraft_engine::engine::run_model_with_cache(
        &plan,
        &datasets,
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

/// Same-bars parity of the real paper step and the historical engine on fills,
/// not only signals: a stateful rules policy with a multi-bar hold exit, real
/// fees and slippage, and opens that differ from closes.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one fixture drives the paper checkpoint and the historical engine over identical bars"
)]
fn paper_fills_match_backtest_fills_for_a_stateful_hold_exit_policy()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_contracts::{
        CollectRequest, DatasetManifest, DatasetSnapshot, DatasetStatus, MarketDataOrigin,
    };
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let mut revision = rules_revision_with_indicators(
        "hold-exit-parity",
        "hold-exit-parity-r1",
        "hold_three_bars",
        Vec::new(),
    );
    let PolicyProgram::Rules { program } = &mut revision.definition.program;
    let expr = |value: NumericExpr| Box::new(value);
    program.states = vec![backcraft_contracts::PolicyState {
        id: "bar_no".into(),
        initial: 0.0,
        scope: backcraft_contracts::PolicyStateScope::Global,
        next: NumericExpr::Add {
            left: expr(NumericExpr::State {
                id: "bar_no".into(),
            }),
            right: expr(NumericExpr::Constant { value: 1.0 }),
        },
    }];
    let compare = |comparison, left, value| backcraft_contracts::BoolExpr::Compare {
        comparison,
        left,
        right: NumericExpr::Constant { value },
    };
    let weight = |value| PolicyTarget::Weight {
        value: NumericExpr::Constant { value },
    };
    program.rules = vec![
        backcraft_contracts::PolicyRule {
            id: "exit_after_three_bars".into(),
            condition: compare(
                backcraft_contracts::CompareOp::Gte,
                NumericExpr::HeldBars,
                3.0,
            ),
            target: weight(0.0),
        },
        backcraft_contracts::PolicyRule {
            id: "enter_after_warmup".into(),
            condition: compare(
                backcraft_contracts::CompareOp::Gte,
                NumericExpr::State {
                    id: "bar_no".into(),
                },
                2.0,
            ),
            target: weight(1.0),
        },
    ];
    program.fallback = weight(0.0);
    revision.reference.definition_digest = ContentHash::of_value(&revision.definition)?;

    // Open differs from close on every bar, so next-bar-open fills cannot be mistaken for close fills.
    let pairs = [
        ("50000", "50400"),
        ("50410", "50300"),
        ("50320", "50900"),
        ("50950", "51200"),
        ("51150", "51000"),
        ("51030", "50700"),
        ("50650", "50550"),
        ("50500", "51100"),
        ("51140", "51500"),
        ("51450", "51250"),
        ("51300", "50800"),
        ("50780", "50600"),
        ("50620", "50950"),
        ("50990", "51400"),
        ("51380", "51050"),
        ("51000", "50900"),
    ];
    let first_open = ts("2025-01-01T01:00:00Z");
    let bars = pairs
        .iter()
        .enumerate()
        .map(|(index, (open, close))| {
            let at = UtcTimestamp(
                first_open.0
                    + CandleInterval::M15.duration() * i32::try_from(index).expect("small index"),
            );
            candle_obs_at(
                &format!("hold-{index}"),
                "KRW-BTC",
                CandleInterval::M15,
                at,
                open,
                close,
            )
        })
        .collect::<Vec<_>>();
    let bps = |value: i64| BasisPoints::new(Decimal::from(value));
    let costs = CostPolicy {
        buy_fee_bps: bps(5)?,
        sell_fee_bps: bps(7)?,
        slippage_bps: bps(10)?,
        assumption_label: "parity fee and slippage".into(),
        ..zero_cost_policy()
    };

    let eval_start = ts("2025-01-01T02:00:00Z");
    let mut checkpoint = PaperMarketCheckpoint::new(
        &PaperSessionId::new("paper-fill-parity")?,
        btc.clone(),
        &revision,
        CandleInterval::M15,
        CandleInterval::M15,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(Decimal::from(100_000))?,
        costs.clone(),
        simple_rules(),
        eval_start,
    )?;
    let mut paper = Vec::new();
    for bar in &bars[3..] {
        let outcome = checkpoint.step_bar(bar, &BTreeMap::new(), bar.candle.close_time_utc)?;
        paper.extend(outcome.events.into_iter().flat_map(|event| event.fills));
    }
    let key = |fill: &FillRecord| {
        (
            fill.context.accounting_event_time,
            fill.side,
            fill.qty.get(),
            fill.price.get(),
            fill.fee.get(),
        )
    };
    let paper = paper.iter().map(key).collect::<Vec<_>>();
    assert!(paper.len() >= 4, "expected two round trips, got {paper:?}");

    let eval_range = UtcRange::new(eval_start, ts("2025-01-01T05:00:00Z"))?;
    let coverage = UtcRange::new(
        bars[0].candle.open_time_utc,
        bars[bars.len() - 1].candle.close_time_utc,
    )?;
    let dataset = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: "1.0".into(),
            id: DatasetId::new("ds-btc-m15-hold")?,
            request: CollectRequest {
                request_id: RequestId::new("req-ds-btc-m15-hold")?,
                markets: vec![btc.clone()],
                range: coverage,
                data_resolution: CandleInterval::M15,
                warmup_bars: 0,
                completed_only: true,
            },
            coverage,
            status: DatasetStatus::Ready,
            row_count: u64::try_from(bars.len())?,
            normalizer_version: "fixture-v1".into(),
            gap_policy: "FAIL_CLOSED".into(),
            semantic_digest: ContentHash::of_value(&bars)?,
            provenance_digest: ContentHash::of_bytes(b"ds-btc-m15-hold"),
            raw_objects: Vec::new(),
            quality_issues: Vec::new(),
            reuse: None,
            origin: MarketDataOrigin::SyntheticTestOnly,
        },
        observations: bars,
    };
    let datasets = vec![dataset];
    let spec = ExperimentSpec {
        schema_version: "3.0".into(),
        dataset_ids: vec![datasets[0].manifest.id.clone()],
        markets: vec![btc],
        range: eval_range,
        policy_selections: vec![revision.reference.clone()],
        causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
        capital_mode: None,
        decision_interval: CandleInterval::M15,
        execution_resolution: CandleInterval::M15,
        latency_ms: 0,
        initial_cash: QuoteAmount::new(Decimal::from(100_000))?,
        costs,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        protection: None,
        market_rules: MarketRuleSnapshot {
            id: RuleSnapshotId::new("hold-exit-rules")?,
            provenance: RuleProvenance::ExplicitScenario,
            valid_range: eval_range,
            observed_at: eval_start,
            source_refs: vec!["synthetic://hold-exit".into()],
            assumption_label: "fixture".into(),
            min_notional: QuoteAmount::new(Decimal::from(10))?,
            quantity_step: AssetQuantity::new(Decimal::new(1, 1))?,
            ticks: vec![TickBand {
                lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                tick: PriceKrw::new(Decimal::ONE)?,
            }],
            fee_schedule: None,
            trading_state: None,
            maintenance_windows: Vec::new(),
        },
        market_rules_history: Vec::new(),
        // Mark-to-market: no artificial terminal fill to exclude.
        terminal_policy: TerminalPolicy::MarkToMarket,
        report_clock: ReportClock {
            timezone: "UTC".into(),
            min_annualization_days: 1,
            risk_free_annual: 0.0,
        },
        seed: 7,
    };
    let plan = backcraft_research::planning::resolve_with_policies(
        &spec,
        &datasets,
        std::slice::from_ref(&revision),
    )?;
    assert_eq!(plan.admissions[0].status, AdmissionStatus::Eligible);
    let ledger = backcraft_engine::engine::run_model_with_cache(
        &plan,
        &datasets,
        &RunId::new("paper-fill-parity-backtest")?,
        &plan.admissions[0],
        0,
        &|| false,
        None,
    )?;
    let backtest = ledger.fills.iter().map(key).collect::<Vec<_>>();
    assert_eq!(paper, backtest);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)] // One fixture compares paper and engine fills, signals, orders and marks across same-bar stop, cooldown and checkpoint round-trip.
fn paper_protection_matches_engine_one_for_one_including_same_bar_stop_cooldown_and_checkpoint_roundtrip()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_contracts::{
        CollectRequest, DatasetManifest, DatasetSnapshot, DatasetStatus, IntrabarPathPolicy,
        MarketDataOrigin, PositionProtectionPolicy, ReasonCode,
    };

    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let revision = backcraft_engine::engine::test_support::always_long_policy("paper-prot-parity");
    let first_open = ts("2025-01-01T01:45:00Z");
    let ohlc = [
        ("1000", "1010", "990", "1000"), // bar0: warmup (01:45..02:00)
        ("1000", "1005", "900", "960"),  // bar1: open entry 1000 + same-bar hard stop at 950
        ("1000", "1010", "990", "1000"), // bar2: cooldown bar 1 (held)
        ("1000", "1010", "990", "1000"), // bar3: cooldown bar 2 (held)
        ("1000", "1010", "990", "1000"), // bar4: re-entry at open 1000 (mid-position round-trip)
        ("1000", "1005", "920", "980"),  // bar5: second hard stop at 950 after round-trip
        ("1000", "1010", "990", "1000"), // bar6: cooldown bar 1 after second stop
    ];
    let bars: Vec<CandleObservation> = ohlc
        .iter()
        .enumerate()
        .map(|(index, (open, high, low, close))| {
            let open_at = UtcTimestamp(
                first_open.0
                    + CandleInterval::M15.duration() * i32::try_from(index).expect("small index"),
            );
            let close_at = UtcTimestamp(open_at.0 + CandleInterval::M15.duration());
            let candle = backcraft_contracts::CandleRecord {
                market: "KRW-BTC".into(),
                interval: CandleInterval::M15,
                open_time_utc: open_at,
                close_time_utc: close_at,
                open: PriceKrw::new(dec(open)).expect("open"),
                high: PriceKrw::new(dec(high)).expect("high"),
                low: PriceKrw::new(dec(low)).expect("low"),
                close: PriceKrw::new(dec(close)).expect("close"),
                volume: AssetQuantity::new(dec("10000")).expect("volume"),
                quote_turnover: QuoteAmount::new(dec("10000000")).expect("turnover"),
                completed: true,
            };
            let digest = observation_digest(&candle).expect("digest");
            CandleObservation {
                id: ObservationId::from_seed(digest.as_str()),
                candle,
                content_digest: digest,
                raw_object_ids: vec![backcraft_contracts::RawObjectId::from_seed(&format!(
                    "raw-prot-parity-{index}"
                ))],
                constituent_ids: Vec::new(),
            }
        })
        .collect();

    let bps = |value: i64| BasisPoints::new(Decimal::from(value));
    let costs = CostPolicy {
        buy_fee_bps: bps(5)?,
        sell_fee_bps: bps(7)?,
        slippage_bps: bps(10)?,
        assumption_label: "protection parity fee and slippage".into(),
        ..zero_cost_policy()
    };
    let protection = PositionProtectionPolicy {
        hard_stop_loss_bps: Some(500),
        take_profit_bps: None,
        trailing_stop_bps: None,
        intrabar_path: IntrabarPathPolicy::PessimisticFirst,
        reentry_cooldown_bars: Some(2),
    };
    let eval_start = ts("2025-01-01T02:00:00Z");
    let eval_end = bars.last().expect("bars").candle.close_time_utc;
    let mut checkpoint = PaperMarketCheckpoint::new(
        &PaperSessionId::new("paper-prot-parity")?,
        btc.clone(),
        &revision,
        CandleInterval::M15,
        CandleInterval::M15,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(Decimal::from(100_000))?,
        costs.clone(),
        simple_rules(),
        eval_start,
    )?
    .with_protection(Some(protection.clone()))?;

    let mut paper_fills = Vec::new();
    let mut paper_signals = Vec::new();
    let mut paper_orders = Vec::new();
    let mut paper_marks = Vec::new();
    for (index, bar) in bars.iter().enumerate() {
        let outcome = checkpoint.step_bar(bar, &BTreeMap::new(), bar.candle.close_time_utc)?;
        for event in outcome.events {
            paper_fills.extend(event.fills);
            paper_signals.extend(event.signals);
            paper_orders.extend(event.order_events);
            paper_marks.extend(event.account_marks);
        }
        // Round-trip the checkpoint JSON mid-position (after re-entry on bar4) to prove
        // carried decision, running peak, and cooldown state survive restarts.
        if index == 4 {
            assert!(checkpoint.engine_state.account.qty() > Decimal::ZERO);
            let encoded = serde_json::to_string(&checkpoint)?;
            checkpoint = serde_json::from_str(&encoded)?;
        }
    }

    let eval_range = UtcRange::new(eval_start, eval_end)?;
    let coverage = UtcRange::new(bars[0].candle.open_time_utc, eval_end)?;
    let dataset = DatasetSnapshot {
        manifest: DatasetManifest {
            schema_version: "1.0".into(),
            id: DatasetId::new("ds-btc-m15-prot")?,
            request: CollectRequest {
                request_id: RequestId::new("req-ds-btc-m15-prot")?,
                markets: vec![btc.clone()],
                range: coverage,
                data_resolution: CandleInterval::M15,
                warmup_bars: 0,
                completed_only: true,
            },
            coverage,
            status: DatasetStatus::Ready,
            row_count: u64::try_from(bars.len())?,
            normalizer_version: "fixture-v1".into(),
            gap_policy: "FAIL_CLOSED".into(),
            semantic_digest: ContentHash::of_value(&bars)?,
            provenance_digest: ContentHash::of_bytes(b"ds-btc-m15-prot"),
            raw_objects: Vec::new(),
            quality_issues: Vec::new(),
            reuse: None,
            origin: MarketDataOrigin::SyntheticTestOnly,
        },
        observations: bars,
    };
    let datasets = vec![dataset];
    let spec = ExperimentSpec {
        schema_version: "3.0".into(),
        dataset_ids: vec![datasets[0].manifest.id.clone()],
        markets: vec![btc],
        range: eval_range,
        policy_selections: vec![revision.reference.clone()],
        causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
        capital_mode: None,
        decision_interval: CandleInterval::M15,
        execution_resolution: CandleInterval::M15,
        latency_ms: 0,
        initial_cash: QuoteAmount::new(Decimal::from(100_000))?,
        costs,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        protection: Some(protection),
        market_rules: MarketRuleSnapshot {
            id: RuleSnapshotId::new("prot-parity-rules")?,
            provenance: RuleProvenance::ExplicitScenario,
            valid_range: eval_range,
            observed_at: eval_start,
            source_refs: vec!["synthetic://prot-parity".into()],
            assumption_label: "fixture".into(),
            min_notional: QuoteAmount::new(Decimal::from(10))?,
            quantity_step: AssetQuantity::new(Decimal::new(1, 1))?,
            ticks: vec![TickBand {
                lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                tick: PriceKrw::new(Decimal::ONE)?,
            }],
            fee_schedule: None,
            trading_state: None,
            maintenance_windows: Vec::new(),
        },
        market_rules_history: Vec::new(),
        terminal_policy: TerminalPolicy::MarkToMarket,
        report_clock: ReportClock {
            timezone: "UTC".into(),
            min_annualization_days: 1,
            risk_free_annual: 0.0,
        },
        seed: 7,
    };
    let plan = backcraft_research::planning::resolve_with_policies(
        &spec,
        &datasets,
        std::slice::from_ref(&revision),
    )?;
    assert_eq!(plan.admissions[0].status, AdmissionStatus::Eligible);
    let ledger = backcraft_engine::engine::run_model_with_cache(
        &plan,
        &datasets,
        &RunId::new("paper-prot-parity-backtest")?,
        &plan.admissions[0],
        0,
        &|| false,
        None,
    )?;

    let fill_key = |fill: &FillRecord| {
        (
            fill.context.accounting_event_time,
            fill.side,
            fill.qty.get(),
            fill.price.get(),
            fill.fee.get(),
            fill.timing.clone(),
        )
    };
    let signal_key = |signal: &SignalRecord| {
        (
            signal.signal_time,
            signal.constrained_target_weight.get(),
            signal.reasons.clone(),
        )
    };
    let order_key = |order: &OrderRecord| {
        (
            order.context.accounting_event_time,
            order.side,
            order.order_type,
            order.status,
            order.requested_price,
            order.requested_qty.get(),
            order.reason,
        )
    };
    let mark_key = |mark: &AccountMark| {
        (
            mark.context.accounting_event_time,
            mark.kind,
            mark.mark_price.get(),
            mark.equity.get(),
        )
    };

    assert_eq!(paper_fills.len(), 4, "expected 2 entries and 2 hard stops");
    assert_eq!(
        paper_fills.iter().map(fill_key).collect::<Vec<_>>(),
        ledger.fills.iter().map(fill_key).collect::<Vec<_>>()
    );
    assert_eq!(
        paper_signals.iter().map(signal_key).collect::<Vec<_>>(),
        ledger.signals.iter().map(signal_key).collect::<Vec<_>>()
    );
    assert!(
        paper_signals
            .iter()
            .filter(|s| s.reasons.contains(&ReasonCode::ReentryCooldown))
            .count()
            >= 3
    );
    assert_eq!(
        paper_orders.iter().map(order_key).collect::<Vec<_>>(),
        ledger
            .order_events
            .iter()
            .map(order_key)
            .collect::<Vec<_>>()
    );
    // Compare all AfterFill marks 1-for-1 and all interior ExecutionClose marks
    // (paper does not emit a pre-open warmup close mark at eval_start or flush
    // the final open bar until the next bar arrives in Path A).
    let comparable_marks = |marks: &[AccountMark]| -> Vec<_> {
        marks
            .iter()
            .filter(|m| {
                m.kind == MarkKind::AfterFill
                    || (m.kind == MarkKind::ExecutionClose
                        && m.context.accounting_event_time > eval_start
                        && m.context.accounting_event_time < eval_end)
            })
            .map(mark_key)
            .collect()
    };
    assert_eq!(
        comparable_marks(&paper_marks),
        comparable_marks(&ledger.account_marks)
    );
    assert_eq!(
        paper_marks.last().map(|m| m.equity),
        ledger.account_marks.last().map(|m| m.equity)
    );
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
    let waiting = checkpoint.step_bar(next, &published, next.candle.close_time_utc)?;
    assert!(!waiting.did_advance);
    assert!(waiting.events.is_empty());
    assert_eq!(
        waiting.preparation.map(|preparation| preparation.status),
        Some(backcraft_contracts::DecisionPreparationStatus::AwaitingPolicySources)
    );
    assert_eq!(checkpoint.checkpoint_digest()?, before);

    let arrived = BTreeMap::from([((btc.clone(), CandleInterval::H1), btc_h1)]);
    let signals = step_signals(&mut checkpoint, std::slice::from_ref(next), &arrived)?;
    assert_eq!(signals.len(), 1);
    assert_eq!(signals[0].signal_time, ts("2025-01-01T03:00:00Z"));
    assert!((policy_value(&signals[0], "btc_h1_sma2") - 150.0).abs() < 1e-9);

    // Re-delivering the same decision bar does not evaluate it again.
    let replay = checkpoint.step_bar(next, &arrived, ts("2025-01-01T03:16:00Z"))?;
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
    let waiting = checkpoint.step_bar(first, &early, first.candle.close_time_utc)?;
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
    let PolicyProgram::Rules { program } = &mut eth_revision.definition.program;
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
