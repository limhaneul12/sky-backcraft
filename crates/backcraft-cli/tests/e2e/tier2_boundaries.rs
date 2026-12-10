use super::harness::{TestEnvironment, ts};

#[test]
fn t2_06_storage_boundary_corrupted_sqlite_header_detection()
-> Result<(), Box<dyn std::error::Error>> {
    let env = TestEnvironment::new("corrupt-db")?;
    std::fs::write(
        env.root.join("lab.sqlite"),
        b"NOT_A_VALID_SQLITE_DATABASE_HEADER_DATA",
    )?;
    let open_result = backcraft_storage::storage::Store::open(&env.root);
    assert!(
        open_result.is_err(),
        "Store::open must reject corrupted SQLite header"
    );
    Ok(())
}

#[test]
fn t2_09_preflight_rejects_empty_markets() -> Result<(), Box<dyn std::error::Error>> {
    let mut spec =
        super::harness::replay_spec(backcraft_cli::contracts::UtcRange::new(ts(0)?, ts(60)?)?)?;
    spec.markets.clear();
    assert!(matches!(
        backcraft_research::planning::preflight_experiment_spec(&spec),
        Err(backcraft_cli::contracts::LabError::InvalidConfig(_))
    ));
    Ok(())
}

#[test]
fn t2_09_preflight_accepts_exact_model_threshold() -> Result<(), Box<dyn std::error::Error>> {
    use backcraft_cli::contracts::{CandleInterval, LimitItem, UtcRange};
    let end = 6250 * 4 * 3600;
    let mut spec = super::harness::replay_spec(UtcRange::new(ts(0)?, ts(end)?)?)?;
    spec.decision_interval = CandleInterval::H4;
    spec.execution_resolution = CandleInterval::H1;
    let at_cap = backcraft_research::planning::preflight_experiment_spec(&spec)?;
    assert_eq!(
        at_cap.request_size.max_model_events,
        Some(at_cap.active_limits.model_events)
    );
    assert!(at_cap.within_limits);

    spec.range = UtcRange::new(ts(0)?, ts(end + 4 * 3600)?)?;
    spec.market_rules.valid_range = spec.range;
    let above_cap = backcraft_research::planning::preflight_experiment_spec(&spec)?;
    assert!(!above_cap.within_limits);
    let [limit] = above_cap.exceeded_limits.as_slice() else {
        panic!("expected exactly the per-model limit");
    };
    assert_eq!(limit.item, LimitItem::ModelEvents);
    assert_eq!(limit.excess, 16);
    Ok(())
}

#[test]
fn t2_12_continuous_rejects_range_endpoints_and_off_grid_split()
-> Result<(), Box<dyn std::error::Error>> {
    let (plan, dataset, run_id) = super::harness::segmented_replay_fixture()?;
    for split in [
        plan.spec.range.start(),
        ts(plan.spec.range.start().0.timestamp() + 1)?,
        plan.spec.range.end(),
    ] {
        assert!(matches!(
            backcraft_engine::engine::run_model_split_continuous(
                &plan,
                std::slice::from_ref(&dataset),
                None,
                &run_id,
                &plan.admissions[0],
                0,
                split,
                &|| false,
            ),
            Err(backcraft_cli::contracts::LabError::InvalidConfig(_))
        ));
    }
    Ok(())
}

#[test]
fn planning_blocks_only_quality_errors_in_the_selected_causal_window()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_cli::contracts::{
        AdmissionStatus, DatasetId, DatasetStatus, QualityIssue, QualityKind, QualitySeverity,
        UtcRange,
    };

    let (plan, dataset, _) = super::harness::segmented_replay_fixture()?;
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
    let resolved =
        backcraft_research::planning::resolve_with_policies(&spec, &datasets, None, &[])?;
    assert_eq!(resolved.admissions[0].status, AdmissionStatus::Eligible);

    datasets[0].manifest.quality_issues.push(QualityIssue {
        start: spec.range.start(),
        end: ts(spec.range.start().0.timestamp() + 60)?,
        ..issue
    });
    let resolved =
        backcraft_research::planning::resolve_with_policies(&spec, &datasets, None, &[])?;
    assert_eq!(resolved.admissions[0].status, AdmissionStatus::BlockedData);
    assert!(
        resolved.admissions[0]
            .reasons
            .iter()
            .any(|reason| reason.contains("UNKNOWN_SOURCE_GAP"))
    );
    Ok(())
}
