//! Compact per-model comparison rows derived from the canonical review projection.

use crate::reporting::build_review;
use crate::reporting::metrics::{CostMetrics, EquityMetrics};
use backcraft_contracts::{
    CapitalMode, ContentHash, LabError, ModelId, ModelStatus, PolicyRevisionRef, RunBundle,
    RunModelComparison, SignalRecord, UtcRange,
};
use schemars::JsonSchema;
use serde::Serialize;

/// Build bounded comparison rows without reinterpreting ledger accounting.
///
/// The causal digest is computed by the v3 execution boundary from the exact causal input slice;
/// this projection commits it beside the canonical semantic digest.
/// # Errors
/// Propagates canonical review/accounting failures or model/review shape mismatches.
pub fn build_comparisons(
    bundle: &RunBundle,
    causal_input_digest: &ContentHash,
) -> Result<Vec<RunModelComparison>, LabError> {
    let review = build_review(bundle)?;
    if review.models.len() != bundle.models.len() {
        return Err(LabError::AccountingInvariant(
            "review model count differs from run ledger".into(),
        ));
    }
    bundle
        .models
        .iter()
        .zip(review.models)
        .map(|(model, reviewed)| {
            if model.model_id != reviewed.model_id || model.market != reviewed.market {
                return Err(LabError::AccountingInvariant(
                    "review model order or identity differs from run ledger".into(),
                ));
            }
            let completed = reviewed.status == backcraft_contracts::ModelStatus::Completed;
            Ok(RunModelComparison {
                run_id: bundle.manifest.run_id.clone(),
                model_id: model.model_id.clone(),
                market: model.market.clone(),
                policy_ref: model.strategy.policy_ref().cloned(),
                status: reviewed.status,
                initial_equity: reviewed.equity.initial_equity,
                final_equity: reviewed.equity.final_equity,
                net_pnl: completed.then_some(reviewed.costs.net_pnl),
                net_return: reviewed.equity.total_return,
                max_drawdown: reviewed.equity.max_drawdown,
                turnover: reviewed.equity.turnover,
                cumulative_fees: completed.then_some(reviewed.costs.cumulative_fees),
                closed_episodes: completed.then_some(reviewed.episodes.closed_count),
                semantic_digest: bundle.semantic_digest.clone(),
                causal_input_digest: causal_input_digest.clone(),
            })
        })
        .collect()
}

