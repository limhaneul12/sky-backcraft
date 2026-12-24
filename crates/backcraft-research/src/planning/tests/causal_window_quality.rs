//! Only quality errors inside the selected causal window block a model.

use super::ts;
use crate::planning::resolve_with_policies;
use backcraft_contracts::{
    AdmissionStatus, DatasetId, DatasetStatus, QualityIssue, QualityKind, QualitySeverity, UtcRange,
};
use backcraft_engine::engine::test_support::buy_and_hold_fixture;

#[test]
fn planning_blocks_only_quality_errors_in_the_selected_causal_window()
-> Result<(), Box<dyn std::error::Error>> {
    let (plan, dataset, _, _, _) = buy_and_hold_fixture();
    let mut spec = plan.spec;
    let mut future = dataset.clone();
    let end = spec.range.end().0.timestamp();
    let issue_start = ts(end + 60)?;
    let issue_end = ts(end + 120)?;
    future.manifest.id = DatasetId::from_seed("future-error");
    future.manifest.status = DatasetStatus::BlockedData;
    future.manifest.coverage = UtcRange::new(issue_start, issue_end)?;
    future.manifest.request.range = future.manifest.coverage;
    future.manifest.row_count = 0;
    future.observations.clear();
    let issue = QualityIssue {
        kind: QualityKind::UnknownSourceGap,
        severity: QualitySeverity::Error,
        market: spec.markets[0].clone(),
        start: issue_start,
        end: issue_end,
        count: 1,
        raw_object_ids: Vec::new(),
        detail: "synthetic outage".into(),
    };
    future.manifest.quality_issues.push(issue.clone());
    spec.dataset_ids.push(future.manifest.id.clone());
    let mut datasets = [dataset, future];
    let resolved = resolve_with_policies(&spec, &datasets, &plan.policy_revisions)?;
    assert_eq!(resolved.admissions[0].status, AdmissionStatus::Eligible);

    datasets[0].manifest.quality_issues.push(QualityIssue {
        start: spec.range.start(),
        end: ts(spec.range.start().0.timestamp() + 60)?,
        ..issue
    });
    let resolved = resolve_with_policies(&spec, &datasets, &plan.policy_revisions)?;
    assert_eq!(resolved.admissions[0].status, AdmissionStatus::BlockedData);
    assert!(
        resolved.admissions[0]
            .reasons
            .iter()
            .any(|reason| reason.contains("UNKNOWN_SOURCE_GAP"))
    );
    Ok(())
}
