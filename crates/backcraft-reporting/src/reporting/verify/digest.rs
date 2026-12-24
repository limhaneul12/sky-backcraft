//! Semantic and input digest identity projections of a run bundle.

use crate::contracts::{
    AccountMark, AccountState, AssetQuantity, BasisPoints, ContentHash, CostProvenance, EpisodeId,
    EpisodeRecord, EpisodeStatus, EventContext, FillId, FillRecord, FillTiming, IndicatorSnapshot,
    LabError, MarkKind, MarketId, ModelId, ModelLedger, ModelStatus, ObservationId, OrderId,
    OrderRecord, OrderStatus, PolicyConditionTrace, PolicyRevisionRef, PolicyTrace, PositionState,
    PriceKrw, QuoteAmount, ReasonCode, RuleSnapshotId, RunBundle, RunId, Side, SignalId,
    SignalOutcome, SignalRecord, SignedAmount, SimulatedOrderType, StrategyBinding, StrategyKind,
    UtcTimestamp, Weight,
};
use serde::{Serialize, Serializer, ser::SerializeSeq};

#[derive(Serialize)]
struct SemanticManifest<'a> {
    schema_version: &'a str,
    code_revision: &'a Option<String>,
    source_digest: &'a ContentHash,
    lockfile_digest: &'a ContentHash,
    toolchain: &'a str,
    engine_version: &'a str,
    indicator_version: &'a str,
    rounding_version: &'a str,
    mode: &'a str,
    historical_availability_model: &'a str,
    execution_origin: &'a str,
    fill_observed: bool,
    origin: crate::contracts::MarketDataOrigin,
    numeric_tolerance: &'a str,
    metric_tolerance: f64,
    start_policy: &'a str,
    account_mode: &'a str,
    assumptions: &'a [String],
}

#[derive(Serialize)]
struct SemanticProjection<'a, Models: Serialize> {
    manifest: SemanticManifest<'a>,
    plan: &'a crate::contracts::ResolvedPlan,
    datasets: &'a [crate::contracts::DatasetSnapshot],
    models: Models,
}

#[derive(Serialize)]
struct SemanticEventContext<'a> {
    run_id: &'a RunId,
    model_id: &'a ModelId,
    market: &'a MarketId,
    event_seq: u64,
    accounting_event_time: UtcTimestamp,
}

impl<'a> SemanticEventContext<'a> {
    fn new(context: &'a EventContext, run_id: &'a RunId) -> Self {
        let EventContext {
            run_id: _,
            model_id,
            market,
            event_seq,
            accounting_event_time,
        } = context;
        Self {
            run_id,
            model_id,
            market,
            event_seq: *event_seq,
            accounting_event_time: *accounting_event_time,
        }
    }
}

#[derive(Serialize)]
struct SemanticSignal<'a> {
    context: SemanticEventContext<'a>,
    signal_id: &'a SignalId,
    strategy: StrategyKind,
    strategy_version: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy_ref: Option<&'a PolicyRevisionRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    policy_trace: Option<&'a PolicyTrace>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_trace: Option<&'a Vec<PolicyConditionTrace>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actual_weight_at_decision: Option<&'a Weight>,
    source_bar_ids: &'a [ObservationId],
    signal_time: UtcTimestamp,
    decision_available_at: UtcTimestamp,
    valid_until: UtcTimestamp,
    state_before: PositionState,
    state_after: PositionState,
    raw_target_weight: Weight,
    constrained_target_weight: Weight,
    intended_side: Option<Side>,
    reasons: &'a [ReasonCode],
    indicators: &'a IndicatorSnapshot,
    outcome: SignalOutcome,
}

