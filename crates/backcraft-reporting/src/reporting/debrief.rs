//! Pure operational debrief projection from one saved automation review snapshot.

use super::automation_review;
use super::metrics::{kst_day_utc_bounds, utc_to_kst_date_string};
use backcraft_contracts::{
    AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION, AlexandriaDebriefReceipt, AutomationDailyDebrief,
    AutomationDailyDebriefCompleteness, AutomationDailyDebriefUnavailableReason as Unavailable,
    AutomationReviewFee, AutomationReviewFill, AutomationReviewOrder, AutomationReviewSnapshot,
    AutomationSessionMode, CandleObservation, ContentHash, DebriefEquityAssetEvidence,
    DebriefEquityMarkBasis, DebriefEquityObservation, DebriefEquityUnavailableReason, LabError,
    QuoteAmount, SignedAmount, UtcTimestamp, alexandria_daily_debrief_logical_key,
};
use rust_decimal::Decimal;
use serde::Serialize;
use std::collections::BTreeSet;

struct DailySourceDigestInput<'a> {
    snapshot: &'a AutomationReviewSnapshot,
    account_identity: &'a str,
    kst_date: &'a str,
    start: UtcTimestamp,
    end: UtcTimestamp,
    economic_cutoff: UtcTimestamp,
    receipt_cutoff: UtcTimestamp,
    include_end: bool,
    opening: Option<&'a DebriefEquityObservation>,
    current: Option<&'a DebriefEquityObservation>,
    start_mark: Option<&'a CandleObservation>,
    end_mark: Option<&'a CandleObservation>,
}

struct ObservedUntilInput<'a> {
    snapshot: &'a AutomationReviewSnapshot,
    fills: &'a [&'a AutomationReviewFill],
    opening: Option<&'a DebriefEquityObservation>,
    current: Option<&'a DebriefEquityObservation>,
    start_utc: UtcTimestamp,
    end_utc: UtcTimestamp,
    receipt_cutoff_utc: UtcTimestamp,
    economic_cutoff_utc: UtcTimestamp,
}

#[derive(Serialize)]
struct DailySourceProjection<'a> {
    schema_version: &'static str,
    session_id: &'a backcraft_contracts::AutomationSessionId,
    mode: AutomationSessionMode,
    account_identity: &'a str,
    kst_date: &'a str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    economic_cutoff_utc: UtcTimestamp,
    orders: Vec<&'a AutomationReviewOrder>,
    fills: Vec<&'a AutomationReviewFill>,
    fee_accruals: Vec<&'a AutomationReviewFee>,
    opening_inventory: &'a Option<backcraft_contracts::AutomationReviewOpeningInventory>,
    start_mark: Option<&'a CandleObservation>,
    end_mark: Option<&'a CandleObservation>,
    opening_equity: Option<&'a DebriefEquityObservation>,
    current_equity: Option<&'a DebriefEquityObservation>,
}

