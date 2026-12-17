//! Deterministic `0 -> >0 -> 0` strategy trade-episode grouping, causal MFE/MAE, and strategy stats.
//!
//! Shares weighted-average cost basis, fee residual allocation, receipt-order tie detection,
//! opening-inventory verification, and unpriced position-release semantics directly with
//! [`super::accounting`] so episode realized P&L and fees reconcile to the exact `Decimal`.

use super::accounting::{
    self, NO_MARK_AFTER_FILL, OPENING_INVENTORY_COST_UNKNOWN, OPENING_INVENTORY_UNVERIFIED,
    RELEASED_UNPRICED, UNCERTAIN_ORDER, UNRECONCILED_COVERAGE, add, div, mul, remove_pro_rata_cost,
    sub,
};
use super::{PreparedReview, corrupt, count, metric, overflow, saved_evaluation, snapshot_time};
use backcraft_contracts::{
    AUTOMATION_TRADE_EPISODES_SCHEMA_VERSION, AssetQuantity, AutomationDecisionRecord,
    AutomationIntentId, AutomationIntrabarExcursionSequence, AutomationOrderIdentifier,
    AutomationReviewMetric, AutomationReviewOrder, AutomationReviewSnapshot, AutomationSide,
    AutomationStrategyEpisodeSummary, AutomationTradeEpisode, AutomationTradeEpisodeStatus,
    AutomationTradeEpisodesReport, CandleObservation, LabError, PriceKrw, QuoteAmount,
    SignedAmount, UtcTimestamp,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

const MISSING_HOLDING_CANDLE_COVERAGE: &str = "MISSING_HOLDING_CANDLE_COVERAGE";
const INTRABAR_ORDER_AMBIGUOUS: &str = "INTRABAR_ORDER_AMBIGUOUS";
const NO_CLOSED_EPISODES: &str = "NO_CLOSED_EPISODES";
const NO_WINNING_EPISODES: &str = "NO_WINNING_EPISODES";
const NO_LOSING_EPISODES: &str = "NO_LOSING_EPISODES";
const NO_WINNING_OR_LOSING_EPISODES: &str = "NO_WINNING_OR_LOSING_EPISODES";
const ZERO_DEPLOYED_CAPITAL_NO_TRADES: &str = "ZERO_DEPLOYED_CAPITAL_NO_TRADES";
const SAVED_REASON_NOT_AVAILABLE: &str = "SAVED_REASON_NOT_AVAILABLE";
const BPS_SCALE: i64 = 10_000;

const RETURN_DENOMINATOR_BASIS: &str = "PEAK_NET_DEPLOYED_CAPITAL_KRW: max_t max(0, \
    -cumulative_net_quote_cashflow(t)) over session-owned fills and allocated order fees; \
    requires verified zero opening base inventory and excludes unpriced external position releases.";

const CAPITAL_FLOW_ADJUSTMENT_METHOD: &str = "SESSION_ISOLATED_SELF_FUNDED_SLEEVE: isolates \
    strategy-owned fills, proportionally allocated fees, and saved completed-candle marks from \
    external account deposits/withdrawals, manual trades, and sibling sessions; unpriced position \
    releases fail closed for period return and drawdown and are excluded from closed-episode \
    statistics.";

const EPISODES_METHODOLOGY: &str = "Episodes group session-owned inventory from 0 -> >0 -> 0 in \
    canonical execution_order() (stored_trade_time_utc, receipt_sequence, recorded_at_utc), \
    connecting split buys (scale-ins) and split sells (scale-outs) into one episode. Open and \
    externally released episodes are excluded from closed-trade win rate, payoff ratio, and \
    expectancy. Gross realized P&L is sell_funds_krw - buy_funds_krw; actual proportionally \
    allocated fees are subtracted once and only once for net_realized_pnl_krw, matching \
    build_performance realized_pnl_krw to exact Decimal equality. Expected vs executed price \
    differences compare volume-weighted fill prices minus linked order decision_mark_krw. \
    Holding-period MFE/MAE require contiguous completed decision-interval candle coverage and \
    fail closed (INTRABAR_ORDER_AMBIGUOUS) whenever partial boundary or intrabar scale bars could \
    determine or alter the extremum; mfe_bps/mae_bps normalize by total episode buy_funds_krw; \
    same-candle or indeterminate ordering reports UNKNOWN_INTRABAR_RESOLUTION. Strategy period \
    return and completed-candle-close max drawdown use peak net deployed capital without shared \
    account capital attribution.";

#[derive(Clone, Copy)]
struct EpisodeFillStep {
    trade_time: UtcTimestamp,
    side: AutomationSide,
    volume: Decimal,
    funds: Decimal,
    price: PriceKrw,
}

struct ActiveEpisode {
    episode_index: u64,
    opened_at_utc: UtcTimestamp,
    entry_intent_ids: Vec<AutomationIntentId>,
    entry_intent_set: BTreeSet<AutomationIntentId>,
    exit_intent_ids: Vec<AutomationIntentId>,
    exit_intent_set: BTreeSet<AutomationIntentId>,
    entry_reasons: Vec<String>,
    entry_reason_set: BTreeSet<String>,
    exit_reasons: Vec<String>,
    exit_reason_set: BTreeSet<String>,
    order_ids: Vec<AutomationOrderIdentifier>,
    order_id_set: BTreeSet<AutomationOrderIdentifier>,
    trade_uuids: Vec<String>,
    bought_volume: Decimal,
    sold_volume: Decimal,
    released_volume: Decimal,
    buy_funds_krw: Decimal,
    sell_funds_krw: Decimal,
    paid_fees_krw: Decimal,
    partial_realized_net_pnl_krw: Decimal,
    expected_entry_notional_krw: Decimal,
    expected_exit_notional_krw: Decimal,
    externally_released: bool,
    steps: Vec<EpisodeFillStep>,
}

struct RawEpisode {
    episode_index: u64,
    status: AutomationTradeEpisodeStatus,
    opened_at_utc: UtcTimestamp,
    closed_at_utc: Option<UtcTimestamp>,
    entry_intent_ids: Vec<AutomationIntentId>,
    exit_intent_ids: Vec<AutomationIntentId>,
    entry_reasons: Vec<String>,
    exit_reasons: Vec<String>,
    order_ids: Vec<AutomationOrderIdentifier>,
    trade_uuids: Vec<String>,
    bought_volume: Decimal,
    sold_volume: Decimal,
    released_volume: Decimal,
    remaining_volume: Decimal,
    buy_funds_krw: Decimal,
    sell_funds_krw: Decimal,
    paid_fees_krw: Decimal,
    partial_realized_net_pnl_krw: Decimal,
    expected_entry_notional_krw: Decimal,
    expected_exit_notional_krw: Decimal,
    steps: Vec<EpisodeFillStep>,
}

struct EpisodeExcursion {
    mfe_krw: Option<SignedAmount>,
    mfe_bps: Option<SignedAmount>,
    mae_krw: Option<SignedAmount>,
    mae_bps: Option<SignedAmount>,
    sequence: AutomationIntrabarExcursionSequence,
    unavailable_reason: Option<String>,
}

#[derive(Clone, Copy)]
struct GrossState {
    qty: Decimal,
    price_basis: Decimal,
    realized_gross: Decimal,
}

struct InteriorBarExcursion {
    bar_idx: usize,
    fav: Decimal,
    adv: Decimal,
}

struct PartialBarBound {
    bar_idx: usize,
    upper_bound: Decimal,
    lower_bound: Decimal,
}

pub(super) fn build_report(
    prepared: &PreparedReview,
) -> Result<AutomationTradeEpisodesReport, LabError> {
    let accounting = accounting::calculate(&prepared.snapshot)?;
    build_report_with_accounting(prepared, &accounting)
}

pub(super) fn build_summary_for_performance(
    prepared: &PreparedReview,
    accounting: &accounting::Accounting,
) -> Result<AutomationStrategyEpisodeSummary, LabError> {
    Ok(build_report_with_accounting(prepared, accounting)?.summary)
}

fn build_report_with_accounting(
    prepared: &PreparedReview,
    accounting: &accounting::Accounting,
) -> Result<AutomationTradeEpisodesReport, LabError> {
    let s = &prepared.snapshot;
    let mut warnings = Vec::new();
    let (inferred, ambiguous) = accounting::uncertain_order(&s.fills);
    if inferred && !ambiguous {
        warnings.push(UNCERTAIN_ORDER.into());
    }
    let (allocated, total_fees, unresolved) = accounting::allocate_fees(s, &mut warnings)?;

    let mut inherited = s
        .opening_inventory
        .as_ref()
        .is_some_and(|reference| reference.base_quantity.get() > Decimal::ZERO);
    let missing_opening =
        (!s.fills.is_empty() || !total_fees.is_zero()) && s.opening_inventory.is_none();

    let (raw_episodes, peak_deployed_capital, fold_inherited) =
        if !ambiguous && !inherited && !missing_opening && !unresolved {
            fold_episodes(s, &allocated)?
        } else {
            (Vec::new(), Decimal::ZERO, false)
        };
    inherited |= fold_inherited;

    let baseline_reason = if ambiguous {
        Some(UNCERTAIN_ORDER)
    } else if inherited {
        Some(OPENING_INVENTORY_COST_UNKNOWN)
    } else if missing_opening {
        Some(OPENING_INVENTORY_UNVERIFIED)
    } else if unresolved {
        Some(UNRECONCILED_COVERAGE)
    } else {
        None
    };

    if let Some(reason) = baseline_reason {
        warnings.push(reason.into());
        let summary = unavailable_summary(reason)?;
        return Ok(AutomationTradeEpisodesReport {
            schema_version: AUTOMATION_TRADE_EPISODES_SCHEMA_VERSION.into(),
            session: s.session.clone(),
            snapshot_digest: prepared.digest.clone(),
            snapshot_at_utc: snapshot_time(s),
            summary,
            episodes: Vec::new(),
            return_denominator_basis: RETURN_DENOMINATOR_BASIS.into(),
            capital_flow_adjustment_method: CAPITAL_FLOW_ADJUSTMENT_METHOD.into(),
            unavailable_reason: Some(reason.into()),
            methodology: EPISODES_METHODOLOGY.into(),
            warnings,
        });
    }

    if !s.position_releases.is_empty() {
        warnings.push(RELEASED_UNPRICED.into());
    }

    let episodes = raw_episodes
        .iter()
        .map(|raw| finalize_episode(raw, s))
        .collect::<Result<Vec<_>, _>>()?;

    let summary = build_summary(
        s,
        &allocated,
        &raw_episodes,
        &episodes,
        peak_deployed_capital,
        accounting,
    )?;

    Ok(AutomationTradeEpisodesReport {
        schema_version: AUTOMATION_TRADE_EPISODES_SCHEMA_VERSION.into(),
        session: s.session.clone(),
        snapshot_digest: prepared.digest.clone(),
        snapshot_at_utc: snapshot_time(s),
        summary,
        episodes,
        return_denominator_basis: RETURN_DENOMINATOR_BASIS.into(),
        capital_flow_adjustment_method: CAPITAL_FLOW_ADJUSTMENT_METHOD.into(),
        unavailable_reason: None,
        methodology: EPISODES_METHODOLOGY.into(),
        warnings,
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "single sequential fold guarantees 0->pos->0 episode grouping, weighted cost consumption, and peak capital share one state machine"
)]
fn fold_episodes(
    s: &AutomationReviewSnapshot,
    allocated: &BTreeMap<&str, Decimal>,
) -> Result<(Vec<RawEpisode>, Decimal, bool), LabError> {
    let orders_by_id: BTreeMap<&AutomationOrderIdentifier, &AutomationReviewOrder> = s
        .orders
        .iter()
        .map(|row| (&row.order.client_identifier, row))
        .collect();
    let decisions_by_intent: BTreeMap<&AutomationIntentId, &AutomationDecisionRecord> = s
        .decisions
        .iter()
        .map(|decision| (&decision.intent_id, decision))
        .collect();

    let mut qty = Decimal::ZERO;
    let mut cost = Decimal::ZERO;
    let mut cumulative_cashflow = Decimal::ZERO;
    let mut peak_deployed_capital = Decimal::ZERO;
    let mut next_episode_index = 0_u64;
    let mut active: Option<ActiveEpisode> = None;
    let mut completed = Vec::new();

    for row in &s.fills {
        let f = &row.fill;
        let order_entry = orders_by_id
            .get(&f.client_identifier)
            .copied()
            .ok_or_else(|| corrupt("fill has no owned order"))?;
        let decision = decisions_by_intent
            .get(&order_entry.order.intent_id)
            .copied()
            .ok_or_else(|| corrupt("order has no owned decision"))?;
        let fee = allocated
            .get(f.trade_uuid.as_str())
            .copied()
            .unwrap_or(Decimal::ZERO);
        let volume = f.volume.get();
        let funds = f.funds_krw.get();
        let expected_notional = mul(volume, order_entry.decision_mark_krw.get())?;

        match f.side {
            AutomationSide::Bid => {
                cumulative_cashflow = sub(cumulative_cashflow, add(funds, fee)?)?;
                let drawn = sub(Decimal::ZERO, cumulative_cashflow)?;
                if drawn > peak_deployed_capital {
                    peak_deployed_capital = drawn;
                }
                if active.is_none() {
                    next_episode_index = next_episode_index.checked_add(1).ok_or_else(overflow)?;
                    active = Some(ActiveEpisode::new(
                        next_episode_index,
                        row.stored_trade_time_utc,
                    ));
                }
                let ep = active
                    .as_mut()
                    .ok_or_else(|| corrupt("active episode missing after initialization"))?;
                qty = add(qty, volume)?;
                cost = add(cost, add(funds, fee)?)?;
                ep.bought_volume = add(ep.bought_volume, volume)?;
                ep.buy_funds_krw = add(ep.buy_funds_krw, funds)?;
                ep.paid_fees_krw = add(ep.paid_fees_krw, fee)?;
                ep.expected_entry_notional_krw =
                    add(ep.expected_entry_notional_krw, expected_notional)?;
                ep.record_entry_provenance(order_entry, decision, &f.trade_uuid);
                ep.steps.push(EpisodeFillStep {
                    trade_time: row.stored_trade_time_utc,
                    side: AutomationSide::Bid,
                    volume,
                    funds,
                    price: f.price_krw,
                });
            }
            AutomationSide::Ask => {
                if volume > qty {
                    return Ok((Vec::new(), Decimal::ZERO, true));
                }
                cumulative_cashflow = add(cumulative_cashflow, sub(funds, fee)?)?;
                let (consumed, remaining_cost) = remove_pro_rata_cost(cost, volume, qty)?;
                let step_realized = sub(sub(funds, fee)?, consumed)?;
                cost = remaining_cost;
                qty = sub(qty, volume)?;

                let ep = active
                    .as_mut()
                    .ok_or_else(|| corrupt("sell fill arrived without open episode"))?;
                ep.sold_volume = add(ep.sold_volume, volume)?;
                ep.sell_funds_krw = add(ep.sell_funds_krw, funds)?;
                ep.paid_fees_krw = add(ep.paid_fees_krw, fee)?;
                ep.partial_realized_net_pnl_krw =
                    add(ep.partial_realized_net_pnl_krw, step_realized)?;
                ep.expected_exit_notional_krw =
                    add(ep.expected_exit_notional_krw, expected_notional)?;
                ep.record_exit_provenance(order_entry, decision, &f.trade_uuid);
                ep.steps.push(EpisodeFillStep {
                    trade_time: row.stored_trade_time_utc,
                    side: AutomationSide::Ask,
                    volume,
                    funds,
                    price: f.price_krw,
                });

                if qty.is_zero()
                    && let Some(finished) = active.take()
                {
                    completed.push(finished.into_raw(
                        AutomationTradeEpisodeStatus::Closed,
                        Some(row.stored_trade_time_utc),
                        Decimal::ZERO,
                    ));
                }
            }
        }
    }

    let mut releases: Vec<_> = s.position_releases.iter().collect();
    releases.sort_by(|a, b| {
        (a.released_at_utc, &a.request_id).cmp(&(b.released_at_utc, &b.request_id))
    });
    for release in releases {
        let release_qty = release.quantity.get();
        if release_qty > qty {
            return Ok((Vec::new(), Decimal::ZERO, true));
        }
        let (_, remaining_cost) = remove_pro_rata_cost(cost, release_qty, qty)?;
        cost = remaining_cost;
        qty = sub(qty, release_qty)?;
        if let Some(ep) = active.as_mut() {
            ep.externally_released = true;
            ep.released_volume = add(ep.released_volume, release_qty)?;
        }
    }

    if let Some(remaining) = active.take() {
        let status = if remaining.externally_released {
            AutomationTradeEpisodeStatus::ExternallyReleased
        } else {
            AutomationTradeEpisodeStatus::Open
        };
        completed.push(remaining.into_raw(status, None, qty));
    }

    Ok((completed, peak_deployed_capital, false))
}

impl ActiveEpisode {
    fn new(episode_index: u64, opened_at_utc: UtcTimestamp) -> Self {
        Self {
            episode_index,
            opened_at_utc,
            entry_intent_ids: Vec::new(),
            entry_intent_set: BTreeSet::new(),
            exit_intent_ids: Vec::new(),
            exit_intent_set: BTreeSet::new(),
            entry_reasons: Vec::new(),
            entry_reason_set: BTreeSet::new(),
            exit_reasons: Vec::new(),
            exit_reason_set: BTreeSet::new(),
            order_ids: Vec::new(),
            order_id_set: BTreeSet::new(),
            trade_uuids: Vec::new(),
            bought_volume: Decimal::ZERO,
            sold_volume: Decimal::ZERO,
            released_volume: Decimal::ZERO,
            buy_funds_krw: Decimal::ZERO,
            sell_funds_krw: Decimal::ZERO,
            paid_fees_krw: Decimal::ZERO,
            partial_realized_net_pnl_krw: Decimal::ZERO,
            expected_entry_notional_krw: Decimal::ZERO,
            expected_exit_notional_krw: Decimal::ZERO,
            externally_released: false,
            steps: Vec::new(),
        }
    }

    fn record_entry_provenance(
        &mut self,
        order_entry: &AutomationReviewOrder,
        decision: &AutomationDecisionRecord,
        trade_uuid: &str,
    ) {
        if self
            .entry_intent_set
            .insert(order_entry.order.intent_id.clone())
        {
            self.entry_intent_ids
                .push(order_entry.order.intent_id.clone());
            for reason in extract_decision_reasons(decision) {
                if self.entry_reason_set.insert(reason.clone()) {
                    self.entry_reasons.push(reason);
                }
            }
        }
        if self
            .order_id_set
            .insert(order_entry.order.client_identifier.clone())
        {
            self.order_ids
                .push(order_entry.order.client_identifier.clone());
        }
        self.trade_uuids.push(trade_uuid.to_owned());
    }

    fn record_exit_provenance(
        &mut self,
        order_entry: &AutomationReviewOrder,
        decision: &AutomationDecisionRecord,
        trade_uuid: &str,
    ) {
        if self
            .exit_intent_set
            .insert(order_entry.order.intent_id.clone())
        {
            self.exit_intent_ids
                .push(order_entry.order.intent_id.clone());
            for reason in extract_decision_reasons(decision) {
                if self.exit_reason_set.insert(reason.clone()) {
                    self.exit_reasons.push(reason);
                }
            }
        }
        if self
            .order_id_set
            .insert(order_entry.order.client_identifier.clone())
        {
            self.order_ids
                .push(order_entry.order.client_identifier.clone());
        }
        self.trade_uuids.push(trade_uuid.to_owned());
    }

    fn into_raw(
        self,
        status: AutomationTradeEpisodeStatus,
        closed_at_utc: Option<UtcTimestamp>,
        remaining_volume: Decimal,
    ) -> RawEpisode {
        RawEpisode {
            episode_index: self.episode_index,
            status,
            opened_at_utc: self.opened_at_utc,
            closed_at_utc,
            entry_intent_ids: self.entry_intent_ids,
            exit_intent_ids: self.exit_intent_ids,
            entry_reasons: self.entry_reasons,
            exit_reasons: self.exit_reasons,
            order_ids: self.order_ids,
            trade_uuids: self.trade_uuids,
            bought_volume: self.bought_volume,
            sold_volume: self.sold_volume,
            released_volume: self.released_volume,
            remaining_volume,
            buy_funds_krw: self.buy_funds_krw,
            sell_funds_krw: self.sell_funds_krw,
            paid_fees_krw: self.paid_fees_krw,
            partial_realized_net_pnl_krw: self.partial_realized_net_pnl_krw,
            expected_entry_notional_krw: self.expected_entry_notional_krw,
            expected_exit_notional_krw: self.expected_exit_notional_krw,
            steps: self.steps,
        }
    }
}

fn extract_decision_reasons(decision: &AutomationDecisionRecord) -> Vec<String> {
    let eval = saved_evaluation(decision);
    let mut reasons = Vec::new();
    if let Some(array) = eval.get("reasons").and_then(serde_json::Value::as_array) {
        for item in array {
            let text = item
                .as_str()
                .map_or_else(|| item.to_string(), str::to_owned);
            if !text.is_empty() {
                reasons.push(text);
            }
        }
    } else if let Some(single) = eval.get("reason").and_then(serde_json::Value::as_str)
        && !single.is_empty()
    {
        reasons.push(single.to_owned());
    }
    if reasons.is_empty() {
        reasons.push(SAVED_REASON_NOT_AVAILABLE.into());
    }
    reasons
}

fn finalize_episode(
    raw: &RawEpisode,
    s: &AutomationReviewSnapshot,
) -> Result<AutomationTradeEpisode, LabError> {
    let holding_duration_seconds = raw
        .closed_at_utc
        .map(|closed| {
            u64::try_from((closed.0 - raw.opened_at_utc.0).num_seconds())
                .map_err(|_| corrupt("episode closed before opened"))
        })
        .transpose()?;

    let (
        average_entry_price_krw,
        expected_entry_price_krw,
        entry_price_diff_krw,
        entry_price_diff_bps,
    ) = compute_price_diff(
        raw.bought_volume,
        raw.buy_funds_krw,
        raw.expected_entry_notional_krw,
    )?;
    let (average_exit_price_krw, expected_exit_price_krw, exit_price_diff_krw, exit_price_diff_bps) =
        compute_price_diff(
            raw.sold_volume,
            raw.sell_funds_krw,
            raw.expected_exit_notional_krw,
        )?;

    let (gross_realized_pnl_krw, net_realized_pnl_krw, partial_realized_net_pnl_krw) =
        if raw.status == AutomationTradeEpisodeStatus::Closed {
            let gross = sub(raw.sell_funds_krw, raw.buy_funds_krw)?;
            let net = sub(gross, raw.paid_fees_krw)?;
            (
                Some(SignedAmount::new(gross)?),
                Some(SignedAmount::new(net)?),
                None,
            )
        } else {
            let partial = if raw.sold_volume > Decimal::ZERO {
                Some(SignedAmount::new(raw.partial_realized_net_pnl_krw)?)
            } else {
                None
            };
            (None, None, partial)
        };

    let excursion = compute_episode_excursion(raw, &s.candles)?;

    Ok(AutomationTradeEpisode {
        episode_index: raw.episode_index,
        status: raw.status,
        policy_ref: s.session.policy_ref.clone(),
        market: s.session.market.clone(),
        opened_at_utc: raw.opened_at_utc,
        closed_at_utc: raw.closed_at_utc,
        holding_duration_seconds,
        entry_intent_ids: raw.entry_intent_ids.clone(),
        exit_intent_ids: raw.exit_intent_ids.clone(),
        entry_reasons: raw.entry_reasons.clone(),
        exit_reasons: raw.exit_reasons.clone(),
        order_ids: raw.order_ids.clone(),
        trade_uuids: raw.trade_uuids.clone(),
        bought_volume: AssetQuantity::new(raw.bought_volume)?,
        sold_volume: AssetQuantity::new(raw.sold_volume)?,
        released_volume: AssetQuantity::new(raw.released_volume)?,
        remaining_volume: AssetQuantity::new(raw.remaining_volume)?,
        buy_funds_krw: QuoteAmount::new(raw.buy_funds_krw)?,
        sell_funds_krw: QuoteAmount::new(raw.sell_funds_krw)?,
        average_entry_price_krw,
        average_exit_price_krw,
        paid_fees_krw: Some(QuoteAmount::new(raw.paid_fees_krw)?),
        gross_realized_pnl_krw,
        net_realized_pnl_krw,
        partial_realized_net_pnl_krw,
        expected_entry_price_krw,
        entry_price_diff_krw,
        entry_price_diff_bps,
        expected_exit_price_krw,
        exit_price_diff_krw,
        exit_price_diff_bps,
        mfe_krw: excursion.mfe_krw,
        mfe_bps: excursion.mfe_bps,
        mae_krw: excursion.mae_krw,
        mae_bps: excursion.mae_bps,
        excursion_sequence: excursion.sequence,
        excursion_unavailable_reason: excursion.unavailable_reason,
    })
}

type PriceDiffFields = (
    Option<PriceKrw>,
    Option<PriceKrw>,
    Option<SignedAmount>,
    Option<SignedAmount>,
);

fn compute_price_diff(
    volume: Decimal,
    funds_krw: Decimal,
    expected_notional_krw: Decimal,
) -> Result<PriceDiffFields, LabError> {
    if volume.is_zero() {
        return Ok((None, None, None, None));
    }
    let avg_exec = div(funds_krw, volume)?;
    let avg_expected = div(expected_notional_krw, volume)?;
    let diff_krw = sub(avg_exec, avg_expected)?;
    let diff_bps = mul(div(diff_krw, avg_expected)?, Decimal::from(BPS_SCALE))?;
    Ok((
        Some(PriceKrw::new(avg_exec)?),
        Some(PriceKrw::new(avg_expected)?),
        Some(SignedAmount::new(diff_krw)?),
        Some(SignedAmount::new(diff_bps)?),
    ))
}

fn unavailable_excursion(reason: &str) -> EpisodeExcursion {
    EpisodeExcursion {
        mfe_krw: None,
        mfe_bps: None,
        mae_krw: None,
        mae_bps: None,
        sequence: AutomationIntrabarExcursionSequence::UnknownIntrabarResolution,
        unavailable_reason: Some(reason.into()),
    }
}

fn contiguous_candles_for_window(
    candles: &[CandleObservation],
    start: UtcTimestamp,
    end: UtcTimestamp,
) -> Option<Vec<&CandleObservation>> {
    let overlapping: Vec<&CandleObservation> = candles
        .iter()
        .filter(|obs| obs.candle.open_time_utc < end && obs.candle.close_time_utc > start)
        .collect();
    let first = overlapping.first()?;
    let last = overlapping.last()?;
    if first.candle.open_time_utc > start || last.candle.close_time_utc < end {
        return None;
    }
    for pair in overlapping.windows(2) {
        if pair[1].candle.open_time_utc != pair[0].candle.close_time_utc {
            return None;
        }
    }
    Some(overlapping)
}

fn apply_gross_step(state: &mut GrossState, step: EpisodeFillStep) -> Result<(), LabError> {
    match step.side {
        AutomationSide::Bid => {
            state.qty = add(state.qty, step.volume)?;
            state.price_basis = add(state.price_basis, step.funds)?;
        }
        AutomationSide::Ask => {
            if step.volume > state.qty {
                return Err(corrupt("episode excursion sell exceeds held quantity"));
            }
            let (consumed, remaining_basis) =
                remove_pro_rata_cost(state.price_basis, step.volume, state.qty)?;
            state.realized_gross = add(state.realized_gross, sub(step.funds, consumed)?)?;
            state.price_basis = remaining_basis;
            state.qty = sub(state.qty, step.volume)?;
        }
    }
    Ok(())
}

fn gross_pnl_at_price(state: GrossState, price: Decimal) -> Result<Decimal, LabError> {
    add(
        state.realized_gross,
        sub(mul(state.qty, price)?, state.price_basis)?,
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "causal candle-resolution excursion checks contiguity, interior envelopes, partial-bar bounds, and sequence ordering together"
)]
fn compute_episode_excursion(
    raw: &RawEpisode,
    candles: &[CandleObservation],
) -> Result<EpisodeExcursion, LabError> {
    if raw.status == AutomationTradeEpisodeStatus::ExternallyReleased {
        return Ok(unavailable_excursion(RELEASED_UNPRICED));
    }

    let window_end = match raw.status {
        AutomationTradeEpisodeStatus::Closed => raw
            .closed_at_utc
            .ok_or_else(|| corrupt("closed episode missing closed_at_utc"))?,
        AutomationTradeEpisodeStatus::Open => {
            let last_fill = raw
                .steps
                .last()
                .map(|step| step.trade_time)
                .ok_or_else(|| corrupt("open episode has no fills"))?;
            let Some(mark) = candles
                .iter()
                .filter(|obs| obs.candle.close_time_utc > last_fill)
                .max_by_key(|obs| obs.candle.close_time_utc)
            else {
                return Ok(unavailable_excursion(MISSING_HOLDING_CANDLE_COVERAGE));
            };
            mark.candle.close_time_utc
        }
        AutomationTradeEpisodeStatus::ExternallyReleased => {
            return Ok(unavailable_excursion(RELEASED_UNPRICED));
        }
    };

    if raw.opened_at_utc == window_end {
        let covered = candles.iter().any(|obs| {
            obs.candle.open_time_utc <= raw.opened_at_utc
                && raw.opened_at_utc <= obs.candle.close_time_utc
        });
        return Ok(unavailable_excursion(if covered {
            INTRABAR_ORDER_AMBIGUOUS
        } else {
            MISSING_HOLDING_CANDLE_COVERAGE
        }));
    }

    let Some(overlapping) = contiguous_candles_for_window(candles, raw.opened_at_utc, window_end)
    else {
        return Ok(unavailable_excursion(MISSING_HOLDING_CANDLE_COVERAGE));
    };

    let mut state = GrossState {
        qty: Decimal::ZERO,
        price_basis: Decimal::ZERO,
        realized_gross: Decimal::ZERO,
    };
    let mut step_idx = 0_usize;
    let mut interior_bars = Vec::new();
    let mut partial_bars = Vec::new();

    for (bar_idx, obs) in overlapping.iter().enumerate() {
        let c = &obs.candle;
        while step_idx < raw.steps.len() && raw.steps[step_idx].trade_time <= c.open_time_utc {
            apply_gross_step(&mut state, raw.steps[step_idx])?;
            step_idx += 1;
        }
        let intrabar_start = step_idx;
        while step_idx < raw.steps.len() && raw.steps[step_idx].trade_time < c.close_time_utc {
            step_idx += 1;
        }
        let intrabar_steps = &raw.steps[intrabar_start..step_idx];
        let is_interior = c.open_time_utc >= raw.opened_at_utc
            && c.close_time_utc <= window_end
            && intrabar_steps.is_empty();

        if is_interior {
            let fav = gross_pnl_at_price(state, c.high.get())?;
            let adv = gross_pnl_at_price(state, c.low.get())?;
            interior_bars.push(InteriorBarExcursion { bar_idx, fav, adv });
        } else {
            let mut active_states = Vec::new();
            if c.open_time_utc >= raw.opened_at_utc && state.qty > Decimal::ZERO {
                active_states.push(state);
            }
            let mut eff_high = c.high.get();
            let mut eff_low = c.low.get();
            for &step in intrabar_steps {
                eff_high = eff_high.max(step.price.get());
                eff_low = eff_low.min(step.price.get());
                apply_gross_step(&mut state, step)?;
                active_states.push(state);
            }
            let mut upper = None::<Decimal>;
            let mut lower = None::<Decimal>;
            for candidate in active_states {
                let fav = gross_pnl_at_price(candidate, eff_high)?;
                let adv = gross_pnl_at_price(candidate, eff_low)?;
                upper = Some(upper.map_or(fav, |prev| prev.max(fav)));
                lower = Some(lower.map_or(adv, |prev| prev.min(adv)));
            }
            if let (Some(upper_bound), Some(lower_bound)) = (upper, lower) {
                partial_bars.push(PartialBarBound {
                    bar_idx,
                    upper_bound,
                    lower_bound,
                });
            }
        }
    }

    let boundary_exit_gross = if step_idx < raw.steps.len() {
        while step_idx < raw.steps.len() {
            apply_gross_step(&mut state, raw.steps[step_idx])?;
            step_idx += 1;
        }
        Some(state.realized_gross)
    } else {
        None
    };

    if interior_bars.is_empty() {
        return Ok(unavailable_excursion(INTRABAR_ORDER_AMBIGUOUS));
    }

    let mut proven_favorable = Decimal::ZERO;
    let mut proven_adverse = Decimal::ZERO;
    let mut first_interior_favorable_idx = None;
    let mut first_interior_adverse_idx = None;

    for bar in &interior_bars {
        if bar.fav > proven_favorable {
            proven_favorable = bar.fav;
            first_interior_favorable_idx = Some(bar.bar_idx);
        }
        if bar.adv < proven_adverse {
            proven_adverse = bar.adv;
            first_interior_adverse_idx = Some(bar.bar_idx);
        }
    }
    if let Some(exit_gross) = boundary_exit_gross {
        if exit_gross > proven_favorable {
            proven_favorable = exit_gross;
            first_interior_favorable_idx = Some(overlapping.len());
        }
        if exit_gross < proven_adverse {
            proven_adverse = exit_gross;
            first_interior_adverse_idx = Some(overlapping.len());
        }
    }

    if partial_bars
        .iter()
        .any(|bar| bar.upper_bound > proven_favorable || bar.lower_bound < proven_adverse)
    {
        return Ok(unavailable_excursion(INTRABAR_ORDER_AMBIGUOUS));
    }

    let sequence = if proven_favorable <= Decimal::ZERO || proven_adverse >= Decimal::ZERO {
        AutomationIntrabarExcursionSequence::UnknownIntrabarResolution
    } else if let (Some(latest_first_favorable), Some(latest_first_adverse)) =
        (first_interior_favorable_idx, first_interior_adverse_idx)
    {
        let earliest_favorable_idx = partial_bars
            .iter()
            .filter(|bar| bar.upper_bound == proven_favorable)
            .map(|bar| bar.bar_idx)
            .chain([latest_first_favorable])
            .min()
            .unwrap_or(latest_first_favorable);
        let earliest_adverse_idx = partial_bars
            .iter()
            .filter(|bar| bar.lower_bound == proven_adverse)
            .map(|bar| bar.bar_idx)
            .chain([latest_first_adverse])
            .min()
            .unwrap_or(latest_first_adverse);
        if latest_first_favorable < earliest_adverse_idx {
            AutomationIntrabarExcursionSequence::MfeBeforeMae
        } else if latest_first_adverse < earliest_favorable_idx {
            AutomationIntrabarExcursionSequence::MaeBeforeMfe
        } else {
            AutomationIntrabarExcursionSequence::UnknownIntrabarResolution
        }
    } else {
        AutomationIntrabarExcursionSequence::UnknownIntrabarResolution
    };

    let favorable_bps = mul(
        div(proven_favorable, raw.buy_funds_krw)?,
        Decimal::from(BPS_SCALE),
    )?;
    let adverse_bps = mul(
        div(proven_adverse, raw.buy_funds_krw)?,
        Decimal::from(BPS_SCALE),
    )?;

    Ok(EpisodeExcursion {
        mfe_krw: Some(SignedAmount::new(proven_favorable)?),
        mfe_bps: Some(SignedAmount::new(favorable_bps)?),
        mae_krw: Some(SignedAmount::new(proven_adverse)?),
        mae_bps: Some(SignedAmount::new(adverse_bps)?),
        sequence,
        unavailable_reason: None,
    })
}

fn unavailable_summary(reason: &str) -> Result<AutomationStrategyEpisodeSummary, LabError> {
    Ok(AutomationStrategyEpisodeSummary {
        total_episode_count: 0,
        closed_episode_count: 0,
        winning_episode_count: 0,
        losing_episode_count: 0,
        breakeven_episode_count: 0,
        open_episode_count: 0,
        excluded_external_release_count: 0,
        closed_gross_realized_pnl_krw: None,
        closed_paid_fees_krw: None,
        closed_net_realized_pnl_krw: None,
        winning_net_total_krw: None,
        losing_net_abs_total_krw: None,
        period_return_ratio: metric(None, "RATIO", reason)?,
        max_drawdown_ratio: metric(None, "RATIO", reason)?,
        win_rate_ratio: metric(None, "RATIO", reason)?,
        payoff_ratio: metric(None, "RATIO", reason)?,
        expectancy_krw: metric(None, "KRW", reason)?,
        profit_factor: metric(None, "RATIO", reason)?,
        return_denominator_krw: None,
        return_denominator_basis: RETURN_DENOMINATOR_BASIS.into(),
        capital_flow_adjustment_method: CAPITAL_FLOW_ADJUSTMENT_METHOD.into(),
        unavailable_reason: Some(reason.into()),
    })
}

#[derive(Default)]
pub(super) struct EpisodeTally {
    pub(super) closed_count: u64,
    pub(super) winning_count: u64,
    pub(super) losing_count: u64,
    pub(super) breakeven_count: u64,
    open_count: u64,
    excluded_external_release_count: u64,
    closed_gross_total: Decimal,
    closed_fees_total: Decimal,
    pub(super) closed_net_total: Decimal,
    pub(super) winning_net_total: Decimal,
    pub(super) losing_net_abs_total: Decimal,
}

impl EpisodeTally {
    /// Classify one closed result by its net sign: `> 0` wins, `< 0` loses, `0` breaks even.
    pub(super) fn add_closed_net(&mut self, net: Decimal) -> Result<(), LabError> {
        self.closed_count = self.closed_count.checked_add(1).ok_or_else(overflow)?;
        self.closed_net_total = add(self.closed_net_total, net)?;
        match net.cmp(&Decimal::ZERO) {
            std::cmp::Ordering::Greater => {
                self.winning_count = self.winning_count.checked_add(1).ok_or_else(overflow)?;
                self.winning_net_total = add(self.winning_net_total, net)?;
            }
            std::cmp::Ordering::Less => {
                self.losing_count = self.losing_count.checked_add(1).ok_or_else(overflow)?;
                self.losing_net_abs_total =
                    add(self.losing_net_abs_total, sub(Decimal::ZERO, net)?)?;
            }
            std::cmp::Ordering::Equal => {
                self.breakeven_count = self.breakeven_count.checked_add(1).ok_or_else(overflow)?;
            }
        }
        Ok(())
    }
}

fn tally_episodes(episodes: &[AutomationTradeEpisode]) -> Result<EpisodeTally, LabError> {
    let mut tally = EpisodeTally::default();
    for ep in episodes {
        match ep.status {
            AutomationTradeEpisodeStatus::Closed => {
                let gross = ep
                    .gross_realized_pnl_krw
                    .ok_or_else(|| corrupt("closed episode missing gross_realized_pnl_krw"))?
                    .get();
                let fees = ep
                    .paid_fees_krw
                    .ok_or_else(|| corrupt("closed episode missing paid_fees_krw"))?
                    .get();
                let net = ep
                    .net_realized_pnl_krw
                    .ok_or_else(|| corrupt("closed episode missing net_realized_pnl_krw"))?
                    .get();
                tally.closed_gross_total = add(tally.closed_gross_total, gross)?;
                tally.closed_fees_total = add(tally.closed_fees_total, fees)?;
                tally.add_closed_net(net)?;
            }
            AutomationTradeEpisodeStatus::Open => {
                tally.open_count = tally.open_count.checked_add(1).ok_or_else(overflow)?;
            }
            AutomationTradeEpisodeStatus::ExternallyReleased => {
                tally.excluded_external_release_count = tally
                    .excluded_external_release_count
                    .checked_add(1)
                    .ok_or_else(overflow)?;
            }
        }
    }
    Ok(tally)
}

pub(super) fn win_rate(tally: &EpisodeTally) -> Result<AutomationReviewMetric, LabError> {
    if tally.closed_count == 0 {
        return metric(None, "RATIO", NO_CLOSED_EPISODES);
    }
    let ratio = div(
        Decimal::from(tally.winning_count),
        Decimal::from(tally.closed_count),
    )?;
    metric(Some(ratio), "RATIO", "")
}

/// Winning net total over the absolute losing net total; zero wins with losses is a real 0.
pub(super) fn profit_factor(tally: &EpisodeTally) -> Result<AutomationReviewMetric, LabError> {
    if tally.closed_count == 0 {
        return metric(None, "RATIO", NO_CLOSED_EPISODES);
    }
    if tally.losing_net_abs_total == Decimal::ZERO {
        return metric(None, "RATIO", NO_LOSING_EPISODES);
    }
    let ratio = div(tally.winning_net_total, tally.losing_net_abs_total)?;
    metric(Some(ratio), "RATIO", "")
}

/// Average net win over average absolute net loss.
pub(super) fn payoff_ratio(tally: &EpisodeTally) -> Result<AutomationReviewMetric, LabError> {
    if tally.closed_count == 0 {
        metric(None, "RATIO", NO_CLOSED_EPISODES)
    } else if tally.winning_count == 0 && tally.losing_count == 0 {
        metric(None, "RATIO", NO_WINNING_OR_LOSING_EPISODES)
    } else if tally.winning_count == 0 {
        metric(None, "RATIO", NO_WINNING_EPISODES)
    } else if tally.losing_count == 0 {
        metric(None, "RATIO", NO_LOSING_EPISODES)
    } else {
        let avg_win = div(tally.winning_net_total, Decimal::from(tally.winning_count))?;
        let avg_loss_abs = div(
            tally.losing_net_abs_total,
            Decimal::from(tally.losing_count),
        )?;
        metric(Some(div(avg_win, avg_loss_abs)?), "RATIO", "")
    }
}

/// Net closed total over the closed count.
pub(super) fn expectancy(tally: &EpisodeTally) -> Result<AutomationReviewMetric, LabError> {
    if tally.closed_count == 0 {
        return metric(None, "KRW", NO_CLOSED_EPISODES);
    }
    metric(
        Some(div(
            tally.closed_net_total,
            Decimal::from(tally.closed_count),
        )?),
        "KRW",
        "",
    )
}

fn build_summary(
    s: &AutomationReviewSnapshot,
    allocated: &BTreeMap<&str, Decimal>,
    raw_episodes: &[RawEpisode],
    episodes: &[AutomationTradeEpisode],
    peak_deployed_capital: Decimal,
    accounting: &accounting::Accounting,
) -> Result<AutomationStrategyEpisodeSummary, LabError> {
    let tally = tally_episodes(episodes)?;

    let win_rate_ratio = win_rate(&tally)?;
    let profit_factor = profit_factor(&tally)?;

    let payoff_ratio = payoff_ratio(&tally)?;
    let expectancy_krw = expectancy(&tally)?;

    let (period_return_ratio, return_denominator_krw) = if !s.position_releases.is_empty() {
        (metric(None, "RATIO", RELEASED_UNPRICED)?, None)
    } else if peak_deployed_capital <= Decimal::ZERO {
        (
            metric(None, "RATIO", ZERO_DEPLOYED_CAPITAL_NO_TRADES)?,
            None,
        )
    } else if let Some(total_pnl) = accounting.total {
        (
            metric(Some(div(total_pnl, peak_deployed_capital)?), "RATIO", "")?,
            Some(QuoteAmount::new(peak_deployed_capital)?),
        )
    } else {
        let reason = if accounting.mark_reason.is_empty() {
            NO_MARK_AFTER_FILL
        } else {
            accounting.mark_reason.as_str()
        };
        (metric(None, "RATIO", reason)?, None)
    };

    let max_drawdown_ratio = compute_max_drawdown(
        s,
        allocated,
        raw_episodes,
        peak_deployed_capital,
        accounting,
    )?;

    Ok(AutomationStrategyEpisodeSummary {
        total_episode_count: count(episodes.len())?,
        closed_episode_count: tally.closed_count,
        winning_episode_count: tally.winning_count,
        losing_episode_count: tally.losing_count,
        breakeven_episode_count: tally.breakeven_count,
        open_episode_count: tally.open_count,
        excluded_external_release_count: tally.excluded_external_release_count,
        closed_gross_realized_pnl_krw: Some(SignedAmount::new(tally.closed_gross_total)?),
        closed_paid_fees_krw: Some(QuoteAmount::new(tally.closed_fees_total)?),
        closed_net_realized_pnl_krw: Some(SignedAmount::new(tally.closed_net_total)?),
        winning_net_total_krw: Some(QuoteAmount::new(tally.winning_net_total)?),
        losing_net_abs_total_krw: Some(QuoteAmount::new(tally.losing_net_abs_total)?),
        period_return_ratio,
        max_drawdown_ratio,
        win_rate_ratio,
        payoff_ratio,
        expectancy_krw,
        profit_factor,
        return_denominator_krw,
        return_denominator_basis: RETURN_DENOMINATOR_BASIS.into(),
        capital_flow_adjustment_method: CAPITAL_FLOW_ADJUSTMENT_METHOD.into(),
        unavailable_reason: None,
    })
}

fn compute_max_drawdown(
    s: &AutomationReviewSnapshot,
    allocated: &BTreeMap<&str, Decimal>,
    raw_episodes: &[RawEpisode],
    peak_deployed_capital: Decimal,
    accounting: &accounting::Accounting,
) -> Result<AutomationReviewMetric, LabError> {
    if !s.position_releases.is_empty() {
        return metric(None, "RATIO", RELEASED_UNPRICED);
    }
    if peak_deployed_capital <= Decimal::ZERO {
        return metric(None, "RATIO", ZERO_DEPLOYED_CAPITAL_NO_TRADES);
    }
    if accounting.total.is_none() {
        let reason = if accounting.mark_reason.is_empty() {
            NO_MARK_AFTER_FILL
        } else {
            accounting.mark_reason.as_str()
        };
        return metric(None, "RATIO", reason);
    }

    for ep in raw_episodes {
        let window_end = match ep.status {
            AutomationTradeEpisodeStatus::Closed => ep
                .closed_at_utc
                .ok_or_else(|| corrupt("closed episode missing closed_at_utc"))?,
            AutomationTradeEpisodeStatus::Open => {
                let Some(mark_time) = accounting.mark_time else {
                    return metric(None, "RATIO", NO_MARK_AFTER_FILL);
                };
                mark_time
            }
            AutomationTradeEpisodeStatus::ExternallyReleased => {
                return metric(None, "RATIO", RELEASED_UNPRICED);
            }
        };
        if ep.opened_at_utc < window_end
            && contiguous_candles_for_window(&s.candles, ep.opened_at_utc, window_end).is_none()
        {
            return metric(None, "RATIO", MISSING_HOLDING_CANDLE_COVERAGE);
        }
    }

    let mut equity_peak = peak_deployed_capital;
    let mut max_dd = Decimal::ZERO;
    let mut qty = Decimal::ZERO;
    let mut cost = Decimal::ZERO;
    let mut realized = Decimal::ZERO;
    let mut fill_idx = 0_usize;

    for obs in &s.candles {
        let close_time = obs.candle.close_time_utc;
        while fill_idx < s.fills.len() && s.fills[fill_idx].stored_trade_time_utc < close_time {
            apply_equity_fill(
                &s.fills[fill_idx],
                allocated,
                &mut qty,
                &mut cost,
                &mut realized,
            )?;
            if qty.is_zero() {
                observe_equity(
                    add(peak_deployed_capital, realized)?,
                    &mut equity_peak,
                    &mut max_dd,
                )?;
            }
            fill_idx += 1;
        }
        if fill_idx > 0 {
            let equity = if qty.is_zero() {
                add(peak_deployed_capital, realized)?
            } else {
                let unrealized = sub(mul(qty, obs.candle.close.get())?, cost)?;
                add(peak_deployed_capital, add(realized, unrealized)?)?
            };
            observe_equity(equity, &mut equity_peak, &mut max_dd)?;
        }
    }

    while fill_idx < s.fills.len() {
        apply_equity_fill(
            &s.fills[fill_idx],
            allocated,
            &mut qty,
            &mut cost,
            &mut realized,
        )?;
        if qty.is_zero() {
            observe_equity(
                add(peak_deployed_capital, realized)?,
                &mut equity_peak,
                &mut max_dd,
            )?;
        }
        fill_idx += 1;
    }

    metric(Some(max_dd), "RATIO", "")
}

fn apply_equity_fill(
    row: &backcraft_contracts::AutomationReviewFill,
    allocated: &BTreeMap<&str, Decimal>,
    qty: &mut Decimal,
    cost: &mut Decimal,
    realized: &mut Decimal,
) -> Result<(), LabError> {
    let f = &row.fill;
    let fee = allocated
        .get(f.trade_uuid.as_str())
        .copied()
        .unwrap_or(Decimal::ZERO);
    match f.side {
        AutomationSide::Bid => {
            *qty = add(*qty, f.volume.get())?;
            *cost = add(*cost, add(f.funds_krw.get(), fee)?)?;
        }
        AutomationSide::Ask => {
            if f.volume.get() > *qty {
                return Err(corrupt("equity drawdown sell exceeds held quantity"));
            }
            let (consumed, remaining_cost) = remove_pro_rata_cost(*cost, f.volume.get(), *qty)?;
            *realized = add(*realized, sub(sub(f.funds_krw.get(), fee)?, consumed)?)?;
            *cost = remaining_cost;
            *qty = sub(*qty, f.volume.get())?;
        }
    }
    Ok(())
}

fn observe_equity(
    equity: Decimal,
    equity_peak: &mut Decimal,
    max_dd: &mut Decimal,
) -> Result<(), LabError> {
    if equity > *equity_peak {
        *equity_peak = equity;
    } else if *equity_peak > Decimal::ZERO {
        let drawdown = div(sub(*equity_peak, equity)?, *equity_peak)?;
        if drawdown > *max_dd {
            *max_dd = drawdown;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profit_factor_and_win_rate_fold_net_totals_and_null_without_losses() -> Result<(), LabError>
    {
        // One +5,000,000 win against 100 losses totalling -3,000,000.
        let tally = EpisodeTally {
            closed_count: 101,
            winning_count: 1,
            losing_count: 100,
            winning_net_total: Decimal::from(5_000_000),
            losing_net_abs_total: Decimal::from(3_000_000),
            ..EpisodeTally::default()
        };
        let factor = profit_factor(&tally)?.value.ok_or_else(overflow)?.get();
        assert_eq!(factor.round_dp(4), Decimal::new(16_667, 4));
        let rate = win_rate(&tally)?.value.ok_or_else(overflow)?.get();
        assert_eq!(rate.round_dp(4), Decimal::new(99, 4));

        let no_loss = EpisodeTally {
            closed_count: 1,
            winning_count: 1,
            winning_net_total: Decimal::from(10),
            ..EpisodeTally::default()
        };
        let metric = profit_factor(&no_loss)?;
        assert_eq!(metric.value, None);
        assert_eq!(
            metric.unavailable_reason.as_deref(),
            Some(NO_LOSING_EPISODES)
        );
        Ok(())
    }
}
