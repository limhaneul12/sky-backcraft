//! Join recorded entry evidence with the independent current admission controls.

pub mod protection;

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
        contains("UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED") || session.recovery_reason.is_some(),
    );
    result.recorded_decision_at_utc = decision.map(|decision| decision.decision_time_utc);
    result.order_capable &= account.capabilities.can_submit_orders;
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
    Ok(Some(result))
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
}