impl<'a> SemanticSignal<'a> {
    fn new(signal: &'a SignalRecord, run_id: &'a RunId) -> Self {
        let SignalRecord {
            context,
            signal_id,
            strategy,
            strategy_version,
            policy_ref,
            policy_trace,
            decision_trace,
            actual_weight_at_decision,
            source_bar_ids,
            signal_time,
            decision_available_at,
            valid_until,
            state_before,
            state_after,
            raw_target_weight,
            constrained_target_weight,
            intended_side,
            reasons,
            indicators,
            outcome,
        } = signal;
        Self {
            context: SemanticEventContext::new(context, run_id),
            signal_id,
            strategy: *strategy,
            strategy_version,
            policy_ref: policy_ref.as_ref(),
            policy_trace: policy_trace.as_ref(),
            decision_trace: decision_trace.as_ref(),
            actual_weight_at_decision: actual_weight_at_decision.as_ref(),
            source_bar_ids,
            signal_time: *signal_time,
            decision_available_at: *decision_available_at,
            valid_until: *valid_until,
            state_before: *state_before,
            state_after: *state_after,
            raw_target_weight: *raw_target_weight,
            constrained_target_weight: *constrained_target_weight,
            intended_side: *intended_side,
            reasons,
            indicators,
            outcome: *outcome,
        }
    }
}

#[derive(Serialize)]
struct SemanticOrder<'a> {
    context: SemanticEventContext<'a>,
    order_id: &'a OrderId,
    parent_signal_id: &'a SignalId,
    episode_id: &'a Option<EpisodeId>,
    side: Side,
    order_type: SimulatedOrderType,
    requested_price: Option<PriceKrw>,
    requested_qty: AssetQuantity,
    created_at: UtcTimestamp,
    effective_at: UtcTimestamp,
    expires_at: UtcTimestamp,
    rule_snapshot_id: &'a RuleSnapshotId,
    policy_version: &'a str,
    reserved_cash: QuoteAmount,
    cumulative_filled_qty: AssetQuantity,
    status: OrderStatus,
    reason: ReasonCode,
    order_origin: &'a str,
}

impl<'a> SemanticOrder<'a> {
    fn new(order: &'a OrderRecord, run_id: &'a RunId) -> Self {
        let OrderRecord {
            context,
            order_id,
            parent_signal_id,
            episode_id,
            side,
            order_type,
            requested_price,
            requested_qty,
            created_at,
            effective_at,
            expires_at,
            rule_snapshot_id,
            policy_version,
            reserved_cash,
            cumulative_filled_qty,
            status,
            reason,
            order_origin,
        } = order;
        Self {
            context: SemanticEventContext::new(context, run_id),
            order_id,
            parent_signal_id,
            episode_id,
            side: *side,
            order_type: *order_type,
            requested_price: *requested_price,
            requested_qty: *requested_qty,
            created_at: *created_at,
            effective_at: *effective_at,
            expires_at: *expires_at,
            rule_snapshot_id,
            policy_version,
            reserved_cash: *reserved_cash,
            cumulative_filled_qty: *cumulative_filled_qty,
            status: *status,
            reason: *reason,
            order_origin,
        }
    }
}

#[derive(Serialize)]
struct SemanticFill<'a> {
    context: SemanticEventContext<'a>,
    fill_id: &'a FillId,
    order_id: &'a OrderId,
    episode_id: &'a EpisodeId,
    side: Side,
    price: PriceKrw,
    qty: AssetQuantity,
    notional: QuoteAmount,
    fee: QuoteAmount,
    fee_bps: BasisPoints,
    fee_currency: &'a str,
    timing: &'a FillTiming,
    source_bar_id: &'a ObservationId,
    liquidity_source_bar_id: &'a ObservationId,
    liquidity_source_close_time: UtcTimestamp,
    decision_reference: PriceKrw,
    bar_open_proxy: PriceKrw,
    arrival_mid: Option<PriceKrw>,
    arrival_mid_null_reason: &'a str,
    adverse_slippage_bps: SignedAmount,
    price_cost_attribution: SignedAmount,
    liquidity_role_assumption: &'a str,
    execution_origin: &'a str,
    fill_observed: bool,
    model_version: &'a str,
    artificial_terminal_exit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_provenance: Option<&'a CostProvenance>,
    accounting_mark_seq: u64,
}

