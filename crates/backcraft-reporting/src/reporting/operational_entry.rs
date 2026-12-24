//! Join recorded entry evidence with the independent current admission controls.

pub mod protection;

/// Admission reasons that refuse a new entry only: a sell of the session's own coins and the
/// hard stop are still admitted (storage: capital checks skip a risk-reducing order; an
/// exit-only session refuses buys alone). Same list as the interface's live status.
const ENTRY_ONLY_REASONS: [&str; 6] = [
    "CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK",
    "STRATEGY_LOSS_LIMIT_REACHED",
    "CAPITAL_ALLOCATION_REQUIRED",
    "LIVE_ENTRY_EXIT_GUARANTEE_MISSING",
    "OPEN_ORDER_LIMIT_REACHED",
    "INTERVAL_ORDER_LIMIT_REACHED",
];

/// Buy refusals storage applies at admission but does not list in `admission_block_reasons`:
/// a LIVE session without the hard stop and every entry book guard is exit-only, and one with
/// no bound capital allocation never buys.
fn buy_refusals(session: &AutomationSessionView) -> Vec<&'static str> {
    if session.mode != AutomationSessionMode::Live {
        return Vec::new();
    }
    let risk = &session.risk;
    let unguarded = risk.hard_stop_loss_bps.is_none()
        || risk.max_orderbook_age_seconds.is_none()
        || risk.max_spread_bps.is_none()
        || risk.max_estimated_slippage_bps.is_none();
    let unallocated = session
        .account_risk
        .as_ref()
        .is_some_and(|account| account.capital_allocation.is_none());
    [
        (unguarded, "LIVE_ENTRY_EXIT_GUARANTEE_MISSING"),
        (unallocated, "CAPITAL_ALLOCATION_REQUIRED"),
    ]
    .into_iter()
    .filter_map(|(refused, code)| refused.then_some(code))
    .collect()
}

use backcraft_contracts::{
    AutomationAccountRiskProjection, AutomationFreshness, AutomationOperationalReview,
    AutomationReviewAction, AutomationReviewSnapshot, AutomationSessionMode, AutomationSessionView,
    EntryBlockCategory, LabError, PolicyConditionRole, PolicyConditionScope, PolicyConditionTrace,
    QuoteAmount, TradableReadinessBreakdown,
};

/// Join a session's recorded entry evidence with its current admission controls.
///
/// # Errors
/// [`LabError::AccountingInvariant`] when the holding risk overflows, and decision projection failures.
pub fn project(
    session: &AutomationSessionView,
    snapshot: Option<&AutomationReviewSnapshot>,
    review: Option<&AutomationOperationalReview>,
    live_send_enabled: bool,
) -> Result<Option<TradableReadinessBreakdown>, LabError> {
    let Some(account) = session.account_risk.as_ref() else {
        return Ok(None);
    };
    let decision =
        snapshot.and_then(|snapshot| {
            snapshot.decisions.iter().rev().find(|decision| {
                Some(decision.decision_time_utc) == session.last_finalized_candle_at
            })
        });
    let trace = decision
        .map(super::decision_explanation::automation_entry_condition_trace)
        .transpose()?
        .unwrap_or_default();
    let (market_condition, quota) = entry_evidence(&trace);
    let recorded_buy =
        decision.is_some_and(|decision| decision.action == AutomationReviewAction::Buy);
    let quota = quota.filter(|(used, limit)| !recorded_buy || used < limit);
    let blockers = &account.admission_block_reasons;
    let contains = |reason| blockers.iter().any(|candidate| candidate == reason);
    let budget = &account.risk;
    let mut result = TradableReadinessBreakdown::evaluate(
        session.state,
        account.feed.freshness == AutomationFreshness::Fresh,
        blockers
            .iter()
            .find(|code| code.starts_with("FINALIZED_FEED_NOT_FRESH"))
            .cloned(),
        !budget.emergency_latched && !contains("ORDER_ADMISSION_BLOCKED"),
        session.mode == AutomationSessionMode::Mock || live_send_enabled,
        market_condition,
        quota.map(|(used, _)| used),
        quota.map(|(_, limit)| limit),
        holding_risk(session, review)?,
        exhausted_budget(account),
        reconciliation_required(
            session,
            contains("UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED"),
        ),
    );
    result.recorded_decision_at_utc = decision.map(|decision| decision.decision_time_utc);
    // Any other recovery reason still holds orders; it is named by its own `RECOVERY:` code.
    result.order_capable &=
        account.capabilities.can_submit_orders && session.recovery_reason.is_none();
    if result.can_enter_new_position && !recorded_buy {
        result
            .entry_block_reasons
            .push(EntryBlockCategory::NoRecordedEntryRequest);
    }
    result.can_enter_new_position &= result.order_capable && recorded_buy;
    if quota.is_none()
        && trace
            .iter()
            .any(|item| item.role == PolicyConditionRole::EntryQuota)
    {
        if !result
            .entry_block_reasons
            .contains(&EntryBlockCategory::EntryEvidenceUnavailable)
        {
            result
                .entry_block_reasons
                .push(EntryBlockCategory::EntryEvidenceUnavailable);
        }
        result.can_enter_new_position = false;
    }
    append_admission_blocks(&mut result, account);
    for code in buy_refusals(session) {
        let category = EntryBlockCategory::AdmissionBlocked {
            reason: code.to_owned(),
        };
        if !result.entry_block_reasons.contains(&category) {
            result.entry_block_reasons.push(category);
        }
        result.can_enter_new_position = false;
    }
    Ok(Some(result))
}

