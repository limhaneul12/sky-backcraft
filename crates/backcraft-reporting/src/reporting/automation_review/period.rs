//! Bounded-memory streaming accounting fold for period review and bounded daily debriefs.
//!
//! Shares the exact weighted-average cost basis, fee residual, receipt-order ambiguity, and
//! unpriced-release rules with whole-session `accounting::calculate` so multi-day period
//! totals telescope to the whole-session report without loading whole sessions into RAM.

use super::{DailyAccountingProjection, corrupt, metric, overflow};
use backcraft_contracts::{
    AssetQuantity, AutomationPeriodCarryForwardState, AutomationReviewMetric,
    AutomationReviewOpeningInventory, AutomationReviewPositionRelease, AutomationSide,
    CandleObservation, ContentHash, LabError, ObservationId, PriceKrw, QuoteAmount, SignedAmount,
    UtcTimestamp,
};
use rust_decimal::Decimal;
use std::collections::BTreeMap;

pub(crate) const RELEASED_UNPRICED: &str = super::accounting::RELEASED_UNPRICED;
pub(crate) const UNCERTAIN_ORDER: &str = "FILL_RECEIPT_ORDER_UNCERTAIN";
const OPENING_INVENTORY_COST_UNKNOWN: &str = "OPENING_INVENTORY_COST_UNKNOWN";
const OPENING_INVENTORY_UNVERIFIED: &str = "OPENING_INVENTORY_UNVERIFIED";
const UNRECONCILED_COVERAGE: &str = "UNRECONCILED_ORDER_OR_FILL_COVERAGE";
const NO_MARK_AFTER_FILL: &str = "NO_SAVED_COMPLETED_MARK_STRICTLY_AFTER_LAST_FILL";

fn add(a: Decimal, b: Decimal) -> Result<Decimal, LabError> {
    a.checked_add(b).ok_or_else(overflow)
}

fn sub(a: Decimal, b: Decimal) -> Result<Decimal, LabError> {
    a.checked_sub(b).ok_or_else(overflow)
}

fn mul(a: Decimal, b: Decimal) -> Result<Decimal, LabError> {
    a.checked_mul(b).ok_or_else(overflow)
}

/// One fill fact fed into [`PeriodAccountingFold`] in canonical execution order
/// `(stored_trade_time_utc, receipt_sequence, recorded_at_utc)`.
#[derive(Debug, Clone, Copy)]
pub struct PeriodFillStep {
    pub side: AutomationSide,
    pub volume: Decimal,
    pub funds_krw: Decimal,
    pub allocated_fee_krw: Decimal,
    pub stored_trade_time_utc: UtcTimestamp,
    pub recorded_at_utc: UtcTimestamp,
    pub receipt_sequence: Option<u64>,
    pub receipt_order_inferred: bool,
}

/// Boundary coverage flags for one cutoff (`before_start` or `by_end`).
#[derive(Debug, Clone, Copy, Default)]
pub struct PeriodBoundaryFlags {
    pub unresolved: bool,
    pub nonzero_fee: bool,
}

/// Boundary evidence supplied when finalizing [`PeriodAccountingFold`].
#[derive(Debug, Clone, Copy)]
pub struct PeriodFoldCompletion<'a> {
    pub before_start: PeriodBoundaryFlags,
    pub by_end: PeriodBoundaryFlags,
    pub releases_before_start: &'a [AutomationReviewPositionRelease],
    pub releases_in_period: &'a [AutomationReviewPositionRelease],
    pub start_mark: Option<&'a CandleObservation>,
    pub end_mark: Option<&'a CandleObservation>,
}

