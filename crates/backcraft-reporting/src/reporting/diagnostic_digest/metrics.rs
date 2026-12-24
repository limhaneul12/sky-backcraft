//! Cost leakage, execution funnel, and exit efficiency metrics for model ledgers.

use super::math::{checked_decimal_sum, decimal_f64, median, ratio_decimal, u64_f64, usize_u64};
use super::{CostLeakageSummary, ExecutionFunnelSummary, ExitEfficiencySummary};
use crate::reporting::fill_price_cost_quote;
use backcraft_contracts::{
    EpisodeRecord, EpisodeStatus, FillId, FillRecord, LabError, MetricValue, ModelLedger,
    NullReason, OrderId, OrderStatus, QuoteAmount, ReasonCode, SignedAmount,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

const BPS_PER_UNIT: i64 = 10_000;

pub(super) fn compute_cost_leakage(
    model: &ModelLedger,
    initial_equity: Option<Decimal>,
) -> Result<CostLeakageSummary, LabError> {
    let explicit_fees_dec = checked_decimal_sum(model.fills.iter().map(|fill| fill.fee.get()))
        .ok_or_else(|| LabError::AccountingInvariant("explicit fee sum overflow".into()))?;
    let gross_price_pnl_dec = model
        .episodes
        .iter()
        .try_fold(Decimal::ZERO, |sum, episode| {
            episode
                .realized_price_pnl
                .get()
                .checked_add(episode.marked_unrealized.get())
                .and_then(|component| sum.checked_add(component))
        })
        .ok_or_else(|| LabError::AccountingInvariant("gross price PnL sum overflow".into()))?;
    let net_pnl_dec = gross_price_pnl_dec
        .checked_sub(explicit_fees_dec)
        .ok_or_else(|| LabError::AccountingInvariant("net PnL subtraction overflow".into()))?;
    let embedded_price_cost_dec = model.fills.iter().try_fold(Decimal::ZERO, |sum, fill| {
        fill_price_cost_quote(fill)?
            .get()
            .checked_add(sum)
            .ok_or_else(|| LabError::ResourceLimit("embedded price cost sum overflow".into()))
    })?;
    let total_cost_drag_dec = explicit_fees_dec
        .checked_add(embedded_price_cost_dec)
        .ok_or_else(|| LabError::AccountingInvariant("total cost drag sum overflow".into()))?;

    // Pre-cost gross edge restores embedded price costs that were already baked into fill prices.
    let pre_cost_gross_dec = gross_price_pnl_dec
        .checked_add(embedded_price_cost_dec)
        .ok_or_else(|| LabError::AccountingInvariant("pre-cost gross PnL sum overflow".into()))?;

    let cost_to_positive_gross_ratio = if pre_cost_gross_dec > Decimal::ZERO {
        ratio_decimal(total_cost_drag_dec, pre_cost_gross_dec)
    } else {
        MetricValue::null(NullReason::NoPositiveProfit)
    };

    let zero_cost_shadow_return = match initial_equity {
        None => MetricValue::null(NullReason::NoAccountMarks),
        Some(equity) if equity <= Decimal::ZERO => MetricValue::null(NullReason::ZeroDenominator),
        Some(equity) => ratio_decimal(pre_cost_gross_dec, equity),
    };

    Ok(CostLeakageSummary {
        gross_price_pnl: SignedAmount::new(gross_price_pnl_dec)?,
        explicit_fees: QuoteAmount::new(explicit_fees_dec)?,
        embedded_price_cost_krw: SignedAmount::new(embedded_price_cost_dec)?,
        net_pnl: SignedAmount::new(net_pnl_dec)?,
        total_cost_drag_krw: SignedAmount::new(total_cost_drag_dec)?,
        cost_to_positive_gross_ratio,
        zero_cost_shadow_return,
    })
}

pub(super) fn compute_execution_funnel(model: &ModelLedger) -> ExecutionFunnelSummary {
    let total_signals = usize_u64(model.signals.len());
    let actionable_signals = usize_u64(
        model
            .signals
            .iter()
            .filter(|signal| signal.intended_side.is_some())
            .count(),
    );

    let volume_capped_event_ids: BTreeSet<&OrderId> = model
        .order_events
        .iter()
        .filter(|event| event.reason == ReasonCode::VolumeCap)
        .map(|event| &event.order_id)
        .collect();

    let mut filled_orders = 0_u64;
    let mut volume_capped_orders = 0_u64;
    let mut passive_unpenetrated_orders = 0_u64;
    let mut passive_would_take_orders = 0_u64;
    let mut blocked_orders = 0_u64;
    let mut cancelled_or_expired_orders = 0_u64;

    for order in &model.orders {
        if matches!(
            order.status,
            OrderStatus::Filled | OrderStatus::PartiallyFilled
        ) || order.cumulative_filled_qty.get() > Decimal::ZERO
        {
            filled_orders = filled_orders.saturating_add(1);
        }
        if order.reason == ReasonCode::VolumeCap
            || volume_capped_event_ids.contains(&order.order_id)
        {
            volume_capped_orders = volume_capped_orders.saturating_add(1);
        }
        if order.reason == ReasonCode::PassiveNotPenetrated {
            passive_unpenetrated_orders = passive_unpenetrated_orders.saturating_add(1);
        }
        if order.reason == ReasonCode::WouldTakeOrUnknown {
            passive_would_take_orders = passive_would_take_orders.saturating_add(1);
        }
        if matches!(
            order.reason,
            ReasonCode::CapitalBlocked
                | ReasonCode::RuleBlocked
                | ReasonCode::QuantityRoundedToZero
        ) {
            blocked_orders = blocked_orders.saturating_add(1);
        }
        if matches!(order.status, OrderStatus::Cancelled | OrderStatus::Expired) {
            cancelled_or_expired_orders = cancelled_or_expired_orders.saturating_add(1);
        }
    }

    let fill_conversion_ratio = if actionable_signals == 0 {
        MetricValue::null(NullReason::ZeroDenominator)
    } else {
        MetricValue::value(u64_f64(filled_orders) / u64_f64(actionable_signals))
    };

    ExecutionFunnelSummary {
        total_signals,
        actionable_signals,
        filled_orders,
        volume_capped_orders,
        passive_unpenetrated_orders,
        passive_would_take_orders,
        blocked_orders,
        cancelled_or_expired_orders,
        fill_conversion_ratio,
    }
}

pub(super) fn compute_exit_efficiency(model: &ModelLedger) -> ExitEfficiencySummary {
    let fills_by_id: BTreeMap<&FillId, &FillRecord> = model
        .fills
        .iter()
        .map(|fill| (&fill.fill_id, fill))
        .collect();

    let mut closed_strategy_episodes = 0_u64;
    let mut artificial_terminal_exits = 0_u64;
    let mut profit_giveback_episodes = 0_u64;
    let mut mfe_capture_ratios: Vec<f64> = Vec::new();
    let mut mae_bps_samples: Vec<f64> = Vec::new();
    let bps_scale = Decimal::from(BPS_PER_UNIT);

    for episode in &model.episodes {
        if episode.status != EpisodeStatus::Closed {
            continue;
        }
        if is_artificial_terminal_exit(episode, &fills_by_id) {
            artificial_terminal_exits = artificial_terminal_exits.saturating_add(1);
            continue;
        }

        closed_strategy_episodes = closed_strategy_episodes.saturating_add(1);

        if episode.mfe_amount.get() > Decimal::ZERO
            && let Some(capture) = episode
                .net_realized
                .get()
                .checked_div(episode.mfe_amount.get())
                .and_then(decimal_f64)
        {
            mfe_capture_ratios.push(capture);
        }

        if episode.mfe_amount.get() > episode.fees.get()
            && episode.net_realized.get() < Decimal::ZERO
        {
            profit_giveback_episodes = profit_giveback_episodes.saturating_add(1);
        }

        if episode.start_equity.get() > Decimal::ZERO
            && let Some(mae_bps) = episode
                .mae_amount
                .get()
                .checked_div(episode.start_equity.get())
                .and_then(|fraction| fraction.checked_mul(bps_scale))
                .and_then(decimal_f64)
        {
            mae_bps_samples.push(mae_bps);
        }
    }

    let median_mfe_capture_ratio = median(&mfe_capture_ratios, NullReason::InsufficientSamples);
    let profit_giveback_ratio = if closed_strategy_episodes == 0 {
        MetricValue::null(NullReason::NoClosedEpisodes)
    } else {
        MetricValue::value(u64_f64(profit_giveback_episodes) / u64_f64(closed_strategy_episodes))
    };
    let median_mae_to_initial_equity_bps = if closed_strategy_episodes == 0 {
        MetricValue::null(NullReason::NoClosedEpisodes)
    } else {
        median(&mae_bps_samples, NullReason::InsufficientSamples)
    };

    ExitEfficiencySummary {
        closed_strategy_episodes,
        artificial_terminal_exits,
        median_mfe_capture_ratio,
        profit_giveback_episodes,
        profit_giveback_ratio,
        median_mae_to_initial_equity_bps,
    }
}

fn is_artificial_terminal_exit(
    episode: &EpisodeRecord,
    fills_by_id: &BTreeMap<&FillId, &FillRecord>,
) -> bool {
    episode
        .fill_ids
        .last()
        .and_then(|fill_id| fills_by_id.get(fill_id))
        .map_or(
            episode.exit_reason == Some(ReasonCode::ArtificialTerminalExit),
            |fill| fill.artificial_terminal_exit,
        )
}
