//! Pure causal strategy evaluation context and shared indicator math.
//!
//! Indicator floats are confined to this module and rejected when nonfinite.
//! Every financial target crosses the checked exact [`Weight`] boundary.

pub mod indicators;

use backcraft_contracts::{
    AssetQuantity, BasisPoints, CandleInterval, IndicatorSnapshot, LabError, NUMERIC_TOLERANCE,
    PositionState, PriceKrw, QuoteAmount, ReasonCode, Side, SignedAmount, UtcTimestamp, Weight,
    checked,
};
use indicators::{finite, finite_positive};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

/// Causal execution context snapshot for the active holding episode and any
/// uncommitted order at `decision_time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionContextSnapshot {
    /// Total confirmed fills recorded in the active holding episode.
    pub episode_fill_count: u64,
    /// Confirmed buy fills in the active holding episode (`> 1` indicates scale-in or partial buy fills).
    pub episode_buy_fill_count: u64,
    /// Confirmed sell fills in the active holding episode (`> 0` while `Long` indicates partial liquidation).
    pub episode_sell_fill_count: u64,
    /// Execution price of the most recent fill in the active episode.
    pub last_fill_price: Option<PriceKrw>,
    /// Executed quantity of the most recent fill in the active episode.
    pub last_fill_qty: Option<AssetQuantity>,
    /// Execution timestamp of the most recent fill in the active episode.
    pub last_fill_at: Option<UtcTimestamp>,
    /// Side of the most recent fill in the active episode.
    pub last_fill_side: Option<Side>,
    /// True when an order is still open or partially filled at decision time.
    pub has_pending_order: bool,
    /// Remaining unexecuted quote notional of the pending order (`0` when none).
    pub pending_remaining_notional_krw: QuoteAmount,
    /// True when the pending order has already partially executed.
    pub pending_partially_filled: bool,
}

/// Causal position and account cost-basis snapshot for an open long holding at `decision_time`.
///
/// All quote amounts are in KRW (`QuoteAmount` / `SignedAmount`), unit prices in `PriceKrw`,
/// and average prices are unrounded `Decimal` quotients (`price_basis_krw / actual_qty` and
/// `total_cost_basis_krw / actual_qty`) so accounting identities hold within [`NUMERIC_TOLERANCE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PositionAccountingSnapshot {
    /// Average execution price per held unit excluding entry fees (`price_basis_krw / actual_qty`).
    pub avg_entry_price_krw: PriceKrw,
    /// Average all-in cost price per held unit including allocated entry fees (`total_cost_basis_krw / actual_qty`).
    pub avg_cost_price_krw: PriceKrw,
    /// Remaining execution notional basis of held inventory ($B_{\text{price}}$).
    pub price_basis_krw: QuoteAmount,
    /// Entry fees allocated to the remaining held inventory ($F_{\text{entry}}$).
    pub allocated_entry_fee_krw: QuoteAmount,
    /// Execution price cost (half-spread + slippage + impact + tick rounding) embedded in `price_basis_krw` on remaining inventory.
    pub allocated_entry_embedded_cost_krw: QuoteAmount,
    /// Total cost basis including allocated entry fees ($B_{\text{total}} = B_{\text{price}} + F_{\text{entry}}$).
    pub total_cost_basis_krw: QuoteAmount,
    /// Mark-to-market position value at decision close ($V_{\text{mark}} = Q \times P_{\text{close}}$).
    pub position_value_krw: QuoteAmount,
    /// Gross unrealized `PnL` before fees ($V_{\text{mark}} - B_{\text{price}}$).
    pub gross_unrealized_pnl_krw: SignedAmount,
    /// Net unrealized `PnL` after allocated entry fees ($V_{\text{mark}} - B_{\text{total}}$).
    pub net_unrealized_pnl_krw: SignedAmount,
    /// Estimated market sell execution price at decision close after sell-side spread, slippage, impact, and tick rounding ($P_{\text{exit}}$).
    pub estimated_exit_price_krw: PriceKrw,
    /// Estimated gross liquidation proceeds ($V_{\text{exit}} = Q \times P_{\text{exit}}$).
    pub estimated_exit_notional_krw: QuoteAmount,
    /// Estimated sell fee upon full liquidation at decision close ($F_{\text{exit}}$).
    pub estimated_exit_fee_krw: QuoteAmount,
    /// Estimated sell-side execution price cost upon full liquidation ($C_{\text{exit\_embedded}} = Q \times \max(0, P_{\text{close}} - P_{\text{exit}})$).
    pub estimated_exit_embedded_cost_krw: QuoteAmount,
    /// Estimated net realized `PnL` if the entire position were liquidated at decision close ($(V_{\text{exit}} - F_{\text{exit}}) - B_{\text{total}}$).
    pub estimated_liquidation_net_pnl_krw: SignedAmount,
    /// Account total quote cash (`cash_free_krw + cash_locked_krw`).
    pub cash_total_krw: QuoteAmount,
    /// Account free quote cash.
    pub cash_free_krw: QuoteAmount,
    /// Account reserved/locked quote cash.
    pub cash_locked_krw: QuoteAmount,
    /// Total account or portfolio equity at decision mark.
    pub equity_krw: QuoteAmount,
    /// Cumulative gross realized price `PnL` across the account/slot.
    pub cumulative_realized_pnl_krw: SignedAmount,
    /// Cumulative fees paid across the account/slot.
    pub cumulative_fees_krw: QuoteAmount,
}

