//! `research-suite`, `collection-schedule` and `storage-maintenance`: offline storage
//! actions, plus a waited suite run on an owned job runtime.

use crate::args::{data_root, flag_flag, flag_value, read_config, validate_args};
use crate::{finish_database, print_json, runtime};
use backcraft_cli::contracts::{LabError, UtcTimestamp, page_cursor};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::{DatabaseHandle, DatabaseOwner};
use std::path::PathBuf;

enum ResearchCommand {
    Suite(backcraft_cli::contracts::ResearchSuiteAction),
    Schedule(backcraft_cli::contracts::CollectionScheduleAction),
    Maintenance(backcraft_cli::contracts::StorageMaintenanceAction),
}

fn parse_research_command(args: &[String]) -> Result<(ResearchCommand, bool), LabError> {
    use backcraft_cli::contracts::{
        CollectionScheduleAction, ResearchSuiteAction, StorageMaintenanceAction,
        validate_research_page,
    };

    let command = args
        .first()
        .ok_or_else(|| LabError::InvalidConfig("research command is missing".into()))?;
    let switches: &[&str] = if command == "research-suite" {
        &["--wait"]
    } else {
        &[]
    };
    validate_args(&args[1..], &["--request", "--data-root"], switches, &[])?;
    let path = flag_value(&args[1..], "--request")
        .ok_or_else(|| LabError::InvalidConfig("research command requires --request".into()))?;
    let request = match command.as_str() {
        "research-suite" => {
            let action: ResearchSuiteAction = read_config(&path)?;
            match &action {
                ResearchSuiteAction::Create { request } => {
                    request.template.validate_admission()?;
                    let _geometry = backcraft_research::research::expand_geometry(request)?;
                }
                ResearchSuiteAction::Plan { request } => {
                    let _plan = backcraft_research::research::plan_suite(request)?;
                }
                ResearchSuiteAction::List { limit, .. }
                | ResearchSuiteAction::Cases { limit, .. }
                | ResearchSuiteAction::Comparisons { limit, .. } => {
                    validate_research_page(*limit)?;
                }
                ResearchSuiteAction::Get { .. }
                | ResearchSuiteAction::Pause { .. }
                | ResearchSuiteAction::Resume { .. } => {}
            }
            ResearchCommand::Suite(action)
        }
        "collection-schedule" => {
            let action: CollectionScheduleAction = read_config(&path)?;
            match &action {
                CollectionScheduleAction::Create { request } => request.validate()?,
                CollectionScheduleAction::List { limit, .. } => {
                    validate_research_page(*limit)?;
                }
                CollectionScheduleAction::Get { .. }
                | CollectionScheduleAction::Pause { .. }
                | CollectionScheduleAction::Resume { .. }
                | CollectionScheduleAction::Freshness { .. } => {}
            }
            ResearchCommand::Schedule(action)
        }
        "storage-maintenance" => {
            let action: StorageMaintenanceAction = read_config(&path)?;
            if let StorageMaintenanceAction::RetentionCandidates {
                keep_recent, limit, ..
            } = &action
            {
                if *keep_recent == 0 {
                    return Err(LabError::InvalidConfig(
                        "retention keep_recent must be at least 1".into(),
                    ));
                }
                validate_research_page(*limit)?;
            }
            ResearchCommand::Maintenance(action)
        }
        _ => return Err(LabError::Internal("unknown research command".into())),
    };
    let wait = flag_flag(&args[1..], "--wait");
    if wait
        && !matches!(
            &request,
            ResearchCommand::Suite(
                ResearchSuiteAction::Create { .. } | ResearchSuiteAction::Resume { .. }
            )
        )
    {
        return Err(LabError::InvalidConfig(
            "--wait is supported only for research-suite create or resume".into(),
        ));
    }
    Ok((request, wait))
}

