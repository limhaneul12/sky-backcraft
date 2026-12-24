//! Account-wide shared capital caps, approval-bound per-strategy capital allocations,
//! append-only allocation/recall ledger events, 5-way cash/asset segregation, and
//! single-transaction order reservation enforcement.

use super::{
    MAX_AUTOMATION_PAGE, Store, account_flow, adoption_approval, from_sql_u64, json_error,
    latest_mark_price, load_live_activation_reference, local_reservations, mode_name,
    parse_decimal, parse_mode, sql_error, to_sql_u64, validate_account_identity,
};
use backcraft_contracts::{
    AutomationAccountCapitalCapView, AutomationApprovalId, AutomationCapitalAllocationId,
    AutomationCapitalAllocationState, AutomationCapitalWrite, AutomationCapitalWriteOutcome,
    AutomationCapitalWriteResponse, AutomationSessionId, AutomationSessionMode,
    AutomationStrategyCapitalAllocationView, AutomationStrategyRiskLimits, ContentHash, LabError,
    PolicyId, PolicyRevisionId, PolicyRevisionRef, QuoteAmount, RequestId, UtcTimestamp,
};
use rusqlite::{Connection, OptionalExtension, params};

mod apply;
mod events;
mod projection;
mod read;

use apply::{AllocateCapitalInput, SetAccountCapInput, UpdateAllocationInput};
use events::{
    CapitalEventInsert, decode_event_row, insert_capital_event_in_tx,
    persist_applied_capital_request_in_tx, persist_rejected_capital_request,
};
pub(super) use projection::{
    OrderCapitalLimitCheckInput, OrderCashCheckInput, SessionCapitalProjectionInput,
    bound_entry_allocation_block_reason, effective_session_unreserved_quote_in_tx,
    load_session_capital_projection_in_tx, validate_capital_risk_limits_in_tx,
    verify_order_cash_and_inventory_in_tx,
};
use projection::{
    build_segregation_view_in_tx, compute_account_cash_pool_in_tx,
    compute_session_cash_accounting_in_tx, compute_strategy_unreserved_krw,
    load_latest_snapshot_for_account,
};

/// Load the account-wide capital cap for `(account_identity, mode)`, if configured.
///
/// # Errors
/// Propagates SQLite or stored-row decoding failures.
pub(crate) fn load_account_capital_cap_in_tx(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
) -> Result<Option<AutomationAccountCapitalCapView>, LabError> {
    let row = connection
        .query_row(
            "SELECT max_account_capital_krw, max_account_order_notional_krw, \
                    max_account_daily_notional_krw, max_account_asset_exposure_krw, \
                    max_account_daily_loss_krw, account_held_funds_krw, \
                    version, updated_at_utc, request_id, operator_note \
             FROM automation_account_capital_caps \
             WHERE account_identity=?1 AND mode=?2",
            params![account_identity, mode_name(mode)],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, String>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, Option<String>>(9)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(AutomationAccountCapitalCapView {
        account_identity: account_identity.to_owned(),
        mode,
        max_account_capital_krw: QuoteAmount::new(parse_decimal(&row.0)?)?,
        max_account_order_notional_krw: QuoteAmount::new(parse_decimal(&row.1)?)?,
        max_account_daily_notional_krw: QuoteAmount::new(parse_decimal(&row.2)?)?,
        max_account_asset_exposure_krw: QuoteAmount::new(parse_decimal(&row.3)?)?,
        max_account_daily_loss_krw: QuoteAmount::new(parse_decimal(&row.4)?)?,
        account_held_funds_krw: QuoteAmount::new(parse_decimal(&row.5)?)?,
        version: from_sql_u64(row.6)?,
        updated_at_utc: UtcTimestamp::parse_rfc3339(&row.7)?,
        request_id: RequestId::new(row.8)?,
        operator_note: row.9,
    }))
}

