//! Streamed carry-forward accounting fold: fenced opening inventory and position
//! releases, relevant-order scan with fee-accrual validation, and the fill fold.

use super::{
    FoldRunOptions, LedgerFence, MAX_EVENT_DETAIL_PROBE_BYTES, OrderScanSummary,
    StreamedFoldResult, is_terminal_order_state, parse_order_state, query_optional_text,
    to_sql_i64,
};
use crate::storage::live::automation_review::{
    find_opening_snapshot, load_opening_balances, load_position_releases, opening_base_quantity,
    parse_decimal, parse_side,
};
use crate::storage::{json_error, sql_error};
use backcraft_contracts::{
    AssetQuantity, AutomationFillView, AutomationOrderIdentifier, AutomationPeriodFillItem,
    AutomationReviewOpeningInventory, AutomationReviewPositionRelease, AutomationReviewSession,
    AutomationSessionId, ContentHash, LabError, MarketId, PriceKrw, QuoteAmount, UtcTimestamp,
};
use backcraft_reporting::reporting::automation_review::{
    PeriodAccountingFold, PeriodBoundaryFlags, PeriodFillStep, allocate_order_fees,
};
use rusqlite::{Connection, OptionalExtension, params};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MAX_MISSING_FEE_ACCRUAL_WARNINGS: usize = 32;

#[derive(Debug, Clone, Copy)]
struct ResolvedOrderAtFence {
    paid_fee_krw: Decimal,
    unresolved: bool,
}

pub(super) fn run_streamed_accounting_fold(
    connection: &Connection,
    session: &AutomationReviewSession,
    options: &FoldRunOptions,
) -> Result<StreamedFoldResult, LabError> {
    let opening_inventory = load_opening_inventory_fenced(connection, session, options.fence)?;
    let (releases_before_start, releases_in_period) = load_fenced_position_releases(
        connection,
        &session.session_id,
        options.period_start_utc,
        options.period_end_utc,
        options.include_end,
        options.fence,
    )?;

    let (order_scan, historical_paid_overrides) = scan_relevant_orders(
        connection,
        session,
        options.period_start_utc,
        options.period_end_utc,
        options.include_end,
        options.fence,
    )?;

    let mut fold = PeriodAccountingFold::new(
        opening_inventory.as_ref(),
        options.period_start_utc,
        options.period_end_utc,
        options.include_end,
    )?;

    let (facts_digest, fills_page) = stream_fills_into_fold(
        connection,
        session,
        options,
        &order_scan,
        &historical_paid_overrides,
        &mut fold,
    )?;

    Ok(StreamedFoldResult {
        fold,
        order_scan,
        opening_inventory,
        releases_before_start,
        releases_in_period,
        facts_digest,
        fills_page,
    })
}