/// Finalized period accounting state for bounded period reviews.
#[derive(Debug, Clone)]
pub struct PeriodFoldOutcome {
    pub opening_state: AutomationPeriodCarryForwardState,
    pub closing_state: AutomationPeriodCarryForwardState,
    pub buy_funds_krw: QuoteAmount,
    pub sell_funds_krw: QuoteAmount,
    pub paid_fees_krw: Option<QuoteAmount>,
    pub net_quote_cashflow_krw: Option<SignedAmount>,
    pub realized_pnl_krw: AutomationReviewMetric,
    pub unrealized_pnl_krw: AutomationReviewMetric,
    pub remaining_volume: Option<AssetQuantity>,
    pub remaining_cost_krw: Option<QuoteAmount>,
    pub mark_price_krw: Option<PriceKrw>,
    pub mark_at_utc: Option<UtcTimestamp>,
    pub mark_observation_id: Option<ObservationId>,
    pub mark_content_digest: Option<ContentHash>,
    pub period_fill_count: u64,
    pub late_received_fill_count: u64,
    pub last_fill_at_utc: Option<UtcTimestamp>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
struct FoldPoint {
    qty: Decimal,
    cost: Decimal,
    realized: Decimal,
    fees: Decimal,
    fill_count: u64,
    inherited: bool,
    last_fill_at: Option<UtcTimestamp>,
}

#[derive(Debug, Clone, Copy, Default)]
struct OrderTieFlags {
    inferred: bool,
    ambiguous: bool,
}

#[derive(Debug, Clone, Default)]
struct ReceiptOrderTracker {
    current_trade_time: Option<UtcTimestamp>,
    same_trade_time_sides: BTreeMap<UtcTimestamp, AutomationSide>,
    before_start: OrderTieFlags,
    by_end: OrderTieFlags,
}

impl ReceiptOrderTracker {
    fn observe(&mut self, step: PeriodFillStep, before_start: bool) {
        if self.current_trade_time != Some(step.stored_trade_time_utc) {
            self.same_trade_time_sides.clear();
            self.current_trade_time = Some(step.stored_trade_time_utc);
        }
        if step.receipt_sequence.is_some() && !step.receipt_order_inferred {
            return;
        }
        let mut step_inferred = step.receipt_order_inferred;
        let mut step_ambiguous = false;
        if let Some(previous_side) = self
            .same_trade_time_sides
            .insert(step.recorded_at_utc, step.side)
        {
            step_inferred = true;
            step_ambiguous = previous_side != step.side;
        }
        self.by_end.inferred |= step_inferred;
        self.by_end.ambiguous |= step_ambiguous;
        if before_start {
            self.before_start.inferred |= step_inferred;
            self.before_start.ambiguous |= step_ambiguous;
        }
    }
}

/// Streaming O(1)-memory weighted-average accounting fold over one session prefix
/// ending at `period_end_utc`.
#[derive(Debug, Clone)]
pub struct PeriodAccountingFold {
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    include_end: bool,
    opening_inventory_present: bool,
    current: FoldPoint,
    opening_snapshot: Option<FoldPoint>,
    fill_at_start_boundary: bool,
    receipt_order: ReceiptOrderTracker,
    period_buys: Decimal,
    period_sells: Decimal,
    period_fees: Decimal,
    period_realized: Decimal,
    period_fill_count: u64,
    late_received_fill_count: u64,
    last_trade_time_seen: Option<UtcTimestamp>,
}

impl PeriodAccountingFold {
    /// Create a streaming fold starting from the session's verified opening inventory (if any).
    ///
    /// # Errors
    /// Rejects inverted bounds (`period_start_utc > period_end_utc`).
    pub fn new(
        opening_inventory: Option<&AutomationReviewOpeningInventory>,
        period_start_utc: UtcTimestamp,
        period_end_utc: UtcTimestamp,
        include_end: bool,
    ) -> Result<Self, LabError> {
        if period_start_utc > period_end_utc {
            return Err(LabError::InvalidConfig(
                "period accounting fold has start after end".into(),
            ));
        }
        let opening_base = opening_inventory.map_or(Decimal::ZERO, |inv| inv.base_quantity.get());
        Ok(Self {
            period_start_utc,
            period_end_utc,
            include_end,
            opening_inventory_present: opening_inventory.is_some(),
            current: FoldPoint {
                qty: opening_base,
                cost: Decimal::ZERO,
                realized: Decimal::ZERO,
                fees: Decimal::ZERO,
                fill_count: 0,
                inherited: opening_base > Decimal::ZERO,
                last_fill_at: None,
            },
            opening_snapshot: None,
            fill_at_start_boundary: false,
            receipt_order: ReceiptOrderTracker::default(),
            period_buys: Decimal::ZERO,
            period_sells: Decimal::ZERO,
            period_fees: Decimal::ZERO,
            period_realized: Decimal::ZERO,
            period_fill_count: 0,
            late_received_fill_count: 0,
            last_trade_time_seen: None,
        })
    }