/// Load one strategy capital allocation by id inside an existing connection/transaction.
///
/// # Errors
/// Propagates SQLite or decoding failures.
pub(crate) fn load_allocation_by_id_in_tx(
    connection: &Connection,
    allocation_id: &AutomationCapitalAllocationId,
) -> Result<Option<AutomationStrategyCapitalAllocationView>, LabError> {
    let row = connection
        .query_row(
            "SELECT allocation_id, account_identity, mode, policy_id, revision_id, \
                    definition_digest, session_id, approval_id, approval_digest, \
                    allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                    max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                    valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                    updated_at_utc, last_request_id, note \
             FROM automation_strategy_capital_allocations \
             WHERE allocation_id=?1",
            [allocation_id.as_str()],
            decode_allocation_row,
        )
        .optional()
        .map_err(sql_error)?;
    row.transpose()
}

/// Load the durable capital allocation bound to `session_id`, if any exists.
///
/// Prefers an `ACTIVE` allocation; if only a `RECALLED` allocation exists, returns the
/// most recently updated one. Legacy sessions without an explicit allocation row return `None`.
///
/// # Errors
/// Propagates SQLite or decoding failures.
pub(crate) fn load_session_allocation_in_tx(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<Option<AutomationStrategyCapitalAllocationView>, LabError> {
    let row = connection
        .query_row(
            "SELECT allocation_id, account_identity, mode, policy_id, revision_id, \
                    definition_digest, session_id, approval_id, approval_digest, \
                    allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                    max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                    valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                    updated_at_utc, last_request_id, note \
             FROM automation_strategy_capital_allocations \
             WHERE session_id=?1 \
             ORDER BY CASE WHEN state='ACTIVE' THEN 0 ELSE 1 END, updated_at_utc DESC, allocation_id DESC \
             LIMIT 1",
            [session_id.as_str()],
            decode_allocation_row,
        )
        .optional()
        .map_err(sql_error)?;
    row.transpose()
}

fn load_active_allocations_for_account_in_tx(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
) -> Result<Vec<AutomationStrategyCapitalAllocationView>, LabError> {
    let mut statement = connection
        .prepare(
            "SELECT allocation_id, account_identity, mode, policy_id, revision_id, \
                    definition_digest, session_id, approval_id, approval_digest, \
                    allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                    max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                    valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                    updated_at_utc, last_request_id, note \
             FROM automation_strategy_capital_allocations \
             WHERE account_identity=?1 AND mode=?2 AND state='ACTIVE' \
             ORDER BY allocation_id ASC",
        )
        .map_err(sql_error)?;
    let rows = statement
        .query_map(
            params![account_identity, mode_name(mode)],
            decode_allocation_row,
        )
        .map_err(sql_error)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql_error)?;
    rows.into_iter().collect()
}

fn decode_allocation_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<Result<AutomationStrategyCapitalAllocationView, LabError>> {
    let allocation_id: String = row.get(0)?;
    let account_identity: String = row.get(1)?;
    let mode_raw: String = row.get(2)?;
    let policy_id: String = row.get(3)?;
    let revision_id: String = row.get(4)?;
    let definition_digest: String = row.get(5)?;
    let session_id: Option<String> = row.get(6)?;
    let approval_id: String = row.get(7)?;
    let approval_digest: String = row.get(8)?;
    let allocated_amount_krw: String = row.get(9)?;
    let strategy_held_funds_krw: String = row.get(10)?;
    let max_order_notional_krw: String = row.get(11)?;
    let max_asset_exposure_krw: String = row.get(12)?;
    let max_loss_krw: String = row.get(13)?;
    let hard_stop_loss_bps: Option<i64> = row.get(14)?;
    let valid_from_utc: String = row.get(15)?;
    let valid_until_utc: String = row.get(16)?;
    let version: i64 = row.get(17)?;
    let state_raw: String = row.get(18)?;
    let created_at_utc: String = row.get(19)?;
    let updated_at_utc: String = row.get(20)?;
    let last_request_id: String = row.get(21)?;
    let note: Option<String> = row.get(22)?;

    Ok((|| {
        Ok(AutomationStrategyCapitalAllocationView {
            allocation_id: AutomationCapitalAllocationId::new(allocation_id)?,
            account_identity,
            mode: parse_mode(&mode_raw)?,
            policy_ref: PolicyRevisionRef {
                policy_id: PolicyId::new(policy_id)?,
                revision_id: PolicyRevisionId::new(revision_id)?,
                definition_digest: ContentHash::try_from(definition_digest)?,
            },
            session_id: session_id.map(AutomationSessionId::new).transpose()?,
            approval_id: AutomationApprovalId::new(approval_id)?,
            approval_digest: ContentHash::try_from(approval_digest)?,
            allocated_amount_krw: QuoteAmount::new(parse_decimal(&allocated_amount_krw)?)?,
            strategy_held_funds_krw: QuoteAmount::new(parse_decimal(&strategy_held_funds_krw)?)?,
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: QuoteAmount::new(parse_decimal(&max_order_notional_krw)?)?,
                max_asset_exposure_krw: QuoteAmount::new(parse_decimal(&max_asset_exposure_krw)?)?,
                max_loss_krw: QuoteAmount::new(parse_decimal(&max_loss_krw)?)?,
                hard_stop_loss_bps: hard_stop_loss_bps
                    .map(|raw| {
                        u32::try_from(raw).map_err(|_| {
                            LabError::DataCorrupt("invalid stored hard_stop_loss_bps".into())
                        })
                    })
                    .transpose()?,
            },
            valid_from_utc: UtcTimestamp::parse_rfc3339(&valid_from_utc)?,
            valid_until_utc: UtcTimestamp::parse_rfc3339(&valid_until_utc)?,
            version: from_sql_u64(version)?,
            state: parse_allocation_state(&state_raw)?,
            created_at_utc: UtcTimestamp::parse_rfc3339(&created_at_utc)?,
            updated_at_utc: UtcTimestamp::parse_rfc3339(&updated_at_utc)?,
            last_request_id: RequestId::new(last_request_id)?,
            note,
        })
    })())
}

