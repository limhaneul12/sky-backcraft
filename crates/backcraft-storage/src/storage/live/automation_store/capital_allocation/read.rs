//! Read-only capital views over `Store`: account capital summary, per-session capital
//! status, and allocation and capital-event pages.

use super::{
    MAX_AUTOMATION_PAGE, SessionCapitalProjectionInput, Store, build_segregation_view_in_tx,
    compute_account_cash_pool_in_tx, compute_session_cash_accounting_in_tx, decode_allocation_row,
    decode_event_row, from_sql_u64, json_error, latest_mark_price,
    load_latest_snapshot_for_account, load_session_capital_projection_in_tx, local_reservations,
    mode_name, parse_mode, sql_error, validate_account_identity,
};
use backcraft_contracts::{
    AutomationAccountCapitalSummaryView, AutomationCapitalAllocationId,
    AutomationCapitalAllocationPage, AutomationCapitalEventPage, AutomationRiskPolicy,
    AutomationSessionCapitalStatusView, AutomationSessionId, AutomationSessionMode, LabError,
    QuoteAmount, UtcTimestamp,
};
use rusqlite::{OptionalExtension, params};
use rust_decimal::Decimal;

/// Explicit non-guessing reason surfaced for legacy sessions without an allocation record.
const UNATTRIBUTED_LEGACY_SESSION_REASON: &str = "UNATTRIBUTED_LEGACY_SESSION: session has no durable capital allocation record; historical capital attribution is not inferred";

impl Store {
    /// Reconcile the account-wide shared cap, active allocations, and 5-way segregation.
    ///
    /// # Errors
    /// Rejects invalid account identity or SQLite/decoding failures.
    pub fn automation_account_capital_summary(
        &self,
        account_identity: &str,
        mode: AutomationSessionMode,
        now: UtcTimestamp,
    ) -> Result<AutomationAccountCapitalSummaryView, LabError> {
        validate_account_identity(mode, account_identity)?;
        let snapshot = load_latest_snapshot_for_account(&self.connection, account_identity)?;
        let balances = snapshot
            .as_ref()
            .map_or(&[][..], |(_, _, items)| items.as_slice());
        let krw = balances.iter().find(|b| b.currency == "KRW");
        let quote_free = snapshot
            .as_ref()
            .map(|_| krw.map_or(Decimal::ZERO, |b| b.balance));
        let quote_locked = snapshot
            .as_ref()
            .map(|_| krw.map_or(Decimal::ZERO, |b| b.locked));
        let (local_reserved_opt, _) =
            local_reservations(&self.connection, account_identity, "KRW")?;
        let local_reserved = local_reserved_opt.map_or(Decimal::ZERO, QuoteAmount::get);
        let pool = compute_account_cash_pool_in_tx(
            &self.connection,
            account_identity,
            mode,
            quote_free,
            local_reserved,
            None,
        )?;
        let remaining_allocatable = pool
            .account_cap
            .as_ref()
            .map(|cap| {
                cap.max_account_capital_krw
                    .get()
                    .checked_sub(pool.total_active_allocated_krw)
                    .and_then(|v| v.checked_sub(pool.account_held_funds_krw))
                    .ok_or_else(|| {
                        LabError::AccountingInvariant("remaining allocatable cap underflow".into())
                    })
                    .map(|v| v.max(Decimal::ZERO))
                    .and_then(QuoteAmount::new)
            })
            .transpose()?;
        let segregation = build_segregation_view_in_tx(
            &self.connection,
            account_identity,
            mode,
            balances,
            &pool,
            None,
            None,
            None,
        )?;
        Ok(AutomationAccountCapitalSummaryView {
            account_identity: account_identity.to_owned(),
            mode,
            account_cap: pool.account_cap,
            total_active_allocated_krw: QuoteAmount::new(pool.total_active_allocated_krw)?,
            total_active_strategy_held_funds_krw: QuoteAmount::new(
                pool.total_active_strategy_held_funds_krw,
            )?,
            remaining_allocatable_cap_krw: remaining_allocatable,
            account_quote_free_krw: quote_free.map(QuoteAmount::new).transpose()?,
            account_quote_exchange_locked_krw: quote_locked.map(QuoteAmount::new).transpose()?,
            account_local_reserved_quote_krw: QuoteAmount::new(local_reserved)?,
            account_tradable_free_quote_krw: pool
                .account_tradable_free_raw
                .map(|raw| QuoteAmount::new(raw.max(Decimal::ZERO)))
                .transpose()?,
            active_allocations: pool.active_allocations,
            segregation,
            observed_at_utc: now,
        })
    }

