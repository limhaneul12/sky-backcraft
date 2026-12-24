//! Capital governance writes applied by the write dispatch: account cap, allocate, update,
//! recall and session binding, each with its typed input and allocation/approval/cap checks.

use super::{
    CapitalEventInsert, Store, adoption_approval, allocation_state_name,
    compute_session_cash_accounting_in_tx, compute_strategy_unreserved_krw,
    insert_capital_event_in_tx, load_account_capital_cap_in_tx,
    load_active_allocations_for_account_in_tx, load_allocation_by_id_in_tx, mode_name,
    persist_applied_capital_request_in_tx, persist_rejected_capital_request, sql_error, to_sql_u64,
};
use backcraft_contracts::{
    AutomationAccountCapitalCapView, AutomationAdoptionApproval,
    AutomationApprovalComparisonTarget, AutomationApprovalId, AutomationCapitalAllocationId,
    AutomationCapitalAllocationState, AutomationCapitalEventKind, AutomationCapitalWrite,
    AutomationCapitalWriteAction, AutomationCapitalWriteOutcome, AutomationCapitalWriteReceipt,
    AutomationCapitalWriteResponse, AutomationSessionId, AutomationSessionMode,
    AutomationStrategyCapitalAllocationView, AutomationStrategyRiskLimits, ContentHash,
    LIVE_AGENT_TRIAL_CAPITAL_CAP_KRW, LIVE_AGENT_TRIAL_LOSS_CAP_KRW, LabError, PolicyRevisionRef,
    QuoteAmount, RefusalReasonCode, RequestId, UtcTimestamp, compare_session_against_approval,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rust_decimal::Decimal;

impl Store {
    #[expect(
        clippy::too_many_lines,
        reason = "atomic account cap upsert, active-allocation upper-bound check, event, and receipt"
    )]
    pub(super) fn apply_set_account_cap(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        input: SetAccountCapInput<'_>,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let existing =
            load_account_capital_cap_in_tx(&transaction, input.account_identity, input.mode)?;
        let current_version = existing.as_ref().map_or(0, |cap| cap.version);
        if input.expected_version != current_version {
            drop(transaction);
            let error = LabError::Conflict(format!(
                "ACCOUNT_CAP_VERSION_CONFLICT: expected version {}, current version {current_version}",
                input.expected_version
            ));
            persist_rejected_capital_request(
                &mut self.connection,
                write,
                payload_digest,
                &error.to_string(),
                input.now,
            )?;
            return Err(error);
        }
        let active_allocations = load_active_allocations_for_account_in_tx(
            &transaction,
            input.account_identity,
            input.mode,
        )?;
        let total_active_allocated = sum_active_allocations(&active_allocations, None)?;
        let required_cap = total_active_allocated
            .checked_add(input.account_held_funds_krw.get())
            .ok_or_else(|| {
                LabError::AccountingInvariant("account cap requirement overflow".into())
            })?;
        if required_cap > input.max_account_capital_krw.get() {
            drop(transaction);
            let error = LabError::Conflict(format!(
                "ACCOUNT_CAPITAL_CAP_BELOW_ACTIVE_COMMITMENTS: active allocations ({total_active_allocated}) + account_held_funds ({}) = {required_cap} exceeds max_account_capital_krw ({})",
                input.account_held_funds_krw.get(),
                input.max_account_capital_krw.get()
            ));
            persist_rejected_capital_request(
                &mut self.connection,
                write,
                payload_digest,
                &error.to_string(),
                input.now,
            )?;
            return Err(error);
        }

        let next_version = current_version
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("account cap version overflow".into()))?;
        transaction
            .execute(
                "INSERT INTO automation_account_capital_caps(\
                     account_identity, mode, max_account_capital_krw, max_account_order_notional_krw, \
                     max_account_daily_notional_krw, max_account_asset_exposure_krw, \
                     max_account_daily_loss_krw, account_held_funds_krw, version, \
                     updated_at_utc, request_id, operator_note\
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12) \
                 ON CONFLICT(account_identity, mode) DO UPDATE SET \
                     max_account_capital_krw=excluded.max_account_capital_krw, \
                     max_account_order_notional_krw=excluded.max_account_order_notional_krw, \
                     max_account_daily_notional_krw=excluded.max_account_daily_notional_krw, \
                     max_account_asset_exposure_krw=excluded.max_account_asset_exposure_krw, \
                     max_account_daily_loss_krw=excluded.max_account_daily_loss_krw, \
                     account_held_funds_krw=excluded.account_held_funds_krw, \
                     version=excluded.version, \
                     updated_at_utc=excluded.updated_at_utc, \
                     request_id=excluded.request_id, \
                     operator_note=excluded.operator_note",
                params![
                    input.account_identity,
                    mode_name(input.mode),
                    input.max_account_capital_krw.get().to_string(),
                    input.max_account_order_notional_krw.get().to_string(),
                    input.max_account_daily_notional_krw.get().to_string(),
                    input.max_account_asset_exposure_krw.get().to_string(),
                    input.max_account_daily_loss_krw.get().to_string(),
                    input.account_held_funds_krw.get().to_string(),
                    to_sql_u64(next_version)?,
                    input.now.to_rfc3339(),
                    input.request_id.as_str(),
                    input.operator_note,
                ],
            )
            .map_err(sql_error)?;

        let cap_view = AutomationAccountCapitalCapView {
            account_identity: input.account_identity.to_owned(),
            mode: input.mode,
            max_account_capital_krw: input.max_account_capital_krw,
            max_account_order_notional_krw: input.max_account_order_notional_krw,
            max_account_daily_notional_krw: input.max_account_daily_notional_krw,
            max_account_asset_exposure_krw: input.max_account_asset_exposure_krw,
            max_account_daily_loss_krw: input.max_account_daily_loss_krw,
            account_held_funds_krw: input.account_held_funds_krw,
            version: next_version,
            updated_at_utc: input.now,
            request_id: input.request_id.clone(),
            operator_note: input.operator_note.map(ToOwned::to_owned),
        };
        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::AccountCapSet,
                account_identity: input.account_identity,
                mode: input.mode,
                allocation_id: None,
                session_id: None,
                approval_id: None,
                request_id: input.request_id,
                version: next_version,
                delta_allocated_krw: Decimal::ZERO,
                allocated_after_krw: total_active_allocated,
                held_funds_after_krw: input.account_held_funds_krw.get(),
                valid_from_utc: None,
                valid_until_utc: None,
                detail_json: serde_json::json!({
                    "max_account_capital_krw": cap_view.max_account_capital_krw,
                    "max_account_order_notional_krw": cap_view.max_account_order_notional_krw,
                    "max_account_daily_notional_krw": cap_view.max_account_daily_notional_krw,
                    "max_account_asset_exposure_krw": cap_view.max_account_asset_exposure_krw,
                    "max_account_daily_loss_krw": cap_view.max_account_daily_loss_krw,
                    "account_held_funds_krw": cap_view.account_held_funds_krw,
                    "operator_note": cap_view.operator_note,
                }),
                observed_at_utc: input.now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: input.request_id.clone(),
                action: AutomationCapitalWriteAction::SetAccountCap,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: next_version,
                observed_at_utc: input.now,
                reason: None,
            },
            account_cap: Some(cap_view),
            allocation: None,
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(
            &transaction,
            write,
            payload_digest,
            &response,
            input.now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "validates approval, account cap, and session history then inserts allocation, event, and receipt atomically"
    )]
    pub(super) fn apply_allocate_capital(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        input: AllocateCapitalInput<'_>,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let reject = |conn: &mut rusqlite::Connection,
                      error: LabError|
         -> Result<AutomationCapitalWriteResponse, LabError> {
            persist_rejected_capital_request(
                conn,
                write,
                payload_digest,
                &error.to_string(),
                input.now,
            )?;
            Err(error)
        };

        if load_allocation_by_id_in_tx(&transaction, input.allocation_id)?.is_some() {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_ID_ALREADY_EXISTS: capital allocation {} already exists",
                    input.allocation_id
                )),
            );
        }

        let Some(account_cap) =
            load_account_capital_cap_in_tx(&transaction, input.account_identity, input.mode)?
        else {
            drop(transaction);
            return reject(
                &mut self.connection,
                backcraft_contracts::RefusalReasonCode::AccountCapitalCapNotConfigured.blocked(
                    format!(
                        "configure account capital cap for ({}, {:?}) before allocating strategy capital",
                        input.account_identity, input.mode
                    ),
                ),
            );
        };

        let Some(approval) =
            adoption_approval::load_approval_in_tx(&transaction, input.approval_id)?
        else {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::InvalidConfig(format!(
                    "CAPITAL_APPROVAL_NOT_FOUND: unknown strategy adoption approval {}",
                    input.approval_id
                )),
            );
        };

        if let Err(error) = enforce_live_allocation_trial_boundary(
            input.desktop_authority,
            input.mode,
            input.allocated_amount_krw,
            input.risk_limits,
        ) {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        if let Err(error) = validate_allocation_against_approval_and_cap(
            input.account_identity,
            input.mode,
            input.policy_ref,
            input.allocated_amount_krw,
            input.risk_limits,
            input.valid_from_utc,
            input.valid_until_utc,
            &approval,
            &account_cap,
        ) {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        let active_allocations = load_active_allocations_for_account_in_tx(
            &transaction,
            input.account_identity,
            input.mode,
        )?;
        let existing_total = sum_active_allocations(&active_allocations, None)?;
        let projected_total = existing_total
            .checked_add(input.allocated_amount_krw.get())
            .and_then(|v| v.checked_add(account_cap.account_held_funds_krw.get()))
            .ok_or_else(|| {
                LabError::AccountingInvariant("projected capital allocation overflow".into())
            })?;
        if projected_total > account_cap.max_account_capital_krw.get() {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ACCOUNT_CAPITAL_CAP_EXCEEDED: active allocations ({existing_total}) + requested ({}) + account_held_funds ({}) = {projected_total} exceeds max_account_capital_krw ({})",
                    input.allocated_amount_krw.get(),
                    account_cap.account_held_funds_krw.get(),
                    account_cap.max_account_capital_krw.get()
                )),
            );
        }

        if let Some(session_id) = input.session_id
            && let Err(error) = validate_session_for_new_allocation_binding(
                &transaction,
                session_id,
                input.account_identity,
                input.mode,
                input.policy_ref,
                &approval,
                input.now,
            )
        {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        transaction
            .execute(
                "INSERT INTO automation_strategy_capital_allocations(\
                     allocation_id, account_identity, mode, policy_id, revision_id, \
                     definition_digest, session_id, approval_id, approval_digest, \
                     allocated_amount_krw, strategy_held_funds_krw, max_order_notional_krw, \
                     max_asset_exposure_krw, max_loss_krw, hard_stop_loss_bps, \
                     valid_from_utc, valid_until_utc, version, state, created_at_utc, \
                     updated_at_utc, last_request_id, note\
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,1,'ACTIVE',?18,?18,?19,?20)",
                params![
                    input.allocation_id.as_str(),
                    input.account_identity,
                    mode_name(input.mode),
                    input.policy_ref.policy_id.as_str(),
                    input.policy_ref.revision_id.as_str(),
                    input.policy_ref.definition_digest.as_str(),
                    input.session_id.map(AutomationSessionId::as_str),
                    input.approval_id.as_str(),
                    approval.approval_digest.as_str(),
                    input.allocated_amount_krw.get().to_string(),
                    input.strategy_held_funds_krw.get().to_string(),
                    input.risk_limits.max_order_notional_krw.get().to_string(),
                    input.risk_limits.max_asset_exposure_krw.get().to_string(),
                    input.risk_limits.max_loss_krw.get().to_string(),
                    input.risk_limits.hard_stop_loss_bps.map(i64::from),
                    input.valid_from_utc.to_rfc3339(),
                    input.valid_until_utc.to_rfc3339(),
                    input.now.to_rfc3339(),
                    input.request_id.as_str(),
                    input.note,
                ],
            )
            .map_err(sql_error)?;

        let allocation_view = AutomationStrategyCapitalAllocationView {
            allocation_id: input.allocation_id.clone(),
            account_identity: input.account_identity.to_owned(),
            mode: input.mode,
            policy_ref: input.policy_ref.clone(),
            session_id: input.session_id.cloned(),
            approval_id: input.approval_id.clone(),
            approval_digest: approval.approval_digest,
            allocated_amount_krw: input.allocated_amount_krw,
            strategy_held_funds_krw: input.strategy_held_funds_krw,
            risk_limits: input.risk_limits.clone(),
            valid_from_utc: input.valid_from_utc,
            valid_until_utc: input.valid_until_utc,
            version: 1,
            state: AutomationCapitalAllocationState::Active,
            created_at_utc: input.now,
            updated_at_utc: input.now,
            last_request_id: input.request_id.clone(),
            note: input.note.map(ToOwned::to_owned),
        };
        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::CapitalAllocated,
                account_identity: input.account_identity,
                mode: input.mode,
                allocation_id: Some(input.allocation_id),
                session_id: input.session_id,
                approval_id: Some(input.approval_id),
                request_id: input.request_id,
                version: 1,
                delta_allocated_krw: input.allocated_amount_krw.get(),
                allocated_after_krw: input.allocated_amount_krw.get(),
                held_funds_after_krw: input.strategy_held_funds_krw.get(),
                valid_from_utc: Some(input.valid_from_utc),
                valid_until_utc: Some(input.valid_until_utc),
                detail_json: serde_json::json!({
                    "risk_limits": allocation_view.risk_limits,
                    "note": allocation_view.note,
                }),
                observed_at_utc: input.now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: input.request_id.clone(),
                action: AutomationCapitalWriteAction::AllocateCapital,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: 1,
                observed_at_utc: input.now,
                reason: None,
            },
            account_cap: Some(account_cap),
            allocation: Some(allocation_view),
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(
            &transaction,
            write,
            payload_digest,
            &response,
            input.now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "validates CAS, approval, account cap, and unreserved balance then persists update and event atomically"
    )]
    pub(super) fn apply_update_allocation(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        input: UpdateAllocationInput<'_>,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let reject = |conn: &mut rusqlite::Connection,
                      error: LabError|
         -> Result<AutomationCapitalWriteResponse, LabError> {
            persist_rejected_capital_request(
                conn,
                write,
                payload_digest,
                &error.to_string(),
                input.now,
            )?;
            Err(error)
        };

        let existing = match active_allocation_at(
            &transaction,
            input.allocation_id,
            input.expected_version,
        )? {
            Ok(existing) => existing,
            Err(refusal) => {
                drop(transaction);
                return reject(&mut self.connection, refusal);
            }
        };
        let Some(account_cap) = load_account_capital_cap_in_tx(
            &transaction,
            &existing.account_identity,
            existing.mode,
        )?
        else {
            drop(transaction);
            return reject(
                &mut self.connection,
                backcraft_contracts::RefusalReasonCode::AccountCapitalCapNotConfigured
                    .blocked("account capital cap is missing"),
            );
        };
        let approval = adoption_approval::load_approval_in_tx(&transaction, &existing.approval_id)?
            .ok_or_else(|| {
                LabError::DataCorrupt(format!(
                    "allocation {} references missing approval {}",
                    existing.allocation_id, existing.approval_id
                ))
            })?;

        if let Err(error) = enforce_live_allocation_trial_boundary(
            input.desktop_authority,
            existing.mode,
            input.allocated_amount_krw,
            input.risk_limits,
        ) {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        if let Err(error) = validate_allocation_against_approval_and_cap(
            &existing.account_identity,
            existing.mode,
            &existing.policy_ref,
            input.allocated_amount_krw,
            input.risk_limits,
            input.valid_from_utc,
            input.valid_until_utc,
            &approval,
            &account_cap,
        ) {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        let active_allocations = load_active_allocations_for_account_in_tx(
            &transaction,
            &existing.account_identity,
            existing.mode,
        )?;
        let others_total =
            sum_active_allocations(&active_allocations, Some(&existing.allocation_id))?;
        let projected_total = others_total
            .checked_add(input.allocated_amount_krw.get())
            .and_then(|v| v.checked_add(account_cap.account_held_funds_krw.get()))
            .ok_or_else(|| {
                LabError::AccountingInvariant("projected capital update overflow".into())
            })?;
        if projected_total > account_cap.max_account_capital_krw.get() {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ACCOUNT_CAPITAL_CAP_EXCEEDED: other active allocations ({others_total}) + updated ({}) + account_held_funds ({}) = {projected_total} exceeds max_account_capital_krw ({})",
                    input.allocated_amount_krw.get(),
                    account_cap.account_held_funds_krw.get(),
                    account_cap.max_account_capital_krw.get()
                )),
            );
        }

        if let Some(session_id) = &existing.session_id {
            let acct = compute_session_cash_accounting_in_tx(&transaction, session_id)?;
            if acct.unresolved_order_count > 0 {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(
                        "CAPITAL_UPDATE_BLOCKED_UNRESOLVED_ORDERS: resolve session orders before modifying capital allocation"
                            .into(),
                    ),
                );
            }
            let new_unreserved = input
                .allocated_amount_krw
                .get()
                .checked_sub(input.strategy_held_funds_krw.get())
                .and_then(|v| v.checked_add(acct.settled_net_quote_cashflow_krw))
                .and_then(|v| v.checked_sub(acct.active_reserved_quote_krw))
                .ok_or_else(|| {
                    LabError::AccountingInvariant("updated unreserved overflow".into())
                })?;
            if new_unreserved < Decimal::ZERO {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(format!(
                        "CAPITAL_UPDATE_EXCEEDS_UNRESERVED_CASH: updated allocation/held funds would leave negative unreserved cash ({new_unreserved})"
                    )),
                );
            }
        }

        let next_version = existing
            .version
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("allocation version overflow".into()))?;
        let delta_allocated = input
            .allocated_amount_krw
            .get()
            .checked_sub(existing.allocated_amount_krw.get())
            .ok_or_else(|| LabError::AccountingInvariant("allocation delta overflow".into()))?;

        let updated = transaction
            .execute(
                "UPDATE automation_strategy_capital_allocations \
                 SET allocated_amount_krw=?1, strategy_held_funds_krw=?2, \
                     max_order_notional_krw=?3, max_asset_exposure_krw=?4, \
                     max_loss_krw=?5, hard_stop_loss_bps=?6, \
                     valid_from_utc=?7, valid_until_utc=?8, \
                     version=?9, updated_at_utc=?10, last_request_id=?11, note=?12 \
                 WHERE allocation_id=?13 AND version=?14 AND state='ACTIVE'",
                params![
                    input.allocated_amount_krw.get().to_string(),
                    input.strategy_held_funds_krw.get().to_string(),
                    input.risk_limits.max_order_notional_krw.get().to_string(),
                    input.risk_limits.max_asset_exposure_krw.get().to_string(),
                    input.risk_limits.max_loss_krw.get().to_string(),
                    input.risk_limits.hard_stop_loss_bps.map(i64::from),
                    input.valid_from_utc.to_rfc3339(),
                    input.valid_until_utc.to_rfc3339(),
                    to_sql_u64(next_version)?,
                    input.now.to_rfc3339(),
                    input.request_id.as_str(),
                    input.note,
                    existing.allocation_id.as_str(),
                    to_sql_u64(existing.version)?,
                ],
            )
            .map_err(sql_error)?;
        if updated != 1 {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict("allocation CAS update conflicted".into()),
            );
        }

        let mut updated_view = existing;
        updated_view.allocated_amount_krw = input.allocated_amount_krw;
        updated_view.strategy_held_funds_krw = input.strategy_held_funds_krw;
        updated_view.risk_limits = input.risk_limits.clone();
        updated_view.valid_from_utc = input.valid_from_utc;
        updated_view.valid_until_utc = input.valid_until_utc;
        updated_view.version = next_version;
        updated_view.updated_at_utc = input.now;
        updated_view.last_request_id = input.request_id.clone();
        updated_view.note = input.note.map(ToOwned::to_owned);

        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::CapitalUpdated,
                account_identity: &updated_view.account_identity,
                mode: updated_view.mode,
                allocation_id: Some(&updated_view.allocation_id),
                session_id: updated_view.session_id.as_ref(),
                approval_id: Some(&updated_view.approval_id),
                request_id: input.request_id,
                version: next_version,
                delta_allocated_krw: delta_allocated,
                allocated_after_krw: updated_view.allocated_amount_krw.get(),
                held_funds_after_krw: updated_view.strategy_held_funds_krw.get(),
                valid_from_utc: Some(updated_view.valid_from_utc),
                valid_until_utc: Some(updated_view.valid_until_utc),
                detail_json: serde_json::json!({
                    "risk_limits": updated_view.risk_limits,
                    "note": updated_view.note,
                }),
                observed_at_utc: input.now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: input.request_id.clone(),
                action: AutomationCapitalWriteAction::UpdateAllocation,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: next_version,
                observed_at_utc: input.now,
                reason: None,
            },
            account_cap: Some(account_cap),
            allocation: Some(updated_view),
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(
            &transaction,
            write,
            payload_digest,
            &response,
            input.now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "atomic recall checks CAS, unresolved orders, unreserved cash, and open inventory then persists event and receipt"
    )]
    pub(super) fn apply_recall_capital(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        request_id: &RequestId,
        allocation_id: &AutomationCapitalAllocationId,
        expected_version: u64,
        recall_amount_krw: QuoteAmount,
        note: Option<&str>,
        now: UtcTimestamp,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let reject = |conn: &mut rusqlite::Connection,
                      error: LabError|
         -> Result<AutomationCapitalWriteResponse, LabError> {
            persist_rejected_capital_request(conn, write, payload_digest, &error.to_string(), now)?;
            Err(error)
        };

        let existing = match active_allocation_at(&transaction, allocation_id, expected_version)? {
            Ok(existing) => existing,
            Err(refusal) => {
                drop(transaction);
                return reject(&mut self.connection, refusal);
            }
        };
        let max_recall_against_held = existing
            .allocated_amount_krw
            .get()
            .checked_sub(existing.strategy_held_funds_krw.get())
            .ok_or_else(|| LabError::AccountingInvariant("recall held ceiling underflow".into()))?;
        if recall_amount_krw.get() > max_recall_against_held {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "CAPITAL_RECALL_EXCEEDS_ALLOCATION_OR_HELD: recall {} exceeds allocated ({}) minus strategy_held_funds ({})",
                    recall_amount_krw.get(),
                    existing.allocated_amount_krw.get(),
                    existing.strategy_held_funds_krw.get()
                )),
            );
        }

        let allocated_after = existing
            .allocated_amount_krw
            .get()
            .checked_sub(recall_amount_krw.get())
            .ok_or_else(|| LabError::AccountingInvariant("allocated_after underflow".into()))?;

        if let Some(session_id) = &existing.session_id {
            let acct = compute_session_cash_accounting_in_tx(&transaction, session_id)?;
            if acct.unresolved_order_count > 0 {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(format!(
                        "CAPITAL_RECALL_BLOCKED_UNRESOLVED_ORDERS: session {session_id} has {} unresolved order(s)",
                        acct.unresolved_order_count
                    )),
                );
            }
            let strategy_unreserved = compute_strategy_unreserved_krw(&existing, &acct)?;
            if recall_amount_krw.get() > strategy_unreserved {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(format!(
                        "CAPITAL_RECALL_EXCEEDS_UNRESERVED_CASH: recall {} exceeds strategy unreserved cash {} (deployed inventory and active order reservations cannot be recalled)",
                        recall_amount_krw.get(),
                        strategy_unreserved
                    )),
                );
            }
            if allocated_after.is_zero()
                && (acct.strategy_base_qty > Decimal::ZERO || acct.active_order_count > 0)
            {
                drop(transaction);
                return reject(
                    &mut self.connection,
                    LabError::Conflict(format!(
                        "CAPITAL_RECALL_FULL_REQUIRES_FLAT_SESSION: cannot fully recall allocation while session {session_id} holds {} base asset or {} active order(s)",
                        acct.strategy_base_qty, acct.active_order_count
                    )),
                );
            }
        }

        let next_state = if allocated_after.is_zero() {
            AutomationCapitalAllocationState::Recalled
        } else {
            AutomationCapitalAllocationState::Active
        };
        let next_version = existing
            .version
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("allocation version overflow".into()))?;
        let changed = transaction
            .execute(
                "UPDATE automation_strategy_capital_allocations \
                 SET allocated_amount_krw=?1, version=?2, state=?3, updated_at_utc=?4, \
                     last_request_id=?5, note=COALESCE(?6, note) \
                 WHERE allocation_id=?7 AND version=?8 AND state='ACTIVE'",
                params![
                    allocated_after.to_string(),
                    to_sql_u64(next_version)?,
                    allocation_state_name(next_state),
                    now.to_rfc3339(),
                    request_id.as_str(),
                    note,
                    existing.allocation_id.as_str(),
                    to_sql_u64(existing.version)?,
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict("capital recall CAS update conflicted".into()),
            );
        }

        let account_cap = load_account_capital_cap_in_tx(
            &transaction,
            &existing.account_identity,
            existing.mode,
        )?;
        let mut updated_view = existing;
        updated_view.allocated_amount_krw = QuoteAmount::new(allocated_after)?;
        updated_view.version = next_version;
        updated_view.state = next_state;
        updated_view.updated_at_utc = now;
        updated_view.last_request_id = request_id.clone();
        if let Some(note) = note {
            updated_view.note = Some(note.to_owned());
        }

        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::CapitalRecalled,
                account_identity: &updated_view.account_identity,
                mode: updated_view.mode,
                allocation_id: Some(&updated_view.allocation_id),
                session_id: updated_view.session_id.as_ref(),
                approval_id: Some(&updated_view.approval_id),
                request_id,
                version: next_version,
                delta_allocated_krw: -recall_amount_krw.get(),
                allocated_after_krw: allocated_after,
                held_funds_after_krw: updated_view.strategy_held_funds_krw.get(),
                valid_from_utc: Some(updated_view.valid_from_utc),
                valid_until_utc: Some(updated_view.valid_until_utc),
                detail_json: serde_json::json!({
                    "recalled_amount_krw": recall_amount_krw,
                    "state_after": allocation_state_name(next_state),
                    "note": note,
                }),
                observed_at_utc: now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: request_id.clone(),
                action: AutomationCapitalWriteAction::RecallCapital,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: next_version,
                observed_at_utc: now,
                reason: None,
            },
            account_cap,
            allocation: Some(updated_view),
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(&transaction, write, payload_digest, &response, now)?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "atomic session-binding CAS verifies scope and history then persists event and receipt"
    )]
    pub(super) fn apply_bind_allocation_session(
        &mut self,
        write: &AutomationCapitalWrite,
        payload_digest: &ContentHash,
        request_id: &RequestId,
        allocation_id: &AutomationCapitalAllocationId,
        expected_version: u64,
        session_id: &AutomationSessionId,
        now: UtcTimestamp,
    ) -> Result<AutomationCapitalWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let reject = |conn: &mut rusqlite::Connection,
                      error: LabError|
         -> Result<AutomationCapitalWriteResponse, LabError> {
            persist_rejected_capital_request(conn, write, payload_digest, &error.to_string(), now)?;
            Err(error)
        };

        let existing = match active_allocation_at(&transaction, allocation_id, expected_version)? {
            Ok(existing) => existing,
            Err(refusal) => {
                drop(transaction);
                return reject(&mut self.connection, refusal);
            }
        };
        if let Some(bound) = &existing.session_id {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict(format!(
                    "ALLOCATION_ALREADY_BOUND: capital allocation {allocation_id} is already bound to session {bound}"
                )),
            );
        }
        let approval = adoption_approval::load_approval_in_tx(&transaction, &existing.approval_id)?
            .ok_or_else(|| {
                LabError::DataCorrupt(format!(
                    "allocation {} references missing approval {}",
                    existing.allocation_id, existing.approval_id
                ))
            })?;
        if let Err(error) = validate_session_for_new_allocation_binding(
            &transaction,
            session_id,
            &existing.account_identity,
            existing.mode,
            &existing.policy_ref,
            &approval,
            now,
        ) {
            drop(transaction);
            return reject(&mut self.connection, error);
        }

        let next_version = existing
            .version
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("allocation version overflow".into()))?;
        let changed = transaction
            .execute(
                "UPDATE automation_strategy_capital_allocations \
                 SET session_id=?1, version=?2, updated_at_utc=?3, last_request_id=?4 \
                 WHERE allocation_id=?5 AND version=?6 AND state='ACTIVE' AND session_id IS NULL",
                params![
                    session_id.as_str(),
                    to_sql_u64(next_version)?,
                    now.to_rfc3339(),
                    request_id.as_str(),
                    existing.allocation_id.as_str(),
                    to_sql_u64(existing.version)?,
                ],
            )
            .map_err(sql_error)?;
        if changed != 1 {
            drop(transaction);
            return reject(
                &mut self.connection,
                LabError::Conflict("allocation session binding CAS conflicted".into()),
            );
        }

        let account_cap = load_account_capital_cap_in_tx(
            &transaction,
            &existing.account_identity,
            existing.mode,
        )?;
        let mut updated_view = existing;
        updated_view.session_id = Some(session_id.clone());
        updated_view.version = next_version;
        updated_view.updated_at_utc = now;
        updated_view.last_request_id = request_id.clone();

        let event = insert_capital_event_in_tx(
            &transaction,
            CapitalEventInsert {
                event_kind: AutomationCapitalEventKind::AllocationSessionBound,
                account_identity: &updated_view.account_identity,
                mode: updated_view.mode,
                allocation_id: Some(&updated_view.allocation_id),
                session_id: Some(session_id),
                approval_id: Some(&updated_view.approval_id),
                request_id,
                version: next_version,
                delta_allocated_krw: Decimal::ZERO,
                allocated_after_krw: updated_view.allocated_amount_krw.get(),
                held_funds_after_krw: updated_view.strategy_held_funds_krw.get(),
                valid_from_utc: Some(updated_view.valid_from_utc),
                valid_until_utc: Some(updated_view.valid_until_utc),
                detail_json: serde_json::json!({
                    "session_id": session_id,
                }),
                observed_at_utc: now,
            },
        )?;
        let response = AutomationCapitalWriteResponse {
            receipt: AutomationCapitalWriteReceipt {
                request_id: request_id.clone(),
                action: AutomationCapitalWriteAction::BindAllocationSession,
                outcome: AutomationCapitalWriteOutcome::Applied,
                version: next_version,
                observed_at_utc: now,
                reason: None,
            },
            account_cap,
            allocation: Some(updated_view),
            event: Some(event),
        };
        persist_applied_capital_request_in_tx(&transaction, write, payload_digest, &response, now)?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }
}