/// Recovery reasons that are an order or account reconciliation.
const RECONCILIATION_RECOVERY_REASONS: [&str; 3] = [
    "ORDER_READBACK_REQUIRED",
    "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK",
    "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION",
];

/// An unresolved own order or a reconciliation recovery reason. Any other recovery reason (a
/// start refused under an inactive grant, a candle gap) is not a reconciliation.
fn reconciliation_required(session: &AutomationSessionView, unresolved_code: bool) -> bool {
    unresolved_code
        || session.unresolved_order_count > 0
        || session.recovery_reason.as_deref().is_some_and(|reason| {
            let head = reason.split(':').next().unwrap_or(reason);
            RECONCILIATION_RECOVERY_REASONS.contains(&head)
        })
}

fn exhausted_budget(account: &AutomationAccountRiskProjection) -> Option<String> {
    let budget = &account.risk;
    [
        (
            budget.daily_notional_used_krw,
            budget.daily_notional_limit_krw,
            "DAILY_NOTIONAL_LIMIT_REACHED",
        ),
        (
            budget.asset_exposure_krw,
            budget.asset_exposure_limit_krw,
            "ASSET_EXPOSURE_LIMIT_REACHED",
        ),
    ]
    .into_iter()
    .find_map(|(used, limit, reason)| used.filter(|used| *used >= limit).map(|_| reason))
    .or_else(|| {
        account
            .effective_loss
            .used_krw
            .zip(account.effective_loss.limit_krw)
            .filter(|(used, limit)| used >= limit)
            .map(|_| "LOSS_LIMIT_REACHED")
    })
    .map(str::to_owned)
}

fn append_admission_blocks(
    result: &mut TradableReadinessBreakdown,
    account: &AutomationAccountRiskProjection,
) {
    let budget = &account.risk;
    let blockers = &account.admission_block_reasons;
    for (blocked, reason) in [
        (
            budget.open_order_count >= budget.open_order_limit,
            "OPEN_ORDER_LIMIT_REACHED",
        ),
        (
            budget
                .orders_in_interval
                .is_some_and(|used| used >= budget.orders_per_interval_limit),
            "INTERVAL_ORDER_LIMIT_REACHED",
        ),
    ] {
        if blocked {
            result
                .entry_block_reasons
                .push(EntryBlockCategory::AdmissionBlocked {
                    reason: reason.to_owned(),
                });
            result.can_enter_new_position = false;
        }
    }
    for reason in blockers.iter().filter(|reason| {
        !matches!(
            reason.as_str(),
            "SESSION_NOT_RUNNING"
                | "ORDER_ADMISSION_BLOCKED"
                | "EMERGENCY_STOP_LATCHED"
                | "UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED"
        ) && !reason.starts_with("FINALIZED_FEED_NOT_FRESH")
    }) {
        result
            .entry_block_reasons
            .push(EntryBlockCategory::AdmissionBlocked {
                reason: reason.clone(),
            });
        result.can_enter_new_position = false;
    }
}

