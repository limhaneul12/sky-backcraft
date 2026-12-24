//! Persistent causal paper-trading session engine and checkpoint state machine.
//!
//! Reuses [`PolicyEvaluator`] and [`EngineState`] so every indicator, signal,
//! virtual order reservation, fill, cost attribution, mark, and episode follows
//! the exact spot accounting invariants without re-running from bar zero.

use backcraft_contracts::{
    AccountMark, AdmissionStatus, AssetQuantity, BasisPoints, CandleInterval, CandleObservation,
    CapitalMode, CausalExecutionPolicy, ContentHash, CostPolicy, DatasetId, ENGINE_VERSION,
    EpisodeRecord, ExecutionPolicy, ExperimentSpec, FillRecord, FrozenPolicyRevision, LabError,
    MarkKind, MarketId, MarketRuleSnapshot, MarketTradingState, ModelAdmission, ModelId,
    ObservationId, OrderRecord, OrderStatus, OrderbookSnapshot, PaperBenchmarkKind,
    PaperBenchmarkSnapshot, PaperCandleReference, PaperEventKind, PaperExternalSourceFeed,
    PaperFreshness, PaperMarketRuleScenario, PaperMarketSnapshot, PaperNullReason,
    PaperOrderbookExecutionPolicy, PaperPolicyOption, PaperRecoveryCause, PaperScenarioPreset,
    PaperSessionEvent, PaperSessionId, PaperSessionLimits, PaperSessionStartOptions,
    PaperVerification, PaperVerificationStatus, PlanId, PolicyProgram, PolicyRevisionRef, PriceKrw,
    QuoteAmount, ReasonCode, ReportClock, RequestId, ResolvedPlan, RuleProvenance, RuleSnapshotId,
    RunId, Side, SignalOutcome, SignalRecord, SignedAmount, SimulatedOrderType, StrategyBinding,
    TerminalPolicy, TickBand, UtcRange, UtcTimestamp, Weight, checked, observation_digest,
};
use backcraft_engine::engine::{
    EngineState, PendingExecution,
    accounting::Account,
    add_millis,
    execution::{plan_market_arrival, plan_market_request},
};
use backcraft_engine::policy_engine::PolicyEvaluator;
use backcraft_engine::strategy::PositionView;
use chrono::{TimeZone, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod catch_up;
pub mod shadow;
mod source;
mod verification;
mod warmup;
pub use shadow::PaperShadowInput;
pub use source::{PaperSourceStream, PreparedPaperSourceFrame};
pub use verification::{
    MAX_PAPER_SESSION_VERIFICATION_EVENT_BYTES, MAX_PAPER_SESSION_VERIFICATION_EVENTS,
    MAX_PAPER_SESSION_VERIFICATION_JSON_BYTES, MAX_PAPER_SESSION_VERIFICATION_OBSERVATION_BYTES,
    MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS, StoredCheckpointRow, StoredEventRow,
    failed_paper_verification, unavailable_paper_verification, verification_observation_ids,
    verify_paper_session,
};

/// Schema version for persisted per-market paper checkpoints.
pub const PAPER_CHECKPOINT_SCHEMA_VERSION: &str = "paper-market-checkpoint-v1";

/// Maximum active (`RUNNING` or `PAUSED`) paper sessions.
pub const MAX_ACTIVE_PAPER_SESSIONS: u32 = 8;
/// Maximum independent markets per paper session.
pub const MAX_PAPER_MARKETS_PER_SESSION: u32 = 20;
/// Maximum completed candles fetched per market/interval recovery pass.
pub const MAX_PAPER_RECOVERY_BARS: u32 = 199;

/// Source interval cursor stored in a market checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaperSourceCursor {
    pub interval: CandleInterval,
    pub last_bar_close_utc: Option<UtcTimestamp>,
    pub last_bar_digest: Option<ContentHash>,
    pub completed_bars: u64,
}

impl PaperSourceCursor {
    fn empty(interval: CandleInterval) -> Self {
        Self {
            interval,
            last_bar_close_utc: None,
            last_bar_digest: None,
            completed_bars: 0,
        }
    }
}

/// Completed policy source bars keyed by their `(source market, source interval)` stream.
pub type PaperSourceBars = BTreeMap<(MarketId, CandleInterval), Vec<CandleObservation>>;

/// Whether a saved bar may warm a session that started at `started_at`: it is completed and
/// closed at or before the start, whenever the provider fetch persisted it. Shared with the
/// shadow replay so both warm up from the same pre-start history.
pub(crate) fn usable_before_start(bar: &CandleObservation, started_at: UtcTimestamp) -> bool {
    bar.candle.completed && bar.candle.close_time_utc <= started_at
}

/// Pre-start warm-up a checkpoint still lacks before it may decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreStartWarmupGap {
    /// Fewer contiguous decision bars ending at the start boundary were observed than needed.
    DecisionBars {
        interval: CandleInterval,
        required: u32,
        warmed: u32,
    },
    /// A cross-interval source stream lacks causal pre-start history.
    SourceHistory {
        interval: CandleInterval,
        required: u64,
        warmed: u64,
    },
}

impl std::fmt::Display for PreStartWarmupGap {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DecisionBars {
                interval,
                required,
                warmed,
            } => write!(
                formatter,
                "needs {required} contiguous completed {interval:?} decision bars ending at the last boundary at or before the PAPER session start; warmed {warmed}"
            ),
            Self::SourceHistory {
                interval,
                required,
                warmed,
            } => write!(
                formatter,
                "needs {required} completed {interval:?} source bars up to the PAPER session start; warmed {warmed}"
            ),
        }
    }
}

/// Serializable per-market continuation checkpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaperMarketCheckpoint {
    pub schema_version: String,
    pub engine_version: String,
    pub session_id: PaperSessionId,
    pub market: MarketId,
    pub model_id: ModelId,
    pub policy_ref: PolicyRevisionRef,
    pub initial_cash: QuoteAmount,
    pub costs: CostPolicy,
    pub cost_policy_digest: ContentHash,
    pub market_rules: PaperMarketRuleScenario,
    pub rules_digest: ContentHash,
    pub plan: ResolvedPlan,
    pub(crate) evaluator: PolicyEvaluator,
    pub(crate) engine_state: EngineState,
    pub(crate) pending: Option<PendingExecution>,
    pub prior_execution_bar: Option<CandleObservation>,
    pub prior_passive_liquidity_bar: Option<CandleObservation>,
    pub prior_bar_evaluated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prior_bar_marked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orderbook_execution: Option<PaperOrderbookExecutionPolicy>,
    pub last_finalized_candle_at: Option<UtcTimestamp>,
    pub last_finalized_candle_digest: Option<ContentHash>,
    pub last_source_event_at: Option<UtcTimestamp>,
    pub last_heartbeat_at: Option<UtcTimestamp>,
    /// Cursors of non-decision source streams on this checkpoint's own market.
    pub source_cursors: BTreeMap<CandleInterval, PaperSourceCursor>,
    /// Cursors of cross-market reference streams, keyed by source market. Omitted
    /// when empty so same-market checkpoints keep their stored bytes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub external_source_cursors: BTreeMap<MarketId, BTreeMap<CandleInterval, PaperSourceCursor>>,
    pub warmup_completed_bars: u32,
    pub warmup_required_bars: u32,
    pub initial_mark: Option<AccountMark>,
    pub latest_mark: Option<AccountMark>,
    pub signal_count: u64,
    pub fill_count: u64,
    pub market_event_count: u64,
    pub benchmark_base_observation_id: Option<ObservationId>,
    pub(crate) benchmark_account: Account,
    pub benchmark: Option<PaperBenchmarkSnapshot>,
    pub benchmark_null_reason: Option<PaperNullReason>,
    pub freshness: PaperFreshness,
    pub recovery_reason: Option<String>,
}

