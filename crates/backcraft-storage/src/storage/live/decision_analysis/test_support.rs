//! Deterministic decision-analysis fixture seeded into a temporary store for
//! this crate's tests and, through the `test-support` feature, MCP tests.

use crate::storage::{Store, sql_error};
use backcraft_contracts::{
    AutomationIntentId, AutomationOrderIdentifier, ContentHash, DecisionAnalysisDecisionId,
    DecisionAnalysisPeriod, DecisionAnalysisPopulation, DecisionAnalysisSource, LabError,
    PaperEventKind, PolicyRevisionRef, UtcTimestamp,
};
use rusqlite::params;
use rust_decimal::Decimal;

#[derive(Debug, Clone)]
pub struct DecisionAnalysisTestFixture {
    pub paper_population: DecisionAnalysisPopulation,
    pub paper_before_period: DecisionAnalysisDecisionId,
    pub paper_previous: DecisionAnalysisDecisionId,
    pub paper_selected: DecisionAnalysisDecisionId,
    pub automation_population: DecisionAnalysisPopulation,
    pub automation_before_period: DecisionAnalysisDecisionId,
    pub automation_previous: DecisionAnalysisDecisionId,
    pub automation_selected: DecisionAnalysisDecisionId,
    pub automation_client_identifier: AutomationOrderIdentifier,
}

pub(super) struct PaperSignalFixture {
    pub(super) signal_id: backcraft_contracts::SignalId,
    pub(super) run_id: String,
    pub(super) model_id: String,
    pub(super) event_sequence: u64,
    pub(super) market: backcraft_contracts::MarketId,
    pub(super) strategy: backcraft_contracts::StrategyKind,
    pub(super) policy_ref: PolicyRevisionRef,
    pub(super) decision_time: UtcTimestamp,
    pub(super) raw_weight: Decimal,
    pub(super) constrained_weight: Decimal,
    pub(super) reason: backcraft_contracts::ReasonCode,
}

impl Store {
    /// Seed a temporary-database fixture for MCP and storage decision-analysis tests.
    ///
    /// It creates one stopped simulated paper session with two equal-time signals in one event,
    /// and one stopped MOCK automation session with a linked partial order/fill plus a later HOLD.
    /// It performs no provider, job, schedule, or venue calls.
    ///
    /// # Errors
    /// Propagates SQLite and decoding failures, and rejects a request that conflicts with or is not
    /// admitted by the durable state.
    pub fn seed_decision_analysis_fixture(
        &mut self,
    ) -> Result<DecisionAnalysisTestFixture, LabError> {
        self.seed_decision_analysis_fixture_with_namespace("default")
    }