/// Build the latest operational KST-day debrief using only caller-supplied snapshot facts.
///
/// The current report window ends at the latest valid account-equity observation when one
/// exists, otherwise at `observed_at_utc`. The KST date is the local day containing that
/// explicit cutoff. Fill membership uses economic trade time in `[day_start, day_end)`;
/// a receipt exactly at the cutoff is included.
///
/// # Errors
/// Rejects a malformed account identity/date, invalid saved review snapshot, or exact
/// decimal overflow. Missing or unverifiable evidence is returned as explicit null metrics.
#[expect(
    clippy::too_many_lines,
    reason = "one deterministic projection binds KST boundaries, full-order accounting and receipt identity to one snapshot fence"
)]
pub fn project_automation_debrief(
    snapshot: &AutomationReviewSnapshot,
    account_identity: &str,
    kst_date: &str,
    observed_at_utc: UtcTimestamp,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
) -> Result<AutomationDailyDebrief, LabError> {
    let current_kst_date = utc_to_kst_date_string(observed_at_utc)?;
    let (kst_day_start_utc, kst_day_end_utc) = kst_day_utc_bounds(kst_date)?;
    let logical_key = alexandria_daily_debrief_logical_key(account_identity, kst_date)?;
    let historical_day = kst_date != current_kst_date;
    let _full_review = automation_review::build_performance(snapshot)?;

    let mut unavailable_reasons = Vec::new();
    let opening_valid = if let Some(observation) = opening_equity {
        match validate_equity_observation(
            observation,
            account_identity,
            snapshot.session.mode,
            observed_at_utc,
            Some(kst_day_start_utc),
        ) {
            Ok(()) => Some(observation),
            Err(reason) => {
                push_reason(&mut unavailable_reasons, reason);
                None
            }
        }
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::MissingOpeningEquityObservation,
        );
        None
    };
    let current_valid = if let Some(observation) = current_equity {
        match validate_equity_observation(
            observation,
            account_identity,
            snapshot.session.mode,
            observed_at_utc,
            historical_day.then_some(kst_day_end_utc),
        ) {
            Ok(()) if observation.observed_at_utc >= kst_day_start_utc => Some(observation),
            Ok(()) => {
                push_reason(
                    &mut unavailable_reasons,
                    Unavailable::EquityObservationUnverified,
                );
                None
            }
            Err(reason) => {
                push_reason(&mut unavailable_reasons, reason);
                None
            }
        }
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::MissingCurrentEquityObservation,
        );
        None
    };

    // Align fill accounting to the balance observation used for reconciliation.
    let accounting_cutoff_utc = if historical_day {
        kst_day_end_utc
    } else {
        current_valid.map_or_else(
            || {
                latest_economic_cutoff(
                    snapshot,
                    kst_day_start_utc,
                    kst_day_end_utc,
                    observed_at_utc,
                )
            },
            |observation| observation.observed_at_utc,
        )
    };
    let fills = snapshot
        .fills
        .iter()
        .filter(|row| {
            row.stored_trade_time_utc >= kst_day_start_utc
                && row.stored_trade_time_utc < kst_day_end_utc
                && row.stored_trade_time_utc <= observed_at_utc
                && row.recorded_at_utc <= observed_at_utc
        })
        .collect::<Vec<_>>();
    let executed_fill_count = checked_count(fills.len(), "daily debrief fill count overflow")?;
    let late_received_fill_count = checked_count(
        fills
            .iter()
            .filter(|row| row.recorded_at_utc >= kst_day_end_utc)
            .count(),
        "late debrief fill count overflow",
    )?;

    let base_currency = snapshot.session.market.base.code();
    let start_mark = selected_equity_mark(
        snapshot,
        opening_valid,
        base_currency,
        kst_day_start_utc,
        true,
    );
    let end_mark = selected_equity_mark(
        snapshot,
        current_valid,
        base_currency,
        accounting_cutoff_utc,
        historical_day,
    );
    let accounting = automation_review::daily_accounting_projection(
        snapshot,
        kst_day_start_utc,
        accounting_cutoff_utc,
        observed_at_utc,
        !historical_day,
        start_mark,
        end_mark,
    )?;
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

    let opening_equity_krw = opening_valid.and_then(|value| value.equity_krw);
    let observed_equity_krw = current_valid.and_then(|value| value.equity_krw);
    let observed_equity_at_utc = current_valid.map(|value| value.observed_at_utc);
    let account_equity_change_krw = match (opening_equity_krw, observed_equity_krw) {
        (Some(opening), Some(observed)) => Some(SignedAmount::new(
            observed.get().checked_sub(opening.get()).ok_or_else(|| {
                LabError::AccountingInvariant("account equity change overflow".into())
            })?,
        )?),
        _ => None,
    };
    let balance_reconciliation_delta_krw = match (account_equity_change_krw, intraday_net_pnl_krw) {
        (Some(change), Some(pnl)) => Some(SignedAmount::new(
            change.get().checked_sub(pnl.get()).ok_or_else(|| {
                LabError::AccountingInvariant("debrief reconciliation delta overflow".into())
            })?,
        )?),
        _ => None,
    };
    let balance_reconciled =
        balance_reconciliation_delta_krw.map(|delta| delta.get() == Decimal::ZERO);

    let source_digest = debrief_source_digest(&DailySourceDigestInput {
        snapshot,
        account_identity,
        kst_date,
        start: kst_day_start_utc,
        end: kst_day_end_utc,
        economic_cutoff: accounting_cutoff_utc,
        receipt_cutoff: observed_at_utc,
        include_end: !historical_day,
        opening: opening_equity,
        current: current_equity,
        start_mark,
        end_mark,
    })?;
    let matched_receipt = if let Some(receipt) = alexandria_receipt {
        receipt.validate()?;
        if receipt.mode == snapshot.session.mode
            && receipt.account_identity == account_identity
            && receipt.kst_date == kst_date
            && receipt.logical_key == logical_key
            && receipt.source_digest == source_digest
        {
            Some(receipt.clone())
        } else {
            push_reason(
                &mut unavailable_reasons,
                Unavailable::NoMatchingAlexandriaReceipt,
            );
            None
        }
    } else {
        push_reason(
            &mut unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        None
    };

    let observed_until_utc = observed_until(&ObservedUntilInput {
        snapshot,
        fills: &fills,
        opening: opening_valid,
        current: current_valid,
        start_utc: kst_day_start_utc,
        end_utc: kst_day_end_utc,
        receipt_cutoff_utc: observed_at_utc,
        economic_cutoff_utc: accounting_cutoff_utc,
    });
    let exact_boundary_coverage = historical_day
        && opening_valid.is_some()
        && current_valid.is_some_and(|observation| observation.observed_at_utc == kst_day_end_utc)
        && accounting.unavailable_reason != Some("UNRECONCILED_ORDER_OR_FILL_COVERAGE")
        && !accounting.fill_at_start_boundary;
    let completeness = if !has_daily_evidence(
        snapshot,
        &fills,
        opening_valid.is_some(),
        current_valid.is_some(),
        kst_day_start_utc,
        accounting_cutoff_utc,
    ) {
        AutomationDailyDebriefCompleteness::NotCaptured
    } else if !exact_boundary_coverage {
        AutomationDailyDebriefCompleteness::PartialCutoff
    } else if executed_fill_count == 0 {
        AutomationDailyDebriefCompleteness::CompleteZeroTrades
    } else {
        AutomationDailyDebriefCompleteness::CompleteWithTrades
    };
    let missing_from_utc = if completeness != AutomationDailyDebriefCompleteness::PartialCutoff {
        None
    } else if opening_valid.is_none() {
        Some(kst_day_start_utc)
    } else if current_valid.is_none_or(|observation| observation.observed_at_utc != kst_day_end_utc)
    {
        observed_until_utc.or(Some(kst_day_start_utc))
    } else {
        Some(kst_day_end_utc)
    };

    Ok(AutomationDailyDebrief {
        schema_version: AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION.into(),
        session_id: snapshot.session.session_id.clone(),
        account_identity: account_identity.to_owned(),
        mode: snapshot.session.mode,
        kst_date: kst_date.to_owned(),
        kst_day_start_utc,
        kst_day_end_utc,
        observed_until_utc,
        missing_from_utc,
        completeness,
        source_digest,
        opening_equity_krw,
        observed_equity_krw,
        observed_equity_at_utc,
        account_equity_change_krw,
        intraday_realized_pnl_krw,
        intraday_net_pnl_krw,
        cumulative_session_net_pnl_krw,
        session_mark_at_utc: accounting.end_mark_at_utc,
        intraday_fees_krw,
        executed_fill_count,
        late_received_fill_count,
        balance_reconciliation_delta_krw,
        balance_reconciled,
        unavailable_reasons,
        alexandria_receipt: matched_receipt,
    })
}

