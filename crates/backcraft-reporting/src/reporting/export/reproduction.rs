//! Shareable facts from a verified offline replay package.

use super::{ReplayQualification, read_export_package};
use crate::reporting::BuildIdentity;
use backcraft_contracts::{
    ActiveLimits, AssetQuantity, ContentHash, ENGINE_VERSION, FillTiming, INDICATOR_VERSION,
    LabError, ModelStatus, OrderStatus, PolicyConditionEvidence, PolicyConditionOutcome,
    PolicyConditionRole, PolicyConditionTrace, PriceKrw, QualityKind, QualitySeverity, QuoteAmount,
    ROUNDING_VERSION, ReasonCode, RequestSize, RunManifest, Side, SignalOutcome, UtcRange,
    UtcTimestamp, Weight, active_limits,
};
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Serialize)]
pub struct ReproductionPackage {
    evidence: ReproductionEvidence,
    evidence_sha256: ContentHash,
}

#[derive(Debug, Serialize)]
struct ReproductionEvidence {
    schema: &'static str,
    source_run_digest: ContentHash,
    packaged_ledger_digest: ContentHash,
    input_digest: ContentHash,
    configuration_digest: ContentHash,
    source_build_digest: ContentHash,
    lockfile_digest: ContentHash,
    build_metadata_digest: ContentHash,
    build: BuildEvidence,
    replay_qualification: ReplayQualification,
    replay_manifest_identity_sha256: ContentHash,
    original_artifact_sha256: Vec<ContentHash>,
    replay_inputs: Vec<ReplayInput>,
    dataset_semantic_sha256: Vec<ContentHash>,
    policy_revisions: Vec<ReproductionPolicy>,
    evaluation_range: UtcRange,
    verification_limits: ActiveLimits,
    frozen_plan_size: RequestSize,
    missing_data: Vec<DataIssue>,
    models: Vec<ModelEvidence>,
    free_form_metadata: &'static str,
}

#[derive(Debug, Serialize)]
struct BuildEvidence {
    code_revision: Option<&'static str>,
    engine_version: Option<&'static str>,
    indicator_version: Option<&'static str>,
    rounding_version: Option<&'static str>,
    toolchain: Option<&'static str>,
}

#[derive(Debug, Serialize)]
struct ReplayInput {
    file: String,
    sha256: ContentHash,
}

#[derive(Debug, Serialize)]
struct ReproductionPolicy {
    revision_identity_sha256: ContentHash,
    definition_sha256: ContentHash,
}

#[derive(Debug, Serialize)]
struct DataIssue {
    kind: QualityKind,
    severity: QualitySeverity,
    start: UtcTimestamp,
    end: UtcTimestamp,
    count: u64,
}

#[derive(Debug, Serialize)]
struct ModelEvidence {
    identity_sha256: ContentHash,
    policy_revision_identity_sha256: Option<ContentHash>,
    policy_definition_sha256: Option<ContentHash>,
    status: ModelStatus,
    decisions: Vec<DecisionEvidence>,
    order_events: Vec<OrderEvidence>,
    fills: Vec<FillEvidence>,
}

#[derive(Debug, Serialize)]
struct DecisionEvidence {
    sequence: u64,
    decision_sha256: ContentHash,
    cutoff: UtcTimestamp,
    available_at: UtcTimestamp,
    source_bars_sha256: ContentHash,
    target: Weight,
    reasons: Vec<ReasonCode>,
    outcome: SignalOutcome,
    conditions: Option<Vec<ConditionEvidence>>,
}

#[derive(Debug, Serialize)]
struct ConditionEvidence {
    predicate_identity_sha256: ContentHash,
    role: PolicyConditionRole,
    outcome: PolicyConditionOutcome,
    engine_result: Option<bool>,
    operands: Option<PolicyConditionEvidence>,
}

#[derive(Debug, Serialize)]
struct OrderEvidence {
    sequence: u64,
    order_sha256: ContentHash,
    decision_sha256: ContentHash,
    at: UtcTimestamp,
    status: OrderStatus,
    reason: ReasonCode,
    side: Side,
    qty: AssetQuantity,
    reserved: QuoteAmount,
}