pub(super) fn run_research_command(args: &[String]) -> Result<(), LabError> {
    let (request, wait) = parse_research_command(args)?;
    let root = data_root(&args[1..]);
    let owner = DatabaseOwner::open(root.clone())?;
    let outcome = if wait {
        let ResearchCommand::Suite(action) = request else {
            return Err(LabError::Internal(
                "validated wait request was not a research suite".into(),
            ));
        };
        let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
        runtime()?.block_on(run_waiting_suite(
            action,
            owner.handle(),
            upbit,
            root,
            backcraft_cli::identity::build_git_revision(),
        ))
    } else {
        runtime()?.block_on(run_offline_research_command(request, owner.handle()))
    };
    finish_database(outcome, Some(owner))
}

async fn run_waiting_suite(
    action: backcraft_cli::contracts::ResearchSuiteAction,
    database: DatabaseHandle,
    upbit: UpbitClient,
    root: PathBuf,
    revision: Option<String>,
) -> Result<(), LabError> {
    use backcraft_cli::contracts::ResearchSuiteAction;

    let runtime =
        backcraft_runtime::jobs::JobRuntime::start(database, upbit, root, revision).await?;
    let service = runtime.service();
    let result = async {
        let mut value = service.research_suite(action).await?;
        let id = value
            .get("id")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| LabError::DataCorrupt("suite result omitted id".into()))?;
        let suite_id = backcraft_cli::contracts::SuiteId::new(id)?;
        let deadline = tokio::time::Instant::now() + crate::CLI_WAIT_DEADLINE;
        while value.get("status").and_then(serde_json::Value::as_str) == Some("running") {
            if tokio::time::Instant::now() >= deadline {
                service
                    .research_suite(ResearchSuiteAction::Pause {
                        suite_id: suite_id.clone(),
                    })
                    .await?;
                return Err(LabError::ResourceLimit(
                    "suite CLI wait expired; pause requested".into(),
                ));
            }
            tokio::time::sleep(crate::CLI_WAIT_POLL).await;
            value = service
                .research_suite(ResearchSuiteAction::Get {
                    suite_id: suite_id.clone(),
                })
                .await?;
        }
        print_json(&value)
    }
    .await;
    result.and(runtime.shutdown().await)
}

async fn run_offline_research_command(
    request: ResearchCommand,
    database: DatabaseHandle,
) -> Result<(), LabError> {
    let value = match request {
        ResearchCommand::Suite(action) => run_offline_suite(action, &database).await?,
        ResearchCommand::Schedule(action) => run_offline_schedule(action, &database).await?,
        ResearchCommand::Maintenance(action) => run_offline_maintenance(action, &database).await?,
    };
    print_json(&value)
}

async fn run_offline_suite(
    action: backcraft_cli::contracts::ResearchSuiteAction,
    database: &DatabaseHandle,
) -> Result<serde_json::Value, LabError> {
    use backcraft_cli::contracts::ResearchSuiteAction;

    match action {
        ResearchSuiteAction::Plan { request } => {
            // Read-only preview works without a database handle.
            Ok(serde_json::to_value(
                backcraft_research::research::plan_suite(&request)?,
            )?)
        }
        ResearchSuiteAction::Create { request } => create_offline_suite(*request, database).await,
        ResearchSuiteAction::Get { suite_id } => {
            database
                .call("get_research_suite_cli", move |store| {
                    let record = store
                        .get_research_suite(&suite_id)?
                        .ok_or_else(|| LabError::InvalidConfig("unknown research suite".into()))?;
                    Ok(serde_json::to_value(
                        backcraft_research::research::summarize(&record),
                    )?)
                })
                .await
        }
        ResearchSuiteAction::List {
            cursor,
            offset,
            limit,
        } => {
            let offset = page_cursor(cursor, offset, "offset")?.unwrap_or(0);
            database
                .call("list_research_suites_cli", move |store| {
                    Ok(serde_json::to_value(
                        store.list_research_suites(offset, limit)?,
                    )?)
                })
                .await
        }
        ResearchSuiteAction::Cases {
            suite_id,
            cursor,
            offset,
            limit,
        } => {
            let offset = page_cursor(cursor, offset, "offset")?.unwrap_or(0);
            database
                .call("list_suite_cases_cli", move |store| {
                    Ok(serde_json::to_value(
                        store.list_suite_cases(&suite_id, offset, limit)?,
                    )?)
                })
                .await
        }
        ResearchSuiteAction::Comparisons {
            suite_id,
            cursor,
            offset,
            limit,
        } => {
            let offset = page_cursor(cursor, offset, "offset")?.unwrap_or(0);
            database
                .call("list_suite_comparisons_cli", move |store| {
                    Ok(serde_json::to_value(
                        store.list_suite_comparisons(&suite_id, offset, limit)?,
                    )?)
                })
                .await
        }
        ResearchSuiteAction::Pause { suite_id } => {
            database
                .call("pause_research_suite_cli", move |store| {
                    let (record, _running_jobs) =
                        store.pause_research_suite(&suite_id, UtcTimestamp::now())?;
                    Ok(serde_json::to_value(
                        backcraft_research::research::summarize(&record),
                    )?)
                })
                .await
        }
        ResearchSuiteAction::Resume { suite_id } => {
            database
                .call("resume_research_suite_cli", move |store| {
                    let record = store.resume_research_suite(&suite_id, UtcTimestamp::now())?;
                    Ok(serde_json::to_value(
                        backcraft_research::research::summarize(&record),
                    )?)
                })
                .await
        }
    }
}

