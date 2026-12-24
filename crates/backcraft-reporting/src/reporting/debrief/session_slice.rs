//! Per-session KST-day source slices and their source digests.

use super::{BoundedDailyDebriefSource, SessionSliceProjection, has_daily_evidence};
use crate::reporting::automation_review;
use backcraft_contracts::{
    AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION, AssetQuantity, AutomationReviewFee,
    AutomationReviewFill, AutomationReviewOrder, AutomationReviewSnapshot, AutomationSessionId,
    AutomationSessionMode, AutomationSide, CandleObservation, ContentHash, DebriefEquityMarkBasis,
    DebriefEquityObservation, DebriefSourceDigestVersion, LabError, UtcTimestamp,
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

const BOUNDED_AUTOMATION_DAILY_DEBRIEF_DIGEST_VERSION: &str =
    "spot-lab-automation-daily-debrief-bounded-v1";

#[derive(Serialize)]
struct BoundedDailySourceProjection<'a> {
    schema_version: &'static str,
    session_id: &'a AutomationSessionId,
    mode: AutomationSessionMode,
    account_identity: &'a str,
    kst_date: &'a str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    economic_cutoff_utc: UtcTimestamp,
    facts_digest: &'a ContentHash,
    opening_inventory: &'a Option<backcraft_contracts::AutomationReviewOpeningInventory>,
    start_mark: Option<&'a CandleObservation>,
    end_mark: Option<&'a CandleObservation>,
    opening_equity: Option<&'a DebriefEquityObservation>,
    current_equity: Option<&'a DebriefEquityObservation>,
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "single session-slice projection shared identically between AutomationDailyDebrief and AutomationAccountDailySettlement"
)]
pub(super) fn project_snapshot_session_slice(
    snapshot: &AutomationReviewSnapshot,
    account_identity: &str,
    kst_date: &str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    observed_at_utc: UtcTimestamp,
    historical_day: bool,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    opening_valid: Option<&DebriefEquityObservation>,
    current_valid: Option<&DebriefEquityObservation>,
) -> Result<SessionSliceProjection, LabError> {
    let _full_review = automation_review::build_performance(snapshot)?;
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
    let late_fills = fills
        .iter()
        .copied()
        .filter(|row| row.recorded_at_utc >= kst_day_end_utc)
        .collect::<Vec<_>>();
    let late_received_fill_count =
        checked_count(late_fills.len(), "late debrief fill count overflow")?;
    let latest_late_fill_recorded_at_utc = late_fills.iter().map(|row| row.recorded_at_utc).max();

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
    let include_end = !historical_day;
    let accounting = automation_review::daily_accounting_projection(
        snapshot,
        kst_day_start_utc,
        accounting_cutoff_utc,
        observed_at_utc,
        include_end,
        start_mark,
        end_mark,
    )?;
    let opening_strategy_quantity = opening_strategy_quantity_for_snapshot(
        snapshot,
        kst_day_start_utc,
        accounting_cutoff_utc,
        observed_at_utc,
        include_end,
        accounting,
    )?;
    let (source_digest, source_digest_version, legacy_pre_v31_digest) =
        debrief_source_digest_with_legacy(&DailySourceDigestInput {
            snapshot,
            account_identity,
            kst_date,
            start: kst_day_start_utc,
            end: kst_day_end_utc,
            economic_cutoff: accounting_cutoff_utc,
            receipt_cutoff: observed_at_utc,
            include_end,
            opening: opening_equity,
            current: current_equity,
            start_mark,
            end_mark,
        })?;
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
    let daily_evidence = has_daily_evidence(
        snapshot,
        &fills,
        opening_valid.is_some(),
        current_valid.is_some(),
        kst_day_start_utc,
        accounting_cutoff_utc,
    );
    Ok(SessionSliceProjection {
        accounting,
        opening_strategy_quantity,
        executed_fill_count,
        late_received_fill_count,
        latest_late_fill_recorded_at_utc,
        source_digest,
        source_digest_version,
        legacy_pre_v31_digest,
        observed_until_utc,
        has_daily_evidence: daily_evidence,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "single bounded session-slice projection shared identically between AutomationDailyDebrief and AutomationAccountDailySettlement"
)]
pub(super) fn project_bounded_session_slice(
    bounded: &BoundedDailyDebriefSource,
    account_identity: &str,
    kst_date: &str,
    kst_day_start_utc: UtcTimestamp,
    kst_day_end_utc: UtcTimestamp,
    observed_at_utc: UtcTimestamp,
    opening_equity: Option<&DebriefEquityObservation>,
    current_equity: Option<&DebriefEquityObservation>,
    opening_valid: Option<&DebriefEquityObservation>,
    current_valid: Option<&DebriefEquityObservation>,
) -> Result<SessionSliceProjection, LabError> {
    let source_digest = ContentHash::of_value(&BoundedDailySourceProjection {
        schema_version: BOUNDED_AUTOMATION_DAILY_DEBRIEF_DIGEST_VERSION,
        session_id: &bounded.session_id,
        mode: bounded.mode,
        account_identity,
        kst_date,
        kst_day_start_utc,
        kst_day_end_utc,
        economic_cutoff_utc: bounded.accounting_cutoff_utc,
        facts_digest: &bounded.facts_digest,
        opening_inventory: &bounded.opening_inventory,
        start_mark: bounded.start_mark.as_ref(),
        end_mark: bounded.end_mark.as_ref(),
        opening_equity,
        current_equity,
    })?;
    let observed_until_utc = bounded
        .observed_until_utc
        .into_iter()
        .chain(opening_valid.map(|obs| obs.observed_at_utc))
        .chain(current_valid.map(|obs| obs.observed_at_utc))
        .filter(|time| *time <= observed_at_utc)
        .max();
    let daily_evidence =
        bounded.has_daily_evidence || opening_valid.is_some() || current_valid.is_some();
    let opening_strategy_quantity = if bounded.accounting.unavailable_reason.is_some()
        || bounded.accounting.fill_at_start_boundary
    {
        None
    } else {
        bounded.opening_strategy_quantity
    };
    Ok(SessionSliceProjection {
        accounting: bounded.accounting,
        opening_strategy_quantity,
        executed_fill_count: bounded.executed_fill_count,
        late_received_fill_count: bounded.late_received_fill_count,
        latest_late_fill_recorded_at_utc: bounded.latest_late_fill_recorded_at_utc,
        source_digest,
        source_digest_version: DebriefSourceDigestVersion::BoundedV1,
        legacy_pre_v31_digest: None,
        observed_until_utc,
        has_daily_evidence: daily_evidence,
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

/// Compute both the canonical post-migration-0031 `source_digest` and, when fills carry
/// post-0031 receipt sequence metadata, the exact pre-migration-0031 fill projection digest
/// (fills with `receipt_sequence: None, receipt_order_inferred: false`, sorted by
/// `(stored_trade_time_utc, trade_uuid)`).
fn debrief_source_digest_with_legacy(
    input: &DailySourceDigestInput<'_>,
) -> Result<(ContentHash, DebriefSourceDigestVersion, Option<ContentHash>), LabError> {
    let mut included_orders = input
        .snapshot
        .orders
        .iter()
        .filter(|row| {
            row.order.created_at_utc < input.economic_cutoff
                || (input.include_end && row.order.created_at_utc == input.economic_cutoff)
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
    let mut fills = input
        .snapshot
        .fills
        .iter()
        .filter(|row| {
            included_order_ids.contains(&row.fill.client_identifier)
                && row.recorded_at_utc <= input.receipt_cutoff
        })
        .collect::<Vec<_>>();
    fills.sort_by_key(|row| row.execution_order());
    let mut fees = input
        .snapshot
        .fee_accruals
        .iter()
        .filter(|row| {
            included_order_ids.contains(&row.client_identifier)
                && row.observed_at_utc <= input.receipt_cutoff
        })
        .collect::<Vec<_>>();
    fees.sort_by(|left, right| {
        (&left.client_identifier, left.sequence).cmp(&(&right.client_identifier, right.sequence))
    });
    let has_v31_receipt_order = fills
        .iter()
        .any(|row| row.receipt_sequence.is_some() || row.receipt_order_inferred);
    let version = if has_v31_receipt_order || fills.is_empty() {
        DebriefSourceDigestVersion::V31ReceiptSequence
    } else {
        DebriefSourceDigestVersion::PreV31FillOrder
    };
    let current_digest = hash_daily_source_projection(input, &included_orders, &fills, &fees)?;
    let legacy_pre_v31_digest = if fills.is_empty() {
        None
    } else {
        let legacy_fills_owned = legacy_pre_v31_fills(&fills);
        let legacy_fill_refs = legacy_fills_owned.iter().collect::<Vec<_>>();
        let legacy_digest =
            hash_daily_source_projection(input, &included_orders, &legacy_fill_refs, &fees)?;
        (legacy_digest != current_digest).then_some(legacy_digest)
    };
    Ok((current_digest, version, legacy_pre_v31_digest))
}

fn hash_daily_source_projection(
    input: &DailySourceDigestInput<'_>,
    orders: &[&AutomationReviewOrder],
    fills: &[&AutomationReviewFill],
    fee_accruals: &[&AutomationReviewFee],
) -> Result<ContentHash, LabError> {
    ContentHash::of_value(&DailySourceProjection {
        schema_version: AUTOMATION_DAILY_DEBRIEF_SCHEMA_VERSION,
        session_id: &input.snapshot.session.session_id,
        mode: input.snapshot.session.mode,
        account_identity: input.account_identity,
        kst_date: input.kst_date,
        kst_day_start_utc: input.start,
        kst_day_end_utc: input.end,
        economic_cutoff_utc: input.economic_cutoff,
        orders: orders.to_vec(),
        fills: fills.to_vec(),
        fee_accruals: fee_accruals.to_vec(),
        opening_inventory: &input.snapshot.opening_inventory,
        start_mark: input.start_mark,
        end_mark: input.end_mark,
        opening_equity: input.opening,
        current_equity: input.current,
    })
}

fn legacy_pre_v31_fills(fills: &[&AutomationReviewFill]) -> Vec<AutomationReviewFill> {
    let mut legacy = fills
        .iter()
        .map(|row| {
            let mut cloned = (*row).clone();
            cloned.receipt_sequence = None;
            cloned.receipt_order_inferred = false;
            cloned
        })
        .collect::<Vec<_>>();
    legacy.sort_by(|left, right| {
        (left.stored_trade_time_utc, &left.fill.trade_uuid)
            .cmp(&(right.stored_trade_time_utc, &right.fill.trade_uuid))
    });
    legacy
}

fn opening_strategy_quantity_for_snapshot(
    snapshot: &AutomationReviewSnapshot,
    kst_day_start_utc: UtcTimestamp,
    accounting_cutoff_utc: UtcTimestamp,
    receipt_cutoff_utc: UtcTimestamp,
    include_end: bool,
    accounting: automation_review::DailyAccountingProjection,
) -> Result<Option<AssetQuantity>, LabError> {
    if accounting.unavailable_reason.is_some() || accounting.fill_at_start_boundary {
        return Ok(None);
    }
    let mut qty = snapshot
        .opening_inventory
        .as_ref()
        .map_or(Decimal::ZERO, |opening| opening.base_quantity.get());
    if qty > Decimal::ZERO {
        return Ok(None);
    }
    let released_before_start = snapshot.position_releases.iter().any(|release| {
        release.released_at_utc <= receipt_cutoff_utc && release.released_at_utc < kst_day_start_utc
    });
    if released_before_start {
        return Ok(None);
    }
    let relevant_orders = snapshot
        .orders
        .iter()
        .filter(|row| {
            row.order.created_at_utc < accounting_cutoff_utc
                || (include_end && row.order.created_at_utc == accounting_cutoff_utc)
        })
        .map(|row| row.order.client_identifier.clone())
        .collect::<BTreeSet<_>>();
    let mut prior_fills = snapshot
        .fills
        .iter()
        .filter(|row| {
            relevant_orders.contains(&row.fill.client_identifier)
                && row.recorded_at_utc <= receipt_cutoff_utc
                && row.stored_trade_time_utc < kst_day_start_utc
        })
        .collect::<Vec<_>>();
    prior_fills.sort_by_key(|row| row.execution_order());
    if !prior_fills.is_empty() && snapshot.opening_inventory.is_none() {
        return Ok(None);
    }
    for row in prior_fills {
        match row.fill.side {
            AutomationSide::Bid => {
                qty = qty.checked_add(row.fill.volume.get()).ok_or_else(|| {
                    LabError::AccountingInvariant("opening strategy quantity overflow".into())
                })?;
            }
            AutomationSide::Ask => {
                if row.fill.volume.get() > qty {
                    return Ok(None);
                }
                qty = qty.checked_sub(row.fill.volume.get()).ok_or_else(|| {
                    LabError::AccountingInvariant("opening strategy quantity underflow".into())
                })?;
            }
        }
    }
    Ok(Some(AssetQuantity::new(qty)?))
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

fn checked_count(count: usize, message: &'static str) -> Result<u64, LabError> {
    u64::try_from(count).map_err(|_| LabError::ResourceLimit(message.into()))
}
