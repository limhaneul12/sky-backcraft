//! Position, episode-accounting and execution-context operand state.

use super::{
    EvalAccountingValues, EvalExecutionValues, RulesEvaluator, nonnegative_decimal_f64,
    signed_decimal_f64,
};
use crate::strategy::indicators::finite;
use crate::strategy::{PositionView, decimal_f64};
use backcraft_contracts::{CandleObservation, LabError, PositionState, UtcTimestamp, checked};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(super) struct EpisodePriceState {
    opened_at: Option<UtcTimestamp>,
    entry_close: f64,
    peak_close: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(super) struct EpisodeAccountingState {
    opened_at: Option<UtcTimestamp>,
    peak_close: f64,
    trough_close: f64,
    peak_cost_return_bps: f64,
    peak_liquidation_net_pnl_krw: f64,
    peak_liquidation_return_bps: f64,
    last_qty: Decimal,
    last_avg_entry_price: f64,
}

impl EpisodeAccountingState {
    #[allow(
        clippy::too_many_arguments,
        reason = "watermark progression requires prior state, position identity/qty, and current bar accounting metrics"
    )]
    fn advance(
        prior: Option<Self>,
        opened_at: Option<UtcTimestamp>,
        actual_qty: Decimal,
        close: f64,
        avg_entry_price: f64,
        total_cost_basis_krw: f64,
        cost_return_bps: f64,
        liquidation_net_pnl_krw: f64,
        liquidation_net_return_bps: f64,
    ) -> Result<Self, LabError> {
        let (
            peak_close,
            trough_close,
            peak_cost_return_bps,
            peak_liquidation_net_pnl_krw,
            peak_liquidation_return_bps,
        ) = match prior {
            Some(existing)
                if existing.opened_at == opened_at
                    && existing.peak_close > 0.0
                    && existing.trough_close > 0.0 =>
            {
                let peak_close = existing.peak_close.max(close);
                let trough_close = existing.trough_close.min(close);
                let recomputed_peak_cost_ret =
                    ((peak_close - avg_entry_price) / avg_entry_price) * 10_000.0;
                let peak_cost_ret =
                    if (existing.last_avg_entry_price - avg_entry_price).abs() <= 1e-9 {
                        existing.peak_cost_return_bps.max(cost_return_bps)
                    } else {
                        recomputed_peak_cost_ret.max(cost_return_bps)
                    };
                let scaled_prior_peak_liq_pnl =
                    if existing.last_qty > Decimal::ZERO && actual_qty < existing.last_qty {
                        let ratio = decimal_f64(
                            checked::div(
                                actual_qty,
                                existing.last_qty,
                                "partial sell watermark scale ratio",
                            )?,
                            "partial sell watermark scale ratio",
                        )?;
                        existing.peak_liquidation_net_pnl_krw * ratio
                    } else {
                        existing.peak_liquidation_net_pnl_krw
                    };
                let peak_liq_pnl = scaled_prior_peak_liq_pnl.max(liquidation_net_pnl_krw);
                let peak_liq_ret = ((peak_liq_pnl / total_cost_basis_krw) * 10_000.0)
                    .max(liquidation_net_return_bps);
                (
                    peak_close,
                    trough_close,
                    peak_cost_ret,
                    peak_liq_pnl,
                    peak_liq_ret,
                )
            }
            _ => (
                close,
                close,
                cost_return_bps,
                liquidation_net_pnl_krw,
                liquidation_net_return_bps,
            ),
        };
        finite(peak_close, "policy episode peak close")?;
        finite(trough_close, "policy episode trough close")?;
        finite(peak_cost_return_bps, "policy peak cost return bps")?;
        finite(
            peak_liquidation_net_pnl_krw,
            "policy peak liquidation net pnl krw",
        )?;
        finite(
            peak_liquidation_return_bps,
            "policy peak liquidation return bps",
        )?;
        Ok(Self {
            opened_at,
            peak_close,
            trough_close,
            peak_cost_return_bps,
            peak_liquidation_net_pnl_krw,
            peak_liquidation_return_bps,
            last_qty: actual_qty,
            last_avg_entry_price: avg_entry_price,
        })
    }
}