#[derive(Clone, Copy)]
pub(super) struct SetAccountCapInput<'a> {
    pub(super) request_id: &'a RequestId,
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) expected_version: u64,
    pub(super) max_account_capital_krw: QuoteAmount,
    pub(super) max_account_order_notional_krw: QuoteAmount,
    pub(super) max_account_daily_notional_krw: QuoteAmount,
    pub(super) max_account_asset_exposure_krw: QuoteAmount,
    pub(super) max_account_daily_loss_krw: QuoteAmount,
    pub(super) account_held_funds_krw: QuoteAmount,
    pub(super) operator_note: Option<&'a str>,
    pub(super) now: UtcTimestamp,
}

#[derive(Clone, Copy)]
pub(super) struct AllocateCapitalInput<'a> {
    pub(super) request_id: &'a RequestId,
    pub(super) allocation_id: &'a AutomationCapitalAllocationId,
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) policy_ref: &'a PolicyRevisionRef,
    pub(super) session_id: Option<&'a AutomationSessionId>,
    pub(super) approval_id: &'a AutomationApprovalId,
    pub(super) allocated_amount_krw: QuoteAmount,
    pub(super) strategy_held_funds_krw: QuoteAmount,
    pub(super) risk_limits: &'a AutomationStrategyRiskLimits,
    pub(super) valid_from_utc: UtcTimestamp,
    pub(super) valid_until_utc: UtcTimestamp,
    pub(super) note: Option<&'a str>,
    pub(super) desktop_authority: bool,
    pub(super) now: UtcTimestamp,
}