impl<'a> SemanticFill<'a> {
    fn new(fill: &'a FillRecord, run_id: &'a RunId) -> Self {
        let FillRecord {
            context,
            fill_id,
            order_id,
            episode_id,
            side,
            price,
            qty,
            notional,
            fee,
            fee_bps,
            fee_currency,
            timing,
            source_bar_id,
            liquidity_source_bar_id,
            liquidity_source_close_time,
            decision_reference,
            bar_open_proxy,
            arrival_mid,
            arrival_mid_null_reason,
            adverse_slippage_bps,
            price_cost_attribution,
            liquidity_role_assumption,
            execution_origin,
            fill_observed,
            model_version,
            artificial_terminal_exit,
            cost_provenance,
            accounting_mark_seq,
        } = fill;
        Self {
            context: SemanticEventContext::new(context, run_id),
            fill_id,
            order_id,
            episode_id,
            side: *side,
            price: *price,
            qty: *qty,
            notional: *notional,
            fee: *fee,
            fee_bps: *fee_bps,
            fee_currency,
            timing,
            source_bar_id,
            liquidity_source_bar_id,
            liquidity_source_close_time: *liquidity_source_close_time,
            decision_reference: *decision_reference,
            bar_open_proxy: *bar_open_proxy,
            arrival_mid: *arrival_mid,
            arrival_mid_null_reason,
            adverse_slippage_bps: *adverse_slippage_bps,
            price_cost_attribution: *price_cost_attribution,
            liquidity_role_assumption,
            execution_origin,
            fill_observed: *fill_observed,
            model_version,
            artificial_terminal_exit: *artificial_terminal_exit,
            cost_provenance: cost_provenance.as_ref(),
            accounting_mark_seq: *accounting_mark_seq,
        }
    }
}

#[derive(Serialize)]
struct SemanticAccountMark<'a> {
    context: SemanticEventContext<'a>,
    kind: MarkKind,
    state: &'a AccountState,
    mark_price: PriceKrw,
    source_bar_id: &'a ObservationId,
    position_value: QuoteAmount,
    gross_unrealized: SignedAmount,
    equity: QuoteAmount,
    target_weight: Weight,
    actual_weight: Weight,
    peak_equity: QuoteAmount,
    drawdown: Weight,
}

impl<'a> SemanticAccountMark<'a> {
    fn new(mark: &'a AccountMark, run_id: &'a RunId) -> Self {
        let AccountMark {
            context,
            kind,
            state,
            mark_price,
            source_bar_id,
            position_value,
            gross_unrealized,
            equity,
            target_weight,
            actual_weight,
            peak_equity,
            drawdown,
        } = mark;
        Self {
            context: SemanticEventContext::new(context, run_id),
            kind: *kind,
            state,
            mark_price: *mark_price,
            source_bar_id,
            position_value: *position_value,
            gross_unrealized: *gross_unrealized,
            equity: *equity,
            target_weight: *target_weight,
            actual_weight: *actual_weight,
            peak_equity: *peak_equity,
            drawdown: *drawdown,
        }
    }
}

#[derive(Serialize)]
struct SemanticEpisode<'a> {
    episode_id: &'a EpisodeId,
    run_id: &'a RunId,
    model_id: &'a ModelId,
    market: &'a MarketId,
    status: EpisodeStatus,
    opened_at: UtcTimestamp,
    closed_at: Option<UtcTimestamp>,
    fill_ids: &'a [FillId],
    order_ids: &'a [OrderId],
    buy_vwap: PriceKrw,
    sell_vwap: Option<PriceKrw>,
    max_qty: AssetQuantity,
    time_weighted_avg_qty: AssetQuantity,
    holding_seconds: u64,
    realized_price_pnl: SignedAmount,
    fees: QuoteAmount,
    net_realized: SignedAmount,
    residual_basis: QuoteAmount,
    residual_qty: AssetQuantity,
    marked_unrealized: SignedAmount,
    exit_reason: Option<ReasonCode>,
    start_equity: QuoteAmount,
    mae_amount: SignedAmount,
    mfe_amount: SignedAmount,
    mae_pct_of_start_equity: SignedAmount,
    mfe_pct_of_start_equity: SignedAmount,
    time_to_mae_seconds: u64,
    time_to_mfe_seconds: u64,
    sampling_definition: &'a str,
    exit_peak_giveback: QuoteAmount,
}