async fn create_offline_suite(
    request: backcraft_cli::contracts::ResearchSuiteRequest,
    database: &DatabaseHandle,
) -> Result<serde_json::Value, LabError> {
    let _verified_inputs =
        backcraft_runtime::plan_preparation::load_inputs(database, &request.template).await?;
    let references = request.template.policy_selections.clone();
    let policies = database
        .call("suite_cli_frozen_policies", move |store| {
            references
                .iter()
                .map(|reference| {
                    store
                        .load_policy_revision(reference)?
                        .map(|revision| revision.snapshot)
                        .ok_or_else(|| {
                            LabError::InvalidConfig("unknown suite policy revision".into())
                        })
                })
                .collect::<Result<Vec<_>, LabError>>()
        })
        .await?;
    let frozen = backcraft_research::research::freeze(request, policies)?;
    let cases = backcraft_research::research::initial_cases(&frozen)?;
    let record = database
        .call("create_research_suite_cli", move |store| {
            store.create_research_suite(&frozen, &cases, UtcTimestamp::now())
        })
        .await?;
    Ok(serde_json::to_value(
        backcraft_research::research::summarize(&record),
    )?)
}

async fn run_offline_schedule(
    action: backcraft_cli::contracts::CollectionScheduleAction,
    database: &DatabaseHandle,
) -> Result<serde_json::Value, LabError> {
    use backcraft_cli::contracts::CollectionScheduleAction;

    match action {
        CollectionScheduleAction::Create { request } => {
            let record =
                backcraft_engine::scheduling::create_schedule(*request, UtcTimestamp::now())?;
            database
                .call("create_collection_schedule_cli", move |store| {
                    Ok(serde_json::to_value(
                        store.create_collection_schedule(&record)?,
                    )?)
                })
                .await
        }
        CollectionScheduleAction::Get { schedule_id } => {
            database
                .call("get_collection_schedule_cli", move |store| {
                    let record = store
                        .get_collection_schedule(&schedule_id)?
                        .ok_or_else(|| {
                            LabError::InvalidConfig("unknown collection schedule".into())
                        })?;
                    Ok(serde_json::to_value(record)?)
                })
                .await
        }
        CollectionScheduleAction::List {
            cursor,
            offset,
            limit,
        } => {
            let offset = page_cursor(cursor, offset, "offset")?.unwrap_or(0);
            database
                .call("list_collection_schedules_cli", move |store| {
                    Ok(serde_json::to_value(
                        store.list_collection_schedules(offset, limit)?,
                    )?)
                })
                .await
        }
        CollectionScheduleAction::Pause { schedule_id } => {
            database
                .call("pause_collection_schedule_cli", move |store| {
                    let (record, _running_jobs) =
                        store.pause_collection_schedule(&schedule_id, UtcTimestamp::now())?;
                    Ok(serde_json::to_value(record)?)
                })
                .await
        }
        CollectionScheduleAction::Resume { schedule_id } => {
            database
                .call("resume_collection_schedule_cli", move |store| {
                    Ok(serde_json::to_value(store.resume_collection_schedule(
                        &schedule_id,
                        UtcTimestamp::now(),
                    )?)?)
                })
                .await
        }
        CollectionScheduleAction::Freshness {
            schedule_id,
            probe_source: _,
        } => {
            // The offline CLI has no live client; freshness stays time-based even
            // when `probe_source` is requested.
            let probes = std::collections::BTreeMap::new();
            database
                .call("collection_freshness_cli", move |store| {
                    Ok(serde_json::to_value(store.collection_freshness(
                        &schedule_id,
                        UtcTimestamp::now(),
                        &probes,
                    )?)?)
                })
                .await
        }
    }
}