fn holding_risk(
    session: &AutomationSessionView,
    review: Option<&AutomationOperationalReview>,
) -> Result<Option<QuoteAmount>, LabError> {
    let Some((quantity, protection)) = review
        .and_then(|review| review.strategy_quantity)
        .zip(session.protection)
    else {
        return Ok(None);
    };
    let Some((reference, trigger)) = protection
        .strategy_reference_price
        .zip(protection.stop_loss_trigger_price)
        .filter(|_| protection.protection_active)
    else {
        return Ok(None);
    };
    let risk = reference
        .get()
        .checked_sub(trigger.get())
        .and_then(|distance| distance.checked_mul(quantity.get()))
        .ok_or_else(|| LabError::AccountingInvariant("operational holding risk overflow".into()))?;
    QuoteAmount::new(risk).map(Some)
}

fn entry_evidence(trace: &[PolicyConditionTrace]) -> (Option<bool>, Option<(u32, u32)>) {
    let quota_paths = trace
        .iter()
        .filter(|item| item.role == PolicyConditionRole::EntryQuota);
    let mut quotas = quota_paths
        .clone()
        .map(PolicyConditionTrace::captured_entry_quota);
    let quota = quotas
        .next()
        .flatten()
        .filter(|first| quotas.all(|other| Some(*first) == other));
    let mut market_conditions = trace
        .iter()
        .filter(|item| {
            item.role == PolicyConditionRole::Entry
                && matches!(&item.scope, PolicyConditionScope::RuleCondition { rule_id }
                    if item.ast_path.strip_prefix("rule:").and_then(|path| path.strip_prefix(rule_id))
                        == Some(":when"))
                && !(item.outcome.is_false() && quota_paths.clone().any(|quota| {
                    quota
                        .ast_path
                        .strip_prefix(&item.ast_path)
                        .is_some_and(|suffix| suffix.starts_with(':') && !quota.outcome.is_true())
                }))
        })
        .map(|item| &item.outcome);
    let first = market_conditions.next();
    let market_condition = match first {
        Some(outcome) if outcome.is_true() => Some(true),
        _ if market_conditions
            .clone()
            .any(backcraft_contracts::PolicyConditionOutcome::is_true) =>
        {
            Some(true)
        }
        Some(outcome)
            if outcome.is_false()
                && market_conditions.all(backcraft_contracts::PolicyConditionOutcome::is_false) =>
        {
            Some(false)
        }
        _ => None,
    };
    (market_condition, quota)
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{
        CompareOp, FinitePolicyNumber, PolicyConditionEvidence, PolicyConditionOutcome,
        PolicyConditionReason,
    };

    #[test]
    fn entry_quota_failure_does_not_become_unmet_market_condition() {
        let mut entry = PolicyConditionTrace {
            scope: PolicyConditionScope::RuleCondition {
                rule_id: "entry".into(),
            },
            ast_path: "rule:entry:when".into(),
            role: PolicyConditionRole::Entry,
            outcome: PolicyConditionOutcome::False,
            engine_result: Some(false),
            evidence: None,
        };
        let quota = PolicyConditionTrace {
            ast_path: "rule:entry:when:and:0".into(),
            role: PolicyConditionRole::EntryQuota,
            evidence: Some(PolicyConditionEvidence::Comparison {
                left: FinitePolicyNumber::new(12.0).expect("used"),
                comparison: CompareOp::Lt,
                right: FinitePolicyNumber::new(12.0).expect("limit"),
            }),
            ..entry.clone()
        };
        assert_eq!(
            entry_evidence(&[entry.clone(), quota.clone()]),
            (None, Some((12, 12)))
        );
        let allowed_quota = PolicyConditionTrace {
            outcome: PolicyConditionOutcome::True,
            engine_result: Some(true),
            evidence: Some(PolicyConditionEvidence::Comparison {
                left: FinitePolicyNumber::new(11.0).expect("used"),
                comparison: CompareOp::Lt,
                right: FinitePolicyNumber::new(12.0).expect("limit"),
            }),
            ..quota.clone()
        };
        let allowed_root = PolicyConditionTrace {
            outcome: PolicyConditionOutcome::True,
            engine_result: Some(true),
            ..entry.clone()
        };
        assert_eq!(
            entry_evidence(&[allowed_root, allowed_quota.clone()]),
            (Some(true), Some((11, 12)))
        );
        assert_eq!(
            entry_evidence(&[entry.clone(), allowed_quota]),
            (Some(false), Some((11, 12)))
        );
        let mut market_leaf = entry.clone();
        market_leaf.ast_path = "rule:entry:when:and:1".into();
        assert_eq!(
            entry_evidence(&[market_leaf.clone(), quota.clone()]),
            (None, Some((12, 12)))
        );
        let mut missing_quota = quota.clone();
        missing_quota.ast_path.push_str(":and:1");
        missing_quota.evidence = None;
        missing_quota.outcome =
            PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable);
        assert_eq!(entry_evidence(&[quota, missing_quota]), (None, None));
        market_leaf.outcome = PolicyConditionOutcome::True;
        assert_eq!(
            entry_evidence(&[entry.clone(), market_leaf.clone()]),
            (Some(false), None)
        );
        entry.outcome =
            PolicyConditionOutcome::Unknown(PolicyConditionReason::CrossHistoryUnavailable);
        assert_eq!(entry_evidence(&[entry, market_leaf]), (None, None));
    }

    /// A LIVE session in `state` with `recovery_reason`, fresh, its admission codes as storage
    /// writes them.
    fn recovering(state: &str, reason: &str) -> AutomationSessionView {
        let now = "2026-12-12T10:00:00Z";
        serde_json::from_value(serde_json::json!({
            "session_id":"session-entry", "account_identity":"fixture", "mode":"LIVE",
            "state":state, "sequence":1, "market":"KRW-BTC", "decision_interval":"m1",
            "created_at_utc":now, "updated_at_utc":now, "recovery_reason":reason,
            "policy_ref":{"policy_id":"policy-entry", "revision_id":"rev-entry",
                "definition_digest":backcraft_contracts::ContentHash::of_bytes(b"fixture")},
            "risk":{
                "max_order_notional_krw":"20000", "max_daily_notional_krw":"50000",
                "max_asset_exposure_krw":"50000", "max_daily_loss_krw":"1000",
                "max_open_orders":1, "max_orders_per_interval":2,
                "max_balance_age_seconds":60, "max_feed_age_seconds":120
            },
            "last_finalized_candle_at":now, "unresolved_order_count":0, "fill_count":0,
            "account_risk":{
                "balance":{"source":"UPBIT_LIVE_READ", "observed_at_utc":now,
                    "received_at_utc":now, "freshness":"FRESH", "quote_currency":"KRW",
                    "base_currency":"BTC"},
                "risk":{"daily_notional_limit_krw":"50000", "daily_loss_limit_krw":"1000",
                    "asset_exposure_krw":"0", "asset_exposure_limit_krw":"50000",
                    "open_order_count":0, "open_order_limit":1, "orders_in_interval":0,
                    "orders_per_interval_limit":2, "emergency_latched":false,
                    "live_grant_active":false},
                "effective_loss":{"basis":"UTC_DAY_BASELINE", "admission_blocked":false},
                "feed":{"source":"UPBIT_PUBLIC_FEED", "observation_close_at_utc":now,
                    "received_at_utc":now, "freshness":"FRESH"},
                "capabilities":{"can_pause":false, "can_resume":false, "can_stop":true,
                    "can_cancel_order":false, "can_submit_orders":false,
                    "live_effects_enabled":true, "explicit_approval_required":true},
                "admission_block_reasons":["SESSION_NOT_RUNNING", format!("RECOVERY:{reason}")]
            }
        }))
        .expect("session fixture")
    }

    #[test]
    fn only_a_reconciliation_reason_reads_as_a_reconciliation() {
        let reasons = |state, reason| {
            project(&recovering(state, reason), None, None, true)
                .expect("projection")
                .expect("readiness")
                .entry_block_reasons
        };
        // A start refused under an inactive grant is named as itself, never as a reconciliation.
        let refused = reasons("BLOCKED_APPROVAL", "LIVE_GRANT_INACTIVE");
        assert!(
            !refused.contains(&EntryBlockCategory::ReconciliationRequired),
            "{refused:?}"
        );
        assert!(refused.contains(&EntryBlockCategory::AdmissionBlocked {
            reason: "RECOVERY:LIVE_GRANT_INACTIVE".into()
        }));
        for reason in [
            "ORDER_READBACK_REQUIRED",
            "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK",
            "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION",
        ] {
            assert!(
                reasons("NEEDS_RECONCILIATION", reason)
                    .contains(&EntryBlockCategory::ReconciliationRequired),
                "{reason}"
            );
        }
    }

    #[test]
    fn a_live_session_that_storage_refuses_to_buy_for_reads_entry_blocked() {
        let allocation = || {
            serde_json::from_value(serde_json::json!({
                "allocation": {
                    "allocation_id": "alloc-1", "account_identity": "fixture", "mode": "LIVE",
                    "policy_ref": {"policy_id": "policy-entry", "revision_id": "rev-entry",
                        "definition_digest": backcraft_contracts::ContentHash::of_bytes(b"fixture")},
                    "approval_id": "appr-1",
                    "approval_digest": backcraft_contracts::ContentHash::of_bytes(b"approval"),
                    "allocated_amount_krw": "500000", "strategy_held_funds_krw": "0",
                    "risk_limits": {"max_order_notional_krw": "20000",
                        "max_asset_exposure_krw": "50000", "max_loss_krw": "1000"},
                    "valid_from_utc": "2026-12-01T00:00:00Z",
                    "valid_until_utc": "2026-12-31T00:00:00Z", "version": 1, "state": "ACTIVE",
                    "created_at_utc": "2026-12-01T00:00:00Z",
                    "updated_at_utc": "2026-12-01T00:00:00Z", "last_request_id": "req-alloc-1"
                },
                "effective_limits": {"max_order_notional_krw": "20000",
                    "max_daily_notional_krw": "50000", "max_asset_exposure_krw": "50000",
                    "max_strategy_loss_krw": "1000", "max_account_daily_loss_krw": "1000"},
                "currently_valid_for_new_risk": true, "total_active_allocated_krw": "500000",
                "strategy_base_qty": "0", "strategy_loss_limit_reached": false,
                "segregation": {
                    "external_flows": {"acknowledged_net_krw": "0",
                        "acknowledged_deposits_krw": "0", "acknowledged_withdrawals_krw": "0",
                        "acknowledgement_count": 0, "has_unexplained_divergence": false},
                    "unresolved_orders": {"account_unresolved_count": 0,
                        "account_unresolved_reserved_quote_krw": "0", "blocking_new_risk": false},
                    "held_funds": {"account_held_funds_krw": "0", "strategy_held_funds_krw": "0",
                        "other_strategies_held_funds_krw": "0", "total_held_funds_krw": "0"},
                    "strategy_cash": {"allocated_amount_krw": "500000",
                        "settled_buy_funds_krw": "0", "settled_sell_funds_krw": "0",
                        "settled_paid_fees_krw": "0", "settled_net_quote_cashflow_krw": "0",
                        "active_reserved_quote_krw": "0", "strategy_unreserved_krw": "500000",
                        "effective_available_for_buy_krw": "500000"}
                }
            }))
            .expect("allocation fixture")
        };
        // A RUNNING LIVE session as storage reports it, with nothing in its admission codes.
        let running = |guarded: bool, allocated: bool| {
            let mut value = recovering("RUNNING", "unused");
            value.recovery_reason = None;
            if guarded {
                value.risk.hard_stop_loss_bps = Some(500);
                value.risk.max_orderbook_age_seconds = Some(5);
                value.risk.max_spread_bps = Some(30);
                value.risk.max_estimated_slippage_bps = Some(30);
            }
            let account = value.account_risk.as_mut().expect("account");
            account.admission_block_reasons.clear();
            account.risk.live_grant_active = true;
            account.capabilities.can_submit_orders = true;
            account.capital_allocation = allocated.then(|| Box::new(allocation()));
            value
        };
        let refusals = |value: &AutomationSessionView| {
            let result = project(value, None, None, true)
                .expect("projection")
                .expect("readiness");
            let codes = result
                .entry_block_reasons
                .iter()
                .filter_map(|category| match category {
                    EntryBlockCategory::AdmissionBlocked { reason } => Some(reason.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            (result.can_enter_new_position, codes)
        };
        let (_, codes) = refusals(&running(true, true));
        assert!(codes.is_empty(), "{codes:?}");
        let (can_enter, codes) = refusals(&running(true, false));
        assert!(!can_enter);
        assert_eq!(codes, ["CAPITAL_ALLOCATION_REQUIRED"]);
        let (can_enter, codes) = refusals(&running(false, true));
        assert!(!can_enter);
        assert_eq!(codes, ["LIVE_ENTRY_EXIT_GUARANTEE_MISSING"]);
    }
}