/// Causal market and venue rule snapshot at `decision_time`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MarketContextSnapshot {
    /// Confirmed completed decision bar close price.
    pub decision_close_krw: PriceKrw,
    /// Minimum order notional in KRW under active market rules.
    pub min_order_notional_krw: QuoteAmount,
    /// Lot/quantity step under active market rules.
    pub quantity_step: AssetQuantity,
    /// Effective tick size at `decision_close_krw`.
    pub tick_size_krw: PriceKrw,
    /// Effective taker sell fee in basis points.
    pub sell_fee_bps: BasisPoints,
    /// Effective taker buy fee in basis points.
    pub buy_fee_bps: BasisPoints,
    /// Whether the market is tradable at `decision_time`.
    pub tradable: bool,
}

/// Actual filled holding context supplied by execution/accounting.
///
/// Strategy evaluation never converts an unfilled signal into inventory.
#[derive(Debug, Clone, Copy)]
pub struct PositionView {
    pub actual_qty: AssetQuantity,
    pub actual_weight: Weight,
    pub episode_opened_at: Option<UtcTimestamp>,
    pub held_decision_bars: Option<u64>,
    pub execution: Option<ExecutionContextSnapshot>,
    pub accounting: Option<PositionAccountingSnapshot>,
    pub market: Option<MarketContextSnapshot>,
}

impl PositionView {
    /// Construct a zero-inventory cash position view.
    ///
    /// # Errors
    /// Propagates contract constructor errors if zero invariants fail.
    pub fn cash() -> Result<Self, LabError> {
        Ok(Self {
            actual_qty: AssetQuantity::new(Decimal::ZERO)?,
            actual_weight: Weight::ZERO,
            episode_opened_at: None,
            held_decision_bars: None,
            execution: None,
            accounting: None,
            market: None,
        })
    }

    /// Construct a basic position view without execution/accounting/market sub-contexts.
    #[must_use]
    pub const fn basic(
        actual_qty: AssetQuantity,
        actual_weight: Weight,
        episode_opened_at: Option<UtcTimestamp>,
        held_decision_bars: Option<u64>,
    ) -> Self {
        Self {
            actual_qty,
            actual_weight,
            episode_opened_at,
            held_decision_bars,
            execution: None,
            accounting: None,
            market: None,
        }
    }