    /// Seed the same deterministic facts under distinct durable identities for comparison tests.
    #[expect(
        clippy::too_many_lines,
        reason = "one test-only cross-source fixture keeps persisted policy, signal, intent, and lifecycle identities linked for MCP acceptance"
    )]
    pub(crate) fn seed_decision_analysis_fixture_with_namespace(
        &mut self,
        namespace: &str,
    ) -> Result<DecisionAnalysisTestFixture, LabError> {
        if namespace.is_empty()
            || namespace.len() > 24
            || !namespace
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(LabError::InvalidConfig(
                "decision-analysis test namespace must contain 1..=24 lowercase letters, digits, or hyphens".into(),
            ));
        }
        let now = analysis_time("2026-10-14T00:00:00Z")?;
        let market = backcraft_contracts::MarketId::parse_upbit("KRW-BTC")?;
        let paper_policy = crate::storage::test_support::create_always_long_policy_in_store(
            self,
            &format!("analysis-paper-policy-{namespace}"),
            now,
        )?
        .snapshot;
        let paper_session = self
            .paper_write(
                &backcraft_contracts::PaperSessionWrite::Start {
                    request_id: backcraft_contracts::RequestId::new(format!(
                        "analysis-paper-start-{namespace}"
                    ))?,
                    policy_ref: paper_policy.reference.clone(),
                    decision_interval: backcraft_contracts::CandleInterval::H1,
                    execution_resolution: backcraft_contracts::CandleInterval::H1,
                    latency_ms: 0,
                    execution: backcraft_contracts::ExecutionPolicy::NextBarOpen {
                        participation_cap: backcraft_contracts::Weight::new(Decimal::ONE)?,
                    },
                    orderbook_execution: None,
                    protection: None,
                    markets: vec![
                        analysis_paper_market_start(market.clone())?,
                        analysis_paper_market_start(backcraft_contracts::MarketId::parse_upbit(
                            "KRW-ETH",
                        )?)?,
                    ],
                },
                now,
            )?
            .session;
        let paper_session_id = paper_session.session_id;
        let paper_before_period =
            backcraft_contracts::SignalId::new(format!("analysis-signal-before-{namespace}"))?;
        let paper_previous =
            backcraft_contracts::SignalId::new(format!("analysis-signal-a-{namespace}"))?;
        let paper_selected =
            backcraft_contracts::SignalId::new(format!("analysis-signal-b-{namespace}"))?;
        let paper_decision_sequence = paper_session
            .sequence
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("paper fixture sequence overflow".into()))?;
        let paper_time = analysis_time("2026-10-14T01:00:00Z")?;
        let paper_before_time = analysis_time("2026-10-14T00:30:00Z")?;
        let decision_event = backcraft_contracts::PaperSessionEvent {
            sequence: paper_decision_sequence,
            kind: PaperEventKind::CandleProcessed,
            market: Some(market.clone()),
            candle: None,
            source_event_at: Some(paper_time),
            finalized_at: Some(paper_time),
            control: None,
            provider_recovery: None,
            preparation: None,
            signals: vec![
                analysis_paper_signal(PaperSignalFixture {
                    signal_id: paper_before_period.clone(),
                    run_id: format!("analysis-run-before-{namespace}"),
                    model_id: format!("analysis-model-before-{namespace}"),
                    event_sequence: paper_decision_sequence,
                    market: market.clone(),
                    strategy: paper_policy.family,
                    policy_ref: paper_policy.reference.clone(),
                    decision_time: paper_before_time,
                    raw_weight: Decimal::new(1, 1),
                    constrained_weight: Decimal::new(1, 1),
                    reason: backcraft_contracts::ReasonCode::HoldState,
                })?,
                analysis_paper_signal(PaperSignalFixture {
                    signal_id: paper_previous.clone(),
                    run_id: format!("analysis-run-{namespace}"),
                    model_id: format!("analysis-model-{namespace}"),
                    event_sequence: paper_decision_sequence,
                    market: market.clone(),
                    strategy: paper_policy.family,
                    policy_ref: paper_policy.reference.clone(),
                    decision_time: paper_time,
                    raw_weight: Decimal::new(5, 1),
                    constrained_weight: Decimal::new(1, 1),
                    reason: backcraft_contracts::ReasonCode::BandEntry,
                })?,
                analysis_paper_signal(PaperSignalFixture {
                    signal_id: paper_selected.clone(),
                    run_id: format!("analysis-run-{namespace}"),
                    model_id: format!("analysis-model-{namespace}"),
                    event_sequence: paper_decision_sequence,
                    market: market.clone(),
                    strategy: paper_policy.family,
                    policy_ref: paper_policy.reference.clone(),
                    decision_time: paper_time,
                    raw_weight: Decimal::new(1, 1),
                    constrained_weight: Decimal::new(1, 1),
                    reason: backcraft_contracts::ReasonCode::RuleBlocked,
                })?,
            ],
            orders: Vec::new(),
            order_events: Vec::new(),
            fills: Vec::new(),
            account_marks: Vec::new(),
            episodes: Vec::new(),
        };
        seed_analysis_paper_event(self, &paper_session_id, &decision_event)?;

        let eth_market = backcraft_contracts::MarketId::parse_upbit("KRW-ETH")?;
        let preparation_time = analysis_time("2026-10-14T01:30:00Z")?;
        let preparation_event = backcraft_contracts::PaperSessionEvent {
            sequence: paper_decision_sequence + 1,
            kind: PaperEventKind::DecisionDeferred,
            market: Some(eth_market.clone()),
            candle: None,
            source_event_at: Some(preparation_time),
            finalized_at: Some(preparation_time),
            control: None,
            provider_recovery: None,
            preparation: Some(backcraft_contracts::DecisionPreparation {
                status: backcraft_contracts::DecisionPreparationStatus::AwaitingPolicySources,
                market: eth_market.clone(),
                interval: backcraft_contracts::CandleInterval::H1,
                observation_id: backcraft_contracts::ObservationId::new(format!(
                    "analysis-eth-preparation-{namespace}"
                ))?,
                decision_time: preparation_time,
                completed_bars_seen: 0,
                required_bars: 2,
            }),
            signals: Vec::new(),
            orders: Vec::new(),
            order_events: Vec::new(),
            fills: Vec::new(),
            account_marks: Vec::new(),
            episodes: Vec::new(),
        };
        seed_analysis_paper_event(self, &paper_session_id, &preparation_event)?;

        let recovery_time = analysis_time("2026-10-14T01:45:00Z")?;
        let recovery_target_completed = analysis_time("2026-10-14T02:00:00Z")?;
        let recovery_event = backcraft_contracts::PaperSessionEvent {
            sequence: paper_decision_sequence + 2,
            kind: PaperEventKind::ProviderRecovery,
            market: None,
            candle: None,
            source_event_at: Some(recovery_time),
            finalized_at: Some(recovery_time),
            control: None,
            provider_recovery: Some(backcraft_contracts::PaperProviderRecovery {
                phase: backcraft_contracts::PaperProviderRecoveryPhase::Progress,
                processed_at: recovery_time,
                target_completed_at: recovery_target_completed,
                proof_ids: vec![ContentHash::of_bytes(
                    format!("analysis-recovery-{namespace}").as_bytes(),
                )],
                checkpoint_transitions: [market.clone(), eth_market]
                    .into_iter()
                    .map(|market| backcraft_contracts::PaperCheckpointTransition {
                        market,
                        before_digest: ContentHash::of_bytes(b"analysis-before"),
                        after_digest: ContentHash::of_bytes(b"analysis-after"),
                        from_close: None,
                        to_close: Some(recovery_target_completed),
                    })
                    .collect(),
            }),
            preparation: None,
            signals: Vec::new(),
            orders: Vec::new(),
            order_events: Vec::new(),
            fills: Vec::new(),
            account_marks: Vec::new(),
            episodes: Vec::new(),
        };
        seed_analysis_paper_event(self, &paper_session_id, &recovery_event)?;
        let _paper_stopped = self
            .paper_write(
                &backcraft_contracts::PaperSessionWrite::Stop {
                    request_id: backcraft_contracts::RequestId::new(format!(
                        "analysis-paper-stop-{namespace}"
                    ))?,
                    session_id: paper_session_id.clone(),
                    expected_sequence: recovery_event.sequence,
                },
                analysis_time("2026-10-14T01:50:00Z")?,
            )?
            .session;

        let definition = backcraft_engine::engine::test_support::always_long_policy(&format!(
            "decision-analysis-auto-{namespace}"
        ))
        .definition;
        let automation_policy = backcraft_contracts::FrozenPolicyRevision {
            reference: PolicyRevisionRef {
                policy_id: backcraft_contracts::PolicyId::new("decision-analysis-auto-policy")?,
                revision_id: backcraft_contracts::PolicyRevisionId::new(
                    "decision-analysis-test-revision",
                )?,
                definition_digest: ContentHash::of_value(&definition)?,
            },
            revision_number: 1,
            parent_revision_id: None,
            family: backcraft_contracts::StrategyKind::Other,
            origin: backcraft_contracts::PolicyOrigin::User,
            definition,
        };
        let automation_session_id = backcraft_contracts::AutomationSessionId::new(format!(
            "decision-analysis-automation-{namespace}"
        ))?;
        let automation_created = analysis_time("2026-10-13T23:00:00Z")?;
        let risk = backcraft_contracts::AutomationRiskPolicy {
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_order_notional_krw: backcraft_contracts::QuoteAmount::new(Decimal::from(50_000))?,
            max_daily_notional_krw: backcraft_contracts::QuoteAmount::new(Decimal::from(500_000))?,
            max_asset_exposure_krw: backcraft_contracts::QuoteAmount::new(Decimal::from(100_000))?,
            max_daily_loss_krw: backcraft_contracts::QuoteAmount::new(Decimal::from(10_000))?,
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 3_600,
            max_feed_age_seconds: 3_600,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
            trailing_stop_bps: None,
            breakeven_trigger_bps: None,
            breakeven_offset_bps: None,
        };
        self.connection
            .execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                ) VALUES (?1,?2,'mock:upbit-default','MOCK','RUNNING',1,?3,?4,\
                           'KRW-BTC','h1',?5,'{}',?6,?6)",
                params![
                    automation_session_id.as_str(),
                    format!("analysis-automation-start-{namespace}"),
                    serde_json::to_string(&automation_policy.reference)?,
                    serde_json::to_string(&automation_policy)?,
                    serde_json::to_string(&risk)?,
                    automation_created.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        let automation_before_period = backcraft_contracts::AutomationIntentId::new(format!(
            "analysis-intent-before-period-{namespace}"
        ))?;
        let automation_warmup = backcraft_contracts::AutomationIntentId::new(format!(
            "analysis-intent-warmup-{namespace}"
        ))?;
        let automation_previous =
            backcraft_contracts::AutomationIntentId::new(format!("analysis-intent-a-{namespace}"))?;
        let automation_selected =
            backcraft_contracts::AutomationIntentId::new(format!("analysis-intent-b-{namespace}"))?;
        let before_period_observation =
            analysis_automation_observation("2026-10-13T23:00:00Z", "2026-10-14T00:00:00Z", 99)?;
        let before_period_time = before_period_observation.candle.close_time_utc;
        let before_period_evaluation = analysis_evaluation(before_period_time, "ANALYSIS_PRIOR");
        self.automation_record_decision(
            &automation_session_id,
            &before_period_observation,
            "{}",
            &automation_before_period,
            "HOLD",
            &before_period_evaluation,
            analysis_time("2026-10-14T00:00:01Z")?,
        )?;
        let warmup_observation =
            analysis_automation_observation("2026-10-14T00:00:00Z", "2026-10-14T01:00:00Z", 99)?;
        let warmup_time = warmup_observation.candle.close_time_utc;
        let warmup_evaluation = analysis_warmup_evaluation(warmup_time);
        self.automation_record_decision(
            &automation_session_id,
            &warmup_observation,
            "{}",
            &automation_warmup,
            "HOLD",
            &warmup_evaluation,
            analysis_time("2026-10-14T01:00:01Z")?,
        )?;
        let first_observation =
            analysis_automation_observation("2026-10-14T01:00:00Z", "2026-10-14T02:00:00Z", 100)?;
        let first_time = first_observation.candle.close_time_utc;
        let first_evaluation = analysis_evaluation(first_time, "ANALYSIS_ENTRY");
        self.automation_record_decision(
            &automation_session_id,
            &first_observation,
            "{}",
            &automation_previous,
            "BUY",
            &first_evaluation,
            analysis_time("2026-10-14T02:00:01Z")?,
        )?;
        seed_analysis_partial_order(self, &automation_session_id, &automation_previous)?;
        let second_observation =
            analysis_automation_observation("2026-10-14T02:00:00Z", "2026-10-14T03:00:00Z", 101)?;
        let second_time = second_observation.candle.close_time_utc;
        let second_evaluation = analysis_evaluation(second_time, "ANALYSIS_HOLD");
        self.automation_record_decision(
            &automation_session_id,
            &second_observation,
            "{}",
            &automation_selected,
            "HOLD",
            &second_evaluation,
            analysis_time("2026-10-14T03:00:01Z")?,
        )?;
        self.connection
            .execute(
                "UPDATE automation_sessions SET state='STOPPED',updated_at_utc=?1 WHERE session_id=?2",
                params![
                    analysis_time("2026-10-14T03:00:01Z")?.to_rfc3339(),
                    automation_session_id.as_str(),
                ],
            )
            .map_err(sql_error)?;

        let period = DecisionAnalysisPeriod {
            start: analysis_time("2026-10-14T01:00:00Z")?,
            end: analysis_time("2026-10-14T04:00:00Z")?,
        };
        let automation_client_identifier =
            AutomationOrderIdentifier::from_intent(&automation_previous);
        Ok(DecisionAnalysisTestFixture {
            paper_population: DecisionAnalysisPopulation {
                source: DecisionAnalysisSource::Paper {
                    session_id: paper_session_id,
                },
                period: period.clone(),
                market: Some(market.clone()),
                policy_ref: Some(paper_policy.reference),
            },
            paper_before_period: DecisionAnalysisDecisionId::Paper {
                event_sequence: paper_decision_sequence,
                signal_id: paper_before_period,
            },
            paper_previous: DecisionAnalysisDecisionId::Paper {
                event_sequence: paper_decision_sequence,
                signal_id: paper_previous,
            },
            paper_selected: DecisionAnalysisDecisionId::Paper {
                event_sequence: paper_decision_sequence,
                signal_id: paper_selected,
            },
            automation_population: DecisionAnalysisPopulation {
                source: DecisionAnalysisSource::Automation {
                    session_id: automation_session_id,
                },
                period,
                market: Some(market),
                policy_ref: Some(automation_policy.reference),
            },
            automation_before_period: DecisionAnalysisDecisionId::Automation {
                intent_id: automation_before_period,
            },
            automation_previous: DecisionAnalysisDecisionId::Automation {
                intent_id: automation_previous,
            },
            automation_selected: DecisionAnalysisDecisionId::Automation {
                intent_id: automation_selected,
            },
            automation_client_identifier,
        })
    }
}

