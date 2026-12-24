//! Terminal accounting of a portfolio run: per-market attribution, totals,
//! drawdown, final reconciliation and same-period benchmarks.

use super::{MarketSlot, RunnerState, SharedCash, close_at, mark_state};
use backcraft_contracts::checked::{
    add as checked_add, div as checked_div, mul as checked_mul, sub as checked_sub,
};
use backcraft_contracts::{
    BenchmarkDrawdownMethod, BenchmarkKind, BenchmarkResult, DatasetSnapshot, LabError, MarketId,
    PortfolioAttribution, PortfolioLedger, PortfolioSpec, PortfolioTotals, QuoteAmount,
    ResolvedPlan, UtcTimestamp, Weight,
};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

pub(super) fn attribution(
    slots: &[MarketSlot],
    terminal_time: UtcTimestamp,
) -> Result<Vec<PortfolioAttribution>, LabError> {
    slots
        .iter()
        .map(|slot| {
            let close = close_at(slot, terminal_time)?;
            let unrealized = checked_sub(
                checked_mul(slot.qty, close, "terminal value")?,
                slot.price_basis,
                "terminal unrealized",
            )?;
            Ok(PortfolioAttribution {
                market: slot.market.clone(),
                strategy: slot.strategy_kind,
                buy_notional: QuoteAmount::new(slot.buy_notional)?,
                sell_notional: QuoteAmount::new(slot.sell_notional)?,
                fees: QuoteAmount::new(slot.fees)?,
                realized_pnl: backcraft_contracts::SignedAmount::new(slot.realized)?,
                unrealized_pnl: backcraft_contracts::SignedAmount::new(unrealized)?,
                closed_trades: slot.closed_trades,
                max_weight_seen: Weight::new(slot.max_weight_seen)?,
                exposure_seconds: slot.exposure_seconds,
            })
        })
        .collect()
}

pub(super) fn totals(
    slots: &[MarketSlot],
    cash: &SharedCash,
    state: &RunnerState,
    terminal_time: UtcTimestamp,
) -> Result<PortfolioTotals, LabError> {
    let marked = mark_state(slots, cash.total, terminal_time)?;
    let max_drawdown = maximum_drawdown(
        state
            .marks
            .iter()
            .map(|mark| mark.equity.get())
            .chain(std::iter::once(marked.equity)),
    )?;
    let gross = slots
        .iter()
        .map(|slot| slot.buy_notional + slot.sell_notional)
        .sum::<Decimal>();
    let mut rejection_reasons = BTreeMap::new();
    for rejection in &state.rejections {
        let key = serde_json::to_value(rejection.reason)?
            .as_str()
            .unwrap_or_default()
            .to_string();
        rejection_reasons
            .entry(key)
            .and_modify(|count: &mut u64| *count = count.saturating_add(1))
            .or_insert(1_u64);
    }
    Ok(PortfolioTotals {
        terminal_equity: QuoteAmount::new(marked.equity)?,
        total_return: if cash.initial.is_zero() {
            Decimal::ZERO
        } else {
            checked_div(
                checked_sub(marked.equity, cash.initial, "total return")?,
                cash.initial,
                "total return",
            )?
        },
        max_drawdown: Weight::new(max_drawdown)?,
        turnover: if cash.initial.is_zero() {
            Decimal::ZERO
        } else {
            checked_div(gross, cash.initial, "turnover")?
        },
        total_fees: QuoteAmount::new(slots.iter().map(|slot| slot.fees).sum::<Decimal>())?,
        price_cost_drag: backcraft_contracts::SignedAmount::new(
            state
                .fills
                .iter()
                .map(|fill| fill.price_cost.get())
                .sum::<Decimal>(),
        )?,
        exposure_seconds: state.portfolio_exposure_seconds,
        rejected_signals: u64::try_from(state.rejections.len())
            .map_err(|_| LabError::ResourceLimit("rejection count overflow".into()))?,
        rejection_reasons,
    })
}

pub(super) fn maximum_drawdown(
    equities: impl IntoIterator<Item = Decimal>,
) -> Result<Decimal, LabError> {
    let mut peak = Decimal::ZERO;
    let mut maximum = Decimal::ZERO;
    for equity in equities {
        if equity >= peak {
            peak = equity;
            continue;
        }
        if peak.is_zero() {
            continue;
        }
        let drawdown = checked_div(
            checked_sub(peak, equity, "max drawdown")?,
            peak,
            "max drawdown",
        )?;
        maximum = maximum.max(drawdown);
    }
    Ok(maximum)
}

/// Final reconciliation: cash bounds, position bounds and the aggregate
/// identity between the terminal equity and the accumulated facts.
pub(super) fn reconcile(slots: &[MarketSlot], cash: &SharedCash) -> Result<(), LabError> {
    if cash.total < Decimal::ZERO || cash.reserved < Decimal::ZERO || cash.reserved > cash.total {
        return Err(LabError::AccountingInvariant(format!(
            "portfolio cash invariants violated at reconciliation: total={}, reserved={}",
            cash.total, cash.reserved
        )));
    }
    for slot in slots {
        if slot.qty < Decimal::ZERO || slot.price_basis < Decimal::ZERO {
            return Err(LabError::AccountingInvariant(format!(
                "portfolio position invariants violated for {}: qty={}, basis={}",
                slot.market, slot.qty, slot.price_basis
            )));
        }
        if slot.qty.is_zero() != slot.price_basis.is_zero() {
            return Err(LabError::AccountingInvariant(format!(
                "portfolio quantity and basis disagree for {}: qty={}, basis={}",
                slot.market, slot.qty, slot.price_basis
            )));
        }
    }
    Ok(())
}