#[derive(Clone, Copy)]
pub(super) struct UpdateAllocationInput<'a> {
    pub(super) request_id: &'a RequestId,
    pub(super) allocation_id: &'a AutomationCapitalAllocationId,
    pub(super) expected_version: u64,
    pub(super) allocated_amount_krw: QuoteAmount,
    pub(super) strategy_held_funds_krw: QuoteAmount,
    pub(super) risk_limits: &'a AutomationStrategyRiskLimits,
    pub(super) valid_from_utc: UtcTimestamp,
    pub(super) valid_until_utc: UtcTimestamp,
    pub(super) note: Option<&'a str>,
    pub(super) desktop_authority: bool,
    pub(super) now: UtcTimestamp,
}

fn enforce_live_allocation_trial_boundary(
    desktop_authority: bool,
    mode: AutomationSessionMode,
    allocated_amount_krw: QuoteAmount,
    risk_limits: &AutomationStrategyRiskLimits,
) -> Result<(), LabError> {
    if desktop_authority || mode != AutomationSessionMode::Live {
        return Ok(());
    }
    if allocated_amount_krw.get() > Decimal::from(LIVE_AGENT_TRIAL_CAPITAL_CAP_KRW) {
        return Err(RefusalReasonCode::DesktopApprovalRequired.conflict(format_args!(
            "allocated_amount_krw ({}) exceeds autonomous LIVE trial limit ({LIVE_AGENT_TRIAL_CAPITAL_CAP_KRW} KRW); allocate or update above this ceiling in the native Desktop app",
            allocated_amount_krw.get()
        )));
    }
    if risk_limits.max_loss_krw.get() > Decimal::from(LIVE_AGENT_TRIAL_LOSS_CAP_KRW) {
        return Err(RefusalReasonCode::DesktopApprovalRequired.conflict(format_args!(
            "risk_limits.max_loss_krw ({}) exceeds autonomous LIVE trial loss limit ({LIVE_AGENT_TRIAL_LOSS_CAP_KRW} KRW); allocate or update above this ceiling in the native Desktop app",
            risk_limits.max_loss_krw.get()
        )));
    }
    Ok(())
}