pub(super) fn analysis_time(value: &str) -> Result<UtcTimestamp, LabError> {
    UtcTimestamp::parse_rfc3339(value)
}

fn analysis_zero_costs() -> Result<backcraft_contracts::CostPolicy, LabError> {
    let zero = backcraft_contracts::BasisPoints::new(Decimal::ZERO)?;
    Ok(backcraft_contracts::CostPolicy {
        buy_fee_bps: zero,
        sell_fee_bps: zero,
        maker_fee_bps: zero,
        half_spread_bps: zero,
        slippage_bps: zero,
        impact_bps: zero,
        assumption_label: "decision-analysis-test-only".into(),
        dynamic: None,
    })
}

fn analysis_paper_market_start(
    market: backcraft_contracts::MarketId,
) -> Result<backcraft_contracts::PaperMarketStart, LabError> {
    Ok(backcraft_contracts::PaperMarketStart {
        market,
        initial_cash: backcraft_contracts::QuoteAmount::new(Decimal::from(1_000))?,
        costs: analysis_zero_costs()?,
        market_rules: backcraft_contracts::PaperMarketRuleScenario::SimulatedScenario {
            min_notional: backcraft_contracts::QuoteAmount::new(Decimal::ONE)?,
            quantity_step: backcraft_contracts::AssetQuantity::new(Decimal::new(1, 1))?,
            ticks: vec![backcraft_contracts::TickBand {
                lower_bound: backcraft_contracts::QuoteAmount::new(Decimal::ZERO)?,
                tick: backcraft_contracts::PriceKrw::new(Decimal::ONE)?,
            }],
            assumption_label: "decision-analysis-test-only".into(),
        },
    })
}