/// Unassigned market event produced by a checkpoint transition.
#[derive(Debug, Clone)]
pub struct PendingPaperEvent {
    pub kind: PaperEventKind,
    pub market: Option<MarketId>,
    pub candle: Option<PaperCandleReference>,
    pub source_event_at: Option<UtcTimestamp>,
    pub finalized_at: Option<UtcTimestamp>,
    pub preparation: Option<backcraft_contracts::DecisionPreparation>,
    pub signals: Vec<SignalRecord>,
    pub orders: Vec<OrderRecord>,
    pub order_events: Vec<OrderRecord>,
    pub fills: Vec<FillRecord>,
    pub account_marks: Vec<AccountMark>,
    pub episodes: Vec<EpisodeRecord>,
}

/// Output of one causal bar step or pause catch-up on a market checkpoint.
#[derive(Debug, Clone)]
pub struct PaperStepOutcome {
    pub events: Vec<PendingPaperEvent>,
    pub did_advance: bool,
    pub recovery_required: Option<String>,
    pub recovery_cause: Option<PaperRecoveryCause>,
    pub preparation: Option<backcraft_contracts::DecisionPreparation>,
}

fn is_live_orderbook_applicable(
    expected_market: &MarketId,
    bar: &CandleObservation,
    orderbook: &OrderbookSnapshot,
    policy: &PaperOrderbookExecutionPolicy,
    now_utc: UtcTimestamp,
) -> bool {
    if &orderbook.market != expected_market {
        return false;
    }
    let Ok(max_age_secs) = i64::try_from(policy.max_orderbook_age_seconds) else {
        return false;
    };
    let max_age = chrono::Duration::seconds(max_age_secs);
    let bar_age = now_utc.0.signed_duration_since(bar.candle.close_time_utc.0);
    let book_age = now_utc.0.signed_duration_since(orderbook.observed_at_utc.0);
    let book_vs_bar = orderbook
        .observed_at_utc
        .0
        .signed_duration_since(bar.candle.close_time_utc.0);
    bar_age >= chrono::Duration::zero()
        && bar_age <= max_age
        && book_age >= chrono::Duration::zero()
        && book_age <= max_age
        && book_vs_bar >= -max_age
}

fn upbit_krw_standard_tick_bands() -> Result<Vec<TickBand>, LabError> {
    let bands: [(Decimal, Decimal); 11] = [
        (Decimal::ZERO, Decimal::new(1, 4)),
        (Decimal::new(1, 1), Decimal::new(1, 3)),
        (Decimal::ONE, Decimal::new(1, 2)),
        (Decimal::from(10), Decimal::new(1, 1)),
        (Decimal::from(100), Decimal::ONE),
        (Decimal::from(1_000), Decimal::from(5)),
        (Decimal::from(10_000), Decimal::from(10)),
        (Decimal::from(100_000), Decimal::from(50)),
        (Decimal::from(500_000), Decimal::from(100)),
        (Decimal::from(1_000_000), Decimal::from(500)),
        (Decimal::from(2_000_000), Decimal::from(1_000)),
    ];
    bands
        .into_iter()
        .map(|(lower, tick)| {
            Ok(TickBand {
                lower_bound: QuoteAmount::new(lower)?,
                tick: PriceKrw::new(tick)?,
            })
        })
        .collect()
}

/// Build the canonical start options for the paper session creation form.
///
/// # Errors
/// Returns an error if default scenario parameters fail validation.
pub fn default_start_options(
    policy_options: Vec<PaperPolicyOption>,
) -> Result<PaperSessionStartOptions, LabError> {
    let preset_costs = CostPolicy {
        buy_fee_bps: BasisPoints::new(Decimal::from(10))?,
        sell_fee_bps: BasisPoints::new(Decimal::from(10))?,
        maker_fee_bps: BasisPoints::new(Decimal::from(5))?,
        half_spread_bps: BasisPoints::new(Decimal::ZERO)?,
        slippage_bps: BasisPoints::new(Decimal::ZERO)?,
        impact_bps: BasisPoints::new(Decimal::ZERO)?,
        assumption_label: "SIMULATED_SCENARIO: repository synthetic fixture values; editable"
            .into(),
        dynamic: None,
    };
    let preset_rules = PaperMarketRuleScenario::SimulatedScenario {
        min_notional: QuoteAmount::new(Decimal::ONE)?,
        quantity_step: AssetQuantity::new(Decimal::new(1, 2))?,
        ticks: vec![TickBand {
            lower_bound: QuoteAmount::new(Decimal::ZERO)?,
            tick: PriceKrw::new(Decimal::ONE)?,
        }],
        assumption_label: "SIMULATED_SCENARIO: repository synthetic fixture values; editable"
            .into(),
    };
    let preset = PaperScenarioPreset {
        preset_id: "repository-synthetic-baseline".into(),
        name: "Repository synthetic baseline (editable)".into(),
        initial_cash: QuoteAmount::new(Decimal::from(10_000))?,
        costs: preset_costs,
        market_rules: preset_rules,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        orderbook_execution: None,
        latency_ms: 0,
        editable: true,
        source_note: "Derived from the existing valid contracts/experiment.rs synthetic test fixture. These values are scenario assumptions, not Upbit fees or venue rules.".into(),
    };
    let upbit_realistic_costs = CostPolicy {
        buy_fee_bps: BasisPoints::new(Decimal::from(5))?,
        sell_fee_bps: BasisPoints::new(Decimal::from(5))?,
        maker_fee_bps: BasisPoints::new(Decimal::from(5))?,
        half_spread_bps: BasisPoints::new(Decimal::ZERO)?,
        slippage_bps: BasisPoints::new(Decimal::ZERO)?,
        impact_bps: BasisPoints::new(Decimal::ZERO)?,
        assumption_label:
            "SIMULATED_SCENARIO: Upbit KRW spot 0.05% fee with live orderbook VWAP execution; editable"
                .into(),
        dynamic: None,
    };
    let upbit_realistic_rules = PaperMarketRuleScenario::SimulatedScenario {
        min_notional: QuoteAmount::new(Decimal::from(5_000))?,
        quantity_step: AssetQuantity::new(Decimal::new(1, 8))?,
        ticks: upbit_krw_standard_tick_bands()?,
        assumption_label:
            "SIMULATED_SCENARIO: Upbit KRW spot 5,000 KRW min notional and standard KRW tick table; editable"
                .into(),
    };
    let upbit_realistic = PaperScenarioPreset {
        preset_id: "upbit-krw-spot-realistic".into(),
        name: "Upbit KRW spot realistic (live orderbook VWAP, editable)".into(),
        initial_cash: QuoteAmount::new(Decimal::from(1_000_000))?,
        costs: upbit_realistic_costs,
        market_rules: upbit_realistic_rules,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        orderbook_execution: Some(PaperOrderbookExecutionPolicy::default()),
        latency_ms: 0,
        editable: true,
        source_note: "Upbit KRW spot realistic paper preset (5 bps fee, 5,000 KRW min notional, 1e-8 step, standard KRW tick table, live orderbook VWAP execution with causal catch-up fallback).".into(),
    };
    let intervals = vec![
        CandleInterval::H1,
        CandleInterval::M15,
        CandleInterval::M5,
        CandleInterval::M1,
        CandleInterval::H4,
        CandleInterval::D1,
    ];
    Ok(PaperSessionStartOptions {
        policy_options,
        scenario_presets: vec![preset, upbit_realistic],
        decision_intervals: intervals.clone(),
        execution_resolutions: intervals,
        limits: PaperSessionLimits {
            active_sessions: MAX_ACTIVE_PAPER_SESSIONS,
            markets_per_session: MAX_PAPER_MARKETS_PER_SESSION,
            recovery_bars_per_market_interval: MAX_PAPER_RECOVERY_BARS,
        },
    })
}