impl<'a> SemanticEpisode<'a> {
    fn new(episode: &'a EpisodeRecord, run_id: &'a RunId) -> Self {
        let EpisodeRecord {
            episode_id,
            run_id: _,
            model_id,
            market,
            status,
            opened_at,
            closed_at,
            fill_ids,
            order_ids,
            buy_vwap,
            sell_vwap,
            max_qty,
            time_weighted_avg_qty,
            holding_seconds,
            realized_price_pnl,
            fees,
            net_realized,
            residual_basis,
            residual_qty,
            marked_unrealized,
            exit_reason,
            start_equity,
            mae_amount,
            mfe_amount,
            mae_pct_of_start_equity,
            mfe_pct_of_start_equity,
            time_to_mae_seconds,
            time_to_mfe_seconds,
            sampling_definition,
            exit_peak_giveback,
        } = episode;
        Self {
            episode_id,
            run_id,
            model_id,
            market,
            status: *status,
            opened_at: *opened_at,
            closed_at: *closed_at,
            fill_ids,
            order_ids,
            buy_vwap: *buy_vwap,
            sell_vwap: *sell_vwap,
            max_qty: *max_qty,
            time_weighted_avg_qty: *time_weighted_avg_qty,
            holding_seconds: *holding_seconds,
            realized_price_pnl: *realized_price_pnl,
            fees: *fees,
            net_realized: *net_realized,
            residual_basis: *residual_basis,
            residual_qty: *residual_qty,
            marked_unrealized: *marked_unrealized,
            exit_reason: *exit_reason,
            start_equity: *start_equity,
            mae_amount: *mae_amount,
            mfe_amount: *mfe_amount,
            mae_pct_of_start_equity: *mae_pct_of_start_equity,
            mfe_pct_of_start_equity: *mfe_pct_of_start_equity,
            time_to_mae_seconds: *time_to_mae_seconds,
            time_to_mfe_seconds: *time_to_mfe_seconds,
            sampling_definition,
            exit_peak_giveback: *exit_peak_giveback,
        }
    }
}

struct SemanticSeq<'a, T, F> {
    items: &'a [T],
    run_id: &'a RunId,
    project: F,
}

impl<'a, T, V, F> Serialize for SemanticSeq<'a, T, F>
where
    V: Serialize,
    F: Fn(&'a T, &'a RunId) -> V,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.items.len()))?;
        for item in self.items {
            seq.serialize_element(&(self.project)(item, self.run_id))?;
        }
        seq.end()
    }
}

#[derive(Serialize)]
struct SemanticModelLedger<'a> {
    model_id: &'a ModelId,
    market: &'a MarketId,
    strategy: &'a StrategyBinding,
    status: ModelStatus,
    status_reason: &'a Option<String>,
    signals: SemanticSeq<'a, SignalRecord, fn(&'a SignalRecord, &'a RunId) -> SemanticSignal<'a>>,
    orders: SemanticSeq<'a, OrderRecord, fn(&'a OrderRecord, &'a RunId) -> SemanticOrder<'a>>,
    order_events: SemanticSeq<'a, OrderRecord, fn(&'a OrderRecord, &'a RunId) -> SemanticOrder<'a>>,
    fills: SemanticSeq<'a, FillRecord, fn(&'a FillRecord, &'a RunId) -> SemanticFill<'a>>,
    episodes:
        SemanticSeq<'a, EpisodeRecord, fn(&'a EpisodeRecord, &'a RunId) -> SemanticEpisode<'a>>,
    account_marks:
        SemanticSeq<'a, AccountMark, fn(&'a AccountMark, &'a RunId) -> SemanticAccountMark<'a>>,
    last_event_seq: u64,
}

impl<'a> SemanticModelLedger<'a> {
    fn new(model: &'a ModelLedger, run_id: &'a RunId) -> Self {
        let ModelLedger {
            model_id,
            market,
            strategy,
            status,
            status_reason,
            signals,
            orders,
            order_events,
            fills,
            episodes,
            account_marks,
            last_event_seq,
        } = model;
        Self {
            model_id,
            market,
            strategy,
            status: *status,
            status_reason,
            signals: SemanticSeq {
                items: signals,
                run_id,
                project: SemanticSignal::new,
            },
            orders: SemanticSeq {
                items: orders,
                run_id,
                project: SemanticOrder::new,
            },
            order_events: SemanticSeq {
                items: order_events,
                run_id,
                project: SemanticOrder::new,
            },
            fills: SemanticSeq {
                items: fills,
                run_id,
                project: SemanticFill::new,
            },
            episodes: SemanticSeq {
                items: episodes,
                run_id,
                project: SemanticEpisode::new,
            },
            account_marks: SemanticSeq {
                items: account_marks,
                run_id,
                project: SemanticAccountMark::new,
            },
            last_event_seq: *last_event_seq,
        }
    }
}