    /// Consume one fill in canonical execution order.
    ///
    /// # Errors
    /// Fails closed on non-monotonic trade time, out-of-window fill, invalid amounts, or
    /// decimal overflow.
    pub fn push_fill(&mut self, step: PeriodFillStep) -> Result<(), LabError> {
        if step.volume <= Decimal::ZERO
            || step.funds_krw <= Decimal::ZERO
            || step.allocated_fee_krw < Decimal::ZERO
        {
            return Err(corrupt(
                "period accounting fold received invalid fill amounts",
            ));
        }
        if self
            .last_trade_time_seen
            .is_some_and(|prev| step.stored_trade_time_utc < prev)
        {
            return Err(corrupt("period accounting fold received out-of-order fill"));
        }
        if step.stored_trade_time_utc > self.period_end_utc
            || (!self.include_end && step.stored_trade_time_utc == self.period_end_utc)
        {
            return Err(corrupt(
                "period accounting fold received fill beyond period end",
            ));
        }

        let in_period = step.stored_trade_time_utc >= self.period_start_utc;
        self.receipt_order.observe(step, !in_period);
        if step.stored_trade_time_utc == self.period_start_utc {
            self.fill_at_start_boundary = true;
        }
        if in_period && self.opening_snapshot.is_none() {
            self.opening_snapshot = Some(self.current.clone());
        }

        self.current.fees = add(self.current.fees, step.allocated_fee_krw)?;
        self.current.fill_count = self
            .current
            .fill_count
            .checked_add(1)
            .ok_or_else(overflow)?;
        let realized_delta = self.apply_position_fill(step, in_period)?;
        if in_period {
            self.period_fees = add(self.period_fees, step.allocated_fee_krw)?;
            self.period_realized = add(self.period_realized, realized_delta)?;
            self.period_fill_count = self.period_fill_count.checked_add(1).ok_or_else(overflow)?;
            if step.recorded_at_utc >= self.period_end_utc {
                self.late_received_fill_count = self
                    .late_received_fill_count
                    .checked_add(1)
                    .ok_or_else(overflow)?;
            }
        }
        self.current.last_fill_at = Some(step.stored_trade_time_utc);
        self.last_trade_time_seen = Some(step.stored_trade_time_utc);
        Ok(())
    }

    fn apply_position_fill(
        &mut self,
        step: PeriodFillStep,
        in_period: bool,
    ) -> Result<Decimal, LabError> {
        match step.side {
            AutomationSide::Bid => {
                if in_period {
                    self.period_buys = add(self.period_buys, step.funds_krw)?;
                }
                self.current.qty = add(self.current.qty, step.volume)?;
                self.current.cost = add(
                    self.current.cost,
                    add(step.funds_krw, step.allocated_fee_krw)?,
                )?;
                Ok(Decimal::ZERO)
            }
            AutomationSide::Ask => {
                if in_period {
                    self.period_sells = add(self.period_sells, step.funds_krw)?;
                }
                if step.volume > self.current.qty {
                    self.current.inherited = true;
                }
                if self.current.inherited {
                    return Ok(Decimal::ZERO);
                }
                let (consumed, remaining_cost) = super::accounting::remove_pro_rata_cost(
                    self.current.cost,
                    step.volume,
                    self.current.qty,
                )?;
                let realized_delta = sub(sub(step.funds_krw, step.allocated_fee_krw)?, consumed)?;
                self.current.realized = add(self.current.realized, realized_delta)?;
                self.current.cost = remaining_cost;
                self.current.qty = sub(self.current.qty, step.volume)?;
                Ok(realized_delta)
            }
        }
    }

