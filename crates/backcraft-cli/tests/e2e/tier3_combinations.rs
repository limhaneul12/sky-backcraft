#[test]
fn t3_02_preflight_and_execution_pipeline() -> Result<(), Box<dyn std::error::Error>> {
    let (plan, dataset, run_id) = super::harness::segmented_replay_fixture()?;
    let preflight = backcraft_research::planning::preflight_experiment_spec(&plan.spec)?;
    assert!(preflight.within_limits);
    assert_eq!(
        preflight.request_size.run_events,
        Some(plan.estimated_events)
    );
    let ledger = backcraft_engine::engine::run_model(
        &plan,
        &[dataset],
        None,
        &run_id,
        &plan.admissions[0],
        0,
        &|| false,
    )?;
    assert!(!ledger.fills.is_empty());
    Ok(())
}

#[test]
fn cli_preflight_never_creates_a_data_root() -> Result<(), Box<dyn std::error::Error>> {
    use super::harness::{TestEnvironment, replay_spec, ts};
    use backcraft_cli::contracts::{BacktestPreflightResponse, UtcRange};

    let env = TestEnvironment::new("cli-preflight")?;
    let spec = replay_spec(UtcRange::new(ts(0)?, ts(60 * 60)?)?)?;
    std::fs::write(env.root.join("spec.json"), serde_json::to_vec(&spec)?)?;
    let output = std::process::Command::new(super::harness::backcraft_binary())
        .current_dir(&env.root)
        .args(["preflight", "--request", "spec.json"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: BacktestPreflightResponse = serde_json::from_slice(&output.stdout)?;
    assert!(result.within_limits);
    assert_eq!(result.request_size.run_events, Some(780));
    assert_eq!(std::fs::read_dir(&env.root)?.count(), 1);
    Ok(())
}

#[test]
fn cli_daily_debrief_reconciles_late_fills_on_economic_day()
-> Result<(), Box<dyn std::error::Error>> {
    use super::harness::TestEnvironment;
    use backcraft_reporting::reporting::metrics::KstDailyDebriefReport;

    let env = TestEnvironment::new("cli-daily-debrief")?;
    let request = serde_json::json!({
        "schema_version": "spot-lab-kst-daily-debrief-v1",
        "account_id": "fixture-account",
        "kst_date": "2024-01-02",
        "opening_equity_krw": "1000",
        "observed_closing_equity_krw": "1090",
        "intraday_gross_pnl_krw": "100",
        "intraday_fees_krw": "10",
        "prior_cumulative_pnl_krw": "20",
        "fills": [{
            "trade_time_utc": "2024-01-02T14:59:00Z",
            "received_at_utc": "2024-01-02T16:00:00Z"
        }],
        "observed_cutoff_utc": "2024-01-02T15:00:00Z",
        "alexandria_storage_stage": "NOT_STORED"
    });
    std::fs::write(
        env.root.join("evidence.json"),
        serde_json::to_vec(&request)?,
    )?;
    let output = std::process::Command::new(super::harness::backcraft_binary())
        .current_dir(&env.root)
        .args(["daily-debrief", "--request", "evidence.json"])
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: KstDailyDebriefReport = serde_json::from_slice(&output.stdout)?;
    assert_eq!(report.balance_reconciled, Some(true));
    assert_eq!(report.executed_fill_count, 1);
    assert_eq!(report.late_received_fill_count, 1);
    assert_eq!(
        report
            .intraday_net_pnl_krw
            .map(backcraft_cli::contracts::SignedAmount::get),
        Some(rust_decimal::Decimal::from(90))
    );
    assert_eq!(
        report
            .cumulative_net_pnl_krw
            .map(backcraft_cli::contracts::SignedAmount::get),
        Some(rust_decimal::Decimal::from(110))
    );
    assert_eq!(
        report.idempotency_key,
        "backcraft/daily-debrief/fixture-account/2024-01-02"
    );
    assert_eq!(std::fs::read_dir(&env.root)?.count(), 1);
    Ok(())
}

#[test]
fn cli_debrief_receipt_is_idempotent_across_owner_restart() -> Result<(), Box<dyn std::error::Error>>
{
    use super::harness::TestEnvironment;

    let env = TestEnvironment::new("debrief-receipt")?;
    let mut receipt = serde_json::json!({
        "mode": "MOCK",
        "account_identity": "mock:upbit-default",
        "kst_date": "2024-01-02",
        "logical_key": "backcraft/daily-debrief/mock:upbit-default/2024-01-02",
        "source_digest": "1".repeat(64),
        "note_id": "fixture-note",
        "note_content_hash": "2".repeat(64),
        "source_readable": true,
        "indexed": false,
        "duplicate_safe": true,
        "canonical_identity_resolved": true,
        "observed_at_utc": "2024-01-02T16:00:00Z"
    });
    let run = |receipt: &serde_json::Value| -> Result<_, Box<dyn std::error::Error>> {
        std::fs::write(env.root.join("receipt.json"), serde_json::to_vec(receipt)?)?;
        Ok(
            std::process::Command::new(super::harness::production_binary())
                .current_dir(&env.root)
                .args([
                    "daily-debrief-receipt",
                    "--request",
                    "receipt.json",
                    "--data-root",
                    "data",
                ])
                .output()?,
        )
    };
    for expected in [true, false] {
        let output = run(&receipt)?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let result: serde_json::Value = serde_json::from_slice(&output.stdout)?;
        assert_eq!(result["stored"], expected);
    }
    receipt["note_id"] = serde_json::json!("duplicate-note");
    receipt["observed_at_utc"] = serde_json::json!("2024-01-02T16:01:00Z");
    let rejected = run(&receipt)?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("different note"));
    Ok(())
}
