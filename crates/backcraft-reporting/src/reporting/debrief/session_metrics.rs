//! Per-session accounting metrics derived from the daily accounting projection.

use super::{SessionAccountingMetrics, push_reason};
use crate::reporting::automation_review;
use backcraft_contracts::{
    AutomationDailyDebriefUnavailableReason as Unavailable, LabError, QuoteAmount, SignedAmount,
};
use rust_decimal::Decimal;

pub(super) fn derive_session_accounting_metrics(
    accounting: automation_review::DailyAccountingProjection,
) -> Result<SessionAccountingMetrics, LabError> {
    let mut unavailable_reasons = Vec::new();
    if accounting.fill_at_start_boundary {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::SessionFillAtKstBoundary,
        );
    }
    if let Some(reason) = accounting.unavailable_reason {
        push_reason(&mut unavailable_reasons, map_accounting_reason(reason));
    }
    let attribution_boundary_ambiguous = accounting.fill_at_start_boundary;
    let intraday_realized_pnl_krw = if attribution_boundary_ambiguous {
        None
    } else {
        decimal_difference(accounting.realized_at_end, accounting.realized_before_start)?
    };
    let intraday_fees_krw =
        decimal_amount_difference(accounting.fees_at_end, accounting.fees_before_start)?;
    let intraday_net_pnl_krw = if attribution_boundary_ambiguous {
        None
    } else if let (Some(end), Some(start)) = (accounting.net_at_end, accounting.net_before_start) {
        Some(SignedAmount::new(end.checked_sub(start).ok_or_else(
            || LabError::AccountingInvariant("daily session PnL overflow".into()),
        )?)?)
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::SessionBoundaryMarkMissing,
        );
        None
    };
    let cumulative_session_net_pnl_krw =
        accounting.net_at_end.map(SignedAmount::new).transpose()?;
    Ok(SessionAccountingMetrics {
        intraday_realized_pnl_krw,
        intraday_net_pnl_krw,
        cumulative_session_net_pnl_krw,
        intraday_fees_krw,
        unavailable_reasons,
    })
}

fn decimal_difference(
    end: Option<Decimal>,
    start: Option<Decimal>,
) -> Result<Option<SignedAmount>, LabError> {
    match (end, start) {
        (Some(end), Some(start)) => Ok(Some(SignedAmount::new(
            end.checked_sub(start).ok_or_else(|| {
                LabError::AccountingInvariant("debrief metric delta overflow".into())
            })?,
        )?)),
        _ => Ok(None),
    }
}

fn decimal_amount_difference(
    end: Option<Decimal>,
    start: Option<Decimal>,
) -> Result<Option<QuoteAmount>, LabError> {
    match (end, start) {
        (Some(end), Some(start)) => {
            let value = end.checked_sub(start).ok_or_else(|| {
                LabError::AccountingInvariant("debrief fee delta overflow".into())
            })?;
            if value < Decimal::ZERO {
                return Err(LabError::AccountingInvariant(
                    "cumulative fees decreased across the debrief boundary".into(),
                ));
            }
            Ok(Some(QuoteAmount::new(value)?))
        }
        _ => Ok(None),
    }
}

fn map_accounting_reason(reason: &str) -> Unavailable {
    match reason {
        "OPENING_INVENTORY_COST_UNKNOWN" | "OPENING_INVENTORY_UNVERIFIED" => {
            Unavailable::SessionAttributionHasInheritedInventory
        }
        "UNRECONCILED_ORDER_OR_FILL_COVERAGE" => {
            Unavailable::SessionAttributionHasUnresolvedOrdersOrFees
        }
        "NO_SAVED_COMPLETED_MARK_STRICTLY_AFTER_LAST_FILL" => {
            Unavailable::SessionBoundaryMarkMissing
        }
        "POSITION_RELEASED_UNPRICED" => Unavailable::PositionReleasedUnpriced,
        _ => Unavailable::SessionAttributionUnavailable,
    }
}