#[derive(Debug, Serialize)]
struct FillEvidence {
    sequence: u64,
    order_sha256: ContentHash,
    timing: FillTiming,
    price: PriceKrw,
    qty: AssetQuantity,
    fee: QuoteAmount,
    notional: QuoteAmount,
}

/// Read and independently verify an existing replay export, then project only
/// typed evidence and hashes. The original inputs remain the replay authority.
/// `build` is the running binary's identity; a revision or toolchain is
/// published only when the package names exactly that value.
///
/// # Errors
/// Propagates export verification, ledger and serialization failures.
pub fn reproduction_package(
    directory: &Path,
    build: &BuildIdentity,
) -> Result<ReproductionPackage, LabError> {
    let package = read_export_package(directory)?;
    let bundle = package.bundle;
    let manifest = package.manifest;
    let replay_manifest_identity_sha256 = ContentHash::of_value(&manifest)?;
    let frozen_plan_size = backcraft_contracts::plan_size(&bundle.plan)?;
    let models = bundle
        .models
        .iter()
        .map(model_evidence)
        .collect::<Result<_, _>>()?;
    let policy_revisions = manifest
        .policy_revisions
        .iter()
        .map(|policy| {
            Ok::<_, LabError>(ReproductionPolicy {
                revision_identity_sha256: ContentHash::of_value(&policy.revision_id)?,
                definition_sha256: policy.definition_digest.clone(),
            })
        })
        .collect::<Result<_, _>>()?;
    let evidence = ReproductionEvidence {
        schema: "spot-lab-reproduction-evidence-v2",
        source_run_digest: manifest.source_run_semantic_digest,
        packaged_ledger_digest: manifest.semantic_digest,
        input_digest: manifest.input_digest,
        configuration_digest: bundle.plan.config_digest,
        source_build_digest: bundle.manifest.source_digest.clone(),
        lockfile_digest: bundle.manifest.lockfile_digest.clone(),
        build_metadata_digest: ContentHash::of_value(&(
            &bundle.manifest.code_revision,
            &bundle.manifest.toolchain,
            &bundle.manifest.engine_version,
            &bundle.manifest.indicator_version,
            &bundle.manifest.rounding_version,
        ))?,
        build: build_evidence(&bundle.manifest, build),
        replay_qualification: manifest.replay_qualification,
        replay_manifest_identity_sha256,
        original_artifact_sha256: manifest
            .artifacts
            .iter()
            .map(|file| file.sha256.clone())
            .collect(),
        replay_inputs: manifest
            .artifacts
            .into_iter()
            .map(|file| ReplayInput {
                file: file.relative_path,
                sha256: file.sha256,
            })
            .collect(),
        dataset_semantic_sha256: bundle
            .datasets
            .iter()
            .map(|data| data.manifest.semantic_digest.clone())
            .collect(),
        policy_revisions,
        evaluation_range: bundle.plan.spec.range,
        verification_limits: active_limits(),
        frozen_plan_size,
        missing_data: bundle
            .datasets
            .iter()
            .flat_map(|data| &data.manifest.quality_issues)
            .filter(|issue| issue.severity == QualitySeverity::Error)
            .map(|issue| DataIssue {
                kind: issue.kind,
                severity: issue.severity,
                start: issue.start,
                end: issue.end,
                count: issue.count,
            })
            .collect(),
        models,
        free_form_metadata: "[REDACTED]",
    };
    Ok(ReproductionPackage {
        evidence_sha256: ContentHash::of_value(&evidence)?,
        evidence,
    })
}

fn build_evidence(manifest: &RunManifest, build: &BuildIdentity) -> BuildEvidence {
    // Only publish versions whose exact value is known to the running binary.
    // Hashes still bind older or arbitrary source metadata.
    BuildEvidence {
        code_revision: (manifest.code_revision.as_deref() == Some(build.git_revision))
            .then_some(build.git_revision),
        engine_version: (manifest.engine_version == ENGINE_VERSION).then_some(ENGINE_VERSION),
        indicator_version: (manifest.indicator_version == INDICATOR_VERSION)
            .then_some(INDICATOR_VERSION),
        rounding_version: (manifest.rounding_version == ROUNDING_VERSION)
            .then_some(ROUNDING_VERSION),
        toolchain: (manifest.toolchain == build.toolchain).then_some(build.toolchain),
    }
}