/// The outer error is a failed read and records nothing. The inner error is a refusal that the
/// caller records as rejected after dropping its transaction.
fn active_allocation_at(
    connection: &Connection,
    allocation_id: &AutomationCapitalAllocationId,
    expected_version: u64,
) -> Result<Result<AutomationStrategyCapitalAllocationView, LabError>, LabError> {
    let Some(existing) = load_allocation_by_id_in_tx(connection, allocation_id)? else {
        return Ok(Err(LabError::InvalidConfig(format!(
            "ALLOCATION_NOT_FOUND: unknown capital allocation {allocation_id}"
        ))));
    };
    if existing.state != AutomationCapitalAllocationState::Active {
        return Ok(Err(LabError::Conflict(format!(
            "ALLOCATION_NOT_ACTIVE: capital allocation {} is {:?}",
            existing.allocation_id, existing.state
        ))));
    }
    if existing.version != expected_version {
        return Ok(Err(LabError::Conflict(format!(
            "ALLOCATION_VERSION_CONFLICT: expected version {expected_version}, current version {}",
            existing.version
        ))));
    }
    Ok(Ok(existing))
}

#[expect(
    clippy::too_many_arguments,
    reason = "checks all allocation bounds directly against the approval record and account cap in one helper"
)]
fn validate_allocation_against_approval_and_cap(
    account_identity: &str,
    mode: AutomationSessionMode,
    policy_ref: &PolicyRevisionRef,
    allocated_amount_krw: QuoteAmount,
    risk_limits: &AutomationStrategyRiskLimits,
    valid_from_utc: UtcTimestamp,
    valid_until_utc: UtcTimestamp,
    approval: &backcraft_contracts::AutomationAdoptionApproval,
    account_cap: &AutomationAccountCapitalCapView,
) -> Result<(), LabError> {
    if approval.account_identity != account_identity
        || approval.mode != mode
        || approval.policy_ref != *policy_ref
    {
        return Err(LabError::Conflict(format!(
            "CAPITAL_APPROVAL_SCOPE_MISMATCH: approval {} scope does not match requested account/mode/policy_ref",
            approval.approval_id
        )));
    }
    if allocated_amount_krw.get() > approval.approved_capital_krw.get() {
        return Err(LabError::Conflict(format!(
            "CAPITAL_EXCEEDS_APPROVED_CAPITAL: allocated_amount_krw ({}) exceeds approval {} approved_capital_krw ({})",
            allocated_amount_krw.get(),
            approval.approval_id,
            approval.approved_capital_krw.get()
        )));
    }
    if valid_from_utc < approval.valid_from_utc || valid_until_utc > approval.valid_until_utc {
        return Err(LabError::Conflict(format!(
            "CAPITAL_WINDOW_EXCEEDS_APPROVAL: allocation window [{}, {}) must lie within approval {} validity [{}, {})",
            valid_from_utc.to_rfc3339(),
            valid_until_utc.to_rfc3339(),
            approval.approval_id,
            approval.valid_from_utc.to_rfc3339(),
            approval.valid_until_utc.to_rfc3339()
        )));
    }
    if risk_limits.max_order_notional_krw > account_cap.max_account_order_notional_krw {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LIMIT_EXCEEDS_ACCOUNT_CAP: max_order_notional_krw ({}) exceeds account cap ({})",
            risk_limits.max_order_notional_krw.get(),
            account_cap.max_account_order_notional_krw.get()
        )));
    }
    if risk_limits.max_asset_exposure_krw > account_cap.max_account_asset_exposure_krw {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LIMIT_EXCEEDS_ACCOUNT_CAP: max_asset_exposure_krw ({}) exceeds account cap ({})",
            risk_limits.max_asset_exposure_krw.get(),
            account_cap.max_account_asset_exposure_krw.get()
        )));
    }
    if risk_limits.max_loss_krw > account_cap.max_account_daily_loss_krw {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LIMIT_EXCEEDS_ACCOUNT_CAP: max_loss_krw ({}) exceeds account cap ({})",
            risk_limits.max_loss_krw.get(),
            account_cap.max_account_daily_loss_krw.get()
        )));
    }
    if risk_limits.max_order_notional_krw > approval.approved_risk.max_order_notional_krw
        || risk_limits.max_asset_exposure_krw > approval.approved_risk.max_asset_exposure_krw
        || risk_limits.max_loss_krw > approval.approved_risk.max_daily_loss_krw
    {
        return Err(LabError::Conflict(format!(
            "STRATEGY_LIMIT_EXCEEDS_APPROVAL: strategy risk limits exceed approval {} approved_risk ceilings",
            approval.approval_id
        )));
    }
    if let Some(approved_stop_bps) = approval.hard_stop_loss_bps {
        match risk_limits.hard_stop_loss_bps {
            Some(bps) if bps <= approved_stop_bps => {}
            _ => {
                return Err(LabError::Conflict(format!(
                    "STRATEGY_STOP_LOSS_WEAKER_THAN_APPROVAL: strategy hard_stop_loss_bps must be set and <= approved {approved_stop_bps}"
                )));
            }
        }
    }
    Ok(())
}