fn selected_equity_mark<'a>(
    snapshot: &'a AutomationReviewSnapshot,
    equity: Option<&DebriefEquityObservation>,
    base_currency: &str,
    boundary_utc: UtcTimestamp,
    exact: bool,
) -> Option<&'a CandleObservation> {
    if let Some(equity) = equity {
        let asset = equity.assets.iter().find(|asset| {
            asset.currency == base_currency
                && asset.mark_basis == Some(DebriefEquityMarkBasis::FinalizedCandleClose)
        })?;
        let (Some(mark_at), Some(mark_id), Some(mark_digest), Some(mark_price)) = (
            asset.mark_close_at_utc,
            asset.mark_observation_id.as_ref(),
            asset.mark_content_digest.as_ref(),
            asset.mark_price_krw,
        ) else {
            return None;
        };
        return snapshot.candles.iter().find(|candle| {
            candle.candle.close_time_utc == mark_at
                && &candle.id == mark_id
                && &candle.content_digest == mark_digest
                && candle.candle.close == mark_price
        });
    }
    if exact {
        snapshot
            .candles
            .iter()
            .find(|candle| candle.candle.close_time_utc == boundary_utc)
    } else {
        snapshot
            .candles
            .iter()
            .filter(|candle| candle.candle.close_time_utc <= boundary_utc)
            .max_by_key(|candle| candle.candle.close_time_utc)
    }
}