impl RulesEvaluator {
    #[allow(
        clippy::large_types_passed_by_value,
        reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
    )]
    pub(super) fn update_position_prices(
        &mut self,
        close: f64,
        position: PositionView,
        actual_state: PositionState,
    ) -> Result<(f64, f64, f64), LabError> {
        if close <= 0.0 {
            return Err(LabError::DataCorrupt(
                "policy observation close must be positive".into(),
            ));
        }
        match actual_state {
            PositionState::Cash => {
                self.last_cash_close = Some(close);
                self.episode_prices = None;
                Ok((0.0, 0.0, 0.0))
            }
            PositionState::Long => {
                let (entry_close, peak_close) = match self.episode_prices {
                    Some(existing)
                        if existing.opened_at == position.episode_opened_at
                            && existing.entry_close > 0.0
                            && existing.peak_close > 0.0 =>
                    {
                        (existing.entry_close, existing.peak_close.max(close))
                    }
                    _ => {
                        let entry = self.last_cash_close.filter(|v| *v > 0.0).unwrap_or(close);
                        (entry, entry.max(close))
                    }
                };
                self.episode_prices = Some(EpisodePriceState {
                    opened_at: position.episode_opened_at,
                    entry_close,
                    peak_close,
                });
                let unrealized_return_bps = ((close - entry_close) / entry_close) * 10_000.0;
                let trailing_drawdown_bps =
                    (((peak_close - close) / peak_close) * 10_000.0).max(0.0);
                finite(entry_close, "policy entry price")?;
                finite(unrealized_return_bps, "policy unrealized return bps")?;
                finite(trailing_drawdown_bps, "policy trailing drawdown bps")?;
                Ok((entry_close, unrealized_return_bps, trailing_drawdown_bps))
            }
        }
    }

    #[allow(
        clippy::large_types_passed_by_value,
        reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
    )]
    pub(super) fn update_episode_accounting(
        &mut self,
        close: f64,
        position: PositionView,
        actual_state: PositionState,
    ) -> Result<Option<EvalAccountingValues>, LabError> {
        if !self.program.uses_accounting_operands() || actual_state == PositionState::Cash {
            self.episode_accounting = None;
            return Ok(None);
        }
        let Some(acc) = position.accounting else {
            return Err(LabError::InvalidConfig(
                "policy references position accounting operands while Long, but PositionAccountingSnapshot is absent"
                    .into(),
            ));
        };
        let avg_entry_price = decimal_f64(acc.avg_entry_price_krw.get(), "policy avg entry price")?;
        let avg_cost_price = decimal_f64(acc.avg_cost_price_krw.get(), "policy avg cost price")?;
        let cost_basis_krw = decimal_f64(acc.price_basis_krw.get(), "policy cost basis krw")?;
        let allocated_entry_fee_krw = nonnegative_decimal_f64(
            acc.allocated_entry_fee_krw.get(),
            "policy allocated entry fee krw",
        )?;
        let total_cost_basis_krw = decimal_f64(
            acc.total_cost_basis_krw.get(),
            "policy total cost basis krw",
        )?;
        let gross_unrealized_pnl_krw = signed_decimal_f64(
            acc.gross_unrealized_pnl_krw.get(),
            "policy gross unrealized pnl krw",
        )?;
        let net_unrealized_pnl_krw = signed_decimal_f64(
            acc.net_unrealized_pnl_krw.get(),
            "policy net unrealized pnl krw",
        )?;
        let liquidation_net_pnl_krw = signed_decimal_f64(
            acc.estimated_liquidation_net_pnl_krw.get(),
            "policy liquidation net pnl krw",
        )?;
        let round_trip_cost_krw = Self::round_trip_cost_krw(&acc)?;
        let cost_return_bps = ((close - avg_entry_price) / avg_entry_price) * 10_000.0;
        let net_unrealized_return_bps = (net_unrealized_pnl_krw / total_cost_basis_krw) * 10_000.0;
        let liquidation_net_return_bps =
            (liquidation_net_pnl_krw / total_cost_basis_krw) * 10_000.0;
        let round_trip_cost_bps = (round_trip_cost_krw / total_cost_basis_krw) * 10_000.0;
        finite(cost_return_bps, "policy cost return bps")?;
        finite(
            net_unrealized_return_bps,
            "policy net unrealized return bps",
        )?;
        finite(
            liquidation_net_return_bps,
            "policy liquidation net return bps",
        )?;
        finite(round_trip_cost_bps, "policy round trip cost bps")?;

        let next_state = EpisodeAccountingState::advance(
            self.episode_accounting,
            position.episode_opened_at,
            position.actual_qty.get(),
            close,
            avg_entry_price,
            total_cost_basis_krw,
            cost_return_bps,
            liquidation_net_pnl_krw,
            liquidation_net_return_bps,
        )?;
        let cost_trailing_drawdown_bps =
            (next_state.peak_cost_return_bps - cost_return_bps).max(0.0);
        finite(
            cost_trailing_drawdown_bps,
            "policy cost trailing drawdown bps",
        )?;
        self.episode_accounting = Some(next_state);

        Ok(Some(EvalAccountingValues {
            avg_entry_price,
            avg_cost_price,
            cost_basis_krw,
            allocated_entry_fee_krw,
            total_cost_basis_krw,
            cost_return_bps,
            gross_unrealized_pnl_krw,
            net_unrealized_pnl_krw,
            net_unrealized_return_bps,
            liquidation_net_pnl_krw,
            liquidation_net_return_bps,
            round_trip_cost_krw,
            round_trip_cost_bps,
            episode_peak_close: next_state.peak_close,
            episode_trough_close: next_state.trough_close,
            peak_cost_return_bps: next_state.peak_cost_return_bps,
            cost_trailing_drawdown_bps,
            peak_liquidation_net_pnl_krw: next_state.peak_liquidation_net_pnl_krw,
            peak_liquidation_return_bps: next_state.peak_liquidation_return_bps,
        }))
    }

    fn round_trip_cost_krw(
        acc: &crate::strategy::PositionAccountingSnapshot,
    ) -> Result<f64, LabError> {
        let round_trip_fees_dec = checked::add(
            acc.allocated_entry_fee_krw.get(),
            acc.estimated_exit_fee_krw.get(),
            "round trip fees",
        )?;
        let round_trip_embedded_dec = checked::add(
            acc.allocated_entry_embedded_cost_krw.get(),
            acc.estimated_exit_embedded_cost_krw.get(),
            "round trip embedded cost",
        )?;
        let round_trip_cost_dec = checked::add(
            round_trip_fees_dec,
            round_trip_embedded_dec,
            "round trip total cost",
        )?;
        nonnegative_decimal_f64(round_trip_cost_dec, "policy round trip cost krw")
    }

    #[allow(
        clippy::large_types_passed_by_value,
        reason = "PositionView is stack-only Copy to avoid per-bar heap allocations"
    )]
    pub(super) fn update_episode_execution(
        &self,
        observation: &CandleObservation,
        position: PositionView,
        actual_state: PositionState,
        close_price: f64,
    ) -> Result<Option<EvalExecutionValues>, LabError> {
        if !self.program.uses_execution_operands() {
            return Ok(None);
        }
        match (actual_state, position.execution) {
            (PositionState::Cash, _) => Ok(None),
            (PositionState::Long, None) => Err(LabError::InvalidConfig(
                "policy references position execution operands while Long, but ExecutionContextSnapshot is absent"
                    .into(),
            )),
            (PositionState::Long, Some(exec)) => {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "episode fill count fits exact f64 up to 2^53 fills"
                )]
                let episode_fill_count = exec.episode_fill_count as f64;
                finite(episode_fill_count, "policy episode fill count")?;
                let (last_fill_price, move_since_last_fill_bps) = match exec.last_fill_price {
                    Some(price) => {
                        let lfp = decimal_f64(price.get(), "policy last fill price")?;
                        if lfp <= 0.0 {
                            return Err(LabError::DataCorrupt(
                                "policy last fill price must be positive".into(),
                            ));
                        }
                        let move_bps = ((close_price - lfp) / lfp) * 10_000.0;
                        finite(move_bps, "policy move since last fill bps")?;
                        (lfp, move_bps)
                    }
                    None => (0.0, 0.0),
                };
                let seconds_since_last_fill = match exec.last_fill_at {
                    Some(at) => {
                        if at > observation.candle.close_time_utc {
                            return Err(LabError::DataCorrupt(
                                "policy last fill timestamp cannot be after observation close"
                                    .into(),
                            ));
                        }
                        let secs = observation
                            .candle
                            .close_time_utc
                            .0
                            .signed_duration_since(at.0)
                            .num_seconds();
                        #[expect(
                            clippy::cast_precision_loss,
                            reason = "seconds since last fill fits exact f64 up to 2^53 seconds"
                        )]
                        let val = secs as f64;
                        finite(val, "policy seconds since last fill")?;
                        val
                    }
                    None => 0.0,
                };
                Ok(Some(EvalExecutionValues {
                    episode_fill_count,
                    last_fill_price,
                    seconds_since_last_fill,
                    move_since_last_fill_bps,
                }))
            }
        }
    }

    pub(super) fn held_seconds(
        actual_state: PositionState,
        episode_opened_at: Option<UtcTimestamp>,
        close_time_utc: UtcTimestamp,
    ) -> Result<f64, LabError> {
        match (actual_state, episode_opened_at) {
            (PositionState::Long, Some(opened_at)) => {
                let secs = close_time_utc
                    .0
                    .signed_duration_since(opened_at.0)
                    .num_seconds()
                    .max(0);
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "holding duration in seconds fits exact f64 up to 2^53 seconds"
                )]
                let value = secs as f64;
                finite(value, "policy held seconds")?;
                Ok(value)
            }
            _ => Ok(0.0),
        }
    }
}
