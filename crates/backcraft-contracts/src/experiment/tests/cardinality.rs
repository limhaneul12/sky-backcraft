//! Each cardinality refusal names the limit it hit, the bound and the given
//! count, in the text and in the actionable hint fields.

use super::*;

fn dataset(index: usize) -> crate::DatasetId {
    crate::DatasetId::new(format!("dataset-cardinality-{index}")).expect("valid dataset")
}

fn market(code: &str) -> crate::MarketId {
    crate::MarketId::parse_upbit(code).expect("valid market")
}

fn refusal(spec: &ExperimentSpec) -> (String, crate::ActionableErrorHint) {
    let error = spec.validate().expect_err("cardinality refusal");
    assert!(matches!(error, LabError::InvalidConfig(_)), "{error}");
    (error.to_string(), error.actionable_hint())
}

#[test]
fn too_many_datasets_names_the_dataset_limit_and_count() {
    let mut spec = reference_spec_for_rules();
    spec.dataset_ids = (0..=MAX_EXPERIMENT_DATASETS).map(dataset).collect();
    let (text, hint) = refusal(&spec);
    assert_eq!(
        text,
        "INVALID_CONFIG: cardinality limit exceeded: dataset_ids has 21 entries, allowed 1..=20"
    );
    assert_eq!(hint.offending_field.as_deref(), Some("dataset_ids"));
    assert_eq!(hint.requested.as_deref(), Some("21"));
    assert_eq!(hint.allowed.as_deref(), Some("1..=20"));

    spec.dataset_ids.truncate(MAX_EXPERIMENT_DATASETS);
    spec.validate_selections()
        .expect("twenty datasets are within the selection bounds");
}

#[test]
fn too_many_markets_names_the_market_limit_and_count() {
    let mut spec = reference_spec_for_rules();
    spec.markets = (1..=21)
        .map(|index| market(&format!("KRW-COIN{index}")))
        .collect();
    let (text, hint) = refusal(&spec);
    assert_eq!(
        text,
        "INVALID_CONFIG: cardinality limit exceeded: markets has 21 entries, allowed 1..=20"
    );
    assert_eq!(hint.offending_field.as_deref(), Some("markets"));
    assert_eq!(hint.requested.as_deref(), Some("21"));
    assert_eq!(hint.allowed.as_deref(), Some("1..=20"));

    spec.markets = ["KRW-BTC", "KRW-ETH", "KRW-XRP", "KRW-SOL", "KRW-DOGE"]
        .into_iter()
        .map(market)
        .collect();
    spec.validate_selections()
        .expect("five markets are within the expanded selection bounds");
}

#[test]
fn empty_inputs_and_selection_count_name_their_own_limit() {
    let mut spec = reference_spec_for_rules();
    spec.dataset_ids.clear();
    assert_eq!(
        refusal(&spec).0,
        "INVALID_CONFIG: cardinality limit exceeded: dataset_ids has 0 entries, allowed 1..=20"
    );

    let mut spec = reference_spec_for_rules();
    spec.markets.clear();
    assert_eq!(
        refusal(&spec).0,
        "INVALID_CONFIG: cardinality limit exceeded: markets has 0 entries, allowed 1..=20"
    );

    let mut spec = reference_spec_for_rules();
    spec.strategies = (0..8).map(|_| StrategySpec::BuyAndHold).collect();
    let (text, hint) = refusal(&spec);
    assert_eq!(
        text,
        "INVALID_CONFIG: cardinality limit exceeded: strategies has 8 entries, allowed 1..=7"
    );
    assert_eq!(hint.offending_field.as_deref(), Some("strategies"));
}
