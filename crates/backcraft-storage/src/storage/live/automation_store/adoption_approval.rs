//! Durable strategy adoption approvals, per-account enforcement policies,
//! session bindings, observe-first comparisons, and append-only refusal audits.

use super::{
    MAX_AUTOMATION_PAGE, Store, from_sql_u64, interval_name, json_error, load_view_with_policy,
    mode_name, parse_interval, parse_mode, session_window, sql_error, to_sql_u64,
    validate_account_identity,
};
use backcraft_contracts::{
    AutomationAdoptionApproval, AutomationAdoptionApprovalInput, AutomationAdoptionApprovalPage,
    AutomationAdoptionAuditEvent, AutomationAdoptionAuditKind, AutomationAdoptionAuditPage,
    AutomationAdoptionEnforcementMode, AutomationAdoptionPolicyView, AutomationAdoptionWrite,
    AutomationAdoptionWriteAction, AutomationAdoptionWriteOutcome, AutomationAdoptionWriteReceipt,
    AutomationAdoptionWriteResponse, AutomationApprovalComparisonTarget,
    AutomationApprovalEvidenceStatus, AutomationApprovalId,
    AutomationApprovalLocalEvidenceVerification, AutomationApprovalMismatch,
    AutomationRejectedAdoptionRequestItem, AutomationRejectedAdoptionRequestPage,
    AutomationRiskPolicy, AutomationSessionApprovalCheckView, AutomationSessionId,
    AutomationSessionMode, AutomationSessionState, AutomationSide, CandleInterval, ContentHash,
    FrozenPolicyRevision, LIVE_AGENT_TRIAL_CAPITAL_CAP_KRW, LIVE_AGENT_TRIAL_LOSS_CAP_KRW,
    LabError, MarketId, PolicyDefinition, PolicyRevisionRef, QuoteAmount, RefusalReasonCode,
    RequestId, UtcTimestamp, compare_session_against_approval, frozen_policy_warmup_bars,
};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use rust_decimal::{Decimal, RoundingStrategy};

/// Refusal payload produced when an approval check blocks a write or admission.
pub(super) struct ApprovalRefusal {
    pub(super) event_kind: AutomationAdoptionAuditKind,
    pub(super) account_identity: Option<String>,
    pub(super) mode: Option<AutomationSessionMode>,
    pub(super) session_id: Option<AutomationSessionId>,
    pub(super) approval_id: Option<AutomationApprovalId>,
    pub(super) request_id: Option<RequestId>,
    pub(super) reason_code: String,
    pub(super) reason_detail: String,
    pub(super) mismatches: Vec<AutomationApprovalMismatch>,
    pub(super) error: LabError,
}

#[derive(Clone, Copy)]
pub(super) struct AuditEventInsert<'a> {
    pub(super) event_kind: AutomationAdoptionAuditKind,
    pub(super) account_identity: Option<&'a str>,
    pub(super) mode: Option<AutomationSessionMode>,
    pub(super) session_id: Option<&'a AutomationSessionId>,
    pub(super) approval_id: Option<&'a AutomationApprovalId>,
    pub(super) request_id: Option<&'a RequestId>,
    pub(super) reason_code: &'a str,
    pub(super) reason_detail: &'a str,
    pub(super) mismatches: &'a [AutomationApprovalMismatch],
    pub(super) observed_at_utc: UtcTimestamp,
}

/// LIVE approvals must rest on backtest evidence created within this window.
const MAX_LIVE_APPROVAL_EVIDENCE_AGE_MS: i64 = 7 * 24 * 3_600_000;

#[derive(Clone, Copy)]
pub(super) struct StartApprovalCheckInput<'a> {
    pub(super) request_id: &'a RequestId,
    pub(super) account_identity: &'a str,
    pub(super) mode: AutomationSessionMode,
    pub(super) approval_id: Option<&'a AutomationApprovalId>,
    pub(super) policy_ref: &'a PolicyRevisionRef,
    pub(super) frozen_policy: &'a FrozenPolicyRevision,
    pub(super) market: &'a MarketId,
    pub(super) decision_interval: CandleInterval,
    pub(super) risk: &'a AutomationRiskPolicy,
    pub(super) active_from: Option<UtcTimestamp>,
    pub(super) active_until: Option<UtcTimestamp>,
    pub(super) now: UtcTimestamp,
}