struct SemanticModels<'a> {
    models: &'a [ModelLedger],
    run_id: &'a RunId,
}

impl Serialize for SemanticModels<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.models.len()))?;
        for model in self.models {
            sequence.serialize_element(&SemanticModelLedger::new(model, self.run_id))?;
        }
        sequence.end()
    }
}

#[derive(Serialize)]
struct InputProjection<'a> {
    config_digest: &'a ContentHash,
    dataset_digests: &'a [(crate::contracts::DatasetId, ContentHash)],
}

/// Calculate the frozen input identity from the config and immutable input digests.
///
/// # Errors
/// Returns a contract error only if deterministic serialization fails.
pub fn input_digest(bundle: &RunBundle) -> Result<ContentHash, LabError> {
    ContentHash::of_value(&InputProjection {
        config_digest: &bundle.plan.config_digest,
        dataset_digests: &bundle.plan.dataset_digests,
    })
}

/// Calculate the semantic result digest while explicitly excluding occurrence
/// metadata: run/job/attempt identity, run creation time, and embedded run IDs.
/// All input provenance times, decision/fill/accounting times, configuration,
/// rule/version fields, and economic facts remain in the projection.
///
/// # Errors
/// Returns a contract error only if deterministic serialization fails.
pub fn semantic_digest(bundle: &RunBundle) -> Result<ContentHash, LabError> {
    let semantic_run_id = RunId::from_seed("reporting-semantic-run");
    ContentHash::of_value(&semantic_projection(
        bundle,
        SemanticModels {
            models: &bundle.models,
            run_id: &semantic_run_id,
        },
    ))
}

fn semantic_projection<Models: Serialize>(
    bundle: &RunBundle,
    models: Models,
) -> SemanticProjection<'_, Models> {
    SemanticProjection {
        manifest: SemanticManifest {
            schema_version: &bundle.manifest.schema_version,
            code_revision: &bundle.manifest.code_revision,
            source_digest: &bundle.manifest.source_digest,
            lockfile_digest: &bundle.manifest.lockfile_digest,
            toolchain: &bundle.manifest.toolchain,
            engine_version: &bundle.manifest.engine_version,
            indicator_version: &bundle.manifest.indicator_version,
            rounding_version: &bundle.manifest.rounding_version,
            mode: &bundle.manifest.mode,
            historical_availability_model: &bundle.manifest.historical_availability_model,
            execution_origin: &bundle.manifest.execution_origin,
            fill_observed: bundle.manifest.fill_observed,
            origin: bundle.manifest.origin,
            numeric_tolerance: &bundle.manifest.numeric_tolerance,
            metric_tolerance: bundle.manifest.metric_tolerance,
            start_policy: &bundle.manifest.start_policy,
            account_mode: &bundle.manifest.account_mode,
            assumptions: &bundle.manifest.assumptions,
        },
        plan: &bundle.plan,
        datasets: &bundle.datasets,
        models,
    }
}

#[cfg(test)]
fn normalize_model_run_id(model: &mut ModelLedger, run_id: &RunId) {
    for signal in &mut model.signals {
        signal.context.run_id = run_id.clone();
    }
    for order in &mut model.orders {
        order.context.run_id = run_id.clone();
    }
    for order_event in &mut model.order_events {
        order_event.context.run_id = run_id.clone();
    }
    for fill in &mut model.fills {
        fill.context.run_id = run_id.clone();
    }
    for mark in &mut model.account_marks {
        mark.context.run_id = run_id.clone();
    }
    for episode in &mut model.episodes {
        episode.run_id = run_id.clone();
    }
}

#[cfg(test)]
pub(in crate::reporting) fn semantic_digest_from_full_clone(
    bundle: &RunBundle,
) -> Result<ContentHash, LabError> {
    let semantic_run_id = RunId::from_seed("reporting-semantic-run");
    let mut models = bundle.models.clone();
    for model in &mut models {
        normalize_model_run_id(model, &semantic_run_id);
    }
    ContentHash::of_value(&semantic_projection(bundle, models))
}