/// Build a [`PaperPolicyOption`] from a stored [`FrozenPolicyRevision`].
#[must_use]
pub fn policy_option_from_revision(revision: &FrozenPolicyRevision) -> PaperPolicyOption {
    let probe_result = (|| -> Result<(u32, Vec<CandleInterval>), LabError> {
        let session_id = PaperSessionId::new("paper-option-probe")?;
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let initial_cash = QuoteAmount::new(Decimal::from(10_000))?;
        let costs = CostPolicy {
            buy_fee_bps: BasisPoints::new(Decimal::from(10))?,
            sell_fee_bps: BasisPoints::new(Decimal::from(10))?,
            maker_fee_bps: BasisPoints::new(Decimal::from(5))?,
            half_spread_bps: BasisPoints::new(Decimal::ZERO)?,
            slippage_bps: BasisPoints::new(Decimal::ZERO)?,
            impact_bps: BasisPoints::new(Decimal::ZERO)?,
            assumption_label: "probe".into(),
            dynamic: None,
        };
        let rules = PaperMarketRuleScenario::SimulatedScenario {
            min_notional: QuoteAmount::new(Decimal::ONE)?,
            quantity_step: AssetQuantity::new(Decimal::new(1, 2))?,
            ticks: vec![TickBand {
                lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                tick: PriceKrw::new(Decimal::ONE)?,
            }],
            assumption_label: "probe".into(),
        };
        let started_at = UtcTimestamp(
            Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
                .single()
                .ok_or_else(|| LabError::Internal("invalid probe timestamp".into()))?,
        );
        let cp = PaperMarketCheckpoint::new(
            &session_id,
            market,
            revision,
            CandleInterval::H1,
            CandleInterval::H1,
            0,
            ExecutionPolicy::NextBarOpen {
                participation_cap: Weight::new(Decimal::ONE)?,
            },
            initial_cash,
            costs,
            rules,
            started_at,
        )?;
        // The probe market stands in for any session market, so a stream read
        // through an explicit `source_market` is reported only as an external
        // feed, even when it names the probe market itself.
        let source_intervals = cp
            .source_cursors
            .keys()
            .copied()
            .filter(|interval| reads_session_market_interval(revision, *interval))
            .collect();
        Ok((cp.warmup_required_bars, source_intervals))
    })();

    let external_source_feeds = declared_external_source_feeds(revision);
    match probe_result {
        Ok((decision_warmup_bars, source_intervals)) => PaperPolicyOption {
            reference: revision.reference.clone(),
            family: revision.family,
            name: revision.definition.name.clone(),
            supported: true,
            unavailable_reason: None,
            decision_warmup_bars,
            source_intervals,
            external_source_feeds,
        },
        Err(err) => PaperPolicyOption {
            reference: revision.reference.clone(),
            family: revision.family,
            name: revision.definition.name.clone(),
            supported: false,
            unavailable_reason: Some(err.to_string()),
            decision_warmup_bars: 1,
            source_intervals: Vec::new(),
            external_source_feeds,
        },
    }
}

/// Whether an indicator without an explicit `source_market` reads `interval`.
fn reads_session_market_interval(
    revision: &FrozenPolicyRevision,
    interval: CandleInterval,
) -> bool {
    let PolicyProgram::Rules { program } = &revision.definition.program;
    program.indicators.iter().any(|indicator| {
        indicator.source_market.is_none() && indicator.source_interval == Some(interval)
    })
}

/// Explicit `source_market` feeds read from the definition itself, so the
/// listing does not depend on the market used by the support probe.
fn declared_external_source_feeds(revision: &FrozenPolicyRevision) -> Vec<PaperExternalSourceFeed> {
    let PolicyProgram::Rules { program } = &revision.definition.program;
    let mut feeds = Vec::<PaperExternalSourceFeed>::new();
    for indicator in &program.indicators {
        let Some(market) = &indicator.source_market else {
            continue;
        };
        let feed = PaperExternalSourceFeed {
            market: market.clone(),
            interval: indicator.source_interval,
        };
        if !feeds.contains(&feed) {
            feeds.push(feed);
        }
    }
    feeds.sort_by(|left, right| {
        left.market.code().cmp(&right.market.code()).then_with(|| {
            let seconds = |feed: &PaperExternalSourceFeed| {
                feed.interval
                    .map(|interval| interval.duration().num_seconds())
            };
            seconds(left).cmp(&seconds(right))
        })
    });
    feeds
}

/// Default verification block for persistent paper sessions.
#[must_use]
pub fn default_paper_verification() -> PaperVerification {
    PaperVerification {
        status: PaperVerificationStatus::NotAvailable,
        reason: "PAPER_VERIFICATION_PENDING_READ".into(),
    }
}

pub(crate) fn semantic_digest<T: Serialize>(
    domain: &str,
    value: &T,
) -> Result<ContentHash, LabError> {
    ContentHash::of_value(&(domain, value))
}

/// Compute a deterministic digest over a request payload for idempotent replay checking.
///
/// # Errors
/// Returns an error if the request cannot be serialized.
pub fn request_payload_digest<T: Serialize>(
    action_label: &str,
    request_id: &RequestId,
    payload: &T,
) -> Result<ContentHash, LabError> {
    semantic_digest(
        "paper_request_v1",
        &(action_label, request_id.as_str(), payload),
    )
}

impl PaperMarketCheckpoint {
    /// The compiled policy evaluator this market continues from.
    #[must_use]
    pub fn evaluator(&self) -> &PolicyEvaluator {
        &self.evaluator
    }

    /// The order still pending execution, if any.
    #[must_use]
    pub fn pending(&self) -> Option<&PendingExecution> {
        self.pending.as_ref()
    }