fn load_opening_inventory_fenced(
    connection: &Connection,
    session: &AutomationReviewSession,
    fence: LedgerFence,
) -> Result<Option<AutomationReviewOpeningInventory>, LabError> {
    let first_order_raw = query_optional_text(
        connection,
        "SELECT MIN(created_at_utc) FROM automation_orders \
         WHERE session_id=?1 AND created_at_utc<=?2",
        params![
            session.session_id.as_str(),
            fence.as_of_recorded_at_utc.to_rfc3339()
        ],
    )?;
    let Some(first_order_raw) = first_order_raw else {
        return Ok(None);
    };
    let first_order_at = UtcTimestamp::parse_rfc3339(&first_order_raw)?;
    let account_identity: String = connection
        .query_row(
            "SELECT account_identity FROM automation_sessions WHERE session_id=?1",
            [session.session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let Some(metadata) =
        find_opening_snapshot(connection, session, &account_identity, first_order_at)?
    else {
        return Ok(None);
    };
    let balances = load_opening_balances(connection, &metadata)?;
    let base_quantity = opening_base_quantity(&balances, session.market.base.code())?;
    Ok(Some(AutomationReviewOpeningInventory {
        snapshot_sequence: metadata.sequence,
        source_mode: session.mode,
        observed_at_utc: metadata.observed_at_utc,
        base_quantity,
        balances_digest: metadata.balances_digest,
    }))
}

fn load_fenced_position_releases(
    connection: &Connection,
    session_id: &AutomationSessionId,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    include_end: bool,
    fence: LedgerFence,
) -> Result<
    (
        Vec<AutomationReviewPositionRelease>,
        Vec<AutomationReviewPositionRelease>,
    ),
    LabError,
> {
    let all = load_position_releases(connection, session_id)?;
    let fenced = all
        .into_iter()
        .filter(|release| release.released_at_utc <= fence.as_of_recorded_at_utc)
        .collect::<Vec<_>>();
    if fenced.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let last_fill_recorded = query_optional_text(
        connection,
        "SELECT MAX(created_at_utc) FROM automation_fills \
         WHERE session_id=?1 AND receipt_sequence<=?2",
        params![session_id.as_str(), to_sql_i64(fence.max_receipt_sequence)?],
    )?
    .map(|raw| UtcTimestamp::parse_rfc3339(&raw))
    .transpose()?;
    let mut before_start = Vec::new();
    let mut in_period = Vec::new();
    for release in fenced {
        if release.quantity.get() <= Decimal::ZERO
            || last_fill_recorded.is_some_and(|time| release.released_at_utc < time)
        {
            return Err(LabError::DataCorrupt(
                "position release is empty or precedes a session fill".into(),
            ));
        }
        if release.released_at_utc < period_start_utc {
            before_start.push(release);
        } else if release.released_at_utc < period_end_utc
            || (include_end && release.released_at_utc == period_end_utc)
        {
            in_period.push(release);
        }
    }
    Ok((before_start, in_period))
}

#[expect(
    clippy::too_many_lines,
    reason = "single streaming SQLite scan validates order metadata, fee accruals, and historical order reconstruction in O(1) memory"
)]
fn scan_relevant_orders(
    connection: &Connection,
    session: &AutomationReviewSession,
    period_start_utc: UtcTimestamp,
    period_end_utc: UtcTimestamp,
    include_end: bool,
    fence: LedgerFence,
) -> Result<(OrderScanSummary, BTreeMap<String, Decimal>), LabError> {
    let comparator = if include_end { "<=" } else { "<" };
    let sql = format!(
        "SELECT o.client_identifier, o.market, o.side, o.state, \
                o.executed_volume, o.paid_fee_krw, o.trades_count, \
                o.decision_mark_krw, o.created_at_utc, o.updated_at_utc, \
                (SELECT COUNT(*) FROM automation_fills f \
                  WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                    AND f.receipt_sequence<=?3), \
                (SELECT COUNT(*) FROM automation_fills f \
                  WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                    AND f.receipt_sequence>?3), \
                (SELECT MIN(f.trade_time_utc) FROM automation_fills f \
                  WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                    AND f.receipt_sequence<=?3) \
         FROM automation_orders o \
         WHERE o.session_id=?1 \
           AND o.created_at_utc<=?2 \
           AND ( \
             o.created_at_utc {comparator} ?4 \
             OR EXISTS ( \
               SELECT 1 FROM automation_fills f \
               WHERE f.session_id=o.session_id AND f.client_identifier=o.client_identifier \
                 AND f.receipt_sequence<=?3 AND f.trade_time_utc {comparator} ?4 \
             ) \
           ) \
         ORDER BY o.created_at_utc, o.client_identifier"
    );
    let mut statement = connection.prepare(&sql).map_err(sql_error)?;
    let mut accrual_stmt = connection
        .prepare(
            "SELECT sequence, delta_paid_fee_krw, cumulative_paid_fee_krw, observed_at_utc \
             FROM automation_fee_accruals \
             WHERE client_identifier=?1 AND observed_at_utc<=?2 \
             ORDER BY sequence",
        )
        .map_err(sql_error)?;
    let mut fill_vol_stmt = connection
        .prepare(
            "SELECT volume FROM automation_fills \
             WHERE session_id=?1 AND client_identifier=?2 AND receipt_sequence<=?3",
        )
        .map_err(sql_error)?;
    let mut reconciled_stmt = connection
        .prepare(
            "SELECT CASE WHEN length(CAST(detail_json AS BLOB))<=?4 THEN detail_json END \
             FROM automation_session_events \
             WHERE session_id=?1 AND sequence<=?2 AND kind='ORDER_RECONCILED' \
               AND CASE WHEN kind='ORDER_RECONCILED' AND length(CAST(detail_json AS BLOB))<=?4 \
                        THEN json_extract(detail_json, '$.client_identifier') END = ?3 \
             ORDER BY sequence DESC LIMIT 1",
        )
        .map_err(sql_error)?;

    let as_of_text = fence.as_of_recorded_at_utc.to_rfc3339();
    let max_receipt_i64 = to_sql_i64(fence.max_receipt_sequence)?;
    let max_event_i64 = to_sql_i64(fence.max_event_sequence)?;
    let end_text = period_end_utc.to_rfc3339();

    let mut rows = statement
        .query(params![
            session.session_id.as_str(),
            as_of_text,
            max_receipt_i64,
            end_text,
        ])
        .map_err(sql_error)?;

    let mut summary = OrderScanSummary {
        period_order_count: 0,
        before_start: PeriodBoundaryFlags::default(),
        by_end: PeriodBoundaryFlags::default(),
        warnings: Vec::new(),
    };
    let mut missing_accrual_warning_count = 0_usize;
    let mut historical_paid_overrides = BTreeMap::new();

    while let Some(row) = rows.next().map_err(sql_error)? {
        let raw_identifier: String = row.get(0).map_err(sql_error)?;
        let raw_market: String = row.get(1).map_err(sql_error)?;
        let raw_side: String = row.get(2).map_err(sql_error)?;
        let raw_state: String = row.get(3).map_err(sql_error)?;
        let raw_executed_volume: String = row.get(4).map_err(sql_error)?;
        let raw_paid_fee: String = row.get(5).map_err(sql_error)?;
        let raw_trades_count: i64 = row.get(6).map_err(sql_error)?;
        let raw_decision_mark: String = row.get(7).map_err(sql_error)?;
        let raw_created_at: String = row.get(8).map_err(sql_error)?;
        let raw_updated_at: String = row.get(9).map_err(sql_error)?;
        let raw_fenced_fills: i64 = row.get(10).map_err(sql_error)?;
        let raw_post_fence_fills: i64 = row.get(11).map_err(sql_error)?;
        let raw_min_fill_time: Option<String> = row.get(12).map_err(sql_error)?;

        let identifier = AutomationOrderIdentifier::new(raw_identifier)?;
        let market = MarketId::parse_upbit(&raw_market)?;
        let _side = parse_side(&raw_side)?;
        let state = parse_order_state(&raw_state)?;
        let executed_volume = parse_decimal(&raw_executed_volume)?;
        let paid_fee = parse_decimal(&raw_paid_fee)?;
        let trades_count = u64::try_from(raw_trades_count)
            .map_err(|_| LabError::DataCorrupt("negative order trade count".into()))?;
        let decision_mark = parse_decimal(&raw_decision_mark)?;
        let created_at = UtcTimestamp::parse_rfc3339(&raw_created_at)?;
        let updated_at = UtcTimestamp::parse_rfc3339(&raw_updated_at)?;
        let fenced_fills = u64::try_from(raw_fenced_fills)
            .map_err(|_| LabError::DataCorrupt("negative fenced fill count".into()))?;
        let post_fence_fills = u64::try_from(raw_post_fence_fills)
            .map_err(|_| LabError::DataCorrupt("negative post-fence fill count".into()))?;
        let min_fill_time = raw_min_fill_time
            .as_deref()
            .map(UtcTimestamp::parse_rfc3339)
            .transpose()?;

        if market != session.market || decision_mark <= Decimal::ZERO || updated_at < created_at {
            return Err(LabError::DataCorrupt(
                "automation order differs from its session identity or timestamps".into(),
            ));
        }

        if created_at == fence.as_of_recorded_at_utc
            && fenced_fills == 0
            && order_created_after_event_fence(
                connection,
                &session.session_id,
                identifier.as_str(),
                fence.max_event_sequence,
            )?
        {
            continue;
        }

        if created_at >= period_start_utc
            && (created_at < period_end_utc || (include_end && created_at == period_end_utc))
        {
            summary.period_order_count =
                summary.period_order_count.checked_add(1).ok_or_else(|| {
                    LabError::ResourceLimit("automation period order count overflow".into())
                })?;
        }

        let (accrual_count, accrual_cumulative) =
            validate_order_fee_accruals(&mut accrual_stmt, identifier.as_str(), &as_of_text)?;

        let fenced_fill_volume = if fenced_fills > 0 {
            sum_order_fenced_fill_volume(
                &mut fill_vol_stmt,
                session.session_id.as_str(),
                identifier.as_str(),
                max_receipt_i64,
            )?
        } else {
            Decimal::ZERO
        };

        let mutated_after_fence = updated_at > fence.as_of_recorded_at_utc || post_fence_fills > 0;
        let resolved = if mutated_after_fence {
            let historical = resolve_historical_order_state(
                &mut reconciled_stmt,
                session.session_id.as_str(),
                max_event_i64,
                identifier.as_str(),
                accrual_cumulative,
                fenced_fill_volume,
                post_fence_fills,
            )?;
            historical_paid_overrides.insert(identifier.to_string(), historical.paid_fee_krw);
            historical
        } else {
            let terminal = is_terminal_order_state(state);
            let coverage_matches =
                fenced_fill_volume == executed_volume && fenced_fills == trades_count;
            ResolvedOrderAtFence {
                paid_fee_krw: paid_fee,
                unresolved: !terminal || !coverage_matches,
            }
        };

        if accrual_cumulative > resolved.paid_fee_krw {
            return Err(LabError::DataCorrupt(
                "automation fee accrual cumulative amount exceeds order paid fee".into(),
            ));
        }

        let mut order_unresolved = resolved.unresolved;
        if accrual_count > 0 && accrual_cumulative != resolved.paid_fee_krw {
            order_unresolved = true;
        }
        if accrual_count == 0 && !resolved.paid_fee_krw.is_zero() {
            missing_accrual_warning_count += 1;
            if missing_accrual_warning_count <= MAX_MISSING_FEE_ACCRUAL_WARNINGS {
                summary
                    .warnings
                    .push(format!("FEE_ACCRUAL_HISTORY_MISSING:{identifier}"));
            } else if missing_accrual_warning_count == MAX_MISSING_FEE_ACCRUAL_WARNINGS + 1 {
                summary
                    .warnings
                    .push("FEE_ACCRUAL_HISTORY_MISSING_TRUNCATED".into());
            }
        }
        if fenced_fills == 0 && !resolved.paid_fee_krw.is_zero() {
            order_unresolved = true;
        }

        let affects_before_start = created_at < period_start_utc
            || min_fill_time.is_some_and(|time| time < period_start_utc);
        if order_unresolved {
            summary.by_end.unresolved = true;
            if affects_before_start {
                summary.before_start.unresolved = true;
            }
        }
        if !resolved.paid_fee_krw.is_zero() {
            summary.by_end.nonzero_fee = true;
            if affects_before_start {
                summary.before_start.nonzero_fee = true;
            }
        }
    }

    Ok((summary, historical_paid_overrides))
}