/// Load a registered approval by id inside any active SQLite connection/transaction
/// and re-verify its canonical digest fail-closed.
///
/// Exposed `pub(crate)` so Phase 2 capital allocations can validate `approval_id`
/// inside their single SQLite transaction.
///
/// # Errors
/// Propagates SQLite failures or [`LabError::DataCorrupt`] if stored JSON or digest is invalid.
pub(crate) fn load_approval_in_tx(
    connection: &Connection,
    approval_id: &AutomationApprovalId,
) -> Result<Option<AutomationAdoptionApproval>, LabError> {
    let row = connection
        .query_row(
            "SELECT approval_digest, approval_json FROM automation_strategy_approvals \
             WHERE approval_id=?1",
            [approval_id.as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_error)?;
    let Some((stored_digest, approval_json)) = row else {
        return Ok(None);
    };
    let approval: AutomationAdoptionApproval =
        serde_json::from_str(&approval_json).map_err(json_error)?;
    if approval.approval_id != *approval_id || approval.approval_digest.as_str() != stored_digest {
        return Err(LabError::DataCorrupt(format!(
            "stored approval {approval_id} metadata disagrees with its JSON payload"
        )));
    }
    approval.verify_integrity()?;
    Ok(Some(approval))
}

/// Load the bound `approval_id` for a session, if any.
///
/// # Errors
/// Propagates SQLite and identity decoding failures.
pub(crate) fn load_session_approval_id_in_tx(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<Option<AutomationApprovalId>, LabError> {
    let raw = connection
        .query_row(
            "SELECT approval_id FROM automation_session_approvals WHERE session_id=?1",
            [session_id.as_str()],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    raw.map(AutomationApprovalId::new).transpose()
}

/// Load the bound approval record for a session and verify its bound digest matches.
///
/// # Errors
/// Propagates SQLite failures or [`LabError::DataCorrupt`] on digest/reference mismatch.
pub(crate) fn load_session_approval_in_tx(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<Option<AutomationAdoptionApproval>, LabError> {
    let binding = connection
        .query_row(
            "SELECT approval_id, approval_digest FROM automation_session_approvals \
             WHERE session_id=?1",
            [session_id.as_str()],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_error)?;
    let Some((approval_id_raw, bound_digest)) = binding else {
        return Ok(None);
    };
    let approval_id = AutomationApprovalId::new(approval_id_raw)?;
    let approval = load_approval_in_tx(connection, &approval_id)?.ok_or_else(|| {
        LabError::DataCorrupt(format!(
            "session {session_id} references missing approval {approval_id}"
        ))
    })?;
    if approval.approval_digest.as_str() != bound_digest {
        return Err(LabError::DataCorrupt(format!(
            "session {session_id} bound approval digest disagrees with stored approval {approval_id}"
        )));
    }
    Ok(Some(approval))
}

/// Load the durable per-account adoption enforcement policy, defaulting fail-closed to
/// `ENFORCE_LIVE_APPROVAL` when no row exists in `automation_adoption_policies`.
///
/// # Errors
/// Propagates SQLite and decoding failures.
pub(crate) fn load_adoption_policy_in_tx(
    connection: &Connection,
    account_identity: &str,
    mode: AutomationSessionMode,
) -> Result<AutomationAdoptionPolicyView, LabError> {
    let row = connection
        .query_row(
            "SELECT enforcement, sequence, request_id, operator_note, updated_at_utc \
             FROM automation_adoption_policies WHERE account_identity=?1 AND mode=?2",
            params![account_identity, mode_name(mode)],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some((enforcement_raw, sequence_raw, request_id_raw, operator_note, updated_at_raw)) = row
    else {
        return Ok(AutomationAdoptionPolicyView {
            account_identity: account_identity.to_owned(),
            mode,
            enforcement: AutomationAdoptionEnforcementMode::EnforceLiveApproval,
            sequence: 0,
            request_id: None,
            operator_note: None,
            updated_at_utc: None,
        });
    };
    Ok(AutomationAdoptionPolicyView {
        account_identity: account_identity.to_owned(),
        mode,
        enforcement: parse_enforcement_mode(&enforcement_raw)?,
        sequence: from_sql_u64(sequence_raw)?,
        request_id: Some(RequestId::new(request_id_raw)?),
        operator_note,
        updated_at_utc: Some(UtcTimestamp::parse_rfc3339(&updated_at_raw)?),
    })
}

pub(super) fn bind_session_approval_in_tx(
    connection: &Connection,
    session_id: &AutomationSessionId,
    approval: &AutomationAdoptionApproval,
    binding_source: &str,
    request_id: &RequestId,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    connection
        .execute(
            "INSERT INTO automation_session_approvals(\
                 session_id, approval_id, approval_digest, binding_source, bound_request_id, bound_at_utc\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(session_id) DO UPDATE SET \
                 approval_id=excluded.approval_id, \
                 approval_digest=excluded.approval_digest, \
                 binding_source=excluded.binding_source, \
                 bound_request_id=excluded.bound_request_id, \
                 bound_at_utc=excluded.bound_at_utc",
            params![
                session_id.as_str(),
                approval.approval_id.as_str(),
                approval.approval_digest.as_str(),
                binding_source,
                request_id.as_str(),
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

pub(super) fn record_audit_event_in_tx(
    connection: &Connection,
    event: AuditEventInsert<'_>,
) -> Result<u64, LabError> {
    let mismatches_json = serde_json::to_string(event.mismatches).map_err(json_error)?;
    connection
        .execute(
            "INSERT INTO automation_adoption_audit_events(\
                 event_kind, account_identity, mode, session_id, approval_id, request_id, \
                 reason_code, reason_detail, mismatches_json, observed_at_utc\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                audit_kind_name(event.event_kind),
                event.account_identity,
                event.mode.map(mode_name),
                event.session_id.map(AutomationSessionId::as_str),
                event.approval_id.map(AutomationApprovalId::as_str),
                event.request_id.map(RequestId::as_str),
                event.reason_code,
                event.reason_detail,
                mismatches_json,
                event.observed_at_utc.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    from_sql_u64(connection.last_insert_rowid())
}

pub(super) fn persist_refusal_audit(
    connection: &mut Connection,
    refusal: &ApprovalRefusal,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let transaction = connection.transaction().map_err(sql_error)?;
    record_audit_event_in_tx(
        &transaction,
        AuditEventInsert {
            event_kind: refusal.event_kind,
            account_identity: refusal.account_identity.as_deref(),
            mode: refusal.mode,
            session_id: refusal.session_id.as_ref(),
            approval_id: refusal.approval_id.as_ref(),
            request_id: refusal.request_id.as_ref(),
            reason_code: &refusal.reason_code,
            reason_detail: &refusal.reason_detail,
            mismatches: &refusal.mismatches,
            observed_at_utc: now,
        },
    )?;
    transaction.commit().map_err(sql_error)?;
    Ok(())
}

/// Evaluate pre-start adoption gate requirements.
///
/// - When `approval_id` is `Some(id)` (in ANY mode): verify approval exists and matches every field.
/// - When `approval_id` is `None` and `mode == Live` and account enforcement is
///   `ENFORCE_LIVE_APPROVAL`: refuse with `APPROVAL_REQUIRED_BY_POLICY`.
/// - Otherwise (`OBSERVE_LEGACY` without `approval_id`): permit legacy unbound start.
pub(super) fn verify_start_approval(
    connection: &Connection,
    input: StartApprovalCheckInput<'_>,
) -> Result<Option<AutomationAdoptionApproval>, Box<ApprovalRefusal>> {
    let policy = load_adoption_policy_in_tx(connection, input.account_identity, input.mode)
        .map_err(|error| {
            Box::new(internal_refusal(
                AutomationAdoptionAuditKind::StartRefused,
                error,
            ))
        })?;
    let Some(approval_id) = input.approval_id else {
        if input.mode == AutomationSessionMode::Live
            && policy.enforcement == AutomationAdoptionEnforcementMode::EnforceLiveApproval
        {
            let body = format!(
                "LIVE automation start on {} requires a registered approval_id under ENFORCE_LIVE_APPROVAL policy",
                input.account_identity
            );
            let detail = format!("APPROVAL_REQUIRED_BY_POLICY: {body}");
            return Err(Box::new(ApprovalRefusal {
                event_kind: AutomationAdoptionAuditKind::StartRefused,
                account_identity: Some(input.account_identity.to_owned()),
                mode: Some(input.mode),
                session_id: None,
                approval_id: None,
                request_id: Some(input.request_id.clone()),
                reason_code: "APPROVAL_REQUIRED_BY_POLICY".into(),
                reason_detail: detail,
                mismatches: Vec::new(),
                error: backcraft_contracts::RefusalReasonCode::ApprovalRequiredByPolicy
                    .blocked(body),
            }));
        }
        return Ok(None);
    };

    let approval = load_approval_in_tx(connection, approval_id).map_err(|error| {
        Box::new(internal_refusal(
            AutomationAdoptionAuditKind::StartRefused,
            error,
        ))
    })?;
    let Some(approval) = approval else {
        let detail = format!(
            "APPROVAL_NOT_FOUND: strategy adoption approval {approval_id} is not registered"
        );
        return Err(Box::new(ApprovalRefusal {
            event_kind: AutomationAdoptionAuditKind::StartRefused,
            account_identity: Some(input.account_identity.to_owned()),
            mode: Some(input.mode),
            session_id: None,
            approval_id: Some(approval_id.clone()),
            request_id: Some(input.request_id.clone()),
            reason_code: "APPROVAL_NOT_FOUND".into(),
            reason_detail: detail.clone(),
            mismatches: Vec::new(),
            error: LabError::BlockedEvidence(detail),
        }));
    };

    let warmup_bars =
        frozen_policy_warmup_bars(input.frozen_policy, input.market, input.decision_interval)
            .map_err(|error| {
                Box::new(internal_refusal(
                    AutomationAdoptionAuditKind::StartRefused,
                    error,
                ))
            })?;
    let comparison = compare_session_against_approval(
        &approval,
        AutomationApprovalComparisonTarget {
            account_identity: input.account_identity,
            mode: input.mode,
            policy_ref: input.policy_ref,
            warmup_bars,
            market: input.market,
            decision_interval: input.decision_interval,
            risk: input.risk,
            active_from: input.active_from,
            active_until: input.active_until,
        },
        input.now,
    );
    if !comparison.matched {
        let detail = comparison.refusal_summary();
        let code = comparison.primary_reason_code();
        return Err(Box::new(ApprovalRefusal {
            event_kind: AutomationAdoptionAuditKind::StartRefused,
            account_identity: Some(input.account_identity.to_owned()),
            mode: Some(input.mode),
            session_id: None,
            approval_id: Some(approval_id.clone()),
            request_id: Some(input.request_id.clone()),
            reason_code: code,
            reason_detail: detail.clone(),
            mismatches: comparison.mismatches,
            error: LabError::BlockedEvidence(detail),
        }));
    }
    Ok(Some(approval))
}

pub(super) struct StoredSessionParameters {
    pub(super) account_identity: String,
    pub(super) mode: AutomationSessionMode,
    pub(super) policy_ref: PolicyRevisionRef,
    pub(super) warmup_bars: u32,
    pub(super) market: MarketId,
    pub(super) decision_interval: CandleInterval,
    pub(super) risk: AutomationRiskPolicy,
    pub(super) active_from: Option<UtcTimestamp>,
    pub(super) active_until: Option<UtcTimestamp>,
}

pub(super) fn load_session_parameters(
    connection: &Connection,
    session_id: &AutomationSessionId,
) -> Result<Option<StoredSessionParameters>, LabError> {
    let row = connection
        .query_row(
            "SELECT account_identity, mode, policy_ref_json, frozen_policy_json, market, \
                    decision_interval, risk_json \
             FROM automation_sessions WHERE session_id=?1",
            [session_id.as_str()],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            },
        )
        .optional()
        .map_err(sql_error)?;
    let Some((
        account_identity,
        mode_raw,
        policy_ref_json,
        frozen_policy_json,
        market_raw,
        interval_raw,
        risk_json,
    )) = row
    else {
        return Ok(None);
    };
    let mode = parse_mode(&mode_raw)?;
    let policy_ref: PolicyRevisionRef =
        serde_json::from_str(&policy_ref_json).map_err(json_error)?;
    let frozen_policy: FrozenPolicyRevision =
        serde_json::from_str(&frozen_policy_json).map_err(json_error)?;
    let market = MarketId::parse_upbit(&market_raw)?;
    let decision_interval = parse_interval(&interval_raw)?;
    let risk: AutomationRiskPolicy = serde_json::from_str(&risk_json).map_err(json_error)?;
    let warmup_bars = frozen_policy_warmup_bars(&frozen_policy, &market, decision_interval)?;
    let (active_from, active_until) = session_window(connection, session_id)?;
    Ok(Some(StoredSessionParameters {
        account_identity,
        mode,
        policy_ref,
        warmup_bars,
        market,
        decision_interval,
        risk,
        active_from,
        active_until,
    }))
}

/// Re-verify a bound session's approval on `Resume` or `SetWindow`.
/// Unbound legacy sessions return `Ok(None)`.
pub(super) fn verify_bound_session_approval(
    connection: &Connection,
    session_id: &AutomationSessionId,
    request_id: &RequestId,
    event_kind: AutomationAdoptionAuditKind,
    proposed_window: Option<(Option<UtcTimestamp>, Option<UtcTimestamp>)>,
    now: UtcTimestamp,
) -> Result<Option<AutomationAdoptionApproval>, Box<ApprovalRefusal>> {
    let approval = load_session_approval_in_tx(connection, session_id)
        .map_err(|error| Box::new(internal_refusal(event_kind, error)))?;
    let Some(approval) = approval else {
        return Ok(None);
    };
    let params = load_session_parameters(connection, session_id)
        .map_err(|error| Box::new(internal_refusal(event_kind, error)))?
        .ok_or_else(|| {
            Box::new(internal_refusal(
                event_kind,
                LabError::InvalidConfig(format!("unknown automation session: {session_id}")),
            ))
        })?;
    let (active_from, active_until) =
        proposed_window.unwrap_or((params.active_from, params.active_until));
    let comparison = compare_session_against_approval(
        &approval,
        AutomationApprovalComparisonTarget {
            account_identity: &params.account_identity,
            mode: params.mode,
            policy_ref: &params.policy_ref,
            warmup_bars: params.warmup_bars,
            market: &params.market,
            decision_interval: params.decision_interval,
            risk: &params.risk,
            active_from,
            active_until,
        },
        now,
    );
    if !comparison.matched {
        let detail = comparison.refusal_summary();
        let code = comparison.primary_reason_code();
        return Err(Box::new(ApprovalRefusal {
            event_kind,
            account_identity: Some(params.account_identity),
            mode: Some(params.mode),
            session_id: Some(session_id.clone()),
            approval_id: Some(approval.approval_id.clone()),
            request_id: Some(request_id.clone()),
            reason_code: code,
            reason_detail: detail.clone(),
            mismatches: comparison.mismatches,
            error: LabError::BlockedEvidence(detail),
        }));
    }
    Ok(Some(approval))
}

/// Check mid-run approval validity during order admission.
///
/// MUST run AFTER `LiveOrderControl` send-OFF, `TradingControl` emergency stop,
/// freshness, and reconciliation fences so none of those safety gates can ever
/// be bypassed by an exit order.
///
/// When bound approval has expired (`now >= valid_until_utc`):
/// - Blocks all new risk / entry (`Bid` or non-risk-reducing) orders with
///   `APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED`.
/// - Permits risk-reducing (`Ask`) exit orders that already passed `exit_risk::is_risk_reducing_order`
///   and every normal safety gate — without auto-pausing or auto-liquidating.
pub(super) fn check_order_admission_approval(
    connection: &Connection,
    session_id: &AutomationSessionId,
    account_identity: &str,
    mode: AutomationSessionMode,
    side: AutomationSide,
    risk_reducing: bool,
    now: UtcTimestamp,
) -> Result<(), Box<ApprovalRefusal>> {
    let approval = load_session_approval_in_tx(connection, session_id).map_err(|error| {
        Box::new(internal_refusal(
            AutomationAdoptionAuditKind::OrderExpiredEntryBlocked,
            error,
        ))
    })?;
    let Some(approval) = approval else {
        return Ok(());
    };
    if now < approval.valid_from_utc {
        if risk_reducing && side == AutomationSide::Ask {
            return Ok(());
        }
        let mismatch = AutomationApprovalMismatch {
            field: "valid_from_utc".into(),
            code: "APPROVAL_NOT_YET_VALID".into(),
            approved: approval.valid_from_utc.to_rfc3339(),
            requested: now.to_rfc3339(),
        };
        let detail = format!(
            "APPROVAL_NOT_YET_VALID: bound approval {} is not active until {} (now={})",
            approval.approval_id,
            approval.valid_from_utc.to_rfc3339(),
            now.to_rfc3339()
        );
        return Err(Box::new(ApprovalRefusal {
            event_kind: AutomationAdoptionAuditKind::OrderExpiredEntryBlocked,
            account_identity: Some(account_identity.to_owned()),
            mode: Some(mode),
            session_id: Some(session_id.clone()),
            approval_id: Some(approval.approval_id),
            request_id: None,
            reason_code: "APPROVAL_NOT_YET_VALID".into(),
            reason_detail: detail.clone(),
            mismatches: vec![mismatch],
            error: LabError::BlockedEvidence(detail),
        }));
    }
    if now >= approval.valid_until_utc {
        if risk_reducing && side == AutomationSide::Ask {
            return Ok(());
        }
        let mismatch = AutomationApprovalMismatch {
            field: "valid_until_utc".into(),
            code: "APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED".into(),
            approved: approval.valid_until_utc.to_rfc3339(),
            requested: now.to_rfc3339(),
        };
        let detail = format!(
            "APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED: bound approval {} expired at {} (now={}); new risk entries are blocked while risk-reducing exits follow normal safety gates",
            approval.approval_id,
            approval.valid_until_utc.to_rfc3339(),
            now.to_rfc3339()
        );
        return Err(Box::new(ApprovalRefusal {
            event_kind: AutomationAdoptionAuditKind::OrderExpiredEntryBlocked,
            account_identity: Some(account_identity.to_owned()),
            mode: Some(mode),
            session_id: Some(session_id.clone()),
            approval_id: Some(approval.approval_id),
            request_id: None,
            reason_code: "APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED".into(),
            reason_detail: detail.clone(),
            mismatches: vec![mismatch],
            error: LabError::BlockedEvidence(detail),
        }));
    }
    Ok(())
}

/// Check whether a reserved `Bid` entry's bound approval lapsed before send claim.
pub(super) fn bound_entry_approval_expiry_reason(
    connection: &Connection,
    session_id: &AutomationSessionId,
    now: UtcTimestamp,
) -> Result<Option<(AutomationApprovalId, &'static str, String)>, LabError> {
    let Some(approval) = load_session_approval_in_tx(connection, session_id)? else {
        return Ok(None);
    };
    if now >= approval.valid_until_utc {
        let detail = format!(
            "APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED: bound approval {} expired at {} before send claim (now={})",
            approval.approval_id,
            approval.valid_until_utc.to_rfc3339(),
            now.to_rfc3339()
        );
        return Ok(Some((
            approval.approval_id,
            "APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED",
            detail,
        )));
    }
    if now < approval.valid_from_utc {
        let detail = format!(
            "APPROVAL_NOT_YET_VALID: bound approval {} is not active until {} (now={})",
            approval.approval_id,
            approval.valid_from_utc.to_rfc3339(),
            now.to_rfc3339()
        );
        return Ok(Some((
            approval.approval_id,
            "APPROVAL_NOT_YET_VALID",
            detail,
        )));
    }
    Ok(None)
}

impl Store {
    /// Load one registered strategy adoption approval by id.
    ///
    /// # Errors
    /// Propagates SQLite or digest corruption failures.
    pub fn automation_get_approval(
        &self,
        approval_id: &AutomationApprovalId,
    ) -> Result<Option<AutomationAdoptionApproval>, LabError> {
        load_approval_in_tx(&self.connection, approval_id)
    }

    /// Read the durable adoption enforcement policy for `(account_identity, mode)`.
    ///
    /// # Errors
    /// Rejects invalid account identity format or SQLite failures.
    pub fn automation_adoption_policy(
        &self,
        account_identity: &str,
        mode: AutomationSessionMode,
    ) -> Result<AutomationAdoptionPolicyView, LabError> {
        validate_account_identity(mode, account_identity)?;
        load_adoption_policy_in_tx(&self.connection, account_identity, mode)
    }

    /// Execute an idempotent strategy adoption governance write (`register_approval`,
    /// `set_adoption_policy`, or `bind_approval`).
    ///
    /// # Errors
    /// Rejects conflicting request-id reuse, causality/digest/evidence failures,
    /// sequence CAS conflicts, or mismatched session parameters fail-closed.
    #[cfg(any(test, feature = "test-support"))]
    pub fn automation_adoption_write(
        &mut self,
        write: &AutomationAdoptionWrite,
        now: UtcTimestamp,
    ) -> Result<AutomationAdoptionWriteResponse, LabError> {
        self.automation_adoption_write_with_policy(write, now, LiveExecutionPolicy::Disabled)
    }

    /// Execute an idempotent strategy adoption governance write with explicit process policy.
    ///
    /// # Errors
    /// Rejects conflicting request-id reuse, causality/digest/evidence failures,
    /// sequence CAS conflicts, or mismatched session parameters fail-closed.
    pub fn automation_adoption_write_with_policy(
        &mut self,
        write: &AutomationAdoptionWrite,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationAdoptionWriteResponse, LabError> {
        self.automation_adoption_write_for_caller(write, now, live_execution_policy, true)
    }

    /// Execute an idempotent strategy adoption governance write with explicit caller authority.
    ///
    /// Non-desktop callers (`desktop_authority == false`) are bounded on `LIVE`
    /// `register_approval` by [`LIVE_AGENT_TRIAL_CAPITAL_CAP_KRW`],
    /// [`LIVE_AGENT_TRIAL_LOSS_CAP_KRW`], and a required `hard_stop_loss_bps`;
    /// refusals are persisted with `request_json` so the native desktop app can
    /// review and confirm them.
    ///
    /// # Errors
    /// Rejects conflicting request-id reuse, autonomous money-boundary violations,
    /// causality/digest/evidence failures, sequence CAS conflicts, or mismatched
    /// session parameters fail-closed.
    pub fn automation_adoption_write_for_caller(
        &mut self,
        write: &AutomationAdoptionWrite,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
        desktop_authority: bool,
    ) -> Result<AutomationAdoptionWriteResponse, LabError> {
        let request_id = write.request_id();
        let payload_digest = ContentHash::of_value(write)?;
        if let Some((existing_digest, state, response_json, reason)) = self
            .connection
            .query_row(
                "SELECT payload_digest, state, response_json, reason \
                 FROM automation_adoption_requests WHERE request_id=?1",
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
                    "adoption request_id {request_id} was reused with a different payload"
                )));
            }
            return match state.as_str() {
                "APPLIED" => {
                    let raw = response_json.ok_or_else(|| {
                        LabError::DataCorrupt(
                            "applied adoption request omitted its response payload".into(),
                        )
                    })?;
                    let mut response: AutomationAdoptionWriteResponse =
                        serde_json::from_str(&raw).map_err(json_error)?;
                    response.receipt.outcome = AutomationAdoptionWriteOutcome::Replayed;
                    Ok(response)
                }
                "REJECTED" => Err(LabError::replayed_rejection(reason.unwrap_or_else(|| {
                    "adoption governance command was previously rejected".into()
                }))),
                other => Err(LabError::DataCorrupt(format!(
                    "invalid adoption request state: {other}"
                ))),
            };
        }

        match write {
            AutomationAdoptionWrite::RegisterApproval {
                request_id,
                approval,
                require_local_evidence,
            } => self.apply_register_approval(
                write,
                &payload_digest,
                request_id,
                approval,
                *require_local_evidence,
                desktop_authority,
                now,
            ),
            AutomationAdoptionWrite::SetAdoptionPolicy {
                request_id,
                account_identity,
                mode,
                enforcement,
                operator_note,
            } => self.apply_set_adoption_policy(
                write,
                &payload_digest,
                request_id,
                account_identity,
                *mode,
                *enforcement,
                operator_note.as_deref(),
                now,
            ),
            AutomationAdoptionWrite::BindApproval {
                request_id,
                session_id,
                expected_sequence,
                approval_id,
            } => self.apply_bind_approval(
                write,
                &payload_digest,
                request_id,
                session_id,
                *expected_sequence,
                approval_id,
                now,
                live_execution_policy,
            ),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "atomic approval registration validates authority boundary and local evidence then inserts row, audit, and receipt"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "atomic approval registration validates local evidence and inserts immutable row, audit, and receipt together"
    )]
    fn apply_register_approval(
        &mut self,
        write: &AutomationAdoptionWrite,
        payload_digest: &ContentHash,
        request_id: &RequestId,
        input: &AutomationAdoptionApprovalInput,
        require_local_evidence: bool,
        desktop_authority: bool,
        now: UtcTimestamp,
    ) -> Result<AutomationAdoptionWriteResponse, LabError> {
        let approval_digest = match input.canonical_digest() {
            Ok(digest) => digest,
            Err(error) => {
                persist_rejected_adoption_request(
                    &mut self.connection,
                    write,
                    payload_digest,
                    Some(&input.account_identity),
                    None,
                    Some(&input.approval_id),
                    &error.to_string(),
                    now,
                )?;
                return Err(error);
            }
        };

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;

        let exists = transaction
            .query_row(
                "SELECT 1 FROM automation_strategy_approvals WHERE approval_id=?1",
                [input.approval_id.as_str()],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?
            .is_some();
        if exists {
            drop(transaction);
            let error = LabError::Conflict(format!(
                "APPROVAL_ID_ALREADY_EXISTS: approval {} is already registered and immutable",
                input.approval_id
            ));
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                Some(&input.account_identity),
                None,
                Some(&input.approval_id),
                &error.to_string(),
                now,
            )?;
            return Err(error);
        }

        if !desktop_authority && let Err(error) = check_live_approval_trial_boundary(input) {
            drop(transaction);
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                Some(&input.account_identity),
                None,
                Some(&input.approval_id),
                &error.to_string(),
                now,
            )?;
            return Err(error);
        }

        let local_evidence = match verify_local_registration_evidence(
            &transaction,
            input,
            require_local_evidence,
            now,
        ) {
            Ok(evidence) => evidence,
            Err(error) => {
                drop(transaction);
                persist_rejected_adoption_request(
                    &mut self.connection,
                    write,
                    payload_digest,
                    Some(&input.account_identity),
                    None,
                    Some(&input.approval_id),
                    &error.to_string(),
                    now,
                )?;
                return Err(error);
            }
        };

        let local_policy_verified =
            local_evidence.policy_revision == AutomationApprovalEvidenceStatus::VerifiedLocal;
        let approval = AutomationAdoptionApproval {
            approval_id: input.approval_id.clone(),
            approval_digest: approval_digest.clone(),
            request_id: request_id.clone(),
            registered_at_utc: now,
            account_identity: input.account_identity.clone(),
            mode: input.mode,
            policy_ref: input.policy_ref.clone(),
            dataset_id: input.dataset_id.clone(),
            dataset_semantic_digest: input.dataset_semantic_digest.clone(),
            market: input.market.clone(),
            decision_interval: input.decision_interval,
            cost_assumptions_digest: input.cost_assumptions_digest.clone(),
            fee_bps: input.fee_bps,
            slippage_bps: input.slippage_bps,
            approved_capital_krw: input.approved_capital_krw,
            warmup_bars: input.warmup_bars,
            approved_active_from: input.approved_active_from,
            approved_active_until: input.approved_active_until,
            hard_stop_loss_bps: input.hard_stop_loss_bps,
            reentry_cooldown_bars: input.reentry_cooldown_bars,
            approved_risk: input.approved_risk.clone(),
            acceptance_criteria_digest: input.acceptance_criteria_digest.clone(),
            criteria_frozen_at_utc: input.criteria_frozen_at_utc,
            evaluation_completed_at_utc: input.evaluation_completed_at_utc,
            in_sample_run_id: input.in_sample_run_id.clone(),
            out_of_sample_run_id: input.out_of_sample_run_id.clone(),
            research_suite_id: input.research_suite_id.clone(),
            paper_session_id: input.paper_session_id.clone(),
            valid_from_utc: input.valid_from_utc,
            valid_until_utc: input.valid_until_utc,
            local_policy_verified,
            local_evidence: local_evidence.clone(),
            review_note: input.review_note.clone(),
        };

        let approved_risk_json =
            serde_json::to_string(&approval.approved_risk).map_err(json_error)?;
        let local_evidence_json = serde_json::to_string(&local_evidence).map_err(json_error)?;
        let approval_json = serde_json::to_string(&approval).map_err(json_error)?;

        transaction
            .execute(
                "INSERT INTO automation_strategy_approvals(\
                     approval_id, approval_digest, request_id, account_identity, mode, \
                     policy_id, revision_id, definition_digest, dataset_id, dataset_semantic_digest, \
                     market, decision_interval, cost_assumptions_digest, fee_bps, slippage_bps, \
                     approved_capital_krw, warmup_bars, approved_active_from_utc, approved_active_until_utc, \
                     hard_stop_loss_bps, reentry_cooldown_bars, approved_risk_json, \
                     acceptance_criteria_digest, criteria_frozen_at_utc, evaluation_completed_at_utc, \
                     in_sample_run_id, out_of_sample_run_id, research_suite_id, paper_session_id, \
                     valid_from_utc, valid_until_utc, local_policy_verified, local_evidence_json, \
                     review_note, approval_json, registered_at_utc\
                 ) VALUES (\
                     ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, \
                     ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, \
                     ?31, ?32, ?33, ?34, ?35, ?36\
                 )",
                params![
                    approval.approval_id.as_str(),
                    approval.approval_digest.as_str(),
                    approval.request_id.as_str(),
                    approval.account_identity,
                    mode_name(approval.mode),
                    approval.policy_ref.policy_id.as_str(),
                    approval.policy_ref.revision_id.as_str(),
                    approval.policy_ref.definition_digest.as_str(),
                    approval.dataset_id.as_str(),
                    approval.dataset_semantic_digest.as_str(),
                    approval.market.code(),
                    interval_name(approval.decision_interval),
                    approval.cost_assumptions_digest.as_str(),
                    i64::from(approval.fee_bps),
                    i64::from(approval.slippage_bps),
                    approval.approved_capital_krw.get().to_string(),
                    i64::from(approval.warmup_bars),
                    approval.approved_active_from.map(UtcTimestamp::to_rfc3339),
                    approval.approved_active_until.map(UtcTimestamp::to_rfc3339),
                    approval.hard_stop_loss_bps.map(i64::from),
                    approval.reentry_cooldown_bars.map(i64::from),
                    approved_risk_json,
                    approval.acceptance_criteria_digest.as_str(),
                    approval.criteria_frozen_at_utc.to_rfc3339(),
                    approval.evaluation_completed_at_utc.to_rfc3339(),
                    approval.in_sample_run_id.as_str(),
                    approval
                        .out_of_sample_run_id
                        .as_ref()
                        .map(backcraft_contracts::RunId::as_str),
                    approval.research_suite_id.as_deref(),
                    approval
                        .paper_session_id
                        .as_ref()
                        .map(backcraft_contracts::PaperSessionId::as_str),
                    approval.valid_from_utc.to_rfc3339(),
                    approval.valid_until_utc.to_rfc3339(),
                    i64::from(approval.local_policy_verified),
                    local_evidence_json,
                    approval.review_note.as_deref(),
                    approval_json,
                    approval.registered_at_utc.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;

        record_audit_event_in_tx(
            &transaction,
            AuditEventInsert {
                event_kind: AutomationAdoptionAuditKind::ApprovalRegistered,
                account_identity: Some(&approval.account_identity),
                mode: Some(approval.mode),
                session_id: None,
                approval_id: Some(&approval.approval_id),
                request_id: Some(request_id),
                reason_code: "APPROVAL_REGISTERED",
                reason_detail: &format!(
                    "registered approval {} (digest={})",
                    approval.approval_id, approval.approval_digest
                ),
                mismatches: &[],
                observed_at_utc: now,
            },
        )?;

        let response = AutomationAdoptionWriteResponse {
            receipt: AutomationAdoptionWriteReceipt {
                request_id: request_id.clone(),
                action: AutomationAdoptionWriteAction::RegisterApproval,
                outcome: AutomationAdoptionWriteOutcome::Applied,
                observed_at_utc: now,
                reason: None,
            },
            approval: Some(approval.clone()),
            policy: None,
            session: None,
            comparison: None,
        };
        insert_applied_adoption_request(
            &transaction,
            write,
            payload_digest,
            Some(&approval.account_identity),
            None,
            Some(&approval.approval_id),
            &response,
            now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "atomic enforcement policy transition updates policy, audit event, and idempotent receipt in one transaction"
    )]
    fn apply_set_adoption_policy(
        &mut self,
        write: &AutomationAdoptionWrite,
        payload_digest: &ContentHash,
        request_id: &RequestId,
        account_identity: &str,
        mode: AutomationSessionMode,
        enforcement: AutomationAdoptionEnforcementMode,
        operator_note: Option<&str>,
        now: UtcTimestamp,
    ) -> Result<AutomationAdoptionWriteResponse, LabError> {
        if let Err(error) = validate_account_identity(mode, account_identity) {
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                Some(account_identity),
                None,
                None,
                &error.to_string(),
                now,
            )?;
            return Err(error);
        }
        if operator_note.is_some_and(|note| note.len() > 512) {
            let error = LabError::InvalidConfig(
                "adoption policy operator_note must not exceed 512 bytes".into(),
            );
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                Some(account_identity),
                None,
                None,
                &error.to_string(),
                now,
            )?;
            return Err(error);
        }

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;
        let current = load_adoption_policy_in_tx(&transaction, account_identity, mode)?;
        let next_sequence = current
            .sequence
            .checked_add(1)
            .ok_or_else(|| LabError::ResourceLimit("adoption policy sequence exhausted".into()))?;
        transaction
            .execute(
                "INSERT INTO automation_adoption_policies(\
                     account_identity, mode, enforcement, sequence, request_id, operator_note, updated_at_utc\
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(account_identity, mode) DO UPDATE SET \
                     enforcement=excluded.enforcement, \
                     sequence=excluded.sequence, \
                     request_id=excluded.request_id, \
                     operator_note=excluded.operator_note, \
                     updated_at_utc=excluded.updated_at_utc",
                params![
                    account_identity,
                    mode_name(mode),
                    enforcement_mode_name(enforcement),
                    to_sql_u64(next_sequence)?,
                    request_id.as_str(),
                    operator_note,
                    now.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;

        let policy = load_adoption_policy_in_tx(&transaction, account_identity, mode)?;
        record_audit_event_in_tx(
            &transaction,
            AuditEventInsert {
                event_kind: AutomationAdoptionAuditKind::AdoptionPolicyUpdated,
                account_identity: Some(account_identity),
                mode: Some(mode),
                session_id: None,
                approval_id: None,
                request_id: Some(request_id),
                reason_code: enforcement_mode_name(enforcement),
                reason_detail: &format!(
                    "adoption policy transitioned from {} to {} (sequence={})",
                    enforcement_mode_name(current.enforcement),
                    enforcement_mode_name(enforcement),
                    next_sequence
                ),
                mismatches: &[],
                observed_at_utc: now,
            },
        )?;

        let response = AutomationAdoptionWriteResponse {
            receipt: AutomationAdoptionWriteReceipt {
                request_id: request_id.clone(),
                action: AutomationAdoptionWriteAction::SetAdoptionPolicy,
                outcome: AutomationAdoptionWriteOutcome::Applied,
                observed_at_utc: now,
                reason: None,
            },
            approval: None,
            policy: Some(policy),
            session: None,
            comparison: None,
        };
        insert_applied_adoption_request(
            &transaction,
            write,
            payload_digest,
            Some(account_identity),
            None,
            None,
            &response,
            now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    #[expect(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "atomic sequence-CAS binding verifies exact comparison and writes binding, audit, and receipt together"
    )]
    fn apply_bind_approval(
        &mut self,
        write: &AutomationAdoptionWrite,
        payload_digest: &ContentHash,
        request_id: &RequestId,
        session_id: &AutomationSessionId,
        expected_sequence: u64,
        approval_id: &AutomationApprovalId,
        now: UtcTimestamp,
        live_execution_policy: LiveExecutionPolicy,
    ) -> Result<AutomationAdoptionWriteResponse, LabError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_error)?;

        let Some(view) =
            load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
        else {
            drop(transaction);
            let error =
                LabError::InvalidConfig(format!("unknown automation session: {session_id}"));
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                None,
                None,
                Some(approval_id),
                &error.to_string(),
                now,
            )?;
            return Err(error);
        };
        if view.sequence != expected_sequence {
            drop(transaction);
            let error = LabError::Conflict(format!(
                "automation session sequence conflict for {session_id}: expected {expected_sequence}, current {}",
                view.sequence
            ));
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                Some(&view.account_identity),
                Some(session_id),
                Some(approval_id),
                &error.to_string(),
                now,
            )?;
            return Err(error);
        }
        if view.state == AutomationSessionState::Stopped {
            drop(transaction);
            let error = LabError::Conflict(format!(
                "cannot bind approval to stopped automation session {session_id}"
            ));
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                Some(&view.account_identity),
                Some(session_id),
                Some(approval_id),
                &error.to_string(),
                now,
            )?;
            return Err(error);
        }

        let Some(approval) = load_approval_in_tx(&transaction, approval_id)? else {
            drop(transaction);
            let detail = format!(
                "APPROVAL_NOT_FOUND: strategy adoption approval {approval_id} is not registered"
            );
            let refusal = ApprovalRefusal {
                event_kind: AutomationAdoptionAuditKind::BindRefused,
                account_identity: Some(view.account_identity.clone()),
                mode: Some(view.mode),
                session_id: Some(session_id.clone()),
                approval_id: Some(approval_id.clone()),
                request_id: Some(request_id.clone()),
                reason_code: "APPROVAL_NOT_FOUND".into(),
                reason_detail: detail.clone(),
                mismatches: Vec::new(),
                error: LabError::BlockedEvidence(detail),
            };
            persist_refusal_audit(&mut self.connection, &refusal, now)?;
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                Some(&view.account_identity),
                Some(session_id),
                Some(approval_id),
                &refusal.reason_detail,
                now,
            )?;
            return Err(refusal.error);
        };

        let params = load_session_parameters(&transaction, session_id)?.ok_or_else(|| {
            LabError::DataCorrupt("automation session parameters disappeared during bind".into())
        })?;
        let comparison = compare_session_against_approval(
            &approval,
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
            drop(transaction);
            let detail = comparison.refusal_summary();
            let refusal = ApprovalRefusal {
                event_kind: AutomationAdoptionAuditKind::BindRefused,
                account_identity: Some(params.account_identity.clone()),
                mode: Some(params.mode),
                session_id: Some(session_id.clone()),
                approval_id: Some(approval_id.clone()),
                request_id: Some(request_id.clone()),
                reason_code: comparison.primary_reason_code(),
                reason_detail: detail.clone(),
                mismatches: comparison.mismatches,
                error: LabError::BlockedEvidence(detail),
            };
            persist_refusal_audit(&mut self.connection, &refusal, now)?;
            persist_rejected_adoption_request(
                &mut self.connection,
                write,
                payload_digest,
                Some(&params.account_identity),
                Some(session_id),
                Some(approval_id),
                &refusal.reason_detail,
                now,
            )?;
            return Err(refusal.error);
        }

        let previous_approval_id = load_session_approval_id_in_tx(&transaction, session_id)?;
        if previous_approval_id.as_ref() == Some(approval_id) {
            let response = AutomationAdoptionWriteResponse {
                receipt: AutomationAdoptionWriteReceipt {
                    request_id: request_id.clone(),
                    action: AutomationAdoptionWriteAction::BindApproval,
                    outcome: AutomationAdoptionWriteOutcome::NoOp,
                    observed_at_utc: now,
                    reason: Some("session is already bound to this approval_id".into()),
                },
                approval: Some(approval),
                policy: None,
                session: Some(view),
                comparison: Some(comparison),
            };
            insert_applied_adoption_request(
                &transaction,
                write,
                payload_digest,
                Some(&params.account_identity),
                Some(session_id),
                Some(approval_id),
                &response,
                now,
            )?;
            transaction.commit().map_err(sql_error)?;
            return Ok(response);
        }

        let next_sequence = view.sequence.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("automation session sequence exhausted".into())
        })?;
        let updated = transaction
            .execute(
                "UPDATE automation_sessions SET sequence=?1, updated_at_utc=?2 \
                 WHERE session_id=?3 AND sequence=?4",
                params![
                    to_sql_u64(next_sequence)?,
                    now.to_rfc3339(),
                    session_id.as_str(),
                    to_sql_u64(expected_sequence)?,
                ],
            )
            .map_err(sql_error)?;
        if updated != 1 {
            return Err(LabError::Conflict(
                "automation session changed during bind_approval compare-and-swap".into(),
            ));
        }

        bind_session_approval_in_tx(
            &transaction,
            session_id,
            &approval,
            "BIND_APPROVAL",
            request_id,
            now,
        )?;
        let transition_note = match previous_approval_id {
            Some(previous) => {
                format!("rebound session {session_id} from {previous} to {approval_id}")
            }
            None => format!("bound legacy session {session_id} to {approval_id}"),
        };
        record_audit_event_in_tx(
            &transaction,
            AuditEventInsert {
                event_kind: AutomationAdoptionAuditKind::SessionApprovalBound,
                account_identity: Some(&params.account_identity),
                mode: Some(params.mode),
                session_id: Some(session_id),
                approval_id: Some(approval_id),
                request_id: Some(request_id),
                reason_code: "SESSION_APPROVAL_BOUND",
                reason_detail: &transition_note,
                mismatches: &[],
                observed_at_utc: now,
            },
        )?;

        let updated_view =
            load_view_with_policy(&transaction, session_id, now, live_execution_policy)?
                .ok_or_else(|| {
                    LabError::DataCorrupt("bound automation session cannot be read back".into())
                })?;
        let response = AutomationAdoptionWriteResponse {
            receipt: AutomationAdoptionWriteReceipt {
                request_id: request_id.clone(),
                action: AutomationAdoptionWriteAction::BindApproval,
                outcome: AutomationAdoptionWriteOutcome::Applied,
                observed_at_utc: now,
                reason: None,
            },
            approval: Some(approval),
            policy: None,
            session: Some(updated_view),
            comparison: Some(comparison),
        };
        insert_applied_adoption_request(
            &transaction,
            write,
            payload_digest,
            Some(&params.account_identity),
            Some(session_id),
            Some(approval_id),
            &response,
            now,
        )?;
        transaction.commit().map_err(sql_error)?;
        Ok(response)
    }

    /// Observe-first field-by-field comparison of a session against its bound approval
    /// or a caller-supplied candidate `approval_id`, without mutating any state.
    ///
    /// # Errors
    /// Rejects unknown session or unknown candidate `approval_id`, or storage corruption.
    pub fn automation_approval_check(
        &self,
        session_id: &AutomationSessionId,
        candidate_approval_id: Option<&AutomationApprovalId>,
        now: UtcTimestamp,
    ) -> Result<AutomationSessionApprovalCheckView, LabError> {
        let Some(params) = load_session_parameters(&self.connection, session_id)? else {
            return Err(LabError::InvalidConfig(format!(
                "unknown automation session: {session_id}"
            )));
        };
        let session_sequence: i64 = self
            .connection
            .query_row(
                "SELECT sequence FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let bound_approval_id = load_session_approval_id_in_tx(&self.connection, session_id)?;
        let policy =
            load_adoption_policy_in_tx(&self.connection, &params.account_identity, params.mode)?;
        let target_approval_id = candidate_approval_id
            .cloned()
            .or_else(|| bound_approval_id.clone());

        let (comparison, note) = match &target_approval_id {
            None => (
                None,
                Some(
                    "Legacy unbound session: supply a candidate approval_id to compare field-by-field before calling bind_approval."
                        .into(),
                ),
            ),
            Some(approval_id) => {
                let approval = load_approval_in_tx(&self.connection, approval_id)?.ok_or_else(
                    || {
                        LabError::InvalidConfig(format!(
                            "APPROVAL_NOT_FOUND: unknown strategy adoption approval {approval_id}"
                        ))
                    },
                )?;
                let cmp = compare_session_against_approval(
                    &approval,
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
                let note = if bound_approval_id.is_none() {
                    if cmp.matched {
                        Some(
                            "Observe-first check matched: call bind_approval with expected_sequence to bind this legacy session."
                                .into(),
                        )
                    } else {
                        Some(cmp.refusal_summary())
                    }
                } else if !cmp.matched {
                    Some(cmp.refusal_summary())
                } else {
                    None
                };
                (Some(cmp), note)
            }
        };

        Ok(AutomationSessionApprovalCheckView {
            session_id: session_id.clone(),
            account_identity: params.account_identity,
            mode: params.mode,
            session_sequence: from_sql_u64(session_sequence)?,
            enforcement: policy.enforcement,
            legacy_unbound_session: bound_approval_id.is_none(),
            bound_approval_id,
            evaluated_approval_id: target_approval_id,
            checked_at_utc: now,
            comparison,
            note,
        })
    }

    /// List registered strategy adoption approvals with optional account/mode filters.
    ///
    /// # Errors
    /// Rejects invalid page bounds or SQLite decoding failures.
    pub fn automation_list_approvals(
        &self,
        account_identity: Option<&str>,
        mode: Option<AutomationSessionMode>,
        offset: u32,
        limit: u32,
    ) -> Result<AutomationAdoptionApprovalPage, LabError> {
        if limit == 0 || limit > MAX_AUTOMATION_PAGE {
            return Err(LabError::InvalidConfig(format!(
                "approval page limit must be in 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let mode_filter = mode.map(mode_name);
        let total_raw: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_strategy_approvals \
                 WHERE (?1 IS NULL OR account_identity=?1) AND (?2 IS NULL OR mode=?2)",
                params![account_identity, mode_filter],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_raw)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT approval_digest, approval_json FROM automation_strategy_approvals \
                 WHERE (?1 IS NULL OR account_identity=?1) AND (?2 IS NULL OR mode=?2) \
                 ORDER BY registered_at_utc DESC, approval_id ASC LIMIT ?3 OFFSET ?4",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![
                    account_identity,
                    mode_filter,
                    i64::from(limit),
                    i64::from(offset)
                ],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let mut items = Vec::with_capacity(rows.len());
        for (stored_digest, approval_json) in rows {
            let approval: AutomationAdoptionApproval =
                serde_json::from_str(&approval_json).map_err(json_error)?;
            if approval.approval_digest.as_str() != stored_digest {
                return Err(LabError::DataCorrupt(format!(
                    "stored approval {} digest mismatch",
                    approval.approval_id
                )));
            }
            approval.verify_integrity()?;
            items.push(approval);
        }
        let returned_count = u64::try_from(items.len()).unwrap_or(u64::MAX);
        let next_offset = if u64::from(offset).saturating_add(returned_count) < total_count {
            offset.checked_add(limit)
        } else {
            None
        };
        Ok(AutomationAdoptionApprovalPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }

    /// List durable adoption gate audit events (newest first).
    ///
    /// # Errors
    /// Rejects invalid page bounds or SQLite decoding failures.
    pub fn automation_list_adoption_audit(
        &self,
        account_identity: Option<&str>,
        session_id: Option<&AutomationSessionId>,
        offset: u32,
        limit: u32,
    ) -> Result<AutomationAdoptionAuditPage, LabError> {
        if limit == 0 || limit > MAX_AUTOMATION_PAGE {
            return Err(LabError::InvalidConfig(format!(
                "adoption audit page limit must be in 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let session_filter = session_id.map(AutomationSessionId::as_str);
        let total_raw: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_adoption_audit_events \
                 WHERE (?1 IS NULL OR account_identity=?1) AND (?2 IS NULL OR session_id=?2)",
                params![account_identity, session_filter],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_raw)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT event_sequence, event_kind, account_identity, mode, session_id, \
                        approval_id, request_id, reason_code, reason_detail, mismatches_json, \
                        observed_at_utc \
                 FROM automation_adoption_audit_events \
                 WHERE (?1 IS NULL OR account_identity=?1) AND (?2 IS NULL OR session_id=?2) \
                 ORDER BY event_sequence DESC LIMIT ?3 OFFSET ?4",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![
                    account_identity,
                    session_filter,
                    i64::from(limit),
                    i64::from(offset)
                ],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, Option<String>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, String>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, String>(9)?,
                        r.get::<_, String>(10)?,
                    ))
                },
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let mismatches: Vec<AutomationApprovalMismatch> =
                serde_json::from_str(&row.9).map_err(json_error)?;
            items.push(AutomationAdoptionAuditEvent {
                event_sequence: from_sql_u64(row.0)?,
                event_kind: parse_audit_kind(&row.1)?,
                account_identity: row.2,
                mode: row.3.as_deref().map(parse_mode).transpose()?,
                session_id: row.4.map(AutomationSessionId::new).transpose()?,
                approval_id: row.5.map(AutomationApprovalId::new).transpose()?,
                request_id: row.6.map(RequestId::new).transpose()?,
                reason_code: row.7,
                reason_detail: row.8,
                mismatches,
                observed_at_utc: UtcTimestamp::parse_rfc3339(&row.10)?,
            });
        }
        let returned_count = u64::try_from(items.len()).unwrap_or(u64::MAX);
        let next_offset = if u64::from(offset).saturating_add(returned_count) < total_count {
            offset.checked_add(limit)
        } else {
            None
        };
        Ok(AutomationAdoptionAuditPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }

    /// List rejected `register_approval` requests awaiting owner confirmation
    /// in the native desktop app (`DESKTOP_APPROVAL_REQUIRED`), excluding any
    /// `approval_id` already registered in `automation_strategy_approvals`.
    ///
    /// # Errors
    /// Rejects invalid page bounds or SQLite/JSON decoding failures.
    pub fn automation_list_rejected_adoption_requests(
        &self,
        account_identity: Option<&str>,
        offset: u32,
        limit: u32,
    ) -> Result<AutomationRejectedAdoptionRequestPage, LabError> {
        if limit == 0 || limit > MAX_AUTOMATION_PAGE {
            return Err(LabError::InvalidConfig(format!(
                "rejected adoption request page limit must be in 1..={MAX_AUTOMATION_PAGE}"
            )));
        }
        let total_raw: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_adoption_requests r \
                 WHERE r.action='REGISTER_APPROVAL' AND r.state='REJECTED' \
                   AND r.reason LIKE '%DESKTOP_APPROVAL_REQUIRED%' \
                   AND (?1 IS NULL OR r.account_identity=?1) \
                   AND (r.approval_id IS NULL OR NOT EXISTS ( \
                       SELECT 1 FROM automation_strategy_approvals a \
                       WHERE a.approval_id = r.approval_id \
                   ))",
                params![account_identity],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let total_count = from_sql_u64(total_raw)?;
        let mut statement = self
            .connection
            .prepare(
                "SELECT r.request_id, r.request_json, r.reason, r.created_at_utc \
                 FROM automation_adoption_requests r \
                 WHERE r.action='REGISTER_APPROVAL' AND r.state='REJECTED' \
                   AND r.reason LIKE '%DESKTOP_APPROVAL_REQUIRED%' \
                   AND (?1 IS NULL OR r.account_identity=?1) \
                   AND (r.approval_id IS NULL OR NOT EXISTS ( \
                       SELECT 1 FROM automation_strategy_approvals a \
                       WHERE a.approval_id = r.approval_id \
                   )) \
                 ORDER BY r.created_at_utc DESC, r.request_id DESC LIMIT ?2 OFFSET ?3",
            )
            .map_err(sql_error)?;
        let rows = statement
            .query_map(
                params![account_identity, i64::from(limit), i64::from(offset)],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;

        let mut items = Vec::with_capacity(rows.len());
        for (request_id_raw, request_json, reason_opt, created_at_raw) in rows {
            if let Some(item) = decode_rejected_adoption_request_row(
                &self.connection,
                request_id_raw,
                &request_json,
                reason_opt,
                &created_at_raw,
            )? {
                items.push(item);
            }
        }
        let returned_count = u64::try_from(items.len()).unwrap_or(u64::MAX);
        let next_offset = if u64::from(offset).saturating_add(returned_count) < total_count {
            offset.checked_add(limit)
        } else {
            None
        };
        Ok(AutomationRejectedAdoptionRequestPage {
            items,
            returned_count,
            total_count,
            next_cursor: next_offset,
            next_offset,
        })
    }
}

fn decode_rejected_adoption_request_row(
    connection: &Connection,
    request_id_raw: String,
    request_json: &str,
    reason_opt: Option<String>,
    created_at_raw: &str,
) -> Result<Option<AutomationRejectedAdoptionRequestItem>, LabError> {
    let write: AutomationAdoptionWrite = serde_json::from_str(request_json).map_err(json_error)?;
    let AutomationAdoptionWrite::RegisterApproval {
        approval,
        require_local_evidence,
        ..
    } = write
    else {
        return Ok(None);
    };
    let reason = reason_opt.unwrap_or_default();
    let reason_code = LabError::replayed_rejection(reason.clone())
        .refusal()
        .map(backcraft_contracts::Refusal::code);
    let local_evidence = inspect_local_registration_evidence(connection, &approval)?;
    let max_stop_loss_krw = approval.approved_risk.hard_stop_loss_bps.and_then(|bps| {
        let raw = approval
            .approved_capital_krw
            .get()
            .checked_mul(Decimal::from(bps))?
            / Decimal::from(10_000_u32);
        QuoteAmount::new(raw.round_dp_with_strategy(8, RoundingStrategy::AwayFromZero)).ok()
    });
    Ok(Some(AutomationRejectedAdoptionRequestItem {
        request_id: RequestId::new(request_id_raw)?,
        approval_id: approval.approval_id.clone(),
        account_identity: approval.account_identity.clone(),
        created_at_utc: UtcTimestamp::parse_rfc3339(created_at_raw)?,
        reason,
        reason_code,
        require_local_evidence,
        approval: *approval,
        local_evidence,
        max_stop_loss_krw,
    }))
}

fn check_live_approval_trial_boundary(
    input: &AutomationAdoptionApprovalInput,
) -> Result<(), LabError> {
    if input.mode != AutomationSessionMode::Live {
        return Ok(());
    }
    let capital_cap = Decimal::from(LIVE_AGENT_TRIAL_CAPITAL_CAP_KRW);
    if input.approved_capital_krw.get() > capital_cap {
        return Err(RefusalReasonCode::DesktopApprovalRequired.conflict(format_args!(
            "approved_capital_krw ({}) exceeds autonomous LIVE trial limit ({LIVE_AGENT_TRIAL_CAPITAL_CAP_KRW} KRW); confirm this approval in the native Desktop app",
            input.approved_capital_krw.get()
        )));
    }
    let Some(stop_bps) = input.approved_risk.hard_stop_loss_bps else {
        return Err(RefusalReasonCode::DesktopApprovalRequired.conflict(
            "LIVE strategy adoption approval must declare hard_stop_loss_bps for autonomous registration; confirm in the native Desktop app",
        ));
    };
    let loss_cap_scaled = Decimal::from(LIVE_AGENT_TRIAL_LOSS_CAP_KRW) * Decimal::from(10_000_u32);
    let projected_loss_scaled = input
        .approved_capital_krw
        .get()
        .checked_mul(Decimal::from(stop_bps));
    if projected_loss_scaled.is_none_or(|scaled| scaled > loss_cap_scaled) {
        return Err(RefusalReasonCode::DesktopApprovalRequired.conflict(format_args!(
            "approved_capital_krw ({}) * hard_stop_loss_bps ({stop_bps}) exceeds autonomous LIVE trial loss limit ({LIVE_AGENT_TRIAL_LOSS_CAP_KRW} KRW); confirm this approval in the native Desktop app",
            input.approved_capital_krw.get()
        )));
    }
    Ok(())
}

fn inspect_local_policy_revision(
    connection: &Connection,
    input: &AutomationAdoptionApprovalInput,
) -> Result<AutomationApprovalEvidenceStatus, LabError> {
    let policy_row = connection
        .query_row(
            "SELECT definition_digest, definition_json FROM policy_revisions \
             WHERE policy_id=?1 AND revision_id=?2",
            params![
                input.policy_ref.policy_id.as_str(),
                input.policy_ref.revision_id.as_str()
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_error)?;
    Ok(match policy_row {
        Some((stored_digest, definition_json))
            if stored_digest == input.policy_ref.definition_digest.as_str() =>
        {
            let warmup_ok = serde_json::from_str::<PolicyDefinition>(&definition_json)
                .ok()
                .and_then(|def| {
                    def.decision_warmup_bars_for_market(&input.market, input.decision_interval)
                        .ok()
                })
                .and_then(|bars| u32::try_from(bars).ok())
                .is_some_and(|expected| expected == input.warmup_bars);
            if warmup_ok {
                AutomationApprovalEvidenceStatus::VerifiedLocal
            } else {
                AutomationApprovalEvidenceStatus::ExternalReference
            }
        }
        _ => AutomationApprovalEvidenceStatus::ExternalReference,
    })
}

/// Non-failing inspection of local SQLite evidence for pending desktop review.
fn inspect_local_registration_evidence(
    connection: &Connection,
    input: &AutomationAdoptionApprovalInput,
) -> Result<AutomationApprovalLocalEvidenceVerification, LabError> {
    let policy_revision = inspect_local_policy_revision(connection, input)?;

    let dataset_row = connection
        .query_row(
            "SELECT semantic_digest FROM datasets WHERE id=?1",
            [input.dataset_id.as_str()],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    let dataset = if dataset_row.as_deref() == Some(input.dataset_semantic_digest.as_str()) {
        AutomationApprovalEvidenceStatus::VerifiedLocal
    } else {
        AutomationApprovalEvidenceStatus::ExternalReference
    };

    let in_sample_run = inspect_local_run(connection, input.in_sample_run_id.as_str())?;
    let out_of_sample_run = match &input.out_of_sample_run_id {
        Some(run_id) => inspect_local_run(connection, run_id.as_str())?,
        None => AutomationApprovalEvidenceStatus::NotProvided,
    };

    let research_suite = match &input.research_suite_id {
        Some(suite_id) => {
            let status = connection
                .query_row(
                    "SELECT status FROM research_suites WHERE id=?1",
                    [suite_id.as_str()],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(sql_error)?;
            if status.as_deref() == Some("completed") {
                AutomationApprovalEvidenceStatus::VerifiedLocal
            } else {
                AutomationApprovalEvidenceStatus::ExternalReference
            }
        }
        None => AutomationApprovalEvidenceStatus::NotProvided,
    };

    let paper_session = match &input.paper_session_id {
        Some(paper_id) => {
            let row = connection
                .query_row(
                    "SELECT policy_id, policy_revision_id, decision_interval \
                     FROM paper_sessions WHERE session_id=?1",
                    [paper_id.as_str()],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(sql_error)?;
            match row {
                Some((pid, rid, interval))
                    if pid == input.policy_ref.policy_id.as_str()
                        && rid == input.policy_ref.revision_id.as_str()
                        && interval == interval_name(input.decision_interval) =>
                {
                    AutomationApprovalEvidenceStatus::VerifiedLocal
                }
                _ => AutomationApprovalEvidenceStatus::ExternalReference,
            }
        }
        None => AutomationApprovalEvidenceStatus::NotProvided,
    };

    Ok(AutomationApprovalLocalEvidenceVerification {
        policy_revision,
        dataset,
        in_sample_run,
        out_of_sample_run,
        research_suite,
        paper_session,
    })
}

fn inspect_local_run(
    connection: &Connection,
    run_id: &str,
) -> Result<AutomationApprovalEvidenceStatus, LabError> {
    if let Some(state) = connection
        .query_row("SELECT state FROM runs WHERE id=?1", [run_id], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(sql_error)?
    {
        return Ok(if state == "COMPLETED" {
            AutomationApprovalEvidenceStatus::VerifiedLocal
        } else {
            AutomationApprovalEvidenceStatus::ExternalReference
        });
    }
    if let Some(status) = connection
        .query_row(
            "SELECT status FROM portfolio_runs WHERE id=?1",
            [run_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?
    {
        return Ok(if status == "completed" {
            AutomationApprovalEvidenceStatus::VerifiedLocal
        } else {
            AutomationApprovalEvidenceStatus::ExternalReference
        });
    }
    Ok(AutomationApprovalEvidenceStatus::ExternalReference)
}

#[expect(
    clippy::too_many_lines,
    reason = "exhaustively verifies all 6 optional local evidence tables in one pass"
)]
fn verify_local_registration_evidence(
    connection: &Connection,
    input: &AutomationAdoptionApprovalInput,
    require_local_evidence: bool,
    now: UtcTimestamp,
) -> Result<AutomationApprovalLocalEvidenceVerification, LabError> {
    // 1. Policy revision: verify frozen definition_digest & canonical warmup_bars if present locally.
    let policy_row = connection
        .query_row(
            "SELECT definition_digest, definition_json FROM policy_revisions \
             WHERE policy_id=?1 AND revision_id=?2",
            params![
                input.policy_ref.policy_id.as_str(),
                input.policy_ref.revision_id.as_str()
            ],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()
        .map_err(sql_error)?;
    let policy_revision = if let Some((stored_digest, definition_json)) = policy_row {
        if stored_digest != input.policy_ref.definition_digest.as_str() {
            return Err(LabError::InputHashMismatch(format!(
                "APPROVAL_POLICY_DIGEST_MISMATCH: local policy_revisions digest {stored_digest} differs from approved {}",
                input.policy_ref.definition_digest
            )));
        }
        let definition: PolicyDefinition =
            serde_json::from_str(&definition_json).map_err(json_error)?;
        let expected_warmup =
            definition.decision_warmup_bars_for_market(&input.market, input.decision_interval)?;
        let expected_warmup = u32::try_from(expected_warmup)
            .map_err(|_| LabError::InvalidConfig("policy warmup_bars exceeds u32 range".into()))?;
        if expected_warmup != input.warmup_bars {
            return Err(LabError::InvalidConfig(format!(
                "APPROVAL_WARMUP_MISMATCH: policy revision requires {expected_warmup} warmup bars for {} {:?}, approval declared {}",
                input.market.code(),
                input.decision_interval,
                input.warmup_bars
            )));
        }
        AutomationApprovalEvidenceStatus::VerifiedLocal
    } else if require_local_evidence {
        return Err(LabError::BlockedEvidence(format!(
            "APPROVAL_LOCAL_POLICY_MISSING: policy revision {}:{} does not exist in local SQLite",
            input.policy_ref.policy_id, input.policy_ref.revision_id
        )));
    } else {
        AutomationApprovalEvidenceStatus::ExternalReference
    };

    // 2. Dataset semantic digest verification if present locally.
    let dataset_row = connection
        .query_row(
            "SELECT semantic_digest FROM datasets WHERE id=?1",
            [input.dataset_id.as_str()],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?;
    let dataset = if let Some(stored_semantic_digest) = dataset_row {
        if stored_semantic_digest != input.dataset_semantic_digest.as_str() {
            return Err(LabError::InputHashMismatch(format!(
                "APPROVAL_DATASET_DIGEST_MISMATCH: local dataset {} semantic_digest {stored_semantic_digest} differs from approved {}",
                input.dataset_id, input.dataset_semantic_digest
            )));
        }
        AutomationApprovalEvidenceStatus::VerifiedLocal
    } else if require_local_evidence {
        return Err(LabError::BlockedEvidence(format!(
            "APPROVAL_LOCAL_DATASET_MISSING: dataset {} does not exist in local SQLite",
            input.dataset_id
        )));
    } else {
        AutomationApprovalEvidenceStatus::ExternalReference
    };

    // 3. In-sample run verification (checks both `runs` and `portfolio_runs`).
    let in_sample_run = verify_local_run(
        connection,
        input.in_sample_run_id.as_str(),
        "in_sample_run_id",
        require_local_evidence,
    )?;

    // 4. Optional out-of-sample run.
    let out_of_sample_run = match &input.out_of_sample_run_id {
        Some(run_id) => verify_local_run(
            connection,
            run_id.as_str(),
            "out_of_sample_run_id",
            require_local_evidence,
        )?,
        None => AutomationApprovalEvidenceStatus::NotProvided,
    };

    // 5. Optional research suite.
    let research_suite = match &input.research_suite_id {
        Some(suite_id) => {
            let status = connection
                .query_row(
                    "SELECT status FROM research_suites WHERE id=?1",
                    [suite_id.as_str()],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .map_err(sql_error)?;
            if let Some(status) = status {
                if status != "completed" {
                    return Err(LabError::BlockedEvidence(format!(
                        "APPROVAL_RESEARCH_SUITE_NOT_COMPLETED: local research suite {suite_id} has status '{status}'"
                    )));
                }
                AutomationApprovalEvidenceStatus::VerifiedLocal
            } else if require_local_evidence {
                return Err(LabError::BlockedEvidence(format!(
                    "APPROVAL_LOCAL_RESEARCH_SUITE_MISSING: research suite {suite_id} does not exist in local SQLite"
                )));
            } else {
                AutomationApprovalEvidenceStatus::ExternalReference
            }
        }
        None => AutomationApprovalEvidenceStatus::NotProvided,
    };

    // 6. Optional paper session.
    let paper_session = match &input.paper_session_id {
        Some(paper_id) => {
            let row = connection
                .query_row(
                    "SELECT policy_id, policy_revision_id, decision_interval \
                     FROM paper_sessions WHERE session_id=?1",
                    [paper_id.as_str()],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()
                .map_err(sql_error)?;
            if let Some((pid, rid, interval)) = row {
                if pid != input.policy_ref.policy_id.as_str()
                    || rid != input.policy_ref.revision_id.as_str()
                    || interval != interval_name(input.decision_interval)
                {
                    return Err(LabError::InputHashMismatch(format!(
                        "APPROVAL_PAPER_SESSION_MISMATCH: local paper session {paper_id} ({pid}:{rid}, {interval}) disagrees with approval ({}:{}, {})",
                        input.policy_ref.policy_id,
                        input.policy_ref.revision_id,
                        interval_name(input.decision_interval)
                    )));
                }
                AutomationApprovalEvidenceStatus::VerifiedLocal
            } else if require_local_evidence {
                return Err(LabError::BlockedEvidence(format!(
                    "APPROVAL_LOCAL_PAPER_SESSION_MISSING: paper session {paper_id} does not exist in local SQLite"
                )));
            } else {
                AutomationApprovalEvidenceStatus::ExternalReference
            }
        }
        None => AutomationApprovalEvidenceStatus::NotProvided,
    };

    if input.mode == AutomationSessionMode::Live {
        refuse_stale_local_runs(connection, input, now)?;
    }

    Ok(AutomationApprovalLocalEvidenceVerification {
        policy_revision,
        dataset,
        in_sample_run,
        out_of_sample_run,
        research_suite,
        paper_session,
    })
}

/// Age is read from the run rows the server stored, never from the
/// caller-declared `evaluation_completed_at_utc`. Runs not held locally have no
/// server-side time and are skipped; `require_local_evidence` governs those.
fn refuse_stale_local_runs(
    connection: &Connection,
    input: &AutomationAdoptionApprovalInput,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    for run_id in std::iter::once(&input.in_sample_run_id).chain(&input.out_of_sample_run_id) {
        let created_at_ms: Option<i64> = connection
            .query_row(
                "SELECT created_at_ms FROM runs WHERE id=?1 \
                 UNION ALL SELECT created_at_ms FROM portfolio_runs WHERE id=?1",
                [run_id.as_str()],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql_error)?;
        if let Some(age_ms) = created_at_ms.map(|created| now.0.timestamp_millis() - created)
            && age_ms > MAX_LIVE_APPROVAL_EVIDENCE_AGE_MS
        {
            return Err(RefusalReasonCode::ApprovalEvidenceStale.blocked(format_args!(
                "run {run_id} was created {} hours ago; LIVE approvals accept evidence up to {} hours old. Re-run the backtest on current data and register with the new run id",
                age_ms / 3_600_000,
                MAX_LIVE_APPROVAL_EVIDENCE_AGE_MS / 3_600_000
            )));
        }
    }
    Ok(())
}

fn verify_local_run(
    connection: &Connection,
    run_id: &str,
    label: &str,
    require_local_evidence: bool,
) -> Result<AutomationApprovalEvidenceStatus, LabError> {
    if let Some(state) = connection
        .query_row("SELECT state FROM runs WHERE id=?1", [run_id], |r| {
            r.get::<_, String>(0)
        })
        .optional()
        .map_err(sql_error)?
    {
        if state != "COMPLETED" {
            return Err(LabError::BlockedEvidence(format!(
                "APPROVAL_RUN_NOT_COMPLETED: local {label} {run_id} has state '{state}'"
            )));
        }
        return Ok(AutomationApprovalEvidenceStatus::VerifiedLocal);
    }
    if let Some(status) = connection
        .query_row(
            "SELECT status FROM portfolio_runs WHERE id=?1",
            [run_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(sql_error)?
    {
        if status != "completed" {
            return Err(LabError::BlockedEvidence(format!(
                "APPROVAL_RUN_NOT_COMPLETED: local portfolio {label} {run_id} has status '{status}'"
            )));
        }
        return Ok(AutomationApprovalEvidenceStatus::VerifiedLocal);
    }
    if require_local_evidence {
        return Err(LabError::BlockedEvidence(format!(
            "APPROVAL_LOCAL_RUN_MISSING: {label} {run_id} does not exist in local SQLite"
        )));
    }
    Ok(AutomationApprovalEvidenceStatus::ExternalReference)
}

#[expect(
    clippy::too_many_arguments,
    reason = "writes all columns of automation_adoption_requests in one canonical SQL insert"
)]
fn insert_applied_adoption_request(
    connection: &Connection,
    write: &AutomationAdoptionWrite,
    payload_digest: &ContentHash,
    account_identity: Option<&str>,
    session_id: Option<&AutomationSessionId>,
    approval_id: Option<&AutomationApprovalId>,
    response: &AutomationAdoptionWriteResponse,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let request_json = serde_json::to_string(write).map_err(json_error)?;
    let response_json = serde_json::to_string(response).map_err(json_error)?;
    connection
        .execute(
            "INSERT INTO automation_adoption_requests(\
                 request_id, action, account_identity, session_id, approval_id, \
                 payload_digest, request_json, state, response_json, reason, created_at_utc\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'APPLIED', ?8, NULL, ?9)",
            params![
                write.request_id().as_str(),
                write_action_name(write.action()),
                account_identity,
                session_id.map(AutomationSessionId::as_str),
                approval_id.map(AutomationApprovalId::as_str),
                payload_digest.as_str(),
                request_json,
                response_json,
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "records a rejected adoption request across all audit columns in one canonical SQL insert"
)]
fn persist_rejected_adoption_request(
    connection: &mut Connection,
    write: &AutomationAdoptionWrite,
    payload_digest: &ContentHash,
    account_identity: Option<&str>,
    session_id: Option<&AutomationSessionId>,
    approval_id: Option<&AutomationApprovalId>,
    reason: &str,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let bounded_reason = if reason.len() > 2_048 {
        &reason[..reason.floor_char_boundary(2_048)]
    } else {
        reason
    };
    let request_json = serde_json::to_string(write).map_err(json_error)?;
    let transaction = connection.transaction().map_err(sql_error)?;
    transaction
        .execute(
            "INSERT OR IGNORE INTO automation_adoption_requests(\
                 request_id, action, account_identity, session_id, approval_id, \
                 payload_digest, request_json, state, response_json, reason, created_at_utc\
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'REJECTED', NULL, ?8, ?9)",
            params![
                write.request_id().as_str(),
                write_action_name(write.action()),
                account_identity,
                session_id.map(AutomationSessionId::as_str),
                approval_id.map(AutomationApprovalId::as_str),
                payload_digest.as_str(),
                request_json,
                bounded_reason,
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    transaction.commit().map_err(sql_error)?;
    Ok(())
}

fn internal_refusal(event_kind: AutomationAdoptionAuditKind, error: LabError) -> ApprovalRefusal {
    let detail = error.to_string();
    ApprovalRefusal {
        event_kind,
        account_identity: None,
        mode: None,
        session_id: None,
        approval_id: None,
        request_id: None,
        reason_code: "APPROVAL_INTERNAL_ERROR".into(),
        reason_detail: detail,
        mismatches: Vec::new(),
        error,
    }
}

fn enforcement_mode_name(mode: AutomationAdoptionEnforcementMode) -> &'static str {
    match mode {
        AutomationAdoptionEnforcementMode::ObserveLegacy => "OBSERVE_LEGACY",
        AutomationAdoptionEnforcementMode::EnforceLiveApproval => "ENFORCE_LIVE_APPROVAL",
    }
}

fn parse_enforcement_mode(raw: &str) -> Result<AutomationAdoptionEnforcementMode, LabError> {
    match raw {
        "OBSERVE_LEGACY" => Ok(AutomationAdoptionEnforcementMode::ObserveLegacy),
        "ENFORCE_LIVE_APPROVAL" => Ok(AutomationAdoptionEnforcementMode::EnforceLiveApproval),
        other => Err(LabError::DataCorrupt(format!(
            "invalid adoption enforcement mode: {other}"
        ))),
    }
}

fn write_action_name(action: AutomationAdoptionWriteAction) -> &'static str {
    match action {
        AutomationAdoptionWriteAction::RegisterApproval => "REGISTER_APPROVAL",
        AutomationAdoptionWriteAction::SetAdoptionPolicy => "SET_ADOPTION_POLICY",
        AutomationAdoptionWriteAction::BindApproval => "BIND_APPROVAL",
    }
}

fn audit_kind_name(kind: AutomationAdoptionAuditKind) -> &'static str {
    match kind {
        AutomationAdoptionAuditKind::ApprovalRegistered => "APPROVAL_REGISTERED",
        AutomationAdoptionAuditKind::AdoptionPolicyUpdated => "ADOPTION_POLICY_UPDATED",
        AutomationAdoptionAuditKind::SessionApprovalBound => "SESSION_APPROVAL_BOUND",
        AutomationAdoptionAuditKind::StartRefused => "START_REFUSED",
        AutomationAdoptionAuditKind::ResumeRefused => "RESUME_REFUSED",
        AutomationAdoptionAuditKind::SetWindowRefused => "SET_WINDOW_REFUSED",
        AutomationAdoptionAuditKind::BindRefused => "BIND_REFUSED",
        AutomationAdoptionAuditKind::OrderExpiredEntryBlocked => "ORDER_EXPIRED_ENTRY_BLOCKED",
    }
}

#[cfg(test)]
#[path = "adoption_approval_tests.rs"]
mod tests;

fn parse_audit_kind(raw: &str) -> Result<AutomationAdoptionAuditKind, LabError> {
    match raw {
        "APPROVAL_REGISTERED" => Ok(AutomationAdoptionAuditKind::ApprovalRegistered),
        "ADOPTION_POLICY_UPDATED" => Ok(AutomationAdoptionAuditKind::AdoptionPolicyUpdated),
        "SESSION_APPROVAL_BOUND" => Ok(AutomationAdoptionAuditKind::SessionApprovalBound),
        "START_REFUSED" => Ok(AutomationAdoptionAuditKind::StartRefused),
        "RESUME_REFUSED" => Ok(AutomationAdoptionAuditKind::ResumeRefused),
        "SET_WINDOW_REFUSED" => Ok(AutomationAdoptionAuditKind::SetWindowRefused),
        "BIND_REFUSED" => Ok(AutomationAdoptionAuditKind::BindRefused),
        "ORDER_EXPIRED_ENTRY_BLOCKED" => Ok(AutomationAdoptionAuditKind::OrderExpiredEntryBlocked),
        other => Err(LabError::DataCorrupt(format!(
            "invalid adoption audit event kind: {other}"
        ))),
    }
}