fn condition_evidence(trace: &PolicyConditionTrace) -> Result<ConditionEvidence, LabError> {
    Ok(ConditionEvidence {
        predicate_identity_sha256: ContentHash::of_value(&(&trace.scope, &trace.ast_path))?,
        role: trace.role,
        outcome: trace.outcome.clone(),
        engine_result: trace.engine_result,
        operands: trace.evidence.clone(),
    })
}

fn model_evidence(model: &backcraft_contracts::ModelLedger) -> Result<ModelEvidence, LabError> {
    let decisions = model
        .signals
        .iter()
        .map(|signal| {
            let conditions = signal.decision_trace.as_ref().or_else(|| {
                signal
                    .policy_trace
                    .as_ref()
                    .and_then(|trace| trace.condition_trace.as_ref())
            });
            Ok::<_, LabError>(DecisionEvidence {
                sequence: signal.context.event_seq,
                decision_sha256: ContentHash::of_value(&signal.signal_id)?,
                cutoff: signal.signal_time,
                available_at: signal.decision_available_at,
                source_bars_sha256: ContentHash::of_value(&signal.source_bar_ids)?,
                target: signal.constrained_target_weight,
                reasons: signal.reasons.clone(),
                outcome: signal.outcome,
                conditions: conditions
                    .map(|trace| trace.iter().map(condition_evidence).collect())
                    .transpose()?,
            })
        })
        .collect::<Result<_, _>>()?;
    let order_events = model
        .order_events
        .iter()
        .map(|order| {
            Ok::<_, LabError>(OrderEvidence {
                sequence: order.context.event_seq,
                order_sha256: ContentHash::of_value(&order.order_id)?,
                decision_sha256: ContentHash::of_value(&order.parent_signal_id)?,
                at: order.context.accounting_event_time,
                status: order.status,
                reason: order.reason,
                side: order.side,
                qty: order.requested_qty,
                reserved: order.reserved_cash,
            })
        })
        .collect::<Result<_, _>>()?;
    let fills = model
        .fills
        .iter()
        .map(|fill| {
            Ok::<_, LabError>(FillEvidence {
                sequence: fill.context.event_seq,
                order_sha256: ContentHash::of_value(&fill.order_id)?,
                timing: fill.timing.clone(),
                price: fill.price,
                qty: fill.qty,
                fee: fill.fee,
                notional: fill.notional,
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(ModelEvidence {
        identity_sha256: ContentHash::of_value(&model.model_id)?,
        policy_revision_identity_sha256: model
            .strategy
            .policy_ref()
            .map(|policy| ContentHash::of_value(&policy.revision_id))
            .transpose()?,
        policy_definition_sha256: model
            .strategy
            .policy_ref()
            .map(|policy| policy.definition_digest.clone()),
        status: model.status,
        decisions,
        order_events,
        fills,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use backcraft_contracts::{CompareOp, FinitePolicyNumber, PolicyConditionScope};

    #[test]
    fn reproduction_predicate_keeps_evaluated_operands_without_free_form_path() {
        let private = "test-private-policy-node";
        let mut trace = PolicyConditionTrace {
            scope: PolicyConditionScope::RuleCondition {
                rule_id: private.to_owned(),
            },
            ast_path: format!("rule:{private}:when"),
            role: PolicyConditionRole::EntryQuota,
            outcome: PolicyConditionOutcome::False,
            engine_result: Some(false),
            evidence: Some(PolicyConditionEvidence::Comparison {
                left: FinitePolicyNumber::new(12.0).expect("used"),
                comparison: CompareOp::Lt,
                right: FinitePolicyNumber::new(12.0).expect("limit"),
            }),
        };
        let evidence = condition_evidence(&trace).expect("predicate evidence");
        let wire = serde_json::to_value(&evidence).expect("wire");
        assert!(!wire.to_string().contains(private));
        assert_eq!(wire["role"], "ENTRY_QUOTA");
        assert_eq!(wire["engine_result"], false);
        assert_eq!(wire["operands"]["right"], 12.0);
        trace.ast_path.push_str(":and:0");
        assert_ne!(
            evidence.predicate_identity_sha256,
            condition_evidence(&trace)
                .expect("distinct predicate")
                .predicate_identity_sha256,
        );
    }
}
