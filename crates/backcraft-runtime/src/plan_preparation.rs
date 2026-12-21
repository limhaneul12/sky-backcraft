//! Plan preparation against stored inputs: load and verify the frozen datasets,
//! evidence and policy revisions through the database owner, resolve the plan
//! with the pure planner and save it.

use crate::contracts::{
    ContentHash, DatasetSnapshot, EvidenceSnapshot, ExperimentSpec, LabError, PlanRequest,
    ResolvedPlan, dataset_digests, dataset_id,
};
use backcraft_research::planning::resolve_with_policies;
use backcraft_storage::storage::owner::DatabaseHandle;

/// Read and verify frozen input objects before exposing an executable plan.
///
/// The returned plan is the response copy: its `warnings` also carry the
/// response-only latency rounding note, which the stored plan never holds.
/// # Errors
/// Rejects missing/corrupt snapshots or invalid configuration without altering inputs.
pub async fn prepare(
    database: &DatabaseHandle,
    request: PlanRequest,
) -> Result<ResolvedPlan, LabError> {
    request.spec.validate_admission()?;
    let mut plan = prepare_with_causal_digest(database, request).await?.0;
    plan.warnings
        .extend(backcraft_research::planning::latency_rounding_warning(
            &plan.spec,
        ));
    Ok(plan)
}

/// Freeze the plan and its actual causal-use witness from one verified input load.
/// # Errors
/// Preserves ordinary planning errors and rejects invalid causal input contracts.
pub(crate) async fn prepare_with_causal_digest(
    database: &DatabaseHandle,
    request: PlanRequest,
) -> Result<(ResolvedPlan, ContentHash), LabError> {
    request.spec.validate()?;
    let (datasets, evidence) = load_inputs(database, &request.spec).await?;
    let references = request.spec.policy_selections.clone();
    let policies = database
        .call("load_policy_selections", move |store| {
            references
                .iter()
                .map(|reference| {
                    store
                        .load_policy_revision(reference)?
                        .map(|revision| revision.snapshot)
                        .ok_or_else(|| LabError::InvalidConfig("unknown policy revision".into()))
                })
                .collect::<Result<Vec<_>, LabError>>()
        })
        .await?;
    let plan = resolve_with_policies(&request.spec, &datasets, evidence.as_ref(), &policies)?;
    let causal_digest =
        backcraft_research::research::causal_input_digest(&plan, &datasets, evidence.as_ref())?;
    let saved = plan.clone();
    database
        .call("save_plan", move |store| store.save_plan(&request, &saved))
        .await?;
    Ok((plan, causal_digest))
}

/// Load immutable datasets and evidence, verifying bytes and economic identities.
/// # Errors
/// Returns invalid-input, corrupt-data or persistence errors.
pub async fn load_inputs(
    database: &DatabaseHandle,
    spec: &ExperimentSpec,
) -> Result<(Vec<DatasetSnapshot>, Option<EvidenceSnapshot>), LabError> {
    let ids = spec.dataset_ids.clone();
    let evidence_id = spec.evidence_snapshot_id.clone();
    database
        .call("load_frozen_inputs", move |store| {
            let mut datasets = Vec::with_capacity(ids.len());
            for id in ids {
                let dataset = store
                    .load_dataset(&id)?
                    .ok_or_else(|| LabError::InvalidConfig(format!("unknown dataset {id}")))?;
                let digests = dataset_digests(&dataset)?;
                if dataset.manifest.semantic_digest != digests.semantic
                    || dataset.manifest.provenance_digest != digests.provenance
                    || dataset.manifest.id != dataset_id(&digests)
                {
                    return Err(LabError::InputHashMismatch(format!(
                        "dataset {id} identity mismatch"
                    )));
                }
                for raw in &dataset.manifest.raw_objects {
                    let _verified = store.raw_objects().read_verified(raw)?;
                }
                datasets.push(dataset);
            }
            let evidence = evidence_id
                .map(|id| {
                    store.load_evidence_snapshot(&id)?.ok_or_else(|| {
                        LabError::InvalidConfig(format!("unknown evidence snapshot {id}"))
                    })
                })
                .transpose()?;
            Ok((datasets, evidence))
        })
        .await
}

#[cfg(test)]
#[path = "plan_preparation/replan_latency_tests.rs"]
mod replan_latency_tests;