/// Read-only comparison of two isolated simulations from one frozen run.
#[derive(Debug, Serialize, JsonSchema)]
pub struct ShadowComparison {
    pub input_digest: ContentHash,
    pub evaluation_range: UtcRange,
    pub baseline: ShadowModel,
    pub shadow: ShadowModel,
    pub paired_decisions: usize,
    pub target_disagreements: usize,
    pub intended_side_disagreements: usize,
    pub order_outcome_disagreements: usize,
    pub real_orders_emitted: u64,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ShadowModel {
    pub model_id: ModelId,
    pub policy_ref: Option<PolicyRevisionRef>,
    pub equity: EquityMetrics,
    pub costs: CostMetrics,
}

/// Compare candidate and baseline ledgers from the same immutable historical
/// run. Candidates must have independent capital and the same decision cutoffs.
///
/// # Errors
/// Rejects incomplete, incompatible or non-simulated model pairs.
pub fn compare_shadow_models(
    bundle: &RunBundle,
    baseline_id: &ModelId,
    shadow_id: &ModelId,
) -> Result<ShadowComparison, LabError> {
    if baseline_id == shadow_id
        || bundle.plan.spec.capital_mode == Some(CapitalMode::SharedPortfolio)
        || bundle.manifest.fill_observed
        || bundle.manifest.execution_origin != "SIMULATED_ONLY"
    {
        return Err(LabError::InvalidConfig(
            "shadow comparison requires distinct independent simulations from one run".into(),
        ));
    }
    let find = |id: &ModelId| {
        bundle
            .models
            .iter()
            .find(|model| &model.model_id == id && model.status == ModelStatus::Completed)
            .ok_or_else(|| LabError::InvalidConfig(format!("completed model {id} is unavailable")))
    };
    let baseline = find(baseline_id)?;
    let shadow = find(shadow_id)?;
    if baseline.market != shadow.market {
        return Err(LabError::InvalidConfig(
            "shadow and baseline must share a market".into(),
        ));
    }
    let mut paired_decisions = 0;
    let mut target_disagreements = 0;
    let mut intended_side_disagreements = 0;
    let mut order_outcome_disagreements = 0;
    let decisions = |signal: &&SignalRecord| bundle.plan.spec.range.contains(signal.signal_time);
    let mut baseline_signals = baseline.signals.iter().filter(decisions);
    let mut shadow_signals = shadow.signals.iter().filter(decisions);
    loop {
        match (baseline_signals.next(), shadow_signals.next()) {
            (None, None) => break,
            (Some(left), Some(right))
                if left.signal_time == right.signal_time
                    && left.decision_available_at == right.decision_available_at
                    && left.source_bar_ids == right.source_bar_ids =>
            {
                paired_decisions += 1;
                target_disagreements +=
                    usize::from(left.constrained_target_weight != right.constrained_target_weight);
                intended_side_disagreements +=
                    usize::from(left.intended_side != right.intended_side);
                order_outcome_disagreements += usize::from(left.outcome != right.outcome);
            }
            _ => {
                return Err(LabError::InputHashMismatch(
                    "shadow and baseline decisions differ in cutoff or market source".into(),
                ));
            }
        }
    }
    if paired_decisions == 0 {
        return Err(LabError::DataGap(
            "no paired decision cutoffs are available".into(),
        ));
    }
    let review = build_review(bundle)?;
    let project = |model: &backcraft_contracts::ModelLedger| {
        let row = review
            .models
            .iter()
            .find(|row| row.model_id == model.model_id)
            .ok_or_else(|| LabError::Internal("shadow comparison review row is missing".into()))?;
        Ok::<_, LabError>(ShadowModel {
            model_id: model.model_id.clone(),
            policy_ref: model.strategy.policy_ref().cloned(),
            equity: row.equity.clone(),
            costs: row.costs.clone(),
        })
    };
    Ok(ShadowComparison {
        input_digest: bundle.plan.input_digest.clone(),
        evaluation_range: bundle.plan.spec.range,
        baseline: project(baseline)?,
        shadow: project(shadow)?,
        paired_decisions,
        target_disagreements,
        intended_side_disagreements,
        order_outcome_disagreements,
        real_orders_emitted: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_reuses_canonical_exact_financials_and_lineage() {
        let bundle = crate::reporting::test_support::policy_fixture();
        let causal = ContentHash::of_bytes(b"causal-slice");
        let rows = build_comparisons(&bundle, &causal).expect("comparison projection");
        assert_eq!(rows.len(), bundle.models.len());
        assert_eq!(rows[0].semantic_digest, bundle.semantic_digest);
        assert_eq!(rows[0].causal_input_digest, causal);
        assert_eq!(
            rows[0].policy_ref,
            bundle.plan.spec.policy_selections.first().cloned()
        );
        assert!(rows[0].initial_equity.is_some());
        assert!(rows[0].final_equity.is_some());
        assert!(rows[0].net_pnl.is_some());
        assert!(rows[0].net_return.value.is_some());
    }

    #[test]
    fn unavailable_model_financials_remain_absent_instead_of_zero() {
        let mut bundle = crate::reporting::test_support::policy_fixture();
        let model = &mut bundle.models[0];
        model.status = backcraft_contracts::ModelStatus::BlockedEvidence;
        model.status_reason = Some("evidence unavailable".into());
        model.signals.clear();
        model.orders.clear();
        model.order_events.clear();
        model.fills.clear();
        model.episodes.clear();
        model.account_marks.clear();
        let rows = build_comparisons(&bundle, &ContentHash::of_bytes(b"blocked-causal"))
            .expect("blocked comparison");
        assert!(rows[0].initial_equity.is_none());
        assert!(rows[0].final_equity.is_none());
        assert!(rows[0].net_pnl.is_none());
        assert!(rows[0].cumulative_fees.is_none());
        assert!(rows[0].closed_episodes.is_none());
        assert!(rows[0].net_return.value.is_none());
        assert!(rows[0].net_return.null_reason.is_some());
    }
}