async fn run_offline_maintenance(
    action: backcraft_cli::contracts::StorageMaintenanceAction,
    database: &DatabaseHandle,
) -> Result<serde_json::Value, LabError> {
    use backcraft_cli::contracts::{StorageMaintenanceAction, StorageMaintenanceResult};

    let result = match action {
        StorageMaintenanceAction::Usage => {
            database
                .call("maintenance_usage_cli", |store| {
                    Ok(StorageMaintenanceResult::Usage {
                        usage: store.maintenance_usage()?,
                    })
                })
                .await?
        }
        StorageMaintenanceAction::Growth { earlier } => {
            read_offline_storage_growth(database, earlier).await?
        }
        StorageMaintenanceAction::HealthDiagnostics => {
            database
                .call("database_health_diagnostics_cli", |store| {
                    Ok(StorageMaintenanceResult::HealthDiagnostics {
                        diagnostics: store.database_health_diagnostics()?,
                    })
                })
                .await?
        }
        StorageMaintenanceAction::Checkpoint { mode } => {
            database
                .call("checkpoint_wal_cli", move |store| {
                    Ok(StorageMaintenanceResult::Checkpoint {
                        outcome: store.checkpoint_wal(mode)?,
                    })
                })
                .await?
        }
        StorageMaintenanceAction::Compact => {
            database
                .call("compact_database_cli", move |store| {
                    Ok(StorageMaintenanceResult::Compact {
                        outcome: store.compact_database()?,
                    })
                })
                .await?
        }
        StorageMaintenanceAction::HardDeleteBatch { requests } => {
            StorageMaintenanceResult::HardDeleteBatch {
                outcomes: backcraft_runtime::control_services::DeletionService::new(
                    database.clone(),
                )
                .hard_delete_batch_offline(requests)
                .await?,
            }
        }
        StorageMaintenanceAction::CreateBackup { request_id } => {
            database
                .call("create_managed_backup_cli", move |store| {
                    Ok(StorageMaintenanceResult::Backup {
                        receipt: store.create_managed_backup(&request_id, UtcTimestamp::now())?,
                    })
                })
                .await?
        }
        StorageMaintenanceAction::ListBackups => {
            database
                .call("list_managed_backups_cli", |store| {
                    Ok(StorageMaintenanceResult::Backups {
                        page: store.list_managed_backups()?,
                    })
                })
                .await?
        }
        StorageMaintenanceAction::RetentionCandidates {
            cutoff,
            keep_recent,
            cursor,
            offset,
            limit,
        } => {
            let offset = page_cursor(cursor, offset, "offset")?.unwrap_or(0);
            database
                .call("retention_candidates_cli", move |store| {
                    Ok(StorageMaintenanceResult::RetentionCandidates {
                        page: store.retention_candidates(
                            cutoff,
                            keep_recent,
                            offset,
                            limit,
                            UtcTimestamp::now(),
                        )?,
                    })
                })
                .await?
        }
    };
    Ok(serde_json::to_value(result)?)
}

async fn read_offline_storage_growth(
    database: &DatabaseHandle,
    earlier: Option<Box<backcraft_cli::contracts::StorageGrowthSample>>,
) -> Result<backcraft_cli::contracts::StorageMaintenanceResult, LabError> {
    database
        .call("storage_growth_cli", move |store| {
            let observation = store.storage_growth(earlier.as_deref(), UtcTimestamp::now())?;
            Ok(backcraft_cli::contracts::StorageMaintenanceResult::Growth {
                observation: Box::new(observation),
            })
        })
        .await
}

#[cfg(test)]
mod tests;