impl Store {
    /// Execute an idempotent account capital cap or strategy capital allocation write.
    ///
    /// Uses `TransactionBehavior::Immediate` and monotonic `version` CAS so concurrent
    /// governance mutations and order reservations serialize with zero race window.
    ///
    /// # Errors
    /// Rejects conflicting request-id reuse, cap/approval ceiling violations, CAS version
    /// mismatches, recall exceeding unreserved strategy cash, or storage failures.
    pub fn automation_capital_write(
        &mut self,
        write: &AutomationCapitalWrite,
        now: UtcTimestamp,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        self.automation_capital_write_for_caller(write, now, true)
    }

    /// Execute an idempotent capital governance write with explicit caller authority.
    ///
    /// Non-desktop callers (`desktop_authority == false`) are bounded on `LIVE`
    /// `allocate_capital` and `update_allocation` by
    /// `LIVE_AGENT_TRIAL_CAPITAL_CAP_KRW` and `LIVE_AGENT_TRIAL_LOSS_CAP_KRW`.
    ///
    /// # Errors
    /// Rejects invalid inputs, cap/approval/trial boundary violations, CAS conflicts,
    /// session binding mismatches, recall exceeding unreserved cash, or storage failures.
    #[expect(
        clippy::too_many_lines,
        reason = "idempotent request readback and typed dispatch for all 5 capital governance actions"
    )]
    pub fn automation_capital_write_for_caller(
        &mut self,
        write: &AutomationCapitalWrite,
        now: UtcTimestamp,
        desktop_authority: bool,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let request_id = write.request_id();
        let payload_digest = ContentHash::of_value(write)?;
        if let Some((existing_digest, state, response_json, reason)) = self
            .connection
            .query_row(
                "SELECT payload_digest, state, response_json, reason \
                 FROM automation_capital_requests WHERE request_id=?1",
                [request_id.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?
        {
            if existing_digest != payload_digest.as_str() {
                return Err(LabError::Conflict(format!(
                    "capital request_id {request_id} was reused with a different payload"
                )));
            }
            return match state.as_str() {
                "APPLIED" => {
                    let raw = response_json.ok_or_else(|| {
                        LabError::DataCorrupt(
                            "applied capital request omitted its response payload".into(),
                        )
                    })?;
                    let mut response: AutomationCapitalWriteResponse =
                        serde_json::from_str(&raw).map_err(json_error)?;
                    response.receipt.outcome = AutomationCapitalWriteOutcome::Replayed;
                    Ok(response)
                }
                "REJECTED" => Err(LabError::replayed_rejection(reason.unwrap_or_else(|| {
                    "capital governance command was previously rejected".into()
                }))),
                other => Err(LabError::DataCorrupt(format!(
                    "invalid capital request state: {other}"
                ))),
            };
        }

        if let Err(error) = write.validate() {
            persist_rejected_capital_request(
                &mut self.connection,
                write,
                &payload_digest,
                &error.to_string(),
                now,
            )?;
            return Err(error);
        }

        match write {
            AutomationCapitalWrite::SetAccountCap {
                request_id,
                account_identity,
                mode,
                expected_version,
                max_account_capital_krw,
                max_account_order_notional_krw,
                max_account_daily_notional_krw,
                max_account_asset_exposure_krw,
                max_account_daily_loss_krw,
                account_held_funds_krw,
                operator_note,
            } => self.apply_set_account_cap(
                write,
                &payload_digest,
                SetAccountCapInput {
                    request_id,
                    account_identity,
                    mode: *mode,
                    expected_version: *expected_version,
                    max_account_capital_krw: *max_account_capital_krw,
                    max_account_order_notional_krw: *max_account_order_notional_krw,
                    max_account_daily_notional_krw: *max_account_daily_notional_krw,
                    max_account_asset_exposure_krw: *max_account_asset_exposure_krw,
                    max_account_daily_loss_krw: *max_account_daily_loss_krw,
                    account_held_funds_krw: *account_held_funds_krw,
                    operator_note: operator_note.as_deref(),
                    now,
                },
            ),
            AutomationCapitalWrite::AllocateCapital {
                request_id,
                allocation_id,
                account_identity,
                mode,
                policy_ref,
                session_id,
                approval_id,
                allocated_amount_krw,
                strategy_held_funds_krw,
                risk_limits,
                valid_from_utc,
                valid_until_utc,
                note,
            } => self.apply_allocate_capital(
                write,
                &payload_digest,
                AllocateCapitalInput {
                    request_id,
                    allocation_id,
                    account_identity,
                    mode: *mode,
                    policy_ref,
                    session_id: session_id.as_ref(),
                    approval_id,
                    allocated_amount_krw: *allocated_amount_krw,
                    strategy_held_funds_krw: *strategy_held_funds_krw,
                    risk_limits,
                    valid_from_utc: *valid_from_utc,
                    valid_until_utc: *valid_until_utc,
                    note: note.as_deref(),
                    desktop_authority,
                    now,
                },
            ),
            AutomationCapitalWrite::UpdateAllocation {
                request_id,
                allocation_id,
                expected_version,
                allocated_amount_krw,
                strategy_held_funds_krw,
                risk_limits,
                valid_from_utc,
                valid_until_utc,
                note,
            } => self.apply_update_allocation(
                write,
                &payload_digest,
                UpdateAllocationInput {
                    request_id,
                    allocation_id,
                    expected_version: *expected_version,
                    allocated_amount_krw: *allocated_amount_krw,
                    strategy_held_funds_krw: *strategy_held_funds_krw,
                    risk_limits,
                    valid_from_utc: *valid_from_utc,
                    valid_until_utc: *valid_until_utc,
                    note: note.as_deref(),
                    desktop_authority,
                    now,
                },
            ),
            AutomationCapitalWrite::RecallCapital {
                request_id,
                allocation_id,
                expected_version,
                recall_amount_krw,
                note,
            } => self.apply_recall_capital(
                write,
                &payload_digest,
                request_id,
                allocation_id,
                *expected_version,
                *recall_amount_krw,
                note.as_deref(),
                now,
            ),
            AutomationCapitalWrite::BindAllocationSession {
                request_id,
                allocation_id,
                expected_version,
                session_id,
            } => self.apply_bind_allocation_session(
                write,
                &payload_digest,
                request_id,
                allocation_id,
                *expected_version,
                session_id,
                now,
            ),
        }
    }
}

const fn allocation_state_name(state: AutomationCapitalAllocationState) -> &'static str {
    match state {
        AutomationCapitalAllocationState::Active => "ACTIVE",
        AutomationCapitalAllocationState::Recalled => "RECALLED",
    }
}

fn parse_allocation_state(raw: &str) -> Result<AutomationCapitalAllocationState, LabError> {
    match raw {
        "ACTIVE" => Ok(AutomationCapitalAllocationState::Active),
        "RECALLED" => Ok(AutomationCapitalAllocationState::Recalled),
        other => Err(LabError::DataCorrupt(format!(
            "unknown capital allocation state {other}"
        ))),
    }
}