fn seed_analysis_paper_event(
    store: &mut Store,
    session_id: &backcraft_contracts::PaperSessionId,
    event: &backcraft_contracts::PaperSessionEvent,
) -> Result<(), LabError> {
    let event_time = event
        .finalized_at
        .or(event.source_event_at)
        .ok_or_else(|| {
            LabError::InvalidConfig("paper test event requires a saved event time".into())
        })?;
    let mut view = store.paper_get_session(session_id, event_time)?.session;
    let expected_sequence = view
        .sequence
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("paper fixture sequence overflow".into()))?;
    if event.sequence != expected_sequence {
        return Err(LabError::DataCorrupt(
            "paper test event does not advance the persisted sequence by one".into(),
        ));
    }
    let kind = serde_json::to_value(event.kind)?
        .as_str()
        .ok_or_else(|| LabError::Internal("paper test event kind is not text".into()))?
        .to_owned();
    store
        .connection
        .execute(
            "INSERT INTO paper_session_events(session_id,sequence,market,kind,occurred_at_utc,event_json) \
             VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                session_id.as_str(),
                i64::try_from(event.sequence).map_err(|_| {
                    LabError::ResourceLimit("paper fixture sequence exceeds SQLite range".into())
                })?,
                event.market.as_ref().map(backcraft_contracts::MarketId::code),
                kind,
                event_time.to_rfc3339(),
                serde_json::to_string(event)?,
            ],
        )
        .map_err(sql_error)?;
    view.sequence = event.sequence;
    view.event_count = view
        .event_count
        .checked_add(1)
        .ok_or_else(|| LabError::ResourceLimit("paper fixture event count overflow".into()))?;
    view.last_evaluated_at = Some(event_time);
    let updated = store
        .connection
        .execute(
            "UPDATE paper_sessions SET sequence=?1,event_count=?2,view_json=?3 WHERE session_id=?4",
            params![
                i64::try_from(view.sequence).map_err(|_| {
                    LabError::ResourceLimit("paper fixture sequence exceeds SQLite range".into())
                })?,
                i64::try_from(view.event_count).map_err(|_| {
                    LabError::ResourceLimit("paper fixture event count exceeds SQLite range".into())
                })?,
                serde_json::to_string(&view)?,
                session_id.as_str(),
            ],
        )
        .map_err(sql_error)?;
    if updated != 1 {
        return Err(LabError::DataCorrupt(
            "paper fixture session update did not match exactly one row".into(),
        ));
    }
    Ok(())
}