fn validate_order_fee_accruals(
    statement: &mut rusqlite::Statement<'_>,
    client_identifier: &str,
    as_of_text: &str,
) -> Result<(u64, Decimal), LabError> {
    let mut rows = statement
        .query(params![client_identifier, as_of_text])
        .map_err(sql_error)?;
    let mut expected_sequence = 0_u64;
    let mut running_cumulative = Decimal::ZERO;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let raw_seq: i64 = row.get(0).map_err(sql_error)?;
        let raw_delta: String = row.get(1).map_err(sql_error)?;
        let raw_cumulative: String = row.get(2).map_err(sql_error)?;
        let raw_observed: String = row.get(3).map_err(sql_error)?;
        let _observed = UtcTimestamp::parse_rfc3339(&raw_observed)?;
        let seq = u64::try_from(raw_seq)
            .map_err(|_| LabError::DataCorrupt("negative automation fee sequence".into()))?;
        let delta = parse_decimal(&raw_delta)?;
        let cumulative = parse_decimal(&raw_cumulative)?;
        expected_sequence = expected_sequence
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("automation fee sequence overflow".into()))?;
        running_cumulative = running_cumulative.checked_add(delta).ok_or_else(|| {
            LabError::DataCorrupt("automation cumulative fee exceeds Decimal".into())
        })?;
        if seq != expected_sequence || delta < Decimal::ZERO || cumulative != running_cumulative {
            return Err(LabError::DataCorrupt(
                "automation fee accrual sequence or cumulative amount is inconsistent".into(),
            ));
        }
    }
    Ok((expected_sequence, running_cumulative))
}