    /// Return the latest processed fill trade time (`None` when zero fills were folded).
    #[must_use]
    pub fn last_fill_at_utc(&self) -> Option<UtcTimestamp> {
        self.current.last_fill_at
    }

    /// Return the current ending base quantity (prior to final release/verification checks).
    #[must_use]
    pub fn current_quantity(&self) -> Decimal {
        self.current.qty
    }

    /// Finalize into a period review outcome with explicit fail-closed carry-forward checkpoints.
    ///
    /// # Errors
    /// Propagates decimal overflow or accounting invariant failures.
    #[expect(
        clippy::too_many_lines,
        reason = "one atomic finalizer derives opening/closing checkpoints, period totals, and mark valuation without diverging"
    )]
    pub fn finish_period_review(
        self,
        completion: PeriodFoldCompletion<'_>,
    ) -> Result<PeriodFoldOutcome, LabError> {
        let opening_raw = self
            .opening_snapshot
            .unwrap_or_else(|| self.current.clone());
        let closing_raw = self.current;

        let opening_release_exceeded = completion
            .releases_before_start
            .iter()
            .any(|release| release.quantity.get() > opening_raw.qty);
        let closing_release_exceeded = opening_release_exceeded
            || completion
                .releases_in_period
                .iter()
                .any(|release| release.quantity.get() > closing_raw.qty);

        let opening_inherited = opening_raw.inherited || opening_release_exceeded;
        let closing_inherited =
            closing_raw.inherited || opening_inherited || closing_release_exceeded;

        let has_facts_before_start =
            opening_raw.fill_count > 0 || completion.before_start.nonzero_fee;
        let has_facts_by_end = closing_raw.fill_count > 0 || completion.by_end.nonzero_fee;

        let released_before_start = !completion.releases_before_start.is_empty();
        let released_by_end = released_before_start || !completion.releases_in_period.is_empty();

        let opening_reason = if self.receipt_order.before_start.ambiguous {
            Some(UNCERTAIN_ORDER)
        } else if opening_inherited {
            Some(OPENING_INVENTORY_COST_UNKNOWN)
        } else if has_facts_before_start && !self.opening_inventory_present {
            Some(OPENING_INVENTORY_UNVERIFIED)
        } else if completion.before_start.unresolved {
            Some(UNRECONCILED_COVERAGE)
        } else if released_before_start {
            Some(RELEASED_UNPRICED)
        } else {
            None
        };

        let closing_reason = if self.receipt_order.by_end.ambiguous {
            Some(UNCERTAIN_ORDER)
        } else if closing_inherited {
            Some(OPENING_INVENTORY_COST_UNKNOWN)
        } else if has_facts_by_end && !self.opening_inventory_present {
            Some(OPENING_INVENTORY_UNVERIFIED)
        } else if completion.by_end.unresolved {
            Some(UNRECONCILED_COVERAGE)
        } else if released_by_end {
            Some(RELEASED_UNPRICED)
        } else {
            None
        };

        let mut warnings = Vec::new();
        if self.receipt_order.by_end.inferred && !self.receipt_order.by_end.ambiguous {
            warnings.push(UNCERTAIN_ORDER.into());
        }
        for release in completion
            .releases_before_start
            .iter()
            .chain(completion.releases_in_period.iter())
        {
            warnings.push(format!(
                "{RELEASED_UNPRICED}: {} released at {} ({}); not sold by the app, so no exit \
                 price or realized P&L is recorded and the result is incomplete for this quantity",
                release.quantity.get(),
                release.released_at_utc.to_rfc3339(),
                release.reason
            ));
        }

        let opening_state =
            build_carry_forward_state(self.period_start_utc, &opening_raw, opening_reason)?;
        let closing_state =
            build_carry_forward_state(self.period_end_utc, &closing_raw, closing_reason)?;

        let reliable_period = opening_reason.is_none() && closing_reason.is_none();
        let period_realized_value = if reliable_period {
            let telescoped = sub(closing_raw.realized, opening_raw.realized)?;
            if telescoped != self.period_realized {
                return Err(LabError::AccountingInvariant(
                    "period realized P&L diverged from cumulative fold difference".into(),
                ));
            }
            Some(self.period_realized)
        } else {
            None
        };
        let realized_reason = closing_reason.or(opening_reason).unwrap_or("");
        if !realized_reason.is_empty() && !warnings.iter().any(|w| w == realized_reason) {
            warnings.push(realized_reason.into());
        }

        let (
            unrealized_value,
            mark_price_krw,
            mark_at_utc,
            mark_observation_id,
            mark_content_digest,
            mark_reason,
        ) = if let Some(reason) = closing_reason {
            (None, None, None, None, None, reason)
        } else if closing_raw.qty.is_zero() {
            (Some(Decimal::ZERO), None, None, None, None, "")
        } else if let Some(mark) = completion.end_mark.filter(|candle| {
            closing_raw
                .last_fill_at
                .is_none_or(|last_fill| candle.candle.close_time_utc > last_fill)
        }) {
            let value = sub(
                mul(closing_raw.qty, mark.candle.close.get())?,
                closing_raw.cost,
            )?;
            (
                Some(value),
                Some(mark.candle.close),
                Some(mark.candle.close_time_utc),
                Some(mark.id.clone()),
                Some(mark.content_digest.clone()),
                "",
            )
        } else {
            warnings.push(NO_MARK_AFTER_FILL.into());
            (None, None, None, None, None, NO_MARK_AFTER_FILL)
        };

        let paid_fees_krw = if completion.by_end.unresolved {
            None
        } else {
            Some(QuoteAmount::new(self.period_fees)?)
        };
        let net_quote_cashflow_krw = paid_fees_krw
            .map(|fees| {
                SignedAmount::new(sub(sub(self.period_sells, self.period_buys)?, fees.get())?)
            })
            .transpose()?;

        Ok(PeriodFoldOutcome {
            opening_state,
            closing_state,
            buy_funds_krw: QuoteAmount::new(self.period_buys)?,
            sell_funds_krw: QuoteAmount::new(self.period_sells)?,
            paid_fees_krw,
            net_quote_cashflow_krw,
            realized_pnl_krw: metric(period_realized_value, "KRW", realized_reason)?,
            unrealized_pnl_krw: metric(unrealized_value, "KRW", mark_reason)?,
            remaining_volume: closing_reason
                .is_none()
                .then(|| AssetQuantity::new(closing_raw.qty))
                .transpose()?,
            remaining_cost_krw: closing_reason
                .is_none()
                .then(|| QuoteAmount::new(closing_raw.cost))
                .transpose()?,
            mark_price_krw,
            mark_at_utc,
            mark_observation_id,
            mark_content_digest,
            period_fill_count: self.period_fill_count,
            late_received_fill_count: self.late_received_fill_count,
            last_fill_at_utc: closing_raw.last_fill_at,
            warnings,
        })
    }

    /// Finalize into the exact [`DailyAccountingProjection`] consumed by bounded daily debriefs.
    ///
    /// Matches `accounting::daily_projection` semantics identically without holding all fills.
    ///
    /// # Errors
    /// Propagates decimal overflow.
    pub fn finish_daily_projection(
        self,
        completion: PeriodFoldCompletion<'_>,
    ) -> Result<DailyAccountingProjection, LabError> {
        let start_state = self
            .opening_snapshot
            .unwrap_or_else(|| self.current.clone());
        let end_state = self.current;

        let has_selected_economic_facts = end_state.fill_count > 0 || completion.by_end.nonzero_fee;
        let missing_opening = has_selected_economic_facts && !self.opening_inventory_present;
        let reason = if self.receipt_order.by_end.ambiguous {
            Some(UNCERTAIN_ORDER)
        } else if end_state.inherited || start_state.inherited {
            Some(OPENING_INVENTORY_COST_UNKNOWN)
        } else if missing_opening {
            Some(OPENING_INVENTORY_UNVERIFIED)
        } else if completion.by_end.unresolved {
            Some(UNRECONCILED_COVERAGE)
        } else {
            None
        };
        let attributable = reason.is_none();
        let released_at_start = !completion.releases_before_start.is_empty();
        let released_at_end = released_at_start || !completion.releases_in_period.is_empty();

        let start_total = fold_point_total(
            &start_state,
            completion.start_mark,
            attributable && !released_at_start,
        )?;
        let end_total = fold_point_total(
            &end_state,
            completion.end_mark,
            attributable && !released_at_end,
        )?;
        let mark_missing = attributable
            && ((start_state.qty > Decimal::ZERO && start_total.is_none())
                || (end_state.qty > Decimal::ZERO && end_total.is_none()));
        let unavailable_reason = reason
            .or_else(|| (released_at_start || released_at_end).then_some(RELEASED_UNPRICED))
            .or_else(|| mark_missing.then_some(NO_MARK_AFTER_FILL));

        Ok(DailyAccountingProjection {
            realized_before_start: attributable.then_some(start_state.realized),
            realized_at_end: attributable.then_some(end_state.realized),
            net_before_start: start_total,
            net_at_end: end_total,
            fees_before_start: (!completion.by_end.unresolved).then_some(start_state.fees),
            fees_at_end: (!completion.by_end.unresolved).then_some(end_state.fees),
            end_mark_at_utc: (end_state.qty > Decimal::ZERO)
                .then(|| completion.end_mark.map(|mark| mark.candle.close_time_utc))
                .flatten(),
            unavailable_reason,
            fill_at_start_boundary: self.fill_at_start_boundary,
        })
    }
}

