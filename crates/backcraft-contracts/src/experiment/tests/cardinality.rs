//! Each cardinality refusal names the limit it hit, the bound and the given
//! count, in the text and in the actionable hint fields.

use super::*;

fn dataset(index: usize) -> crate::DatasetId {
    crate::DatasetId::new(format!("dataset-cardinality-{index}")).expect("valid dataset")
}

#[test]
fn cardinality_refusals_name_the_field_bound_and_count() {
    type Case = (
        fn(&mut ExperimentSpec),
        &'static str,
        &'static str,
        &'static str,
        &'static str,
    );
    let cases: [Case; 5] = [
        (
            |spec| spec.dataset_ids = (0..=MAX_EXPERIMENT_DATASETS).map(dataset).collect(),
            "dataset_ids has 21 entries, allowed 1..=20",
            "dataset_ids",
            "21",
            "1..=20",
        ),
        (
            |spec| {
                spec.markets = (1..=21)
                    .map(|index| {
                        crate::MarketId::parse_upbit(&format!("KRW-COIN{index}"))
                            .expect("valid market")
                    })
                    .collect();
            },
            "markets has 21 entries, allowed 1..=20",
            "markets",
            "21",
            "1..=20",
        ),
        (
            |spec| spec.dataset_ids.clear(),
            "dataset_ids has 0 entries, allowed 1..=20",
            "dataset_ids",
            "0",
            "1..=20",
        ),
        (
            |spec| spec.markets.clear(),
            "markets has 0 entries, allowed 1..=20",
            "markets",
            "0",
            "1..=20",
        ),
        (
            |spec| {
                spec.policy_selections = (1..=8)
                    .map(|index| crate::PolicyRevisionRef {
                        policy_id: crate::PolicyId::new(format!("policy-card-{index}"))
                            .expect("policy"),
                        revision_id: crate::PolicyRevisionId::new(format!(
                            "policy-revision-card-{index}"
                        ))
                        .expect("revision"),
                        definition_digest: ContentHash::of_bytes(
                            format!("card-{index}").as_bytes(),
                        ),
                    })
                    .collect();
            },
            "policy_selections has 8 entries, allowed 1..=7",
            "policy_selections",
            "8",
            "1..=7",
        ),
    ];
    for (mutate, detail, field, requested, allowed) in cases {
        let mut spec = reference_spec_for_rules();
        mutate(&mut spec);
        let error = spec.validate().expect_err("cardinality refusal");
        assert!(matches!(error, LabError::InvalidConfig(_)), "{error}");
        assert_eq!(
            error.to_string(),
            format!("INVALID_CONFIG: cardinality limit exceeded: {detail}")
        );
        let hint = error.actionable_hint();
        assert_eq!(hint.offending_field.as_deref(), Some(field));
        assert_eq!(hint.requested.as_deref(), Some(requested));
        assert_eq!(hint.allowed.as_deref(), Some(allowed));
    }

    let mut spec = reference_spec_for_rules();
    spec.dataset_ids = (0..MAX_EXPERIMENT_DATASETS).map(dataset).collect();
    spec.validate_selections()
        .expect("twenty datasets are within the selection bounds");
}