pub(super) fn analysis_paper_signal(
    fixture: PaperSignalFixture,
) -> Result<backcraft_contracts::SignalRecord, LabError> {
    let PaperSignalFixture {
        signal_id,
        run_id,
        model_id,
        event_sequence,
        market,
        strategy,
        policy_ref,
        decision_time,
        raw_weight,
        constrained_weight,
        reason,
    } = fixture;
    Ok(backcraft_contracts::SignalRecord {
        context: backcraft_contracts::EventContext {
            run_id: backcraft_contracts::RunId::new(run_id)?,
            model_id: backcraft_contracts::ModelId::new(model_id)?,
            market,
            event_seq: event_sequence,
            accounting_event_time: decision_time,
        },
        signal_id,
        strategy,
        strategy_version: "decision-analysis-test".into(),
        policy_ref: Some(policy_ref),
        policy_trace: None,
        decision_trace: None,
        actual_weight_at_decision: Some(backcraft_contracts::Weight::new(Decimal::new(1, 1))?),
        source_bar_ids: Vec::new(),
        signal_time: decision_time,
        decision_available_at: decision_time,
        valid_until: UtcTimestamp(decision_time.0 + chrono::Duration::hours(1)),
        state_before: backcraft_contracts::PositionState::Cash,
        state_after: backcraft_contracts::PositionState::Cash,
        raw_target_weight: backcraft_contracts::Weight::new(raw_weight)?,
        constrained_target_weight: backcraft_contracts::Weight::new(constrained_weight)?,
        intended_side: None,
        reasons: vec![reason],
        indicators: backcraft_contracts::IndicatorSnapshot {
            version: "decision-analysis-test".into(),
            ema: None,
            bar_sigma: None,
            annual_vol: None,
            rsi: None,
            entry_high: None,
            exit_low: None,
            completed_bars_seen: 0,
            policy_values: Vec::new(),
        },
        outcome: backcraft_contracts::SignalOutcome::NoAction,
    })
}