fn validate_equity_observation(
    observation: &DebriefEquityObservation,
    account_identity: &str,
    mode: AutomationSessionMode,
    cutoff_utc: UtcTimestamp,
    exact_at: Option<UtcTimestamp>,
) -> Result<(), Unavailable> {
    if observation.account_identity != account_identity {
        return Err(Unavailable::EquityObservationIdentityMismatch);
    }
    if observation.mode != mode {
        return Err(Unavailable::EquityObservationModeMismatch);
    }
    if observation.observed_at_utc > cutoff_utc || observation.recorded_at_utc > cutoff_utc {
        return Err(Unavailable::EquityObservationAfterCutoff);
    }
    if observation.recorded_at_utc < observation.observed_at_utc
        || observation.snapshot_sequence == 0
    {
        return Err(Unavailable::EquityObservationUnverified);
    }
    if exact_at.is_some_and(|boundary| observation.observed_at_utc != boundary) {
        return Err(Unavailable::OpeningEquityObservationNotAtKstBoundary);
    }
    let Some(equity) = observation.equity_krw else {
        return Err(observation
            .unavailable_reason
            .map_or(Unavailable::EquityObservationUnverified, map_equity_reason));
    };
    if observation.unavailable_reason.is_some() {
        return Err(observation
            .unavailable_reason
            .map_or(Unavailable::EquityObservationUnverified, map_equity_reason));
    }

    let mut seen = BTreeSet::new();
    let mut total = Decimal::ZERO;
    for asset in &observation.assets {
        if asset.currency.trim().is_empty()
            || asset.currency.trim() != asset.currency
            || !seen.insert(asset.currency.as_str())
        {
            return Err(Unavailable::EquityObservationUnverified);
        }
        validate_asset_evidence(asset, observation.observed_at_utc, exact_at)
            .map_err(map_equity_reason)?;
        let Some(value) = asset.value_krw else {
            return Err(Unavailable::EquityObservationUnverified);
        };
        total = total
            .checked_add(value.get())
            .ok_or(Unavailable::AssetValuationMismatch)?;
    }
    if total != equity.get() {
        return Err(Unavailable::AssetValuationMismatch);
    }
    Ok(())
}