fn build_carry_forward_state(
    boundary_utc: UtcTimestamp,
    point: &FoldPoint,
    unavailable_reason: Option<&'static str>,
) -> Result<AutomationPeriodCarryForwardState, LabError> {
    if let Some(reason) = unavailable_reason {
        return Ok(AutomationPeriodCarryForwardState {
            boundary_utc,
            cumulative_fill_count: point.fill_count,
            quantity: None,
            cost_krw: None,
            cumulative_fees_krw: None,
            cumulative_realized_pnl_krw: None,
            unavailable_reason: Some(reason.into()),
        });
    }
    Ok(AutomationPeriodCarryForwardState {
        boundary_utc,
        cumulative_fill_count: point.fill_count,
        quantity: Some(AssetQuantity::new(point.qty)?),
        cost_krw: Some(QuoteAmount::new(point.cost)?),
        cumulative_fees_krw: Some(QuoteAmount::new(point.fees)?),
        cumulative_realized_pnl_krw: Some(SignedAmount::new(point.realized)?),
        unavailable_reason: None,
    })
}

fn fold_point_total(
    state: &FoldPoint,
    mark: Option<&CandleObservation>,
    attributable: bool,
) -> Result<Option<Decimal>, LabError> {
    if !attributable {
        return Ok(None);
    }
    if state.qty.is_zero() {
        return Ok(Some(state.realized));
    }
    let Some(mark) = mark.filter(|mark| {
        state
            .last_fill_at
            .is_none_or(|last_fill| mark.candle.close_time_utc > last_fill)
    }) else {
        return Ok(None);
    };
    let value = mul(state.qty, mark.candle.close.get())?;
    Ok(Some(add(state.realized, sub(value, state.cost)?)?))
}