fn analysis_automation_observation(
    open_at: &str,
    close_at: &str,
    close_price: i64,
) -> Result<backcraft_contracts::CandleObservation, LabError> {
    let open_time_utc = analysis_time(open_at)?;
    let close_time_utc = analysis_time(close_at)?;
    let close = backcraft_contracts::PriceKrw::new(Decimal::from(close_price))?;
    let candle = backcraft_contracts::CandleRecord {
        market: "KRW-BTC".into(),
        interval: backcraft_contracts::CandleInterval::H1,
        open_time_utc,
        close_time_utc,
        open: close,
        high: close,
        low: close,
        close,
        volume: backcraft_contracts::AssetQuantity::new(Decimal::ONE)?,
        quote_turnover: backcraft_contracts::QuoteAmount::new(Decimal::from(close_price))?,
        completed: true,
    };
    let content_digest = backcraft_contracts::observation_digest(&candle)?;
    Ok(backcraft_contracts::CandleObservation {
        id: backcraft_contracts::ObservationId::from_seed(content_digest.as_str()),
        candle,
        content_digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    })
}

fn analysis_evaluation(decision_time: UtcTimestamp, reason: &str) -> serde_json::Value {
    let raw_target_weight = if reason == "ANALYSIS_ENTRY" {
        "0.5"
    } else {
        "0.1"
    };
    serde_json::json!({
        "decision_time_utc": decision_time,
        "reasons": [reason],
        "indicators": {"ema": "101.25", "volatility": "0.02"},
        "actual_weight_at_decision": "0.1",
        "raw_target_weight": raw_target_weight,
        "constrained_target_weight": "0.1",
    })
}