fn validate_asset_evidence(
    asset: &DebriefEquityAssetEvidence,
    observed_at_utc: UtcTimestamp,
    exact_boundary: Option<UtcTimestamp>,
) -> Result<(), DebriefEquityUnavailableReason> {
    let Some(basis) = asset.mark_basis else {
        return Err(DebriefEquityUnavailableReason::MissingMark);
    };
    let Some(value) = asset.value_krw else {
        return Err(asset
            .unavailable_reason
            .unwrap_or(DebriefEquityUnavailableReason::MissingMark));
    };
    if asset.unavailable_reason.is_some() {
        return Err(asset
            .unavailable_reason
            .unwrap_or(DebriefEquityUnavailableReason::AssetValuationMismatch));
    }
    let expected = match basis {
        DebriefEquityMarkBasis::QuoteCurrencyParity => {
            if asset.currency != "KRW"
                || asset
                    .mark_price_krw
                    .is_none_or(|price| price.get() != Decimal::ONE)
                || asset.mark_close_at_utc.is_some()
                || asset.mark_observation_id.is_some()
                || asset.mark_content_digest.is_some()
            {
                return Err(DebriefEquityUnavailableReason::UnsupportedCurrencyUnit);
            }
            asset.quantity.get()
        }
        DebriefEquityMarkBasis::ZeroBalance => {
            if !asset.quantity.get().is_zero()
                || asset.mark_price_krw.is_some()
                || asset.mark_close_at_utc.is_some()
                || asset.mark_observation_id.is_some()
                || asset.mark_content_digest.is_some()
            {
                return Err(DebriefEquityUnavailableReason::AssetValuationMismatch);
            }
            Decimal::ZERO
        }
        DebriefEquityMarkBasis::FinalizedCandleClose => {
            let (Some(price), Some(mark_at), Some(observation_id), Some(content_digest)) = (
                asset.mark_price_krw,
                asset.mark_close_at_utc,
                asset.mark_observation_id.as_ref(),
                asset.mark_content_digest.as_ref(),
            ) else {
                return Err(DebriefEquityUnavailableReason::MissingMark);
            };
            if mark_at > observed_at_utc {
                return Err(DebriefEquityUnavailableReason::StaleMark);
            }
            if exact_boundary.is_some_and(|boundary| mark_at != boundary) {
                return Err(DebriefEquityUnavailableReason::NonBoundaryMark);
            }
            let _ = (observation_id, content_digest);
            asset
                .quantity
                .get()
                .checked_mul(price.get())
                .ok_or(DebriefEquityUnavailableReason::AssetValuationMismatch)?
        }
    };
    if expected != value.get() {
        return Err(DebriefEquityUnavailableReason::AssetValuationMismatch);
    }
    Ok(())
}