/// Entry open and held-position closes of one market at the run's mark times.
///
/// The position is bought at the first execution open at or after the plan
/// start and valued at the close of the execution bar ending at each mark
/// time after the start, so the benchmark samples exactly the instants the
/// run's own equity and drawdown sample. The last mark must be the plan end.
fn benchmark_close_path(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    market: &MarketId,
    mark_times: &[UtcTimestamp],
) -> Result<(Decimal, Vec<Decimal>), LabError> {
    let bars = backcraft_engine::engine::observations_for_range(
        datasets,
        market,
        plan.spec.execution_resolution,
        None,
    )?;
    let first_open = bars
        .get(bars.partition_point(|bar| bar.candle.open_time_utc < plan.spec.range.start()))
        .map(|bar| bar.candle.open.get())
        .ok_or_else(|| LabError::DataGap("benchmark first open missing".into()))?;
    if mark_times.last() != Some(&plan.spec.range.end()) {
        return Err(LabError::DataGap(
            "benchmark needs the run's terminal mark at the plan end".into(),
        ));
    }
    let closes = mark_times
        .iter()
        .filter(|time| **time > plan.spec.range.start())
        .map(|time| {
            bars.binary_search_by_key(time, |bar| bar.candle.close_time_utc)
                .map(|index| bars[index].candle.close.get())
                .map_err(|_| {
                    LabError::DataGap(format!("benchmark close for {market} missing at {time}"))
                })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    Ok((first_open, closes))
}

/// Same-period benchmarks for one portfolio run: cash, per-market buy-and-hold
/// and an equal-weight static allocation. Gross price paths, no cost model.
/// Each drawdown is the largest peak-to-later-trough loss of the held value,
/// starting from the initial cash and valued at the run's own mark times, so
/// it is sampled exactly like the run's drawdown.
///
/// # Errors
/// Rejects missing boundary bars, a ledger without its terminal mark or
/// arithmetic failures.
pub fn portfolio_benchmarks(
    plan: &ResolvedPlan,
    datasets: &[DatasetSnapshot],
    spec: &PortfolioSpec,
    ledger: &PortfolioLedger,
) -> Result<Vec<BenchmarkResult>, LabError> {
    let method = Some(BenchmarkDrawdownMethod::HeldValueAtStrategyMarks);
    let mark_times: Vec<UtcTimestamp> = ledger.marks.iter().map(|mark| mark.time).collect();
    let initial = spec.initial_cash.get();
    let mut results = vec![BenchmarkResult {
        kind: BenchmarkKind::Cash,
        market: None,
        terminal_equity: QuoteAmount::new(initial)?,
        total_return: Decimal::ZERO,
        max_drawdown: Weight::new(Decimal::ZERO)?,
        drawdown_method: method,
    }];
    for asset in &spec.assets {
        let (first_open, closes) =
            benchmark_close_path(plan, datasets, &asset.market, &mark_times)?;
        let qty = checked_div(initial, first_open, "benchmark quantity")?;
        let equities = closes
            .iter()
            .map(|close| checked_mul(qty, *close, "benchmark equity"))
            .collect::<Result<Vec<_>, LabError>>()?;
        let terminal = equities
            .last()
            .copied()
            .ok_or_else(|| LabError::DataGap("benchmark terminal close missing".into()))?;
        let drawdown = maximum_drawdown(std::iter::once(initial).chain(equities))?;
        results.push(BenchmarkResult {
            kind: BenchmarkKind::BuyAndHold,
            market: Some(asset.market.clone()),
            terminal_equity: QuoteAmount::new(terminal)?,
            total_return: checked_div(
                checked_sub(terminal, initial, "benchmark return")?,
                initial,
                "benchmark return",
            )?,
            max_drawdown: Weight::new(drawdown)?,
            drawdown_method: method,
        });
    }
    let asset_count = u64::try_from(spec.assets.len())
        .map_err(|_| LabError::ResourceLimit("asset count overflow".into()))?;
    if asset_count > 0 {
        let per_asset = checked_div(initial, Decimal::from(asset_count), "static split")?;
        // Every market is valued at the same mark times, so paths add by index.
        let mut equities: Vec<Decimal> = Vec::new();
        for asset in &spec.assets {
            let (first_open, closes) =
                benchmark_close_path(plan, datasets, &asset.market, &mark_times)?;
            let qty = checked_div(per_asset, first_open, "static quantity")?;
            equities.resize(closes.len(), Decimal::ZERO);
            for (equity, close) in equities.iter_mut().zip(&closes) {
                *equity = checked_add(
                    *equity,
                    checked_mul(qty, *close, "static equity")?,
                    "static equity",
                )?;
            }
        }
        let terminal = equities
            .last()
            .copied()
            .ok_or_else(|| LabError::DataGap("static benchmark close missing".into()))?;
        results.push(BenchmarkResult {
            kind: BenchmarkKind::StaticAllocation,
            market: None,
            terminal_equity: QuoteAmount::new(terminal)?,
            total_return: checked_div(
                checked_sub(terminal, initial, "static return")?,
                initial,
                "static return",
            )?,
            max_drawdown: Weight::new(maximum_drawdown(std::iter::once(initial).chain(equities))?)?,
            drawdown_method: method,
        });
    }
    Ok(results)
}
