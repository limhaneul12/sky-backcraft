use super::harness::ts;

#[test]
fn t4_03_scenario_split_interval_continuous_backtesting() -> Result<(), Box<dyn std::error::Error>>
{
    let (plan, dataset, run_id) = super::harness::segmented_replay_fixture()?;
    let datasets = std::slice::from_ref(&dataset);
    let admission = &plan.admissions[0];
    let baseline =
        backcraft_engine::engine::run_model(&plan, datasets, None, &run_id, admission, 0, &|| {
            false
        })?;
    assert!(!baseline.fills.is_empty());
    let expected = serde_json::to_vec(&baseline)?;
    for minutes in 1..4 {
        let split = ts(plan.spec.range.start().0.timestamp() + minutes * 60)?;
        let (_, replay) = backcraft_engine::engine::run_model_split_continuous(
            &plan,
            datasets,
            None,
            &run_id,
            admission,
            0,
            split,
            &|| false,
        )?;
        assert_eq!(serde_json::to_vec(&replay)?, expected);
    }
    Ok(())
}