fn validate_session_for_new_allocation_binding(
    connection: &Connection,
    session_id: &AutomationSessionId,
    account_identity: &str,
    mode: AutomationSessionMode,
    policy_ref: &PolicyRevisionRef,
    approval: &AutomationAdoptionApproval,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let state: Option<String> = connection
        .query_row(
            "SELECT state FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql_error)?;
    let Some(state) = state else {
        return Err(LabError::InvalidConfig(format!(
            "SESSION_NOT_FOUND: unknown session {session_id}"
        )));
    };
    if state == "STOPPED" {
        return Err(LabError::Conflict(format!(
            "SESSION_STOPPED: cannot bind capital allocation to stopped session {session_id}"
        )));
    }
    let params =
        adoption_approval::load_session_parameters(connection, session_id)?.ok_or_else(|| {
            LabError::InvalidConfig(format!("SESSION_NOT_FOUND: unknown session {session_id}"))
        })?;
    if params.account_identity != account_identity
        || params.mode != mode
        || params.policy_ref != *policy_ref
    {
        return Err(LabError::Conflict(format!(
            "SESSION_ALLOCATION_SCOPE_MISMATCH: session {session_id} account/mode/policy_ref differs from allocation"
        )));
    }
    if mode == AutomationSessionMode::Live && params.risk.hard_stop_loss_bps.is_none() {
        return Err(LabError::Conflict(format!(
            "SESSION_STOP_LOSS_WEAKER_THAN_APPROVAL: LIVE session {session_id} must declare hard_stop_loss_bps before binding a capital allocation"
        )));
    }
    let comparison = compare_session_against_approval(
        approval,
        AutomationApprovalComparisonTarget {
            account_identity: &params.account_identity,
            mode: params.mode,
            policy_ref: &params.policy_ref,
            warmup_bars: params.warmup_bars,
            market: &params.market,
            decision_interval: params.decision_interval,
            risk: &params.risk,
            active_from: params.active_from,
            active_until: params.active_until,
        },
        now,
    );
    if !comparison.matched {
        return Err(LabError::BlockedEvidence(comparison.refusal_summary()));
    }
    if let Some(bound_approval) =
        adoption_approval::load_session_approval_id_in_tx(connection, session_id)?
        && bound_approval != approval.approval_id
    {
        return Err(LabError::Conflict(format!(
            "SESSION_APPROVAL_MISMATCH: session {session_id} is bound to approval {bound_approval}, not {}",
            approval.approval_id
        )));
    }
    let has_active_alloc: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_strategy_capital_allocations \
             WHERE session_id=?1 AND state='ACTIVE')",
            [session_id.as_str()],
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    if has_active_alloc {
        return Err(LabError::Conflict(format!(
            "SESSION_ALREADY_HAS_ACTIVE_ALLOCATION: session {session_id} already has an active capital allocation"
        )));
    }
    let has_prior_activity: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM automation_orders WHERE session_id=?1) \
                 OR EXISTS(SELECT 1 FROM automation_fills WHERE session_id=?1)",
            [session_id.as_str()],
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    if has_prior_activity {
        return Err(LabError::Conflict(format!(
            "LEGACY_SESSION_HAS_UNATTRIBUTED_HISTORY: session {session_id} already has unattributed orders or fills; historical capital attribution is not inferred"
        )));
    }
    Ok(())
}

fn sum_active_allocations(
    allocations: &[AutomationStrategyCapitalAllocationView],
    excluding: Option<&AutomationCapitalAllocationId>,
) -> Result<Decimal, LabError> {
    let mut total = Decimal::ZERO;
    for alloc in allocations {
        if excluding.is_some_and(|id| id == &alloc.allocation_id) {
            continue;
        }
        total = total
            .checked_add(alloc.allocated_amount_krw.get())
            .ok_or_else(|| {
                LabError::AccountingInvariant("active allocation sum overflow".into())
            })?;
    }
    Ok(total)
}