    /// Create an initial checkpoint for one market at session creation time.
    ///
    /// # Errors
    /// Rejects invalid policy definitions, unsupported intervals, or invalid cost/rule parameters.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn new(
        session_id: &PaperSessionId,
        market: MarketId,
        policy_revision: &FrozenPolicyRevision,
        decision_interval: CandleInterval,
        execution_resolution: CandleInterval,
        latency_ms: u64,
        execution: ExecutionPolicy,
        initial_cash: QuoteAmount,
        costs: CostPolicy,
        market_rules: PaperMarketRuleScenario,
        started_at: UtcTimestamp,
    ) -> Result<Self, LabError> {
        if decision_interval != execution_resolution {
            return Err(LabError::InvalidConfig(
                "paper sessions currently require execution_resolution equal to decision_interval"
                    .into(),
            ));
        }
        let cost_policy_digest = semantic_digest("paper_cost_policy_v1", &costs)?;
        let rules_digest = semantic_digest("paper_market_rules_v1", &market_rules)?;
        let model_id = ModelId::new(format!(
            "model-{}-{}",
            session_id.as_str(),
            market.code().to_ascii_lowercase()
        ))?;
        let plan = build_single_market_plan(
            session_id,
            &market,
            &model_id,
            policy_revision,
            decision_interval,
            execution_resolution,
            latency_ms,
            execution,
            initial_cash,
            costs.clone(),
            &market_rules,
            started_at,
        )?;
        let binding = StrategyBinding::Policy {
            reference: policy_revision.reference.clone(),
            family: policy_revision.family,
        };
        let evaluator =
            PolicyEvaluator::compile(binding.clone(), &plan, market.clone(), decision_interval)?;
        let admission = plan
            .admissions
            .first()
            .ok_or_else(|| LabError::Internal("paper plan missing admission".into()))?;
        let run_id = RunId::new(format!("run-{}", session_id.as_str()))?;
        let engine_state = EngineState::new(run_id, admission, binding, initial_cash, 0)?;
        let warmup_required_bars = u32::try_from(evaluator.decision_warmup_bars().max(1))
            .map_err(|_| LabError::ResourceLimit("warmup bar count exceeds u32".into()))?;
        let mut source_cursors = BTreeMap::new();
        let mut external_source_cursors = BTreeMap::<MarketId, BTreeMap<_, _>>::new();
        for (source_market, source_interval, _) in evaluator.cross_source_requirements() {
            let cursors = if source_market == market {
                &mut source_cursors
            } else {
                external_source_cursors.entry(source_market).or_default()
            };
            cursors.insert(source_interval, PaperSourceCursor::empty(source_interval));
        }
        let benchmark_account = Account::new(initial_cash);
        Ok(Self {
            schema_version: PAPER_CHECKPOINT_SCHEMA_VERSION.to_owned(),
            engine_version: ENGINE_VERSION.to_owned(),
            session_id: session_id.clone(),
            market,
            model_id,
            policy_ref: policy_revision.reference.clone(),
            initial_cash,
            costs,
            cost_policy_digest,
            market_rules,
            rules_digest,
            plan,
            evaluator,
            engine_state,
            pending: None,
            prior_execution_bar: None,
            prior_passive_liquidity_bar: None,
            prior_bar_evaluated: false,
            prior_bar_marked: false,
            orderbook_execution: None,
            last_finalized_candle_at: None,
            last_finalized_candle_digest: None,
            last_source_event_at: None,
            last_heartbeat_at: None,
            source_cursors,
            external_source_cursors,
            warmup_completed_bars: 0,
            warmup_required_bars,
            initial_mark: None,
            latest_mark: None,
            signal_count: 0,
            fill_count: 0,
            market_event_count: 0,
            benchmark_base_observation_id: None,
            benchmark_account,
            benchmark: None,
            benchmark_null_reason: Some(PaperNullReason::InsufficientHistory),
            freshness: PaperFreshness::Offline,
            recovery_reason: None,
        })
    }

    /// Attach and validate an optional real-time live orderbook VWAP execution
    /// policy on this checkpoint.
    ///
    /// # Errors
    /// Rejects invalid policy bounds, non-`NextBarOpen` execution models, or
    /// non-zero `latency_ms`.
    pub fn with_orderbook_execution(
        mut self,
        policy: Option<PaperOrderbookExecutionPolicy>,
    ) -> Result<Self, LabError> {
        if let Some(ref policy) = policy {
            policy.validate()?;
            if !matches!(
                self.plan.spec.execution,
                ExecutionPolicy::NextBarOpen { .. }
            ) {
                return Err(LabError::InvalidConfig(
                    "paper orderbook_execution requires execution kind NEXT_BAR_OPEN".into(),
                ));
            }
            if self.plan.spec.latency_ms != 0 {
                return Err(LabError::InvalidConfig(
                    "paper orderbook_execution requires latency_ms == 0".into(),
                ));
            }
        }
        self.orderbook_execution = policy;
        Ok(self)
    }

    /// Attach and validate an optional intrabar OCO position protection policy
    /// (hard stop-loss, trailing stop, take-profit, re-entry cooldown) on this
    /// checkpoint. Passing `None` leaves the checkpoint and its digests
    /// byte-identical.
    ///
    /// # Errors
    /// Rejects invalid protection bounds.
    pub fn with_protection(
        mut self,
        protection: Option<backcraft_contracts::PositionProtectionPolicy>,
    ) -> Result<Self, LabError> {
        let Some(policy) = protection else {
            return Ok(self);
        };
        self.plan.spec.protection = Some(policy);
        self.plan.spec.validate()?;
        self.plan.config_digest = semantic_digest("paper_plan_config_v1", &self.plan.spec)?;
        self.plan.input_digest = semantic_digest(
            "paper_plan_input_v1",
            &(
                self.session_id.as_str(),
                self.market.code(),
                &self.plan.config_digest,
            ),
        )?;
        Ok(self)
    }

    /// Compute the deterministic digest of this checkpoint for CAS and corruption detection.
    ///
    /// # Errors
    /// Propagates serialization failures.
    pub fn checkpoint_digest(&self) -> Result<ContentHash, LabError> {
        semantic_digest("paper_market_checkpoint_v1", self)
    }

    /// Validate checkpoint integrity against the session's immutable identity and invariants.
    ///
    /// # Errors
    /// Returns [`LabError::DataCorrupt`] when any identity digest, version, or accounting
    /// invariant fails verification.
    pub fn verify_integrity(
        &self,
        expected_session_id: &PaperSessionId,
        expected_market: &MarketId,
        expected_policy_ref: &PolicyRevisionRef,
        expected_initial_cash: QuoteAmount,
    ) -> Result<(), LabError> {
        if self.schema_version != PAPER_CHECKPOINT_SCHEMA_VERSION {
            return Err(LabError::DataCorrupt(format!(
                "unsupported paper checkpoint schema version {}",
                self.schema_version
            )));
        }
        if self.engine_version != ENGINE_VERSION {
            return Err(LabError::DataCorrupt(format!(
                "paper checkpoint engine version mismatch: expected {ENGINE_VERSION}, got {}",
                self.engine_version
            )));
        }
        let expected_cost_digest = semantic_digest("paper_cost_policy_v1", &self.costs)?;
        let expected_rules_digest = semantic_digest("paper_market_rules_v1", &self.market_rules)?;
        if &self.session_id != expected_session_id
            || &self.market != expected_market
            || &self.policy_ref != expected_policy_ref
            || self.initial_cash != expected_initial_cash
            || self.cost_policy_digest != expected_cost_digest
            || self.rules_digest != expected_rules_digest
        {
            return Err(LabError::DataCorrupt(
                "paper checkpoint immutable identity mismatch".into(),
            ));
        }
        match (
            &self.prior_execution_bar,
            self.last_finalized_candle_at,
            &self.last_finalized_candle_digest,
        ) {
            (None, None, None) => {}
            (Some(prior), Some(close), Some(digest))
                if prior.candle.completed
                    && prior.candle.market == self.market.code()
                    && prior.candle.interval == self.plan.spec.decision_interval
                    && prior.candle.close_time_utc == close
                    && prior.content_digest == *digest
                    && observation_digest(&prior.candle)? == *digest => {}
            _ => {
                return Err(LabError::DataCorrupt(
                    "paper checkpoint lost its actual prior candle or finalized identity".into(),
                ));
            }
        }
        self.engine_state.account.validate()?;
        self.benchmark_account.validate()?;
        if let Some(pending) = &self.pending
            && pending.order.status != OrderStatus::Created
        {
            return Err(LabError::DataCorrupt(
                "paper checkpoint pending order is not in CREATED state".into(),
            ));
        }
        Ok(())
    }

    /// Process one finalized bar in causal order.
    ///
    /// # Errors
    /// Rejects incomplete, future, or out-of-order observations and transitions to
    /// `RecoveryRequired` on conflicting bar digests or non-contiguous gaps.
    #[cfg(test)]
    pub(crate) fn step_bar(
        &mut self,
        bar: &CandleObservation,
        source_bars: &PaperSourceBars,
        now_utc: UtcTimestamp,
    ) -> Result<PaperStepOutcome, LabError> {
        let mut source_frame = PreparedPaperSourceFrame::new(&self.evaluator, source_bars);
        self.step_bar_with_prepared_sources(bar, &mut source_frame, now_utc)
    }

    /// [`Self::step_bar`] over a source frame the caller prepared once.
    ///
    /// # Errors
    /// Has the failure contract of [`Self::step_bar`].
    pub fn step_bar_with_prepared_sources(
        &mut self,
        bar: &CandleObservation,
        source_frame: &mut PreparedPaperSourceFrame<'_>,
        now_utc: UtcTimestamp,
    ) -> Result<PaperStepOutcome, LabError> {
        self.step_bar_with_prepared_sources_and_orderbook(bar, source_frame, None, now_utc)
    }

    /// [`Self::step_bar_with_prepared_sources`] with an optional live
    /// [`OrderbookSnapshot`] for immediate VWAP execution on genuinely live
    /// bars when [`Self::orderbook_execution`] is configured.
    ///
    /// # Errors
    /// Has the failure contract of [`Self::step_bar`].
    #[allow(clippy::too_many_lines)]
    pub fn step_bar_with_prepared_sources_and_orderbook(
        &mut self,
        bar: &CandleObservation,
        source_frame: &mut PreparedPaperSourceFrame<'_>,
        live_orderbook: Option<&OrderbookSnapshot>,
        now_utc: UtcTimestamp,
    ) -> Result<PaperStepOutcome, LabError> {
        if !bar.candle.completed {
            return Err(LabError::InvalidConfig(
                "paper session only admits completed candles".into(),
            ));
        }
        if bar.candle.close_time_utc > now_utc {
            return Err(LabError::InvalidConfig(format!(
                "paper session rejected future candle closing at {} > {}",
                bar.candle.close_time_utc, now_utc
            )));
        }
        if bar.candle.market != self.market.code()
            || bar.candle.interval != self.plan.spec.decision_interval
        {
            return Err(LabError::InvalidConfig(format!(
                "paper bar market/interval mismatch for {}",
                self.market
            )));
        }
        let bar_digest = observation_digest(&bar.candle)?;
        if bar.content_digest != bar_digest {
            return Err(LabError::InputHashMismatch(
                "paper candle content digest mismatch".into(),
            ));
        }
        if let Some(last_close) = self.last_finalized_candle_at {
            if bar.candle.close_time_utc < last_close {
                return Err(LabError::Conflict(format!(
                    "out-of-order paper bar close {} < cursor {}",
                    bar.candle.close_time_utc, last_close
                )));
            }
            if bar.candle.close_time_utc == last_close {
                if self.last_finalized_candle_digest.as_ref() == Some(&bar_digest) {
                    self.last_heartbeat_at = Some(now_utc);
                    self.refresh_freshness(now_utc);
                    return Ok(PaperStepOutcome {
                        preparation: None,
                        events: Vec::new(),
                        did_advance: false,
                        recovery_required: None,
                        recovery_cause: None,
                    });
                }
                return Ok(self.fail_checkpoint(
                    bar,
                    &bar_digest,
                    now_utc,
                    None,
                    format!(
                        "conflicting bar digest at {} for {}",
                        bar.candle.close_time_utc, self.market
                    ),
                ));
            }
        }
        if let Some(prior) = &self.prior_execution_bar
            && !source_frame.provider_coverage.covers(
                &self.market,
                self.plan.spec.decision_interval,
                prior.candle.close_time_utc,
                bar.candle.open_time_utc,
            )
        {
            return Ok(self.fail_checkpoint(
                bar,
                &bar_digest,
                now_utc,
                Some(PaperRecoveryCause::FeedGap),
                format!(
                    "missing finalized bar on {} between {} and {}",
                    self.market, prior.candle.close_time_utc, bar.candle.open_time_utc
                ),
            ));
        }

        if self.last_finalized_candle_at.is_none()
            && self.prior_execution_bar.is_none()
            && !self.feed_sources_until_prepared(source_frame, bar.candle.close_time_utc)?
        {
            return Ok(PaperStepOutcome {
                preparation: Some(self.decision_preparation(
                    bar,
                    backcraft_contracts::DecisionPreparationStatus::AwaitingPolicySources,
                )),
                events: Vec::new(),
                did_advance: false,
                recovery_required: None,
                recovery_cause: None,
            });
        }

        // A published decision candle can arrive before its source intervals.
        // Wait before touching pending execution or replacing the prior candle;
        // the same durable decision row must be retried once dependencies arrive.
        if !self.prior_bar_evaluated
            && let Some(prior_close) = self
                .prior_execution_bar
                .as_ref()
                .map(|prior| prior.candle.close_time_utc)
            && !self.feed_sources_until_prepared(source_frame, prior_close)?
        {
            return Ok(PaperStepOutcome {
                preparation: Some(self.decision_preparation(
                    bar,
                    backcraft_contracts::DecisionPreparationStatus::AwaitingPolicySources,
                )),
                events: Vec::new(),
                did_advance: false,
                recovery_required: None,
                recovery_cause: None,
            });
        }
        let participation_cap = match self.plan.spec.execution {
            ExecutionPolicy::NextBarOpen { participation_cap }
            | ExecutionPolicy::PassiveBuy {
                participation_cap, ..
            } => participation_cap,
            ExecutionPolicy::PassiveLimit { .. } => {
                return Err(LabError::InvalidConfig(
                    "paper execution currently supports NextBarOpen and PassiveBuy only; PassiveLimit is supported in historical backtests"
                        .into(),
                ));
            }
        };

        if let Some(prev) = self.prior_execution_bar.clone() {
            let now = bar.candle.open_time_utc;
            if self
                .pending
                .as_ref()
                .is_some_and(|order| order.order.expires_at < now)
            {
                let expired = self
                    .pending
                    .take()
                    .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
                self.engine_state.expire_pending(&expired, now)?;
            }
            if self
                .pending
                .as_ref()
                .is_some_and(|order| order.order.order_type == SimulatedOrderType::PassiveBuyLimit)
                && let Some(passive_liq) = &self.prior_passive_liquidity_bar
            {
                self.engine_state.process_passive_close(
                    &mut self.pending,
                    &prev,
                    passive_liq,
                    participation_cap,
                    &self.plan,
                )?;
            }
            if !self.prior_bar_marked
                && self.evaluator.completed_bars_seen() >= u64::from(self.warmup_required_bars)
            {
                self.engine_state.push_mark(
                    MarkKind::ExecutionClose,
                    prev.candle.close,
                    prev.id.clone(),
                    self.engine_state.last_target(),
                    now,
                )?;
                self.mark_benchmark(prev.candle.close)?;
            }
            self.engine_state.process_pending_at(
                &mut self.pending,
                bar,
                &prev,
                participation_cap,
                &self.plan,
                false,
            )?;

            if !self.prior_bar_evaluated {
                let source_ready =
                    self.feed_sources_until_prepared(source_frame, prev.candle.close_time_utc)?;
                if source_ready {
                    let marked = self.engine_state.account.value_at(prev.candle.close)?;
                    let position = self.engine_state.position_view(
                        marked,
                        &prev,
                        self.pending.as_ref(),
                        &self.plan,
                        now,
                    )?;
                    let evaluation = self.evaluator.observe_with_provider_coverage(
                        &prev,
                        position,
                        &source_frame.provider_coverage,
                    )?;
                    let seen =
                        u32::try_from(self.evaluator.completed_bars_seen()).unwrap_or(u32::MAX);
                    self.warmup_completed_bars = seen.min(self.warmup_required_bars);

                    if let Some(mut evaluation) = evaluation {
                        self.engine_state
                            .hold_entry_during_cooldown(&mut evaluation, position.actual_weight);
                        let expiry = self.evaluator.signal_expiry(
                            now,
                            self.plan.spec.decision_interval,
                            self.plan.spec.range.end(),
                        )?;
                        let signal_index = self.engine_state.push_signal(
                            &prev,
                            &evaluation,
                            position.actual_weight,
                            expiry,
                        )?;
                        if self.plan.spec.protection.is_some() {
                            self.engine_state.remember_strategy_decision(signal_index);
                        }
                        let target = evaluation.constrained_target_weight;
                        if self
                            .pending
                            .as_ref()
                            .is_some_and(|order| order.target != target)
                        {
                            let cancelled = self.pending.take().ok_or_else(|| {
                                LabError::Internal("pending order disappeared".into())
                            })?;
                            self.engine_state.cancel_pending(
                                &cancelled,
                                now,
                                ReasonCode::Cancelled,
                            )?;
                        }
                        if self.pending.is_none() && target != position.actual_weight {
                            let tradable = self.plan.spec.rules_at(now)?.tradable_at(now);
                            let effective_at = add_millis(now, self.plan.spec.latency_ms)?;
                            let order_signal_expiry = self.evaluator.order_signal_expiry(
                                now,
                                effective_at,
                                self.plan.spec.decision_interval,
                                self.plan.spec.execution_resolution,
                                self.plan.spec.range.end(),
                            )?;
                            let order_expiry = self.compute_order_expiry(
                                target > position.actual_weight,
                                now,
                                effective_at,
                                order_signal_expiry,
                            )?;
                            if tradable {
                                let position_value = checked::mul(
                                    self.engine_state.account.qty(),
                                    prev.candle.close.get(),
                                    "reference position",
                                )?;
                                let reference_equity = checked::add(
                                    self.engine_state.account.cash_free()?,
                                    position_value,
                                    "reference equity",
                                )?;
                                let target_value =
                                    checked::mul(reference_equity, target.get(), "target value")?;
                                let requested_notional =
                                    checked::sub(target_value, position_value, "target gap")?.abs();
                                self.pending = self.engine_state.create_pending(
                                    signal_index,
                                    target,
                                    &prev,
                                    &prev,
                                    requested_notional,
                                    effective_at,
                                    order_expiry,
                                    &self.plan,
                                )?;
                            } else {
                                self.engine_state.push_rejected_order(
                                    signal_index,
                                    now,
                                    effective_at,
                                    order_expiry,
                                    ReasonCode::RuleBlocked,
                                    &self.plan,
                                )?;
                                self.engine_state
                                    .set_signal_outcome(signal_index, SignalOutcome::RuleBlocked);
                            }
                        } else if self.pending.is_some() {
                            self.engine_state
                                .set_signal_outcome(signal_index, SignalOutcome::OrderUnfilled);
                        }
                        self.engine_state.record_decision_target(target);
                        self.engine_state.process_pending_at(
                            &mut self.pending,
                            bar,
                            &prev,
                            participation_cap,
                            &self.plan,
                            true,
                        )?;
                        self.init_or_mark_benchmark(bar, &prev, participation_cap)?;
                    }
                }
            }
        } else if self.initial_mark.is_none() {
            self.engine_state.push_mark(
                MarkKind::Initial,
                bar.candle.open,
                bar.id.clone(),
                Weight::new(Decimal::ZERO)?,
                bar.candle.open_time_utc,
            )?;
            if let Some(mark) = self.engine_state.take_unrecorded_mark() {
                self.initial_mark = Some(mark.clone());
                self.latest_mark = Some(mark);
            }
        }

        if self
            .pending
            .as_ref()
            .is_some_and(|order| order.order.expires_at < bar.candle.close_time_utc)
        {
            let expired = self
                .pending
                .take()
                .ok_or_else(|| LabError::Internal("pending order disappeared".into()))?;
            self.engine_state
                .expire_pending(&expired, bar.candle.close_time_utc)?;
        }
        if self.plan.spec.protection.is_some() && self.engine_state.account.qty() > Decimal::ZERO {
            let prior_liquidity = self.prior_execution_bar.as_ref().ok_or_else(|| {
                LabError::InsufficientWarmup(
                    "protection execution needs a prior completed liquidity bar".into(),
                )
            })?;
            self.engine_state.process_protection_on_bar(
                &mut self.pending,
                bar,
                prior_liquidity,
                &self.plan,
            )?;
        }

        // Determine whether `bar` itself is a pre-evaluation warmup bar, an
        // immediate live-orderbook decision bar, or awaits the next execution bar.
        let next_seen = self.evaluator.completed_bars_seen().saturating_add(1);
        let mut bar_marked = false;
        let bar_evaluated = if next_seen < u64::from(self.warmup_required_bars) {
            let cash = PositionView::cash()?;
            if self.feed_sources_until_prepared(source_frame, bar.candle.close_time_utc)? {
                self.evaluator.observe_with_provider_coverage(
                    bar,
                    cash,
                    &source_frame.provider_coverage,
                )?;
                let seen = u32::try_from(self.evaluator.completed_bars_seen()).unwrap_or(u32::MAX);
                self.warmup_completed_bars = seen.min(self.warmup_required_bars);
                true
            } else {
                false
            }
        } else if let (Some(policy), Some(book)) = (&self.orderbook_execution, live_orderbook)
            && self.pending.is_none()
            && is_live_orderbook_applicable(&self.market, bar, book, policy, now_utc)
        {
            let policy = policy.clone();
            let close_now = bar.candle.close_time_utc;
            let source_ready = self.feed_sources_until_prepared(source_frame, close_now)?;
            if source_ready {
                self.engine_state.push_mark(
                    MarkKind::ExecutionClose,
                    bar.candle.close,
                    bar.id.clone(),
                    self.engine_state.last_target(),
                    close_now,
                )?;
                self.mark_benchmark(bar.candle.close)?;
                bar_marked = true;
                let marked = self.engine_state.account.value_at(bar.candle.close)?;
                let position = self.engine_state.position_view(
                    marked,
                    bar,
                    self.pending.as_ref(),
                    &self.plan,
                    close_now,
                )?;
                let evaluation = self.evaluator.observe_with_provider_coverage(
                    bar,
                    position,
                    &source_frame.provider_coverage,
                )?;
                let seen = u32::try_from(self.evaluator.completed_bars_seen()).unwrap_or(u32::MAX);
                self.warmup_completed_bars = seen.min(self.warmup_required_bars);
                if let Some(mut evaluation) = evaluation {
                    self.engine_state
                        .hold_entry_during_cooldown(&mut evaluation, position.actual_weight);
                    let expiry = self.evaluator.signal_expiry(
                        close_now,
                        self.plan.spec.decision_interval,
                        self.plan.spec.range.end(),
                    )?;
                    let signal_index = self.engine_state.push_signal(
                        bar,
                        &evaluation,
                        position.actual_weight,
                        expiry,
                    )?;
                    if self.plan.spec.protection.is_some() {
                        self.engine_state.remember_strategy_decision(signal_index);
                    }
                    let target = evaluation.constrained_target_weight;
                    if self.pending.is_none() && target != position.actual_weight {
                        let tradable = self.plan.spec.rules_at(close_now)?.tradable_at(close_now);
                        let effective_at = add_millis(close_now, self.plan.spec.latency_ms)?;
                        let order_signal_expiry = self.evaluator.order_signal_expiry(
                            close_now,
                            effective_at,
                            self.plan.spec.decision_interval,
                            self.plan.spec.execution_resolution,
                            self.plan.spec.range.end(),
                        )?;
                        let order_expiry = self.compute_order_expiry(
                            target > position.actual_weight,
                            close_now,
                            effective_at,
                            order_signal_expiry,
                        )?;
                        if tradable {
                            let position_value = checked::mul(
                                self.engine_state.account.qty(),
                                bar.candle.close.get(),
                                "reference position",
                            )?;
                            let reference_equity = checked::add(
                                self.engine_state.account.cash_free()?,
                                position_value,
                                "reference equity",
                            )?;
                            let target_value =
                                checked::mul(reference_equity, target.get(), "target value")?;
                            let requested_notional =
                                checked::sub(target_value, position_value, "target gap")?.abs();
                            self.pending = self.engine_state.create_pending(
                                signal_index,
                                target,
                                bar,
                                bar,
                                requested_notional,
                                effective_at,
                                order_expiry,
                                &self.plan,
                            )?;
                        } else {
                            self.engine_state.push_rejected_order(
                                signal_index,
                                close_now,
                                effective_at,
                                order_expiry,
                                ReasonCode::RuleBlocked,
                                &self.plan,
                            )?;
                            self.engine_state
                                .set_signal_outcome(signal_index, SignalOutcome::RuleBlocked);
                        }
                    }
                    self.engine_state.record_decision_target(target);
                    self.engine_state.process_pending_at_orderbook(
                        &mut self.pending,
                        bar,
                        book,
                        &policy,
                        &self.plan,
                    )?;
                    self.init_or_mark_benchmark(bar, bar, participation_cap)?;
                }
                true
            } else {
                false
            }
        } else {
            false
        };

        self.last_finalized_candle_at = Some(bar.candle.close_time_utc);
        self.last_finalized_candle_digest = Some(bar_digest.clone());
        self.last_source_event_at = Some(now_utc);
        self.last_heartbeat_at = Some(now_utc);
        self.prior_passive_liquidity_bar = self.prior_execution_bar.take();
        self.prior_execution_bar = Some(bar.clone());
        self.prior_bar_evaluated = bar_evaluated;
        self.prior_bar_marked = bar_marked;

        let mut event = self.drain_candle_event(bar, bar_digest, now_utc);
        if event.signals.is_empty() {
            let status = if next_seen < u64::from(self.warmup_required_bars) {
                backcraft_contracts::DecisionPreparationStatus::PolicyWarmup
            } else {
                backcraft_contracts::DecisionPreparationStatus::AwaitingExecutionBar
            };
            event.preparation = Some(self.decision_preparation(bar, status));
        }
        self.refresh_freshness(now_utc);
        Ok(PaperStepOutcome {
            preparation: None,
            events: vec![event],
            did_advance: true,
            recovery_required: None,
            recovery_cause: None,
        })
    }

    /// Cancel any pending virtual order on `PAUSE` or `STOP`, releasing reserved cash,
    /// and return the cancelled order records.
    ///
    /// # Errors
    /// Propagates accounting or order-transition errors.
    pub fn cancel_pending_for_lifecycle(
        &mut self,
        at: UtcTimestamp,
    ) -> Result<Vec<OrderRecord>, LabError> {
        if let Some(pending) = self.pending.take() {
            self.engine_state
                .cancel_pending(&pending, at, ReasonCode::Cancelled)?;
        }
        Ok(self.engine_state.take_lifecycle_cancellations())
    }

    /// Update the market freshness status relative to `now_utc`.
    pub fn refresh_freshness(&mut self, now_utc: UtcTimestamp) {
        if self.recovery_reason.is_some() {
            self.freshness = PaperFreshness::Offline;
            return;
        }
        let Some(last_close) = self.last_finalized_candle_at else {
            self.freshness = PaperFreshness::Offline;
            return;
        };
        let age = now_utc.0 - last_close.0;
        let interval = self.plan.spec.decision_interval.duration();
        if age <= interval + interval / 2 {
            self.freshness = PaperFreshness::Live;
        } else if age <= interval * 2 {
            self.freshness = PaperFreshness::Delayed;
        } else if age <= interval * 4 {
            self.freshness = PaperFreshness::Stale;
        } else {
            self.freshness = PaperFreshness::Offline;
        }
    }

    /// Project the checkpoint into the wire [`PaperMarketSnapshot`].
    ///
    /// # Errors
    /// Propagates accounting state or decimal arithmetic errors.
    pub fn to_market_snapshot(&self) -> Result<PaperMarketSnapshot, LabError> {
        let account = self.engine_state.account.state()?;
        let (mark_price, equity, unrealized_pnl, drawdown_amount, drawdown_fraction, last_mark_at) =
            if let Some(mark) = &self.latest_mark {
                // Current drawdown from the peak at this mark, not the maximum drawdown.
                let dd_amount = QuoteAmount::new(checked::sub(
                    mark.peak_equity.get(),
                    mark.equity.get(),
                    "paper market drawdown amount",
                )?)?;
                (
                    Some(mark.mark_price),
                    Some(mark.equity),
                    Some(mark.gross_unrealized),
                    Some(dd_amount),
                    Some(mark.drawdown),
                    Some(mark.context.accounting_event_time),
                )
            } else {
                (None, None, None, None, None, None)
            };
        Ok(PaperMarketSnapshot {
            market: self.market.clone(),
            model_id: self.model_id.clone(),
            initial_cash: self.initial_cash,
            cash_total: account.cash_total,
            cash_free: account.cash_free,
            cash_reserved: account.cash_reserved,
            quantity: account.qty,
            mark_price,
            equity,
            realized_pnl: account.gross_realized,
            unrealized_pnl,
            total_fees: account.cumulative_fees,
            drawdown_amount,
            drawdown_fraction,
            signal_count: self.signal_count,
            fill_count: self.fill_count,
            event_count: self.market_event_count,
            last_source_event_at: self.last_source_event_at,
            last_finalized_candle_at: self.last_finalized_candle_at,
            last_account_mark_at: last_mark_at,
            last_heartbeat_at: self.last_heartbeat_at,
            freshness: self.freshness,
            benchmark: self.benchmark.clone(),
            benchmark_null_reason: self.benchmark_null_reason,
            verification: default_paper_verification(),
            costs: self.costs.clone(),
            market_rules: self.market_rules.clone(),
        })
    }

    fn compute_order_expiry(
        &self,
        is_buy: bool,
        decision_close: UtcTimestamp,
        effective_at: UtcTimestamp,
        signal_expiry: UtcTimestamp,
    ) -> Result<UtcTimestamp, LabError> {
        if !is_buy || !matches!(self.plan.spec.execution, ExecutionPolicy::PassiveBuy { .. }) {
            return Ok(signal_expiry);
        }
        let first_open = backcraft_engine::policy_engine::first_eligible_execution_open(
            decision_close,
            effective_at,
            self.plan.spec.execution_resolution,
        )?;
        let duration = self.plan.spec.execution_resolution.duration();
        let next_close = first_open
            .0
            .checked_add_signed(duration)
            .map(UtcTimestamp)
            .ok_or_else(|| LabError::InvalidConfig("passive expiry overflow".into()))?;
        Ok(next_close.min(signal_expiry))
    }

    fn init_or_mark_benchmark(
        &mut self,
        execution_bar: &CandleObservation,
        liquidity_source: &CandleObservation,
        participation_cap: Weight,
    ) -> Result<(), LabError> {
        if self.benchmark_base_observation_id.is_none() {
            self.benchmark_base_observation_id = Some(execution_bar.id.clone());
            let now = execution_bar.candle.open_time_utc;
            let rules = self.plan.spec.rules_at(now)?;
            let req = plan_market_request(
                &self.benchmark_account,
                Weight::new(Decimal::ONE)?,
                liquidity_source.candle.close,
                &self.costs,
                rules,
            )?;
            if let Some(planned_req) = req.fill {
                self.benchmark_account.reserve(planned_req.reserved_cash)?;
                let arrival = plan_market_arrival(
                    &self.benchmark_account,
                    &planned_req,
                    execution_bar.candle.open,
                    &self.costs,
                    rules,
                    liquidity_source.candle.volume,
                    participation_cap,
                )?;
                self.benchmark_account.release(planned_req.reserved_cash)?;
                if let Some(fill) = arrival.fill {
                    self.benchmark_account.reserve(fill.reserved_cash)?;
                    self.benchmark_account.apply_fill(
                        Side::Buy,
                        fill.price,
                        fill.qty,
                        fill.fee,
                        fill.reserved_cash,
                    )?;
                }
            }
            self.mark_benchmark(execution_bar.candle.open)?;
        } else if let Some(last_mark) = self.engine_state.marks().last() {
            self.mark_benchmark(last_mark.mark_price)?;
        }
        Ok(())
    }

    fn mark_benchmark(&mut self, mark_price: PriceKrw) -> Result<(), LabError> {
        let Some(base_id) = &self.benchmark_base_observation_id else {
            self.benchmark = None;
            self.benchmark_null_reason = Some(PaperNullReason::InsufficientHistory);
            return Ok(());
        };
        let marked = self.benchmark_account.mark(mark_price)?;
        let pnl = checked::sub(
            marked.equity,
            self.initial_cash.get(),
            "paper benchmark pnl",
        )?;
        let return_fraction = checked::div(
            pnl,
            self.initial_cash.get(),
            "paper benchmark return fraction",
        )?;
        self.benchmark = Some(PaperBenchmarkSnapshot {
            kind: PaperBenchmarkKind::BuyAndHold,
            initial_cash: self.initial_cash,
            equity: QuoteAmount::new(marked.equity)?,
            pnl: SignedAmount::new(pnl)?,
            return_fraction: SignedAmount::new(return_fraction)?,
            base_observation_id: base_id.clone(),
        });
        self.benchmark_null_reason = None;
        Ok(())
    }

    fn decision_preparation(
        &self,
        bar: &CandleObservation,
        status: backcraft_contracts::DecisionPreparationStatus,
    ) -> backcraft_contracts::DecisionPreparation {
        backcraft_contracts::DecisionPreparation {
            status,
            market: self.market.clone(),
            interval: bar.candle.interval,
            observation_id: bar.id.clone(),
            decision_time: bar.candle.close_time_utc,
            completed_bars_seen: self.evaluator.completed_bars_seen(),
            required_bars: u64::from(self.warmup_required_bars),
        }
    }

    fn drain_candle_event(
        &mut self,
        bar: &CandleObservation,
        content_digest: ContentHash,
        source_event_at: UtcTimestamp,
    ) -> PendingPaperEvent {
        let backcraft_engine::engine::EngineRecords {
            signals,
            orders,
            order_events,
            fills,
            marks: account_marks,
            episodes,
            ..
        } = self.engine_state.drain_records();

        self.signal_count = self
            .signal_count
            .saturating_add(u64::try_from(signals.len()).unwrap_or(0));
        self.fill_count = self
            .fill_count
            .saturating_add(u64::try_from(fills.len()).unwrap_or(0));
        self.market_event_count = self.market_event_count.saturating_add(1);
        for mark in &account_marks {
            if mark.kind == MarkKind::Initial && self.initial_mark.is_none() {
                self.initial_mark = Some(mark.clone());
            }
            self.latest_mark = Some(mark.clone());
        }

        PendingPaperEvent {
            preparation: None,
            kind: PaperEventKind::CandleProcessed,
            market: Some(self.market.clone()),
            candle: Some(PaperCandleReference {
                observation_id: bar.id.clone(),
                interval: bar.candle.interval,
                open_time: bar.candle.open_time_utc,
                close_time: bar.candle.close_time_utc,
                content_digest,
            }),
            source_event_at: Some(source_event_at),
            finalized_at: Some(bar.candle.close_time_utc),
            signals,
            orders,
            order_events,
            fills,
            account_marks,
            episodes,
        }
    }

    fn fail_checkpoint(
        &mut self,
        bar: &CandleObservation,
        content_digest: &ContentHash,
        source_event_at: UtcTimestamp,
        recovery_cause: Option<PaperRecoveryCause>,
        reason: String,
    ) -> PaperStepOutcome {
        self.freshness = PaperFreshness::Offline;
        self.recovery_reason = Some(reason.clone());
        self.market_event_count = self.market_event_count.saturating_add(1);
        PaperStepOutcome {
            preparation: None,
            events: vec![PendingPaperEvent {
                preparation: None,
                kind: PaperEventKind::RecoveryRequired,
                market: Some(self.market.clone()),
                candle: Some(PaperCandleReference {
                    observation_id: bar.id.clone(),
                    interval: bar.candle.interval,
                    open_time: bar.candle.open_time_utc,
                    close_time: bar.candle.close_time_utc,
                    content_digest: content_digest.clone(),
                }),
                source_event_at: Some(source_event_at),
                finalized_at: Some(bar.candle.close_time_utc),
                signals: Vec::new(),
                orders: Vec::new(),
                order_events: Vec::new(),
                fills: Vec::new(),
                account_marks: Vec::new(),
                episodes: Vec::new(),
            }],
            did_advance: true,
            recovery_required: Some(reason),
            recovery_cause,
        }
    }
}