    pub(crate) fn state(self, decision_time: UtcTimestamp) -> Result<PositionState, LabError> {
        let holding = self.actual_qty.get() > Decimal::ZERO;
        if holding {
            if self.actual_weight.get() == Decimal::ZERO
                || self.episode_opened_at.is_none()
                || self.held_decision_bars.is_none()
            {
                return Err(LabError::InvalidConfig(
                    "filled position requires positive actual weight and episode context".into(),
                ));
            }
            if self
                .episode_opened_at
                .is_some_and(|opened| opened > decision_time)
            {
                return Err(LabError::InvalidConfig(
                    "episode opens after decision time".into(),
                ));
            }
            if let Some(acc) = self.accounting {
                self.validate_accounting_snapshot(&acc)?;
            }
            Ok(PositionState::Long)
        } else {
            if self.actual_weight.get() != Decimal::ZERO
                || self.episode_opened_at.is_some()
                || self.held_decision_bars.is_some()
                || self.accounting.is_some()
            {
                return Err(LabError::InvalidConfig(
                    "cash position cannot carry weight, episode, or position accounting context"
                        .into(),
                ));
            }
            Ok(PositionState::Cash)
        }
    }

    fn validate_accounting_snapshot(
        self,
        acc: &PositionAccountingSnapshot,
    ) -> Result<(), LabError> {
        let qty = self.actual_qty.get();
        let price_basis = acc.price_basis_krw.get();
        let entry_fee = acc.allocated_entry_fee_krw.get();
        let total_basis = acc.total_cost_basis_krw.get();
        let pos_value = acc.position_value_krw.get();
        let equity = acc.equity_krw.get();
        if price_basis <= Decimal::ZERO || total_basis < price_basis || equity <= Decimal::ZERO {
            return Err(LabError::AccountingInvariant(
                "filled position accounting requires positive basis and equity".into(),
            ));
        }
        let expected_total_basis =
            checked::add(price_basis, entry_fee, "position total cost basis")?;
        if checked::sub(expected_total_basis, total_basis, "total basis residual")?.abs()
            > NUMERIC_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(
                "total_cost_basis_krw does not equal price_basis_krw + allocated_entry_fee_krw"
                    .into(),
            ));
        }
        let reconstructed_price_basis = checked::mul(
            acc.avg_entry_price_krw.get(),
            qty,
            "reconstructed price basis",
        )?;
        if checked::sub(
            reconstructed_price_basis,
            price_basis,
            "avg entry price basis residual",
        )?
        .abs()
            > NUMERIC_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(
                "avg_entry_price_krw * actual_qty does not reconcile with price_basis_krw".into(),
            ));
        }
        let reconstructed_total_basis = checked::mul(
            acc.avg_cost_price_krw.get(),
            qty,
            "reconstructed total basis",
        )?;
        if checked::sub(
            reconstructed_total_basis,
            total_basis,
            "avg cost price basis residual",
        )?
        .abs()
            > NUMERIC_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(
                "avg_cost_price_krw * actual_qty does not reconcile with total_cost_basis_krw"
                    .into(),
            ));
        }
        Self::validate_cash_and_pnl_reconciliation(
            acc,
            self.actual_weight.get(),
            price_basis,
            total_basis,
            pos_value,
            equity,
        )
    }

    fn validate_cash_and_pnl_reconciliation(
        acc: &PositionAccountingSnapshot,
        actual_weight: Decimal,
        price_basis: Decimal,
        total_basis: Decimal,
        pos_value: Decimal,
        equity: Decimal,
    ) -> Result<(), LabError> {
        let expected_cash_total = checked::add(
            acc.cash_free_krw.get(),
            acc.cash_locked_krw.get(),
            "cash total check",
        )?;
        if checked::sub(
            expected_cash_total,
            acc.cash_total_krw.get(),
            "cash total residual",
        )?
        .abs()
            > NUMERIC_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(
                "cash_free_krw + cash_locked_krw does not equal cash_total_krw".into(),
            ));
        }
        let slot_cash_plus_pos =
            checked::add(acc.cash_total_krw.get(), pos_value, "cash plus position")?;
        if slot_cash_plus_pos > checked::add(equity, NUMERIC_TOLERANCE, "equity upper bound")? {
            return Err(LabError::AccountingInvariant(
                "cash_total_krw + position_value_krw exceeds equity_krw".into(),
            ));
        }
        let expected_weight = checked::div(pos_value, equity, "expected actual weight")?;
        if checked::sub(expected_weight, actual_weight, "actual weight residual")?.abs()
            > NUMERIC_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(
                "position_value_krw / equity_krw does not match actual_weight".into(),
            ));
        }
        let expected_gross_unrealized =
            checked::sub(pos_value, price_basis, "expected gross unrealized")?;
        if checked::sub(
            expected_gross_unrealized,
            acc.gross_unrealized_pnl_krw.get(),
            "gross unrealized residual",
        )?
        .abs()
            > NUMERIC_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(
                "gross_unrealized_pnl_krw does not reconcile with position_value_krw - price_basis_krw"
                    .into(),
            ));
        }
        let expected_net_unrealized =
            checked::sub(pos_value, total_basis, "expected net unrealized")?;
        if checked::sub(
            expected_net_unrealized,
            acc.net_unrealized_pnl_krw.get(),
            "net unrealized residual",
        )?
        .abs()
            > NUMERIC_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(
                "net_unrealized_pnl_krw does not reconcile with position_value_krw - total_cost_basis_krw"
                    .into(),
            ));
        }
        let expected_liquidation_net = checked::sub(
            checked::sub(
                acc.estimated_exit_notional_krw.get(),
                acc.estimated_exit_fee_krw.get(),
                "net exit proceeds",
            )?,
            total_basis,
            "expected liquidation net pnl",
        )?;
        if checked::sub(
            expected_liquidation_net,
            acc.estimated_liquidation_net_pnl_krw.get(),
            "liquidation net pnl residual",
        )?
        .abs()
            > NUMERIC_TOLERANCE
        {
            return Err(LabError::AccountingInvariant(
                "estimated_liquidation_net_pnl_krw does not reconcile with exit proceeds minus total_cost_basis_krw"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// Complete pure output for one post-warmup decision bar.
#[derive(Debug, Clone)]
#[cfg_attr(not(any(test, feature = "test-support")), non_exhaustive)]
pub struct StrategyEvaluation {
    pub decision_time: UtcTimestamp,
    pub state_before: PositionState,
    pub state_after: PositionState,
    pub raw_target_weight: Weight,
    pub constrained_target_weight: Weight,
    pub reasons: Vec<ReasonCode>,
    pub indicators: IndicatorSnapshot,
    pub policy_ref: Option<backcraft_contracts::PolicyRevisionRef>,
    pub policy_trace: Option<backcraft_contracts::PolicyTrace>,
}

pub(crate) fn annualize(sigma: f64, interval: CandleInterval) -> Result<f64, LabError> {
    let interval_seconds = i32::try_from(interval.duration().num_seconds()).map_err(|_| {
        LabError::InvalidConfig("strategy interval seconds exceed i32 range".to_owned())
    })?;
    let bars_per_year = 365.25 * 24.0 * 60.0 * 60.0 / f64::from(interval_seconds);
    let annual = sigma * bars_per_year.sqrt();
    finite(annual, "annualized volatility")?;
    Ok(annual)
}

pub(crate) fn decimal_f64(value: Decimal, label: &str) -> Result<f64, LabError> {
    let value = value.to_f64().ok_or_else(|| {
        LabError::DataCorrupt(format!("{label} cannot be represented as finite f64"))
    })?;
    finite_positive(value, label)?;
    Ok(value)
}