fn sum_order_fenced_fill_volume(
    statement: &mut rusqlite::Statement<'_>,
    session_id: &str,
    client_identifier: &str,
    max_receipt_i64: i64,
) -> Result<Decimal, LabError> {
    let mut rows = statement
        .query(params![session_id, client_identifier, max_receipt_i64])
        .map_err(sql_error)?;
    let mut total = Decimal::ZERO;
    while let Some(row) = rows.next().map_err(sql_error)? {
        let raw_vol: String = row.get(0).map_err(sql_error)?;
        let vol = parse_decimal(&raw_vol)?;
        total = total.checked_add(vol).ok_or_else(|| {
            LabError::ResourceLimit("automation order fill volume exceeds Decimal".into())
        })?;
    }
    Ok(total)
}

fn resolve_historical_order_state(
    reconciled_stmt: &mut rusqlite::Statement<'_>,
    session_id: &str,
    max_event_i64: i64,
    client_identifier: &str,
    accrual_cumulative: Decimal,
    fenced_fill_volume: Decimal,
    post_fence_fills: u64,
) -> Result<ResolvedOrderAtFence, LabError> {
    let detail_json: Option<Option<String>> = reconciled_stmt
        .query_row(
            params![
                session_id,
                max_event_i64,
                client_identifier,
                MAX_EVENT_DETAIL_PROBE_BYTES
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    let Some(Some(detail_json)) = detail_json else {
        return Ok(ResolvedOrderAtFence {
            paid_fee_krw: accrual_cumulative,
            unresolved: true,
        });
    };
    let detail: serde_json::Value = serde_json::from_str(&detail_json).map_err(json_error)?;
    let event_state = detail
        .get("state")
        .and_then(serde_json::Value::as_str)
        .map(parse_order_state)
        .transpose()?;
    let event_paid = parse_json_decimal(detail.get("paid_fee_krw"))?;
    let event_executed = parse_json_decimal(detail.get("executed_volume"))?;
    let paid_fee_krw = event_paid.unwrap_or(accrual_cumulative);
    let terminal = event_state.is_some_and(is_terminal_order_state);
    let volume_matches = event_executed.is_some_and(|vol| vol == fenced_fill_volume);
    Ok(ResolvedOrderAtFence {
        paid_fee_krw,
        unresolved: !terminal || post_fence_fills > 0 || !volume_matches,
    })
}

fn parse_json_decimal(value: Option<&serde_json::Value>) -> Result<Option<Decimal>, LabError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    if let Some(text) = value.as_str() {
        return Ok(Some(parse_decimal(text)?));
    }
    if let Some(number) = value.as_number() {
        return Ok(Some(backcraft_contracts::decimal_from_json_number(number)?));
    }
    Err(LabError::DataCorrupt(
        "order reconciliation event has non-decimal numeric field".into(),
    ))
}

#[expect(
    clippy::too_many_lines,
    reason = "single execution-order fill stream allocates fees via single authority, folds carry-forward state, and slices the requested page"
)]
fn stream_fills_into_fold(
    connection: &Connection,
    session: &AutomationReviewSession,
    options: &FoldRunOptions,
    order_scan: &OrderScanSummary,
    historical_paid_overrides: &BTreeMap<String, Decimal>,
    fold: &mut PeriodAccountingFold,
) -> Result<(ContentHash, Vec<AutomationPeriodFillItem>), LabError> {
    let comparator = if options.include_end { "<=" } else { "<" };
    let sql = format!(
        "SELECT f.trade_uuid, f.client_identifier, f.market, f.side, f.price_krw, \
                f.volume, f.funds_krw, f.trade_time_utc, f.source_digest, f.created_at_utc, \
                f.receipt_sequence, f.receipt_order_inferred, \
                o.market, o.side, o.paid_fee_krw, o.created_at_utc \
         FROM automation_fills f \
         LEFT JOIN automation_orders o \
           ON o.client_identifier = f.client_identifier AND o.session_id = f.session_id \
         WHERE f.session_id = ?1 \
           AND f.receipt_sequence <= ?2 \
           AND f.trade_time_utc {comparator} ?3 \
         ORDER BY f.trade_time_utc, f.receipt_sequence"
    );
    let mut fill_stmt = connection.prepare(&sql).map_err(sql_error)?;
    let mut order_fills_stmt = connection
        .prepare(
            "SELECT trade_uuid, funds_krw FROM automation_fills \
             WHERE session_id=?1 AND client_identifier=?2 AND receipt_sequence<=?3 \
             ORDER BY trade_time_utc, receipt_sequence",
        )
        .map_err(sql_error)?;

    let max_receipt_i64 = to_sql_i64(options.fence.max_receipt_sequence)?;
    let end_text = options.period_end_utc.to_rfc3339();
    let mut rows = fill_stmt
        .query(params![
            session.session_id.as_str(),
            max_receipt_i64,
            end_text
        ])
        .map_err(sql_error)?;

    let mut fee_cache = BTreeMap::<String, BTreeMap<String, Decimal>>::new();
    let mut hasher = Sha256::new();
    hasher.update(b"automation-period-fills-v1\n");
    let mut period_fill_index = 0_u64;
    let page_offset = u64::from(options.offset);
    let page_limit = usize::try_from(options.limit)
        .map_err(|_| LabError::ResourceLimit("automation period fill limit overflow".into()))?;
    let mut fills_page = Vec::new();

    while let Some(row) = rows.next().map_err(sql_error)? {
        let trade_uuid: String = row.get(0).map_err(sql_error)?;
        let raw_client_id: String = row.get(1).map_err(sql_error)?;
        let raw_market: String = row.get(2).map_err(sql_error)?;
        let raw_side: String = row.get(3).map_err(sql_error)?;
        let raw_price: String = row.get(4).map_err(sql_error)?;
        let raw_volume: String = row.get(5).map_err(sql_error)?;
        let raw_funds: String = row.get(6).map_err(sql_error)?;
        let raw_trade_time: String = row.get(7).map_err(sql_error)?;
        let raw_source_digest: String = row.get(8).map_err(sql_error)?;
        let raw_recorded_at: String = row.get(9).map_err(sql_error)?;
        let raw_receipt_seq: i64 = row.get(10).map_err(sql_error)?;
        let receipt_order_inferred: bool = row.get(11).map_err(sql_error)?;
        let order_market: Option<String> = row.get(12).map_err(sql_error)?;
        let order_side: Option<String> = row.get(13).map_err(sql_error)?;
        let order_paid_fee: Option<String> = row.get(14).map_err(sql_error)?;
        let order_created_at: Option<String> = row.get(15).map_err(sql_error)?;

        let (Some(order_market), Some(order_side), Some(order_paid_fee), Some(order_created_at)) =
            (order_market, order_side, order_paid_fee, order_created_at)
        else {
            return Err(LabError::DataCorrupt(
                "automation fill has no owned order".into(),
            ));
        };

        let client_identifier = AutomationOrderIdentifier::new(raw_client_id)?;
        let market = MarketId::parse_upbit(&raw_market)?;
        let side = parse_side(&raw_side)?;
        let price = PriceKrw::new(parse_decimal(&raw_price)?)?;
        let volume = AssetQuantity::new(parse_decimal(&raw_volume)?)?;
        let funds = QuoteAmount::new(parse_decimal(&raw_funds)?)?;
        let stored_trade_time_utc = UtcTimestamp::parse_rfc3339(&raw_trade_time)?;
        let recorded_at_utc = UtcTimestamp::parse_rfc3339(&raw_recorded_at)?;
        let source_digest = ContentHash::try_from(raw_source_digest)?;
        let receipt_sequence = u64::try_from(raw_receipt_seq)
            .map_err(|_| LabError::DataCorrupt("negative fill receipt sequence".into()))?;
        let order_created_at_utc = UtcTimestamp::parse_rfc3339(&order_created_at)?;

        if market != session.market
            || MarketId::parse_upbit(&order_market)? != market
            || parse_side(&order_side)? != side
            || receipt_sequence == 0
            || volume.get() <= Decimal::ZERO
            || funds.get() <= Decimal::ZERO
            || recorded_at_utc < stored_trade_time_utc
            || order_created_at_utc > options.fence.as_of_recorded_at_utc
        {
            return Err(LabError::DataCorrupt(
                "automation fill identity, order link, amounts, or clocks are invalid".into(),
            ));
        }

        let paid_fee = historical_paid_overrides
            .get(client_identifier.as_str())
            .copied()
            .map_or_else(|| parse_decimal(&order_paid_fee), Ok)?;
        let allocated_fee = resolve_fill_allocated_fee(
            &mut order_fills_stmt,
            &mut fee_cache,
            session.session_id.as_str(),
            client_identifier.as_str(),
            &trade_uuid,
            paid_fee,
            max_receipt_i64,
        )?;

        hasher.update(trade_uuid.as_bytes());
        hasher.update(b"|");
        hasher.update(client_identifier.as_str().as_bytes());
        hasher.update(b"|");
        hasher.update(receipt_sequence.to_le_bytes());
        hasher.update(b"|");
        hasher.update(stored_trade_time_utc.to_rfc3339().as_bytes());
        hasher.update(b"|");
        hasher.update(recorded_at_utc.to_rfc3339().as_bytes());
        hasher.update(b"|");
        hasher.update(raw_side.as_bytes());
        hasher.update(b"|");
        hasher.update(volume.get().to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(funds.get().to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(allocated_fee.to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(source_digest.as_str().as_bytes());
        hasher.update(b"\n");

        fold.push_fill(PeriodFillStep {
            side,
            volume: volume.get(),
            funds_krw: funds.get(),
            allocated_fee_krw: allocated_fee,
            stored_trade_time_utc,
            recorded_at_utc,
            receipt_sequence: Some(receipt_sequence),
            receipt_order_inferred,
        })?;

        if stored_trade_time_utc >= options.period_start_utc {
            if options.collect_page
                && period_fill_index >= page_offset
                && fills_page.len() < page_limit
            {
                let allocated_fee_krw = if order_scan.by_end.unresolved {
                    None
                } else {
                    Some(QuoteAmount::new(allocated_fee)?)
                };
                fills_page.push(AutomationPeriodFillItem {
                    fill: AutomationFillView {
                        trade_uuid,
                        client_identifier,
                        market,
                        side,
                        price_krw: price,
                        volume,
                        funds_krw: funds,
                        observed_at_utc: stored_trade_time_utc,
                    },
                    stored_trade_time_utc,
                    recorded_at_utc,
                    source_digest,
                    receipt_sequence,
                    receipt_order_inferred,
                    allocated_fee_krw,
                    late_received: recorded_at_utc >= options.period_end_utc,
                });
            }
            period_fill_index = period_fill_index.checked_add(1).ok_or_else(|| {
                LabError::ResourceLimit("automation period fill count overflow".into())
            })?;
        }
    }

    let facts_digest = ContentHash::try_from(format!("{:x}", hasher.finalize()))?;
    Ok((facts_digest, fills_page))
}

fn resolve_fill_allocated_fee(
    order_fills_stmt: &mut rusqlite::Statement<'_>,
    fee_cache: &mut BTreeMap<String, BTreeMap<String, Decimal>>,
    session_id: &str,
    client_identifier: &str,
    trade_uuid: &str,
    paid_fee: Decimal,
    max_receipt_i64: i64,
) -> Result<Decimal, LabError> {
    if let Some(entries) = fee_cache.get_mut(client_identifier)
        && let Some(fee) = entries.remove(trade_uuid)
    {
        if entries.is_empty() {
            fee_cache.remove(client_identifier);
        }
        return Ok(fee);
    }

    let mut rows = order_fills_stmt
        .query(params![session_id, client_identifier, max_receipt_i64])
        .map_err(sql_error)?;
    let mut order_fills = Vec::new();
    while let Some(row) = rows.next().map_err(sql_error)? {
        let uuid: String = row.get(0).map_err(sql_error)?;
        let raw_funds: String = row.get(1).map_err(sql_error)?;
        order_fills.push((uuid, parse_decimal(&raw_funds)?));
    }
    let funds = order_fills.iter().map(|(_, f)| *f).collect::<Vec<_>>();
    let shares = allocate_order_fees(paid_fee, &funds)?;
    let mut selected = None;
    let mut remaining = BTreeMap::new();
    for ((uuid, _), fee) in order_fills.into_iter().zip(shares) {
        if uuid == trade_uuid {
            selected = Some(fee);
        } else {
            remaining.insert(uuid, fee);
        }
    }
    if !remaining.is_empty() {
        fee_cache.insert(client_identifier.to_owned(), remaining);
    }
    selected.ok_or_else(|| {
        LabError::DataCorrupt("streamed fill missing from its order fill index".into())
    })
}

fn order_created_after_event_fence(
    connection: &Connection,
    session_id: &AutomationSessionId,
    client_identifier: &str,
    max_event_sequence: u64,
) -> Result<bool, LabError> {
    connection
        .query_row(
            "SELECT EXISTS ( \
               SELECT 1 FROM automation_session_events \
               WHERE session_id=?1 AND sequence>?2 AND kind='ORDER_ADMITTED' \
                 AND CASE WHEN kind='ORDER_ADMITTED' AND length(CAST(detail_json AS BLOB))<=?4 \
                          THEN json_extract(detail_json, '$.client_identifier') END = ?3 \
             )",
            params![
                session_id.as_str(),
                to_sql_i64(max_event_sequence)?,
                client_identifier,
                MAX_EVENT_DETAIL_PROBE_BYTES,
            ],
            |row| row.get(0),
        )
        .map_err(sql_error)
}