/// Materialize a numbered [`PaperSessionEvent`] from a [`PendingPaperEvent`].
#[must_use]
pub fn materialize_candle_event(sequence: u64, pending: PendingPaperEvent) -> PaperSessionEvent {
    PaperSessionEvent {
        preparation: pending.preparation,
        sequence,
        kind: pending.kind,
        market: pending.market,
        candle: pending.candle,
        source_event_at: pending.source_event_at,
        finalized_at: pending.finalized_at,
        control: None,
        provider_recovery: None,
        signals: pending.signals,
        orders: pending.orders,
        order_events: pending.order_events,
        fills: pending.fills,
        account_marks: pending.account_marks,
        episodes: pending.episodes,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_single_market_plan(
    session_id: &PaperSessionId,
    market: &MarketId,
    model_id: &ModelId,
    policy_revision: &FrozenPolicyRevision,
    decision_interval: CandleInterval,
    execution_resolution: CandleInterval,
    latency_ms: u64,
    execution: ExecutionPolicy,
    initial_cash: QuoteAmount,
    costs: CostPolicy,
    market_rules: &PaperMarketRuleScenario,
    started_at: UtcTimestamp,
) -> Result<ResolvedPlan, LabError> {
    let aligned_start_secs = (started_at.0.timestamp() - 365 * 86_400)
        .div_euclid(decision_interval.duration().num_seconds())
        * decision_interval.duration().num_seconds();
    let aligned_start = UtcTimestamp(
        Utc.timestamp_opt(aligned_start_secs, 0)
            .single()
            .ok_or_else(|| LabError::InvalidConfig("invalid paper start timestamp".into()))?,
    );
    let far_end = UtcTimestamp(
        Utc.with_ymd_and_hms(2100, 1, 1, 0, 0, 0)
            .single()
            .ok_or_else(|| LabError::Internal("invalid paper horizon timestamp".into()))?,
    );
    let range = UtcRange::new(aligned_start, far_end)?;
    let PaperMarketRuleScenario::SimulatedScenario {
        min_notional,
        quantity_step,
        ticks,
        assumption_label,
    } = market_rules.clone();
    let rules_snapshot = MarketRuleSnapshot {
        id: RuleSnapshotId::new("rule-paper-simulated-scenario")?,
        provenance: RuleProvenance::ExplicitScenario,
        valid_range: range,
        observed_at: started_at,
        source_refs: vec!["paper_session_write:simulated_scenario".into()],
        assumption_label,
        min_notional,
        quantity_step,
        ticks,
        fee_schedule: None,
        trading_state: Some(MarketTradingState::Active),
        maintenance_windows: Vec::new(),
    };
    let spec = ExperimentSpec {
        schema_version: "3.0".into(),
        dataset_ids: vec![DatasetId::new("dataset-paper-live")?],
        markets: vec![market.clone()],
        range,
        policy_selections: vec![policy_revision.reference.clone()],
        causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
        capital_mode: Some(CapitalMode::IndependentModels),
        decision_interval,
        execution_resolution,
        latency_ms,
        initial_cash,
        costs,
        execution,
        protection: None,
        market_rules: rules_snapshot,
        market_rules_history: Vec::new(),
        terminal_policy: TerminalPolicy::MarkToMarket,
        report_clock: ReportClock {
            timezone: "UTC".into(),
            min_annualization_days: 30,
            risk_free_annual: 0.0,
        },
        seed: 0,
    };
    spec.validate()?;
    let config_digest = semantic_digest("paper_plan_config_v1", &spec)?;
    let input_digest = semantic_digest(
        "paper_plan_input_v1",
        &(session_id.as_str(), market.code(), &config_digest),
    )?;
    let plan_id = PlanId::new(format!(
        "plan-{}-{}",
        session_id.as_str(),
        market.code().to_ascii_lowercase()
    ))?;
    let admission = ModelAdmission {
        model_id: model_id.clone(),
        market: market.clone(),
        strategy: policy_revision.family,
        policy_ref: Some(policy_revision.reference.clone()),
        status: AdmissionStatus::Eligible,
        reasons: Vec::new(),
    };
    Ok(ResolvedPlan {
        id: plan_id,
        spec,
        config_digest,
        input_digest,
        dataset_digests: Vec::new(),
        admissions: vec![admission],
        policy_revisions: vec![policy_revision.clone()],
        warnings: Vec::new(),
        estimated_events: 0,
    })
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tests;
