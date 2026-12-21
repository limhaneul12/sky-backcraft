use crate::dispatch;
use crate::test_support::TempRoot;
use backcraft_cli::contracts::{LabError, UtcTimestamp};
use backcraft_storage::storage::owner::DatabaseOwner;

#[test]
fn suite_wait_rejects_read_only_actions_before_storage_open()
-> Result<(), Box<dyn std::error::Error>> {
    let temporary = TempRoot::new("invalid-suite-wait")?;
    let data_root = temporary.0.join("data");
    let request = temporary.0.join("request.json");
    std::fs::write(
        &request,
        serde_json::to_vec(&backcraft_cli::contracts::ResearchSuiteAction::Get {
            suite_id: backcraft_cli::contracts::SuiteId::new("suite-read-only")?,
        })?,
    )?;
    let result = dispatch(&[
        "research-suite".into(),
        "--request".into(),
        request.to_string_lossy().into_owned(),
        "--wait".into(),
        "--data-root".into(),
        data_root.to_string_lossy().into_owned(),
    ]);
    assert!(result.is_err());
    assert!(!data_root.exists(), "invalid --wait opened storage");
    Ok(())
}

#[test]
fn readonly_research_cli_child() -> Result<(), Box<dyn std::error::Error>> {
    let (Ok(command), Ok(request), Ok(root)) = (
        std::env::var("BACKCRAFT_READONLY_CHILD_COMMAND"),
        std::env::var("BACKCRAFT_READONLY_CHILD_REQUEST"),
        std::env::var("BACKCRAFT_READONLY_CHILD_ROOT"),
    ) else {
        return Ok(());
    };
    dispatch(&[
        command,
        "--request".into(),
        request,
        "--data-root".into(),
        root,
    ])?;
    Ok(())
}

#[test]
fn readonly_research_cli_preserves_stale_and_queued_work_across_processes()
-> Result<(), Box<dyn std::error::Error>> {
    use backcraft_cli::contracts::{CollectionScheduleAction, StorageMaintenanceAction};

    let temporary = TempRoot::new("readonly-research-cli")?;
    let data_root = temporary.0.join("data");
    let (first_id, second_id, schedule_id) = seed_readonly_research_cli(&data_root)?;

    let before = research_cli_state(&data_root, &first_id, &second_id, &schedule_id)?;
    let cases = [
        (
            "storage-maintenance",
            serde_json::to_value(StorageMaintenanceAction::Usage)?,
        ),
        (
            "collection-schedule",
            serde_json::to_value(CollectionScheduleAction::Get {
                schedule_id: schedule_id.clone(),
            })?,
        ),
        (
            "collection-schedule",
            serde_json::to_value(CollectionScheduleAction::List {
                cursor: None,
                offset: Some(0),
                limit: 10,
            })?,
        ),
        (
            "collection-schedule",
            serde_json::to_value(CollectionScheduleAction::Freshness {
                schedule_id: schedule_id.clone(),
                probe_source: false,
            })?,
        ),
    ];
    for (index, (command, action)) in cases.into_iter().enumerate() {
        run_readonly_research_cli_child(&temporary.0, &data_root, index, command, &action)?;
        let after = research_cli_state(&data_root, &first_id, &second_id, &schedule_id)?;
        assert_eq!(
            before, after,
            "read-only {command} changed attempts or producer state"
        );
    }
    Ok(())
}

fn seed_readonly_research_cli(
    data_root: &std::path::Path,
) -> Result<
    (
        backcraft_cli::contracts::JobId,
        backcraft_cli::contracts::JobId,
        backcraft_cli::contracts::ScheduleId,
    ),
    Box<dyn std::error::Error>,
> {
    use backcraft_cli::contracts::{
        CandleInterval, CollectRequest, CollectionScheduleRequest, JobPayload, JobSubmission,
        MarketId, RequestId, ScheduleRetryPolicy, UtcRange,
    };

    let now = UtcTimestamp::parse_rfc3339("2024-01-02T00:00:00Z")?;
    let range = UtcRange::new(
        UtcTimestamp::parse_rfc3339("2024-01-01T00:00:00Z")?,
        UtcTimestamp::parse_rfc3339("2024-01-01T01:00:00Z")?,
    )?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let queued = |seed: &str| -> Result<JobSubmission, LabError> {
        Ok(JobSubmission {
            request_id: RequestId::new(format!("readonly-job-{seed}"))?,
            payload: JobPayload::Collect {
                request: CollectRequest {
                    request_id: RequestId::new(format!("readonly-collect-{seed}"))?,
                    markets: vec![market.clone()],
                    range,
                    data_resolution: CandleInterval::H1,
                    warmup_bars: 0,
                    completed_only: true,
                },
            },
        })
    };
    let first = queued("running")?;
    let second = queued("queued")?;
    let schedule = backcraft_engine::scheduling::create_schedule(
        CollectionScheduleRequest {
            request_id: RequestId::new("readonly-schedule")?,
            markets: vec![market],
            interval: CandleInterval::H1,
            lookback_bars: 1,
            cadence_seconds: 60,
            freshness_policy: None,
            retry: ScheduleRetryPolicy {
                max_retries: 1,
                backoff_seconds: 60,
            },
        },
        now,
    )?;
    let schedule_id = schedule.id.clone();
    let owner = DatabaseOwner::open(data_root.to_path_buf())?;
    let (first_id, second_id) =
        owner
            .handle()
            .call_blocking("seed_readonly_research_cli", move |store| {
                let first = store.submit_job(&first, now)?;
                let second = store.submit_job(&second, now)?;
                let _claimed = store.claim_next(now)?.ok_or_else(|| {
                    LabError::Internal("seeded queued attempt was not claimable".into())
                })?;
                store.create_collection_schedule(&schedule)?;
                Ok((first.id, second.id))
            })?;
    owner.shutdown()?;
    Ok((first_id, second_id, schedule_id))
}

fn run_readonly_research_cli_child(
    temporary: &std::path::Path,
    data_root: &std::path::Path,
    index: usize,
    command: &str,
    action: &serde_json::Value,
) -> Result<(), Box<dyn std::error::Error>> {
    let request_path = temporary.join(format!("request-{index}.json"));
    std::fs::write(&request_path, serde_json::to_vec(action)?)?;
    let output = std::process::Command::new(std::env::current_exe()?)
        .args([
            "--exact",
            "research_command::tests::readonly_research_cli_child",
            "--nocapture",
        ])
        .env("BACKCRAFT_READONLY_CHILD_COMMAND", command)
        .env("BACKCRAFT_READONLY_CHILD_REQUEST", &request_path)
        .env("BACKCRAFT_READONLY_CHILD_ROOT", data_root)
        .output()?;
    assert!(
        output.status.success(),
        "read-only {command} subprocess failed: stdout={} stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}

fn research_cli_state(
    root: &std::path::Path,
    first: &backcraft_cli::contracts::JobId,
    second: &backcraft_cli::contracts::JobId,
    schedule: &backcraft_cli::contracts::ScheduleId,
) -> Result<serde_json::Value, LabError> {
    let owner = DatabaseOwner::open(root.to_path_buf())?;
    let first = first.clone();
    let second = second.clone();
    let schedule = schedule.clone();
    let value = owner
        .handle()
        .call_blocking("snapshot_readonly_research_cli", move |store| {
            Ok(serde_json::json!({
                "queue": store.job_queue_status()?,
                "first": store.get_job(&first)?,
                "second": store.get_job(&second)?,
                "schedule": store.get_collection_schedule(&schedule)?,
            }))
        })?;
    owner.shutdown()?;
    Ok(value)
}