fn analysis_warmup_evaluation(decision_time: UtcTimestamp) -> serde_json::Value {
    serde_json::json!({
        "phase": "POLICY_WARMUP",
        "decision_time": decision_time,
        "decision_time_utc": decision_time,
        "completed_bars_seen": 1,
        "policy_evaluation": null,
    })
}

pub(super) fn seed_analysis_partial_order(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    intent_id: &AutomationIntentId,
) -> Result<(), LabError> {
    let client_identifier = AutomationOrderIdentifier::from_intent(intent_id);
    store
        .connection
        .execute(
            "INSERT INTO automation_orders(\
                 client_identifier,intent_id,session_id,account_identity,order_request_json,\
                 rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                 decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                 reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                 locked_amount,locked_currency,trades_count,venue_created_at_utc,created_at_utc,updated_at_utc\
             ) VALUES (?1,?2,?3,'mock:upbit-default','{}','{}',?4,'KRW-BTC','BID',\
                       'PARTIALLY_FILLED','1000','101','1001','BTC','0','1','0.8','2','3','0.2',\
                       '800','KRW',1,'2026-10-14T02:00:02Z','2026-10-14T02:00:02Z','2026-10-14T02:30:00Z')",
            params![
                client_identifier.as_str(),
                intent_id.as_str(),
                session_id.as_str(),
                ContentHash::of_bytes(b"decision-analysis-order").as_str(),
            ],
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "UPDATE automation_intents SET state='ORDER_SUBMITTED' WHERE intent_id=?1",
            [intent_id.as_str()],
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "INSERT INTO automation_fills(\
                 trade_uuid,client_identifier,session_id,market,side,price_krw,volume,funds_krw,\
                 trade_time_utc,source_digest,created_at_utc\
                 ) VALUES (?1,?2,?3,'KRW-BTC','BID','101','2','202',\
                       '2026-10-14T02:30:00Z',?4,'2026-10-14T02:30:01Z')",
            params![
                format!("analysis-partial-fill-{}", intent_id.as_str()),
                client_identifier.as_str(),
                session_id.as_str(),
                ContentHash::of_bytes(intent_id.as_str().as_bytes()).as_str(),
            ],
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "INSERT INTO automation_fee_accruals(\
                 client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
                 ) VALUES (?1,1,'0.2','0.2','2026-10-14T02:30:01Z')",
            [client_identifier.as_str()],
        )
        .map_err(sql_error)?;
    let sequence: i64 = store
        .connection
        .query_row(
            "SELECT COALESCE(MAX(sequence),0)+1 FROM automation_session_events WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
             VALUES (?1,?2,'ORDER_ADMITTED','2026-10-14T02:00:02Z',?3)",
            params![
                session_id.as_str(),
                sequence,
                serde_json::json!({
                    "intent_id": intent_id,
                    "client_identifier": client_identifier,
                    "notional_krw": "1000",
                })
                .to_string(),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}