fn debrief_source_digest(input: &DailySourceDigestInput<'_>) -> Result<ContentHash, LabError> {
    let DailySourceDigestInput {
        snapshot,
        account_identity,
        kst_date,
        start,
        end,
        economic_cutoff,
        receipt_cutoff,
        include_end,
        opening,
        current,
        start_mark,
        end_mark,
    } = *input;
    let mut included_orders = snapshot
        .orders
        .iter()
        .filter(|row| {
            row.order.created_at_utc < economic_cutoff
                || (include_end && row.order.created_at_utc == economic_cutoff)
        })
        .collect::<Vec<_>>();
    included_orders.sort_by(|left, right| {
        (left.order.created_at_utc, &left.order.client_identifier)
            .cmp(&(right.order.created_at_utc, &right.order.client_identifier))
    });
    let included_order_ids = included_orders
        .iter()
        .map(|row| row.order.client_identifier.clone())
        .collect::<BTreeSet<_>>();
    let mut fills = snapshot
        .fills
        .iter()
        .filter(|row| {
            included_order_ids.contains(&row.fill.client_identifier)
                && row.recorded_at_utc <= receipt_cutoff
        })
        .collect::<Vec<_>>();
    fills.sort_by(|left, right| {
        (left.stored_trade_time_utc, &left.fill.trade_uuid)
            .cmp(&(right.stored_trade_time_utc, &right.fill.trade_uuid))
    });
    let mut fees = snapshot
        .fee_accruals
        .iter()
        .filter(|row| {
            included_order_ids.contains(&row.client_identifier)
                && row.observed_at_utc <= receipt_cutoff
        })
        .collect::<Vec<_>>();
    fees.sort_by(|left, right| {
        (&left.client_identifier, left.sequence).cmp(&(&right.client_identifier, right.sequence))
    });
    ContentHash::of_value(&DailySourceProjection {
        schema_version: AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION,
        session_id: &snapshot.session.session_id,
        mode: snapshot.session.mode,
        account_identity,
        kst_date,
        kst_day_start_utc: start,
        kst_day_end_utc: end,
        economic_cutoff_utc: economic_cutoff,
        orders: included_orders,
        fills,
        fee_accruals: fees,
        opening_inventory: &snapshot.opening_inventory,
        start_mark,
        end_mark,
        opening_equity: opening,
        current_equity: current,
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

fn map_equity_reason(reason: DebriefEquityUnavailableReason) -> Unavailable {
    match reason {
        DebriefEquityUnavailableReason::NoExactBoundaryObservation => {
            Unavailable::OpeningEquityObservationNotAtKstBoundary
        }
        DebriefEquityUnavailableReason::StaleBalanceObservation => {
            Unavailable::EquityObservationUnverified
        }
        DebriefEquityUnavailableReason::UnreconciledBalanceSnapshot => {
            Unavailable::SessionAttributionHasUnresolvedOrdersOrFees
        }
        DebriefEquityUnavailableReason::UnsupportedCurrencyUnit
        | DebriefEquityUnavailableReason::AssetValuationMismatch => {
            Unavailable::AssetValuationMismatch
        }
        DebriefEquityUnavailableReason::MissingMark | DebriefEquityUnavailableReason::StaleMark => {
            Unavailable::SessionBoundaryMarkMissing
        }
        DebriefEquityUnavailableReason::NonBoundaryMark => Unavailable::SessionBoundaryMarkMismatch,
    }
}

fn observed_until(input: &ObservedUntilInput<'_>) -> Option<UtcTimestamp> {
    let ObservedUntilInput {
        snapshot,
        fills,
        opening,
        current,
        start_utc,
        end_utc,
        receipt_cutoff_utc,
        economic_cutoff_utc,
    } = *input;
    let fill_receipts = fills.iter().map(|row| row.recorded_at_utc);
    let event_times = snapshot
        .events
        .iter()
        .map(|event| event.at_utc)
        .filter(|time| *time >= start_utc && *time <= end_utc && *time <= receipt_cutoff_utc);
    let candle_times = snapshot
        .candles
        .iter()
        .map(|candle| candle.candle.close_time_utc)
        .filter(|time| *time >= start_utc && *time <= end_utc && *time <= economic_cutoff_utc);
    let equity_times = opening
        .into_iter()
        .chain(current)
        .map(|observation| observation.observed_at_utc);
    fill_receipts
        .chain(event_times)
        .chain(candle_times)
        .chain(equity_times)
        .filter(|time| *time <= receipt_cutoff_utc)
        .max()
}

fn latest_economic_cutoff(
    snapshot: &AutomationReviewSnapshot,
    start_utc: UtcTimestamp,
    end_utc: UtcTimestamp,
    receipt_cutoff_utc: UtcTimestamp,
) -> UtcTimestamp {
    snapshot
        .fills
        .iter()
        .filter(|row| {
            row.stored_trade_time_utc >= start_utc
                && row.stored_trade_time_utc < end_utc
                && row.recorded_at_utc <= receipt_cutoff_utc
        })
        .map(|row| row.stored_trade_time_utc)
        .chain(
            snapshot
                .orders
                .iter()
                .map(|row| row.order.updated_at_utc)
                .filter(|time| *time >= start_utc && *time < end_utc),
        )
        .chain(
            snapshot
                .decisions
                .iter()
                .map(|row| row.decision_time_utc)
                .filter(|time| *time >= start_utc && *time < end_utc),
        )
        .chain(
            snapshot
                .events
                .iter()
                .map(|event| event.at_utc)
                .filter(|time| *time >= start_utc && *time < end_utc),
        )
        .chain(
            snapshot
                .candles
                .iter()
                .map(|row| row.candle.close_time_utc)
                .filter(|time| *time >= start_utc && *time < end_utc),
        )
        .filter(|time| *time <= receipt_cutoff_utc)
        .max()
        .unwrap_or(start_utc)
}

fn has_daily_evidence(
    snapshot: &AutomationReviewSnapshot,
    fills: &[&backcraft_contracts::AutomationReviewFill],
    has_opening_equity: bool,
    has_current_equity: bool,
    start: UtcTimestamp,
    cutoff: UtcTimestamp,
) -> bool {
    has_opening_equity
        || has_current_equity
        || !fills.is_empty()
        || snapshot
            .events
            .iter()
            .any(|event| event.at_utc >= start && event.at_utc <= cutoff)
        || snapshot.candles.iter().any(|candle| {
            candle.candle.close_time_utc >= start && candle.candle.close_time_utc <= cutoff
        })
}

fn checked_count(count: usize, message: &'static str) -> Result<u64, LabError> {
    u64::try_from(count).map_err(|_| LabError::ResourceLimit(message.into()))
}

fn push_reason(reasons: &mut Vec<Unavailable>, reason: Unavailable) {
    if !reasons.contains(&reason) {
        reasons.push(reason);
    }
}