    /// Inspect one session's capital allocation status and 5-way segregation breakdown.
    /// Legacy sessions without an explicit allocation record return `capital_allocation: None`
    /// with `unattributed_legacy_session: true` and never backfill historical attribution.
    ///
    /// # Errors
    /// Rejects unknown session ids or SQLite/decoding failures.
    pub fn automation_session_capital_status(
        &self,
        session_id: &AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationSessionCapitalStatusView, LabError> {
        let row = self
            .connection
            .query_row(
                "SELECT account_identity, mode, risk_json FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
            .ok_or_else(|| LabError::InvalidConfig("unknown automation session".into()))?;
        let account_identity = row.0;
        let mode = parse_mode(&row.1)?;
        let risk: AutomationRiskPolicy = serde_json::from_str(&row.2).map_err(json_error)?;
        let snapshot = load_latest_snapshot_for_account(&self.connection, &account_identity)?;
        let balances = snapshot
            .as_ref()
            .map_or(&[][..], |(_, _, items)| items.as_slice());
        let snapshot_quote_free = snapshot.as_ref().map(|_| {
            balances
                .iter()
                .find(|b| b.currency == "KRW")
                .map_or(Decimal::ZERO, |b| b.balance)
        });
        let (local_reserved_opt, _) =
            local_reservations(&self.connection, &account_identity, "KRW")?;
        let local_reserved_quote = local_reserved_opt.map_or(Decimal::ZERO, QuoteAmount::get);
        let mark_price = latest_mark_price(&self.connection, session_id)?;

        let projection = load_session_capital_projection_in_tx(
            &self.connection,
            SessionCapitalProjectionInput {
                session_id,
                account_identity: &account_identity,
                mode,
                risk: &risk,
                balances,
                snapshot_quote_free,
                local_reserved_quote,
                mark_price,
                external_flow: None,
                now,
            },
        )?;

        if let Some(proj) = projection {
            let account_cap = proj.account_cap.clone();
            let segregation = proj.segregation.clone();
            Ok(AutomationSessionCapitalStatusView {
                session_id: session_id.clone(),
                account_identity,
                mode,
                unattributed_legacy_session: false,
                unattributed_reason: None,
                account_cap,
                capital_allocation: Some(proj),
                segregation,
                observed_at_utc: now,
            })
        } else {
            let pool = compute_account_cash_pool_in_tx(
                &self.connection,
                &account_identity,
                mode,
                snapshot_quote_free,
                local_reserved_quote,
                Some(session_id),
            )?;
            let acct = compute_session_cash_accounting_in_tx(&self.connection, session_id)?;
            let segregation = build_segregation_view_in_tx(
                &self.connection,
                &account_identity,
                mode,
                balances,
                &pool,
                Some((session_id, &acct, Decimal::ZERO)),
                None,
                None,
            )?;
            Ok(AutomationSessionCapitalStatusView {
                session_id: session_id.clone(),
                account_identity,
                mode,
                unattributed_legacy_session: true,
                unattributed_reason: Some(UNATTRIBUTED_LEGACY_SESSION_REASON.to_owned()),
                account_cap: pool.account_cap,
                capital_allocation: None,
                segregation,
                observed_at_utc: now,
            })
        }
    }

    /// List durable strategy capital allocations with optional account/mode filters.
    ///
    /// # Errors
    /// Rejects out-of-range page limits or SQLite/decoding failures.
    pub fn automation_list_capital_allocations(
        &self,
        account_identity: Option<&str>,
        mode: Option<AutomationSessionMode>,
        include_recalled: bool,
        offset: u32,
        limit: u32,
    ) -> Result<AutomationCapitalAllocationPage, LabError> {
        if limit == 0 || limit > MAX_AUTOMATION_PAGE {
            return Err(LabError::InvalidConfig(format!(
                "capital allocation page limit must be in 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let mode_str = mode.map(mode_name);
        let state_filter = if include_recalled {
            None
        } else {
            Some("ACTIVE")
        };
        let total_raw: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_strategy_capital_allocations \
                 WHERE (?1 IS NULL OR account_identity=?1) \
                   AND (?2 IS NULL OR mode=?2) \
                   AND (?3 IS NULL OR state=?3)",
                params![account_identity, mode_str, state_filter],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_raw)?;

        let mut stmt = self
            .connection
            .prepare(
                "SELECT allocation_id, account_identity, mode, policy_id, revision_id, \
                        definition_digest, session_id, approval_id, approval_digest, \
                        allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                        max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                        valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                        updated_at_utc, last_request_id, note \
                 FROM automation_strategy_capital_allocations \
                 WHERE (?1 IS NULL OR account_identity=?1) \
                   AND (?2 IS NULL OR mode=?2) \
                   AND (?3 IS NULL OR state=?3) \
                 ORDER BY updated_at_utc DESC, allocation_id ASC \
                 LIMIT ?4 OFFSET ?5",
            )
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(
                params![
                    account_identity,
                    mode_str,
                    state_filter,
                    i64::from(limit),
                    i64::from(offset)
                ],
                decode_allocation_row,
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let items: Vec<_> = rows.into_iter().collect::<Result<_, _>>()?;
        let returned_count = u64::try_from(items.len()).unwrap_or(0);
        let next_offset = if u64::from(offset).saturating_add(returned_count) < total_count {
            offset.checked_add(limit)
        } else {
            None
        };
        Ok(AutomationCapitalAllocationPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }

    /// List append-only capital allocation and recall ledger events (newest first).
    ///
    /// # Errors
    /// Rejects out-of-range page limits or SQLite/decoding failures.
    pub fn automation_list_capital_events(
        &self,
        account_identity: Option<&str>,
        allocation_id: Option<&AutomationCapitalAllocationId>,
        session_id: Option<&AutomationSessionId>,
        offset: u32,
        limit: u32,
    ) -> Result<AutomationCapitalEventPage, LabError> {
        if limit == 0 || limit > MAX_AUTOMATION_PAGE {
            return Err(LabError::InvalidConfig(format!(
                "capital event page limit must be in 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let alloc_str = allocation_id.map(AutomationCapitalAllocationId::as_str);
        let session_str = session_id.map(AutomationSessionId::as_str);
        let total_raw: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_strategy_capital_events \
                 WHERE (?1 IS NULL OR account_identity=?1) \
                   AND (?2 IS NULL OR allocation_id=?2) \
                   AND (?3 IS NULL OR session_id=?3)",
                params![account_identity, alloc_str, session_str],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_raw)?;

        let mut stmt = self
            .connection
            .prepare(
                "SELECT event_sequence, event_kind, account_identity, mode, allocation_id, \
                        session_id, approval_id, request_id, version, delta_allocated_krw, \
                        allocated_after_krw, held_funds_after_krw, valid_from_utc, \
                        valid_until_utc, detail_json, observed_at_utc \
                 FROM automation_strategy_capital_events \
                 WHERE (?1 IS NULL OR account_identity=?1) \
                   AND (?2 IS NULL OR allocation_id=?2) \
                   AND (?3 IS NULL OR session_id=?3) \
                 ORDER BY event_sequence DESC \
                 LIMIT ?4 OFFSET ?5",
            )
            .map_err(sql_error)?;
        let rows = stmt
            .query_map(
                params![
                    account_identity,
                    alloc_str,
                    session_str,
                    i64::from(limit),
                    i64::from(offset)
                ],
                decode_event_row,
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let items: Vec<_> = rows.into_iter().collect::<Result<_, _>>()?;
        let returned_count = u64::try_from(items.len()).unwrap_or(0);
        let next_offset = if u64::from(offset).saturating_add(returned_count) < total_count {
            offset.checked_add(limit)
        } else {
            None
        };
        Ok(AutomationCapitalEventPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }
}
