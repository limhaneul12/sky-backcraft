//! Typed local CLI and owned runtime composition for public-data research.

use backcraft_cli::contracts::{
    CandleInterval, CandleRecord, CollectRequest, DatasetStatus, LabError, MarketId, ProbeCount,
    ProbeReport, UtcTimestamp,
};
use backcraft_interface::mcp::{self, LabMcpService};
use backcraft_interface::realtime_events::{
    MAX_REALTIME_EVENT_CLIENTS, RealtimeEventAuthorization, RealtimeEventTasks, RealtimeEvents,
    RealtimeVisibility,
};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::{DatabaseHandle, DatabaseOwner};
use backcraft_upbit::upbit::{ExchangeControllers, UpbitExchangeService};

use backcraft_interface::observability::{LifecyclePhase, record_lifecycle_phase};
use std::collections::HashSet;
use std::future::IntoFuture;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // Thin-client commands reserve stderr for their one-line error or the tool's
    // error payload; MCP SDK client logs are not emitted for them.
    let thin_client = matches!(
        args.first().map(String::as_str),
        Some("call" | "tools" | "tool-schema")
    );
    if !thin_client && let Err(error) = backcraft_interface::observability::init_json_stderr() {
        eprintln!("backcraft: initialize logging: {error}");
        std::process::exit(1);
    }
    // Both pinned Reqwest versions use the existing Ring provider. RMCP's
    // no-provider TLS feature requires this before its HTTPS client is built.
    let outcome = rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| LabError::Internal("TLS provider was already installed before startup".into()))
        .and_then(|()| {
            backcraft_runtime::jobs::install_build_identity(
                &backcraft_cli::identity::BUILD_IDENTITY,
            )
        })
        .and_then(|()| {
            backcraft_interface::install_server_build(backcraft_cli::identity::server_build())
        })
        .and_then(|()| dispatch(&args));
    if let Err(error) = outcome {
        eprintln!("backcraft: {error}");
        std::process::exit(1);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "explicit CLI command router keeps synchronous owner startup and close visible"
)]
fn dispatch(args: &[String]) -> Result<(), LabError> {
    match args.first().map(String::as_str) {
        Some("probe") => {
            validate_args(
                &args[1..],
                &["--market", "--interval", "--count", "--data-root"],
                &["--no-save"],
                &[],
            )?;
            let market = MarketId::parse_upbit(
                &flag_value(&args[1..], "--market").unwrap_or_else(|| "KRW-BTC".into()),
            )?;
            let interval = CandleInterval::parse_code(
                &flag_value(&args[1..], "--interval").unwrap_or_else(|| "h1".into()),
            )?;
            let count = parse_count(&args[1..])?;
            let client = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
            let owner = if flag_flag(&args[1..], "--no-save") {
                None
            } else {
                Some(DatabaseOwner::open(data_root(&args[1..]))?)
            };
            let handle = owner.as_ref().map(DatabaseOwner::handle);
            let result = runtime()?.block_on(run_probe(market, interval, count, client, handle));
            finish_database(result, owner)
        }
        Some("collect") => {
            validate_args(&args[1..], &["--request", "--data-root"], &[], &[])?;
            let path = flag_value(&args[1..], "--request").ok_or_else(|| {
                LabError::InvalidConfig("collect requires --request <json-or-toml>".into())
            })?;
            let request: CollectRequest = read_config(&path)?;
            request.validate(UtcTimestamp::now())?;
            let owner = DatabaseOwner::open(data_root(&args[1..]))?;
            let client = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
            let result = runtime()?.block_on(async {
                let cancellation = tokio_util::sync::CancellationToken::new();
                let snapshot = backcraft_runtime::ingest::collect(
                    &client,
                    &owner.handle(),
                    request,
                    &cancellation,
                )
                .await?;
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "dataset_id": snapshot.manifest.id,
                        "status": snapshot.manifest.status,
                        "row_count": snapshot.manifest.row_count,
                        "semantic_digest": snapshot.manifest.semantic_digest,
                        "raw_objects": snapshot.manifest.raw_objects.len(),
                        "quality_issues": snapshot.manifest.quality_issues.len(),
                        "origin": snapshot.manifest.origin,
                    }))?
                );
                if snapshot.manifest.status == DatasetStatus::BlockedData {
                    return Err(LabError::DataGap(
                        "collection persisted with BLOCKED_DATA; inspect dataset quality".into(),
                    ));
                }
                Ok(())
            });
            finish_database(result, Some(owner))
        }
        Some("preflight") => {
            validate_args(&args[1..], &["--request"], &[], &[])?;
            let path = flag_value(&args[1..], "--request").ok_or_else(|| {
                LabError::InvalidConfig("preflight requires --request <experiment-spec>".into())
            })?;
            let spec = read_config(&path)?;
            print_json(&backcraft_research::planning::preflight_experiment_spec(
                &spec,
            )?)
        }
        Some("daily-debrief") => {
            use backcraft_reporting::reporting::metrics::KstDailyDebriefReport;

            validate_args(&args[1..], &["--request"], &[], &[])?;
            let path = flag_value(&args[1..], "--request").ok_or_else(|| {
                LabError::InvalidConfig("daily-debrief requires --request <json-or-toml>".into())
            })?;
            let request = read_config(&path)?;
            print_json(&KstDailyDebriefReport::build(&request)?)
        }
        Some("daily-debrief-receipt") => {
            validate_args(&args[1..], &["--request", "--data-root"], &[], &[])?;
            let path = flag_value(&args[1..], "--request").ok_or_else(|| {
                LabError::InvalidConfig("daily-debrief-receipt requires --request".into())
            })?;
            let receipt: backcraft_cli::contracts::AlexandriaDebriefReceipt = read_config(&path)?;
            receipt.validate()?;
            let result = execute_daily_debrief_receipt(&args[1..], receipt)?;
            print_json(&result)
        }
        Some("plan" | "job" | "job-control" | "evidence-register") => {
            validate_args(&args[1..], &["--request", "--data-root"], &["--wait"], &[])?;
            let path = flag_value(&args[1..], "--request").ok_or_else(|| {
                LabError::InvalidConfig("command requires --request <json-or-toml>".into())
            })?;
            // Parsing is completed before opening storage or starting workers.
            let command = parse_local_request(&args[0], &path)?;
            let root = data_root(&args[1..]);
            let owner = DatabaseOwner::open(root.clone())?;
            let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
            let revision = backcraft_cli::identity::build_git_revision();
            let result = runtime()?.block_on(run_local_request(
                command,
                owner.handle(),
                upbit,
                root,
                revision,
                flag_flag(&args[1..], "--wait"),
            ));
            finish_database(result, Some(owner))
        }
        Some("policy-write" | "policy-query" | "history-query") => run_policy_command(args),
        Some("research-suite" | "collection-schedule" | "storage-maintenance") => {
            run_research_command(args)
        }
        Some("shadow-compare") => {
            validate_args(
                &args[1..],
                &["--directory", "--baseline", "--shadow"],
                &[],
                &[],
            )?;
            let required = |flag| {
                flag_value(&args[1..], flag).ok_or_else(|| {
                    LabError::InvalidConfig(format!("shadow-compare requires {flag}"))
                })
            };
            let directory = PathBuf::from(required("--directory")?);
            let baseline = backcraft_cli::contracts::ModelId::new(required("--baseline")?)?;
            let shadow = backcraft_cli::contracts::ModelId::new(required("--shadow")?)?;
            let package = backcraft_reporting::reporting::read_export_package(&directory)?;
            print_json(
                &backcraft_reporting::reporting::comparison::compare_shadow_models(
                    &package.bundle,
                    &baseline,
                    &shadow,
                )?,
            )
        }
        Some("metrics-review") => {
            validate_args(&args[1..], &["--directory"], &[], &[])?;
            let path = flag_value(&args[1..], "--directory").ok_or_else(|| {
                LabError::InvalidConfig("metrics-review requires --directory".into())
            })?;
            let package =
                backcraft_reporting::reporting::read_export_package(std::path::Path::new(&path))?;
            print_json(
                &backcraft_reporting::reporting::metrics::build_metrics_review_projection(
                    &package.bundle,
                )?,
            )
        }
        Some("reproduction-package") => {
            validate_args(&args[1..], &["--directory"], &[], &[])?;
            let path = flag_value(&args[1..], "--directory").ok_or_else(|| {
                LabError::InvalidConfig("reproduction-package requires --directory".into())
            })?;
            print_json(
                &backcraft_reporting::reporting::export::reproduction::reproduction_package(
                    std::path::Path::new(&path),
                    &backcraft_cli::identity::BUILD_IDENTITY,
                )?,
            )
        }
        Some("verify-export" | "replay-export") => {
            validate_args(&args[1..], &["--directory"], &[], &[])?;
            let path = flag_value(&args[1..], "--directory").ok_or_else(|| {
                LabError::InvalidConfig("verification requires --directory".into())
            })?;
            let package =
                backcraft_reporting::reporting::read_export_package(std::path::Path::new(&path))?;
            let report = if args[0] == "replay-export" {
                backcraft_reporting::replay::replay_package(
                    &package,
                    &backcraft_cli::identity::BUILD_IDENTITY,
                )?
            } else {
                package.validation
            };
            print_json(&report)?;
            if report.status != backcraft_cli::contracts::ValidationStatus::Pass {
                return Err(LabError::AccountingInvariant(report.findings.join("; ")));
            }
            Ok(())
        }
        Some("backup") => {
            validate_args(&args[1..], &["--destination", "--data-root"], &[], &[])?;
            let destination =
                PathBuf::from(flag_value(&args[1..], "--destination").ok_or_else(|| {
                    LabError::InvalidConfig("backup requires --destination".into())
                })?);
            let owner = DatabaseOwner::open(data_root(&args[1..]))?;
            let result = owner
                .handle()
                .call_blocking("backup", move |store| store.backup(destination));
            finish_database(result, Some(owner))
        }
        Some("reseed-policies") => {
            validate_args(&args[1..], &["--data-root"], &[], &[])?;
            let owner = DatabaseOwner::open(data_root(&args[1..]))?;
            let result = owner
                .handle()
                .call_blocking("reseed_builtin_policies", move |store| {
                    let builtins = backcraft_cli::contracts::builtin_policy_definitions()?;
                    store.seed_builtin_policies(&builtins, UtcTimestamp::now())?;
                    serde_json::to_value(store.list_policies(None, 100)?).map_err(LabError::from)
                })
                .and_then(|value| print_json(&value));
            finish_database(result, Some(owner))
        }
        Some("restore") => {
            validate_args(&args[1..], &["--backup", "--data-root"], &[], &[])?;
            let backup = PathBuf::from(
                flag_value(&args[1..], "--backup")
                    .ok_or_else(|| LabError::InvalidConfig("restore requires --backup".into()))?,
            );
            let root = PathBuf::from(flag_value(&args[1..], "--data-root").ok_or_else(|| {
                LabError::InvalidConfig("restore requires an explicit new --data-root".into())
            })?);
            let owner = DatabaseOwner::restore(backup, root)?;
            owner.shutdown()
        }
        Some("derive-dataset") => {
            validate_args(
                &args[1..],
                &["--source", "--interval", "--data-root"],
                &[],
                &[],
            )?;
            let id = backcraft_cli::contracts::DatasetId::new(
                flag_value(&args[1..], "--source").ok_or_else(|| {
                    LabError::InvalidConfig("derive-dataset requires --source <dataset-id>".into())
                })?,
            )?;
            let target =
                CandleInterval::parse_code(&flag_value(&args[1..], "--interval").ok_or_else(
                    || LabError::InvalidConfig("derive-dataset requires --interval".into()),
                )?)?;
            let owner = DatabaseOwner::open(data_root(&args[1..]))?;
            let result = runtime()?.block_on(async {
                let snapshot = owner
                    .handle()
                    .call("derive_dataset", move |store| {
                        let source = store.load_dataset(&id)?.ok_or_else(|| {
                            LabError::InvalidConfig("unknown source dataset".into())
                        })?;
                        let snapshot =
                            backcraft_market::collection::derive_snapshot(&source, target)?;
                        store.finish_derived_dataset(
                            &id,
                            &snapshot,
                            backcraft_market::collection::RESAMPLE_VERSION,
                        )?;
                        Ok(snapshot.manifest)
                    })
                    .await?;
                print_json(&snapshot)
            });
            finish_database(result, Some(owner))
        }
        Some("mcp-serve") => {
            validate_args(
                &args[1..],
                &[
                    "--bind",
                    "--port",
                    "--desktop-port",
                    "--data-root",
                    "--auth-token",
                    "--public-url",
                ],
                &[
                    "--public-no-auth",
                    "--allow-network-bind",
                    "--oauth",
                    "--trading-mcp",
                    "--live-order-control",
                ],
                &["--allow-host"],
            )?;
            let mut config = McpServeConfig::parse(&args[1..])?;
            let private_exchange = config.private_exchange()?;
            prepare_server_root(&config)?;
            let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
            let git_revision = backcraft_cli::identity::build_git_revision();
            let owner = DatabaseOwner::open_with_live_order_control(
                config.data_root.clone(),
                config.live_order_control,
            )?;
            let result = runtime()?.block_on(run_mcp_serve(
                config,
                upbit,
                git_revision,
                owner.handle(),
                private_exchange,
            ));
            finish_database(result, Some(owner))
        }
        Some("mcp-selfcheck") => {
            validate_args(
                &args[1..],
                &["--url", "--market", "--interval", "--count"],
                &[],
                &[],
            )?;
            runtime()?.block_on(run_mcp_selfcheck(&args[1..]))
        }
        Some("call" | "tools" | "tool-schema") => run_cli_client_command(args),
        Some("schemas") => {
            validate_args(&args[1..], &["--out"], &[], &[])?;
            run_schemas(&args[1..])
        }
        Some("--help" | "-h") if args.len() == 1 => {
            print_help();
            Ok(())
        }
        None => {
            print_help();
            Ok(())
        }
        Some(other) => Err(LabError::InvalidConfig(format!(
            "unknown command: {other} (try: probe | mcp-serve | mcp-selfcheck | schemas)"
        ))),
    }
}

fn run_policy_command(args: &[String]) -> Result<(), LabError> {
    use backcraft_cli::contracts::{HistoryQuery, PolicyQuery, PolicyWrite};
    enum Request {
        Write(Box<PolicyWrite>),
        Query(PolicyQuery),
        History(HistoryQuery),
    }
    validate_args(&args[1..], &["--request", "--data-root"], &[], &[])?;
    let path = flag_value(&args[1..], "--request").ok_or_else(|| {
        LabError::InvalidConfig("command requires --request <json-or-toml>".into())
    })?;
    let request = match args[0].as_str() {
        "policy-write" => Request::Write(Box::new(read_config(&path)?)),
        "policy-query" => Request::Query(read_config(&path)?),
        "history-query" => Request::History(read_config(&path)?),
        _ => return Err(LabError::Internal("unknown policy command".into())),
    };
    let owner = DatabaseOwner::open(data_root(&args[1..]))?;
    let result = owner
        .handle()
        .call_blocking("policy_cli", move |store| {
            let value = match request {
                Request::Write(write) => write_policy_cli(store, *write)?,
                Request::Query(PolicyQuery::List {
                    after_policy_id,
                    limit,
                }) => serde_json::to_value(store.list_policies(after_policy_id.as_ref(), limit)?)?,
                Request::Query(PolicyQuery::Get { reference }) => {
                    serde_json::to_value(store.load_policy_revision(&reference)?.ok_or_else(
                        || LabError::InvalidConfig("unknown policy revision".into()),
                    )?)?
                }
                Request::Query(PolicyQuery::History {
                    policy_id,
                    before_revision_number,
                    limit,
                }) => serde_json::to_value(store.policy_history(
                    &policy_id,
                    before_revision_number,
                    limit,
                )?)?,
                Request::Query(PolicyQuery::Runs {
                    reference,
                    cursor,
                    limit,
                }) => {
                    serde_json::to_value(store.policy_runs(&reference, cursor.as_ref(), limit)?)?
                }
                Request::History(HistoryQuery::Runs { cursor, limit }) => {
                    serde_json::to_value(store.run_history(cursor.as_ref(), limit)?)?
                }
                Request::History(HistoryQuery::Jobs { cursor, limit }) => {
                    serde_json::to_value(store.job_history(cursor.as_ref(), limit)?)?
                }
            };
            Ok(value)
        })
        .and_then(|value| print_json(&value));
    finish_database(result, Some(owner))
}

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

fn write_policy_cli(
    store: &mut backcraft_storage::storage::Store,
    write: backcraft_cli::contracts::PolicyWrite,
) -> Result<serde_json::Value, LabError> {
    use backcraft_cli::contracts::PolicyWrite;
    let now = UtcTimestamp::now();
    match write {
        PolicyWrite::Sweep {
            request_id,
            family,
            template,
            mode,
            research,
        } => Ok(serde_json::to_value(store.sweep_policy(
            &request_id,
            family,
            &template,
            &mode,
            research.as_ref(),
            now,
        )?)?),
        PolicyWrite::Preflight {
            family,
            template,
            mode,
            research,
            ..
        } => Ok(serde_json::to_value(
            backcraft_cli::contracts::preflight_parameter_sweep(
                family,
                &template,
                &mode,
                research.as_ref(),
            )?,
        )?),
        PolicyWrite::CompilePreview {
            spec,
            decision_interval,
        } => Ok(serde_json::to_value(
            backcraft_engine::policy_compiler::compile_compact_policy(&spec, decision_interval)?,
        )?),
        write @ (PolicyWrite::Create { .. } | PolicyWrite::Revise { .. }) => {
            Ok(serde_json::to_value(store.write_policy(&write, now)?)?)
        }
    }
}

fn run_research_command(args: &[String]) -> Result<(), LabError> {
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
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1900);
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
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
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
        ResearchSuiteAction::List { offset, limit } => {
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
            offset,
            limit,
        } => {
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
            offset,
            limit,
        } => {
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
        CollectionScheduleAction::List { offset, limit } => {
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
            probe_source,
        } => {
            let probes = if probe_source {
                // The offline CLI has no live client; freshness stays time-based.
                std::collections::BTreeMap::new()
            } else {
                std::collections::BTreeMap::new()
            };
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
            offset,
            limit,
        } => {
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

enum LocalRequest {
    Plan(Box<backcraft_cli::contracts::PlanRequest>),
    Job(backcraft_cli::contracts::JobSubmission),
    Control(backcraft_cli::contracts::JobControl),
    Evidence(backcraft_cli::contracts::EvidenceImport),
}

fn parse_local_request(command: &str, path: &str) -> Result<LocalRequest, LabError> {
    match command {
        "plan" => read_config(path).map(Box::new).map(LocalRequest::Plan),
        "job" => read_config(path).map(LocalRequest::Job),
        "job-control" => read_config(path).map(LocalRequest::Control),
        "evidence-register" => read_config(path).map(LocalRequest::Evidence),
        _ => Err(LabError::InvalidConfig(
            "unknown local request command".into(),
        )),
    }
}

fn print_json(value: &impl serde::Serialize) -> Result<(), LabError> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

async fn run_local_request(
    request: LocalRequest,
    database: DatabaseHandle,
    upbit: UpbitClient,
    root: PathBuf,
    revision: Option<String>,
    wait: bool,
) -> Result<(), LabError> {
    use backcraft_cli::contracts::{AttemptState, JobControl};
    match request {
        LocalRequest::Plan(request) => {
            print_json(&backcraft_runtime::plan_preparation::prepare(&database, *request).await?)
        }
        LocalRequest::Evidence(import) => {
            let snapshot = backcraft_engine::evidence::build_snapshot(import)?;
            let saved = snapshot.clone();
            database
                .call("register_evidence", move |store| {
                    store.register_evidence_snapshot(&saved)
                })
                .await?;
            print_json(&snapshot)
        }
        LocalRequest::Control(JobControl::Get { job_id }) => {
            let job = database
                .call("get_job", move |store| store.get_job(&job_id))
                .await?
                .ok_or_else(|| LabError::InvalidConfig("unknown job ID".into()))?;
            print_json(&job)
        }
        LocalRequest::Control(JobControl::Cancel { job_id }) => {
            let job = database
                .call("cancel_job", move |store| {
                    store.request_cancel(&job_id, UtcTimestamp::now())
                })
                .await?;
            print_json(&job)
        }
        request => {
            let runtime =
                backcraft_runtime::jobs::JobRuntime::start(database, upbit, root, revision).await?;
            let service = runtime.service();
            let should_wait =
                wait || matches!(&request, LocalRequest::Job(_) | LocalRequest::Control(_));
            let outcome = async {
                let mut job = match request {
                    LocalRequest::Job(submission) => service.submit(submission).await?,
                    LocalRequest::Control(control) => service.control(control).await?,
                    LocalRequest::Plan(_) | LocalRequest::Evidence(_) => {
                        return Err(LabError::Internal("invalid local dispatch".into()));
                    }
                };
                if should_wait {
                    let deadline =
                        tokio::time::Instant::now() + std::time::Duration::from_secs(1900);
                    loop {
                        let attempt = job
                            .attempts
                            .last()
                            .ok_or_else(|| LabError::DataCorrupt("job has no attempt".into()))?;
                        if attempt.state.is_terminal() {
                            break;
                        }
                        if tokio::time::Instant::now() >= deadline {
                            service
                                .control(JobControl::Cancel {
                                    job_id: job.id.clone(),
                                })
                                .await?;
                            return Err(LabError::ResourceLimit(
                                "CLI wait expired; cancellation requested".into(),
                            ));
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        job = service
                            .control(JobControl::Get {
                                job_id: job.id.clone(),
                            })
                            .await?;
                    }
                }
                print_json(&job)?;
                if job.attempts.last().is_some_and(|a| {
                    matches!(
                        a.state,
                        AttemptState::Failed { .. }
                            | AttemptState::Cancelled { .. }
                            | AttemptState::Interrupted { .. }
                    )
                }) {
                    return Err(LabError::BlockedEvidence(
                        "job did not complete; inspect typed output".into(),
                    ));
                }
                Ok(())
            }
            .await;
            let shutdown = runtime.shutdown().await;
            outcome.and(shutdown)
        }
    }
}

fn prepare_server_root(config: &McpServeConfig) -> Result<(), LabError> {
    if !config.auth.exposure().public_no_auth() {
        return Ok(());
    }
    let root = &config.data_root;
    let marker = root.join(".public-no-auth");
    if marker.is_file() {
        if std::fs::read_to_string(&marker)
            .map_err(|e| LabError::InvalidConfig(format!("public marker: {e}")))?
            != "PUBLIC_UPBIT_RESEARCH_ONLY\n"
        {
            return Err(LabError::InvalidConfig(
                "invalid public data-root marker".into(),
            ));
        }
        return Ok(());
    }
    if root.exists()
        && std::fs::read_dir(root)
            .map_err(|e| LabError::InvalidConfig(format!("public root: {e}")))?
            .next()
            .is_some()
    {
        return Err(LabError::InvalidConfig(
            "public mode requires a new empty root or an explicitly marked public root".into(),
        ));
    }
    std::fs::create_dir_all(root)
        .map_err(|e| LabError::InvalidConfig(format!("create public root: {e}")))?;
    std::fs::write(marker, "PUBLIC_UPBIT_RESEARCH_ONLY\n")
        .map_err(|e| LabError::InvalidConfig(format!("write public marker: {e}")))
}

enum ServerAuth {
    None,
    PublicNoAuth,
    Bearer(String),
    OAuth(backcraft_interface::oauth::OAuthState),
}

impl ServerAuth {
    const fn exposure(&self) -> mcp::McpExposure {
        match self {
            Self::None => mcp::McpExposure::Local,
            Self::PublicNoAuth => mcp::McpExposure::PublicNoAuth,
            Self::Bearer(_) => mcp::McpExposure::Bearer,
            Self::OAuth(_) => mcp::McpExposure::OAuth,
        }
    }
}

struct McpServeConfig {
    bind_address: std::net::IpAddr,
    port: u16,
    desktop_port: Option<u16>,
    data_root: PathBuf,
    allow_hosts: Vec<String>,
    auth: ServerAuth,
    desktop_access_token: Option<String>,
    trading_mcp: bool,
    live_order_control: bool,
    live_policy: backcraft_upbit::upbit::execution::LiveExecutionPolicy,
}

impl McpServeConfig {
    /// Resolve credentials synchronously, before opening the DB or binding any
    /// listener. A managed desktop launch opts out of all ambient CLI sources.
    fn private_exchange(
        &mut self,
    ) -> Result<Option<(UpbitExchangeService, ExchangeControllers)>, LabError> {
        let source = std::env::var_os("SKY_BACKCRAFT_UPBIT_SOURCE");
        if self.desktop_access_token.is_none() {
            if source.is_some() {
                return Err(LabError::InvalidConfig(
                    "desktop Upbit source requires desktop authentication".into(),
                ));
            }
            if !self.trading_mcp {
                return Ok(None);
            }
        }
        let root = Some(self.data_root.as_path());
        let exchange = match source.as_deref() {
            Some(mode) if mode == "stdin" => {
                let (ServerAuth::OAuth(oauth), Some(_)) = (&mut self.auth, self.desktop_port)
                else {
                    return Err(LabError::InvalidConfig(
                        "desktop Upbit credentials require OAuth and a dedicated desktop port"
                            .into(),
                    ));
                };
                let (service, controllers, binding) = UpbitExchangeService::init_from_desktop_pipe(
                    desktop_credential_pipe()?,
                    self.live_order_control.then_some(self.live_policy),
                )
                .map_err(|error| {
                    LabError::InvalidConfig(format!("initialize private Upbit service: {error}"))
                })?;
                oauth
                    .bind_desktop_credentials(binding)
                    .map_err(LabError::InvalidConfig)?;
                return Ok(Some((service, controllers)));
            }
            Some(mode) if mode == "disabled" => {
                if self.trading_mcp {
                    return Err(LabError::InvalidConfig(
                        "trading MCP requires registered Upbit credentials".into(),
                    ));
                }
                Ok(if self.live_order_control {
                    UpbitExchangeService::new_mock_with_policy_and_send_gate(self.live_policy)
                } else {
                    UpbitExchangeService::credential_free_mock()
                })
            }
            Some(_) => {
                return Err(LabError::InvalidConfig(
                    "unknown desktop Upbit source".into(),
                ));
            }
            None if self.live_order_control && self.trading_mcp => {
                UpbitExchangeService::init_from_env_with_policy_and_send_gate(
                    root,
                    self.live_policy,
                )
            }
            None if self.live_order_control => {
                UpbitExchangeService::init_from_env_or_mock_with_policy_and_send_gate(
                    root,
                    self.live_policy,
                )
            }
            None if self.trading_mcp => UpbitExchangeService::init_from_env_read_only(root),
            None => UpbitExchangeService::init_from_env_or_mock(root),
        }
        .map_err(|error| {
            LabError::InvalidConfig(format!("initialize private Upbit service: {error}"))
        })?;
        Ok(Some(exchange))
    }

    fn parse(args: &[String]) -> Result<Self, LabError> {
        let bind_address: std::net::IpAddr = flag_value(args, "--bind")
            .unwrap_or_else(|| "127.0.0.1".into())
            .parse()
            .map_err(|_| LabError::InvalidConfig("--bind must be an IP address".into()))?;
        if !bind_address.is_loopback() && !flag_flag(args, "--allow-network-bind") {
            return Err(LabError::InvalidConfig(
                "non-loopback bind requires explicit --allow-network-bind; publish container ports on loopback unless public exposure is intended".into(),
            ));
        }
        let port = flag_value(args, "--port")
            .map(|raw| {
                raw.parse::<u16>()
                    .map_err(|error| LabError::InvalidConfig(format!("--port: {error}")))
            })
            .transpose()?
            .unwrap_or(8130);
        let desktop_port = flag_value(args, "--desktop-port")
            .map(|raw| {
                raw.parse::<u16>()
                    .map_err(|error| LabError::InvalidConfig(format!("--desktop-port: {error}")))
            })
            .transpose()?;
        if desktop_port == Some(port) {
            return Err(LabError::InvalidConfig(
                "--desktop-port must differ from --port".into(),
            ));
        }
        let allow_hosts = parse_allow_hosts(args)?;
        let trading_mcp = flag_flag(args, "--trading-mcp");
        let live_order_control = flag_flag(args, "--live-order-control");
        if trading_mcp && !flag_flag(args, "--oauth") {
            return Err(LabError::InvalidConfig("--trading-mcp requires OAuth; anonymous and legacy bearer transports cannot gain trading access".into()));
        }
        let live_policy = if live_order_control {
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::OperatorEnabled
        } else {
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::Disabled
        };
        let (auth, desktop_access_token) = startup_auth(args, bind_address, desktop_port)?;
        if desktop_port.is_some() && desktop_access_token.is_none() {
            return Err(LabError::InvalidConfig(
                "--desktop-port requires SERVICE_DESKTOP_ACCESS_TOKEN in the environment".into(),
            ));
        }
        if live_order_control
            && (!trading_mcp && desktop_access_token.is_none()
                || matches!(auth, ServerAuth::PublicNoAuth | ServerAuth::Bearer(_)))
        {
            return Err(LabError::InvalidConfig("--live-order-control requires scoped OAuth trading configuration or a trusted local desktop capability".into()));
        }
        if !bind_address.is_loopback() && matches!(auth, ServerAuth::None) {
            return Err(LabError::InvalidConfig(
                "non-loopback bind requires --public-no-auth, --auth-token, or --oauth".into(),
            ));
        }
        if !allow_hosts.is_empty()
            && !matches!(auth, ServerAuth::PublicNoAuth | ServerAuth::OAuth(_))
        {
            return Err(LabError::InvalidConfig(
                "additional hosts require explicit --public-no-auth or --oauth".into(),
            ));
        }
        if auth.exposure().public_no_auth() && flag_value(args, "--data-root").is_none() {
            return Err(LabError::InvalidConfig(
                "public mode requires an explicit isolated --data-root".into(),
            ));
        }
        Ok(Self {
            bind_address,
            port,
            desktop_port,
            data_root: data_root(args),
            allow_hosts,
            auth,
            desktop_access_token,
            trading_mcp,
            live_order_control,
            live_policy,
        })
    }
}

fn parse_allow_hosts(args: &[String]) -> Result<Vec<String>, LabError> {
    args.windows(2)
        .filter(|window| window[0] == "--allow-host")
        .map(|window| {
            let authority = window[1]
                .parse::<axum::http::uri::Authority>()
                .map_err(|_| {
                    LabError::InvalidConfig("--allow-host must be an HTTP authority".into())
                })?;
            if authority.as_str().contains('@')
                || authority.host().is_empty()
                || authority
                    .port()
                    .is_some_and(|_| authority.port_u16().is_none_or(|port| port == 0))
            {
                return Err(LabError::InvalidConfig(
                    "invalid --allow-host authority".into(),
                ));
            }
            Ok(window[1].clone())
        })
        .collect()
}

/// Read the shared pipe directly. `StdinLock` would retain a copy in the
/// global stdio buffer and could consume the following Upbit frame.
fn desktop_credential_pipe() -> Result<std::fs::File, LabError> {
    use std::os::fd::AsFd;
    use std::os::unix::fs::FileTypeExt;

    let fd = std::io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map_err(|_| LabError::InvalidConfig("cannot open desktop credential pipe".into()))?;
    let pipe = std::fs::File::from(fd);
    if !pipe.metadata().is_ok_and(|meta| meta.file_type().is_fifo()) {
        return Err(LabError::InvalidConfig(
            "desktop credentials require a pipe".into(),
        ));
    }
    Ok(pipe)
}

fn read_bootstrap_secret(pipe: &mut std::fs::File) -> Result<String, LabError> {
    use std::io::Read as _;

    // Transfer ownership of the allocation to the existing token owner.
    let mut bytes = vec![0_u8; 64];
    if pipe.read_exact(&mut bytes).is_err()
        || !bytes
            .iter()
            .all(|&b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        bytes.fill(0);
        std::hint::black_box(&bytes);
        return Err(LabError::InvalidConfig(
            "invalid desktop bootstrap secret".into(),
        ));
    }
    String::from_utf8(bytes)
        .map_err(|_| LabError::InvalidConfig("invalid desktop bootstrap encoding".into()))
}

fn startup_auth(
    args: &[String],
    bind: std::net::IpAddr,
    desktop_port: Option<u16>,
) -> Result<(ServerAuth, Option<String>), LabError> {
    use std::io::Read as _;

    let Some(marker) = std::env::var_os("SKY_BACKCRAFT_DESKTOP_BOOTSTRAP") else {
        let owner_code = if flag_flag(args, "--oauth") {
            std::env::var("BACKCRAFT_OAUTH_OWNER_CODE").ok()
        } else {
            None
        };
        return Ok((
            server_auth_config(args, owner_code)?,
            desktop_access_token_from_env()?,
        ));
    };
    if marker != "stdin-v1"
        || !bind.is_loopback()
        || desktop_port.is_none()
        || flag_value(args, "--auth-token").is_some()
        || std::env::var_os("SERVICE_DESKTOP_ACCESS_TOKEN").is_some()
        || std::env::var_os("BACKCRAFT_OAUTH_OWNER_CODE").is_some()
    {
        return Err(LabError::InvalidConfig(
            "invalid desktop bootstrap configuration".into(),
        ));
    }
    let oauth = flag_flag(args, "--oauth");
    let has_keys = match std::env::var("SKY_BACKCRAFT_UPBIT_SOURCE").as_deref() {
        Ok("stdin") if oauth => true,
        Ok("disabled") => false,
        _ => {
            return Err(LabError::InvalidConfig(
                "invalid desktop bootstrap credential source".into(),
            ));
        }
    };
    let mut pipe = desktop_credential_pipe()?;
    let desktop_token = read_bootstrap_secret(&mut pipe)?;
    let owner_code = oauth
        .then(|| read_bootstrap_secret(&mut pipe))
        .transpose()?;
    if !has_keys && !matches!(pipe.read(&mut [0]), Ok(0)) {
        return Err(LabError::InvalidConfig(
            "unexpected desktop bootstrap data".into(),
        ));
    }
    Ok((server_auth_config(args, owner_code)?, Some(desktop_token)))
}

fn desktop_access_token_from_env() -> Result<Option<String>, LabError> {
    let Some(token) = std::env::var_os("SERVICE_DESKTOP_ACCESS_TOKEN") else {
        return Ok(None);
    };
    let token = token.into_string().map_err(|_| {
        LabError::InvalidConfig("SERVICE_DESKTOP_ACCESS_TOKEN must be valid UTF-8".into())
    })?;
    validate_desktop_access_token(&token)?;
    Ok(Some(token))
}

fn validate_desktop_access_token(token: &str) -> Result<(), LabError> {
    if token.len() != 64 || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(LabError::InvalidConfig(
            "SERVICE_DESKTOP_ACCESS_TOKEN must contain exactly 64 hexadecimal characters".into(),
        ));
    }
    Ok(())
}

fn server_auth_config(args: &[String], owner_code: Option<String>) -> Result<ServerAuth, LabError> {
    let public = flag_flag(args, "--public-no-auth");
    let oauth = flag_flag(args, "--oauth");
    let auth_token = flag_value(args, "--auth-token");
    let public_url = flag_value(args, "--public-url");
    if usize::from(public) + usize::from(oauth) + usize::from(auth_token.is_some()) > 1 {
        return Err(LabError::InvalidConfig(
            "--public-no-auth, --oauth, and --auth-token are mutually exclusive".into(),
        ));
    }
    if !oauth && public_url.is_some() {
        return Err(LabError::InvalidConfig(
            "--public-url requires --oauth".into(),
        ));
    }
    if public {
        return Ok(ServerAuth::PublicNoAuth);
    }
    if let Some(token) = auth_token {
        if token.len() < 16 {
            return Err(LabError::InvalidConfig(
                "--auth-token must contain at least 16 characters".into(),
            ));
        }
        return Ok(ServerAuth::Bearer(token));
    }
    if !oauth {
        return Ok(ServerAuth::None);
    }
    let public_url = public_url.ok_or_else(|| {
        LabError::InvalidConfig("--oauth requires --public-url https://HOST".into())
    })?;
    let owner_code = owner_code.ok_or_else(|| {
        LabError::InvalidConfig(
            "--oauth requires BACKCRAFT_OAUTH_OWNER_CODE in the environment".into(),
        )
    })?;
    let mut oauth = if flag_flag(args, "--trading-mcp") {
        backcraft_interface::oauth::OAuthState::new_with_full_trading_on_consent(
            &public_url,
            owner_code,
        )
    } else {
        backcraft_interface::oauth::OAuthState::new(&public_url, owner_code)
    }
    .map_err(LabError::InvalidConfig)?;
    if !args
        .windows(2)
        .any(|window| window[0] == "--allow-host" && window[1] == oauth.public_host())
    {
        return Err(LabError::InvalidConfig(
            "--oauth requires --allow-host matching the --public-url host".into(),
        ));
    }
    if let Some(registry) = read_oauth_client_registry(&data_root(args))? {
        oauth = oauth
            .with_pre_registered_clients(registry)
            .map_err(LabError::InvalidConfig)?;
    }
    Ok(ServerAuth::OAuth(oauth))
}

/// Load only operator-owned public client IDs and callback allowlists.
/// Dynamic clients are restored from the issuer-scoped SQLite registry; invalid or unreadable
/// operator config still fails startup.
fn read_oauth_client_registry(
    data_root: &std::path::Path,
) -> Result<Option<backcraft_interface::oauth::OAuthClientRegistryConfig>, LabError> {
    let path = data_root.join("oauth-clients.json");
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(LabError::InvalidConfig(format!(
                "inspect OAuth client registry: {error}"
            )));
        }
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(LabError::InvalidConfig(
                "oauth-clients.json must be a regular file".into(),
            ));
        }
        Ok(_) => {}
    }
    let path = path.to_str().ok_or_else(|| {
        LabError::InvalidConfig("oauth-clients.json path must be valid UTF-8".into())
    })?;
    read_config(path).map(Some)
}

fn read_config<T: serde::de::DeserializeOwned>(path: &str) -> Result<T, LabError> {
    let file = std::fs::File::open(path)
        .map_err(|error| LabError::InvalidConfig(format!("read configuration: {error}")))?;
    let bytes = read_bounded_configuration(file)?;
    if std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("toml"))
    {
        let text = std::str::from_utf8(&bytes)
            .map_err(|error| LabError::InvalidConfig(format!("configuration UTF-8: {error}")))?;
        toml::from_str(text)
            .map_err(|error| LabError::InvalidConfig(format!("configuration: {error}")))
    } else {
        serde_json::from_slice(&bytes).map_err(Into::into)
    }
}

/// Shared 256 KiB request bound for configuration files and stdin requests.
fn read_bounded_configuration(reader: impl std::io::Read) -> Result<Vec<u8>, LabError> {
    use std::io::Read as _;
    let mut bytes = Vec::new();
    reader
        .take(262_145)
        .read_to_end(&mut bytes)
        .map_err(|error| LabError::InvalidConfig(format!("read configuration: {error}")))?;
    if bytes.len() > 262_144 {
        return Err(LabError::ResourceLimit(
            "configuration exceeds 256 KiB".into(),
        ));
    }
    Ok(bytes)
}

/// `call`, `tools` and `tool-schema`: thin clients of the server that owns the
/// data root. They read only `<data-root>/.cli-endpoint.json`, never the database.
fn run_cli_client_command(args: &[String]) -> Result<(), LabError> {
    use backcraft_cli::cli_endpoint::client;

    let command = args[0].as_str();
    let (tool, options) = if command == "tools" {
        (None, &args[1..])
    } else {
        let tool = args
            .get(1)
            .filter(|tool| !tool.starts_with('-'))
            .ok_or_else(|| LabError::InvalidConfig(format!("{command} requires a tool name")))?;
        (Some(tool.as_str()), &args[2..])
    };
    let (value_flags, switches): (&[&str], &[&str]) = match command {
        "call" => (&["--request", "--data-root"], &["--pretty"]),
        "tool-schema" => (&["--action", "--data-root"], &["--pretty"]),
        _ => (&["--data-root"], &[]),
    };
    validate_args(options, value_flags, switches, &[])?;
    let pretty = flag_flag(options, "--pretty");
    let flag = flag_value(options, "--data-root");
    let environment = std::env::var_os(CLI_DATA_ROOT_ENV).filter(|value| !value.is_empty());
    let local = std::path::Path::new("data");
    let desktop = desktop_data_root(std::env::var_os("HOME"));
    if flag.is_none()
        && environment.is_none()
        && let Some(desktop) = shadowed_desktop_root(local, desktop.as_deref())
    {
        eprintln!(
            "backcraft: both {} and the desktop app's data root {} have a CLI endpoint; using {}. Pass --data-root or set {CLI_DATA_ROOT_ENV} to choose.",
            local.display(),
            desktop.display(),
            local.display()
        );
    }
    let root = cli_data_root(flag, environment, local, desktop)?;
    match (command, tool) {
        ("call", Some(tool)) => {
            let path = flag_value(options, "--request").ok_or_else(|| {
                LabError::InvalidConfig("call requires --request <json-or-toml-file | ->".into())
            })?;
            let request: serde_json::Value = if path == "-" {
                serde_json::from_slice(&read_bounded_configuration(std::io::stdin().lock())?)?
            } else {
                read_config(&path)?
            };
            let serde_json::Value::Object(arguments) = request else {
                return Err(LabError::InvalidConfig(
                    "call request must be a JSON object of tool arguments".into(),
                ));
            };
            match runtime()?.block_on(client::call_tool(&root, tool, arguments))? {
                client::CallOutcome::Success(value) => {
                    write_output(std::io::stdout().lock(), &render_json(&value, pretty)?)
                }
                client::CallOutcome::ToolError(payload) => {
                    write_output(std::io::stderr().lock(), &render_json(&payload, pretty)?)?;
                    std::process::exit(1);
                }
            }
        }
        ("tool-schema", Some(tool)) => {
            let tools = runtime()?.block_on(client::list_tools(&root))?;
            let listed = tools
                .iter()
                .find(|listed| listed.name == tool)
                .ok_or_else(|| {
                    LabError::InvalidConfig(format!(
                        "tool {tool} is not available through the CLI endpoint; run `backcraft tools` to list them"
                    ))
                })?;
            let schema = match flag_value(options, "--action") {
                Some(action) => client::action_schema(tool, &listed.input_schema, &action)?,
                None => serde_json::Value::Object((*listed.input_schema).clone()),
            };
            write_output(std::io::stdout().lock(), &render_json(&schema, pretty)?)
        }
        _ => {
            let mut lines = String::new();
            for listed in runtime()?.block_on(client::list_tools(&root))? {
                lines.push_str(&client::tool_line(&listed));
                lines.push('\n');
            }
            write_output(std::io::stdout().lock(), &lines)
        }
    }
}

/// Route `daily-debrief-receipt` through the running server owner whenever a
/// `.cli-endpoint.json` descriptor exists on the resolved data root, falling back
/// to verified direct `DatabaseOwner::open` only when no server endpoint exists.
fn execute_daily_debrief_receipt(
    options: &[String],
    receipt: backcraft_cli::contracts::AlexandriaDebriefReceipt,
) -> Result<serde_json::Value, LabError> {
    let flag = flag_value(options, "--data-root");
    let environment = std::env::var_os(CLI_DATA_ROOT_ENV).filter(|value| !value.is_empty());
    let local = std::path::Path::new("data");
    let desktop = desktop_data_root(std::env::var_os("HOME"));
    if flag.is_none()
        && environment.is_none()
        && let Some(desktop) = shadowed_desktop_root(local, desktop.as_deref())
    {
        eprintln!(
            "backcraft: both {} and the desktop app's data root {} have a CLI endpoint; using {}. Pass --data-root or set {CLI_DATA_ROOT_ENV} to choose.",
            local.display(),
            desktop.display(),
            local.display()
        );
    }
    let (root, use_endpoint) = resolve_debrief_receipt_target(flag, environment, local, desktop);
    if use_endpoint {
        let serde_json::Value::Object(arguments) = serde_json::to_value(&receipt)? else {
            return Err(LabError::Internal(
                "Alexandria debrief receipt must serialize as a JSON object".into(),
            ));
        };
        return match runtime()?.block_on(backcraft_cli::cli_endpoint::client::call_tool(
            &root,
            "daily_debrief_receipt",
            arguments,
        ))? {
            backcraft_cli::cli_endpoint::client::CallOutcome::Success(value) => Ok(value),
            backcraft_cli::cli_endpoint::client::CallOutcome::ToolError(payload) => {
                Err(LabError::Conflict(format_cli_endpoint_tool_error(&payload)))
            }
        };
    }

    let owner = DatabaseOwner::open(root)?;
    let result = owner
        .handle()
        .call_blocking("daily_debrief_receipt", move |store| {
            let outcome = store.automation_verify_and_import_debrief_receipt(
                &receipt,
                UtcTimestamp::now(),
                backcraft_upbit::upbit::execution::LiveExecutionPolicy::Disabled,
                false,
            )?;
            serde_json::to_value(outcome).map_err(LabError::from)
        });
    match (result, owner.shutdown()) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) => Err(error),
        (Ok(_), Err(close_error)) => Err(close_error),
    }
}

fn resolve_debrief_receipt_target(
    flag: Option<String>,
    environment: Option<std::ffi::OsString>,
    local: &std::path::Path,
    desktop: Option<PathBuf>,
) -> (PathBuf, bool) {
    use backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME;
    let has_endpoint =
        |root: &std::path::Path| std::fs::symlink_metadata(root.join(ENDPOINT_FILE_NAME)).is_ok();
    if let Some(flag) = flag {
        let root = PathBuf::from(flag);
        let endpoint = has_endpoint(&root);
        return (root, endpoint);
    }
    if let Some(environment) = environment.filter(|value| !value.is_empty()) {
        let root = PathBuf::from(environment);
        let endpoint = has_endpoint(&root);
        return (root, endpoint);
    }
    if has_endpoint(local) {
        return (local.to_path_buf(), true);
    }
    if let Some(desktop) = desktop
        && has_endpoint(&desktop)
    {
        return (desktop, true);
    }
    (local.to_path_buf(), false)
}

fn format_cli_endpoint_tool_error(payload: &serde_json::Value) -> String {
    payload
        .get("message")
        .and_then(serde_json::Value::as_str)
        .or_else(|| payload.get("error").and_then(serde_json::Value::as_str))
        .map_or_else(|| payload.to_string(), ToOwned::to_owned)
}

/// Environment fallback for the thin-client data root, so repeated `backcraft call`
/// invocations need not repeat a long `--data-root` path.
const CLI_DATA_ROOT_ENV: &str = "BACKCRAFT_DATA_ROOT";

/// Thin-client data root: `--data-root`, else a non-empty `BACKCRAFT_DATA_ROOT`,
/// else `local` (`data`) when it holds an endpoint descriptor, else the desktop
/// app's root when it holds one. With neither, the error names both places.
/// Only `call`, `tools` and `tool-schema` use this; existence is checked here and
/// the descriptor itself is still validated by `CliEndpoint::load`.
fn cli_data_root(
    flag: Option<String>,
    environment: Option<std::ffi::OsString>,
    local: &std::path::Path,
    desktop: Option<PathBuf>,
) -> Result<PathBuf, LabError> {
    use backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME;
    if let Some(flag) = flag {
        return Ok(PathBuf::from(flag));
    }
    if let Some(environment) = environment.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(environment));
    }
    let has_endpoint =
        |root: &std::path::Path| std::fs::symlink_metadata(root.join(ENDPOINT_FILE_NAME)).is_ok();
    if has_endpoint(local) {
        return Ok(local.to_path_buf());
    }
    match desktop {
        Some(desktop) if has_endpoint(&desktop) => Ok(desktop),
        Some(desktop) => {
            let local = local.display();
            Err(LabError::NetworkUnavailable(format!(
                "no running backcraft server owns data root {local} or the desktop app's data root {} (neither has {ENDPOINT_FILE_NAME}); start the desktop app or `backcraft mcp-serve --data-root {local}`, or pass --data-root or set {CLI_DATA_ROOT_ENV} to a running server's data root",
                desktop.display()
            )))
        }
        None => Ok(local.to_path_buf()),
    }
}

/// The desktop app's root when automatic discovery passes over it because `local`
/// also holds an endpoint descriptor. A leftover descriptor in the working
/// directory would otherwise hide the desktop app with no sign of why.
fn shadowed_desktop_root<'a>(
    local: &std::path::Path,
    desktop: Option<&'a std::path::Path>,
) -> Option<&'a std::path::Path> {
    use backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME;
    let has_endpoint =
        |root: &std::path::Path| std::fs::symlink_metadata(root.join(ENDPOINT_FILE_NAME)).is_ok();
    desktop.filter(|desktop| has_endpoint(local) && has_endpoint(desktop))
}

/// `<support dir>/research`, where the desktop app always runs its OAuth-mode
/// server. Must stay in step with `default_support_directory()` and
/// `ConfigurationStore::new` in `desktop/src-tauri/src/config.rs`: on macOS
/// `dirs::data_local_dir()` is `$HOME/Library/Application Support`, the same join
/// that file falls back to, so this derives it from `HOME` without `dirs`.
fn desktop_data_root(home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    home.filter(|home| !home.is_empty()).map(|home| {
        PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Sky Backcraft")
            .join("research")
    })
}

/// JSON text plus newline: compact single-line by default, indented with `--pretty`.
fn render_json(value: &impl serde::Serialize, pretty: bool) -> Result<String, LabError> {
    let mut text = if pretty {
        serde_json::to_string_pretty(value)?
    } else {
        serde_json::to_string(value)?
    };
    text.push('\n');
    Ok(text)
}

/// One write to a locked stream. A reader that closed early (`BrokenPipe`, e.g.
/// `| head`) ends the command normally and silently; other write errors are real.
fn write_output(mut stream: impl std::io::Write, text: &str) -> Result<(), LabError> {
    match stream
        .write_all(text.as_bytes())
        .and_then(|()| stream.flush())
    {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(error) => Err(LabError::Internal(format!("write command output: {error}"))),
    }
}

fn data_root(args: &[String]) -> PathBuf {
    PathBuf::from(flag_value(args, "--data-root").unwrap_or_else(|| "data".into()))
}

fn finish_database(
    result: Result<(), LabError>,
    owner: Option<DatabaseOwner>,
) -> Result<(), LabError> {
    let closed = owner.map(DatabaseOwner::shutdown).transpose();
    match (result, closed) {
        (Ok(()), Ok(_)) => Ok(()),
        (Err(error), Ok(_)) | (Ok(()), Err(error)) => Err(error),
        (Err(error), Err(close_error)) => Err(LabError::Internal(format!(
            "{error}; storage close also failed: {close_error}"
        ))),
    }
}

fn runtime() -> Result<tokio::runtime::Runtime, LabError> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| LabError::Internal(format!("build Tokio runtime: {error}")))
}

fn print_help() {
    println!(
        "backcraft <probe|collect|derive-dataset|preflight|daily-debrief|daily-debrief-receipt|plan|job|job-control|evidence-register|verify-export|replay-export|metrics-review|reproduction-package|shadow-compare|backup|restore|mcp-serve|mcp-selfcheck|call|tools|tool-schema|schemas>"
    );
    println!(
        "  call <tool> --request <json-or-toml-file | -> [--data-root data] [--pretty] # '-' reads JSON from stdin; one-line result JSON on stdout"
    );
    println!(
        "  tools [--data-root data]               # one line per tool: name, read|write|destructive, summary"
    );
    println!(
        "  tool-schema <tool> [--action <name>] [--data-root data] [--pretty] # one-line input JSON Schema; --action keeps the variant whose tag (action, kind, ...) has that value"
    );
    println!(
        "    call/tools/tool-schema talk to the running mcp-serve that owns the data root (via <data-root>/.cli-endpoint.json);"
    );
    println!(
        "    their data root is --data-root, else a non-empty BACKCRAFT_DATA_ROOT, else data if a server runs there,"
    );
    println!(
        "    else the desktop app's data root (~/Library/Application Support/Sky Backcraft/research) if its server runs"
    );
    println!(
        "    commands below that take --data-root open storage directly and only work when no server owns that data root"
    );
    println!(
        "  probe [--market KRW-BTC] [--interval h1] [--count 2] [--data-root data] [--no-save]"
    );
    println!(
        "  mcp-serve [--bind 127.0.0.1] [--port 8130] [--desktop-port <port>] [--data-root data]"
    );
    println!(
        "            [--trading-mcp] [--live-order-control] # separate OAuth scopes and explicit default-OFF live effect gate"
    );
    println!("            [--allow-network-bind] # explicit container/network namespace binding");
    println!(
        "            [--allow-host <host>]  # repeatable: extra Host headers to accept (e.g. a tunnel domain)"
    );
    println!(
        "            [--oauth --public-url https://HOST] # owner code comes from BACKCRAFT_OAUTH_OWNER_CODE"
    );
    println!("            [--auth-token <secret>] # legacy Bearer header only");
    println!(
        "  mcp-selfcheck [--url http://127.0.0.1:8130/mcp] [--market KRW-BTC] [--interval h1] [--count 2]"
    );
    println!(
        "  collect|plan|job|job-control|evidence-register --request <json-or-toml> [--data-root data]"
    );
    println!("  preflight --request <experiment-spec.json-or-toml>");
    println!("  daily-debrief --request <kst-evidence.json-or-toml>");
    println!(
        "  daily-debrief-receipt --request <alexandria-readback.json-or-toml> [--data-root data]"
    );
    println!(
        "  job and retry retain the process until a terminal result; MCP submits asynchronously"
    );
    println!(
        "  verify-export|replay-export|metrics-review|reproduction-package --directory <local-export-directory>"
    );
    println!(
        "  shadow-compare --directory <local-export-directory> --baseline <model-id> --shadow <model-id>"
    );
    println!(
        "  public MCP: --public-no-auth --data-root <isolated-root> --allow-host <actual-tunnel-host>"
    );
    println!("  derive-dataset --source <dataset-id> --interval <h1|h4|d1> [--data-root data]");
    println!("  backup --destination <new-directory> [--data-root data]");
    println!("  restore --backup <backup-directory> --data-root <new-directory>");
    println!("  reseed-policies --data-root data # explicit builtin reinstallation after deletion");
    println!(
        "  policy-write | policy-query | history-query --request <json-or-toml> [--data-root data]"
    );
    println!("  research-suite --request <json-or-toml> [--wait] [--data-root data]");
    println!("  collection-schedule --request <json-or-toml> [--data-root data]");
    println!("  storage-maintenance --request <json-or-toml> [--data-root data]");
    println!("  schemas [--out docs/schema]");
}

fn validate_args(
    args: &[String],
    value_flags: &[&str],
    switches: &[&str],
    repeatable_value_flags: &[&str],
) -> Result<(), LabError> {
    let mut seen = HashSet::new();
    let mut index = 0;
    while let Some(argument) = args.get(index) {
        let is_value_flag = value_flags.contains(&argument.as_str());
        let is_repeatable = repeatable_value_flags.contains(&argument.as_str());
        let is_switch = switches.contains(&argument.as_str());

        if !is_value_flag && !is_repeatable && !is_switch {
            return Err(LabError::InvalidConfig(format!(
                "unknown option or positional argument: {argument}"
            )));
        }
        if !is_repeatable && !seen.insert(argument.as_str()) {
            return Err(LabError::InvalidConfig(format!(
                "duplicate option: {argument}"
            )));
        }
        if is_switch {
            index += 1;
            continue;
        }

        let Some(value) = args.get(index + 1) else {
            return Err(LabError::InvalidConfig(format!(
                "missing value for {argument}"
            )));
        };
        if value.starts_with("--") {
            return Err(LabError::InvalidConfig(format!(
                "missing value for {argument}"
            )));
        }
        index += 2;
    }
    Ok(())
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|argument| argument == name)
        .and_then(|index| args.get(index + 1))
        .cloned()
}

fn flag_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|argument| argument == name)
}

/// Upbit candle `count` accepts 1..=200; the probe requests one extra wire
/// candle for the completed-only filter, so callers get 1..=199.
fn parse_count(args: &[String]) -> Result<ProbeCount, LabError> {
    let count = match flag_value(args, "--count") {
        Some(raw) => raw
            .parse::<u32>()
            .map_err(|error| LabError::InvalidConfig(format!("--count: {error}")))?,
        None => return Ok(ProbeCount::default()),
    };
    ProbeCount::try_from(count)
}

/// Real Upbit probe over the public API; preserves the raw response.
async fn run_probe(
    market: MarketId,
    interval: CandleInterval,
    completed_count: ProbeCount,
    client: UpbitClient,
    database: Option<DatabaseHandle>,
) -> Result<(), LabError> {
    let report = backcraft_runtime::ingest::fetch_completed_candles(
        &client,
        &market,
        interval,
        completed_count,
        database.as_ref(),
    )
    .await?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "single owner visibly composes startup, dedicated desktop listener, stop admission, cancel and joined shutdown"
)]
async fn run_mcp_serve(
    server: McpServeConfig,
    upbit: UpbitClient,
    git_revision: Option<String>,
    database: DatabaseHandle,
    private_exchange: Option<(UpbitExchangeService, ExchangeControllers)>,
) -> Result<(), LabError> {
    use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;

    let McpServeConfig {
        bind_address,
        port,
        desktop_port,
        data_root,
        allow_hosts,
        auth: server_auth,
        desktop_access_token,
        trading_mcp,
        live_order_control,
        live_policy: _,
    } = server;
    let server_auth = match server_auth {
        ServerAuth::OAuth(oauth) => {
            ServerAuth::OAuth(oauth.with_persistent_clients(database.clone()).await?)
        }
        other => other,
    };
    let oauth_state_for_desktop = match &server_auth {
        ServerAuth::OAuth(oauth) => Some(oauth.clone()),
        _ => None,
    };
    let exposure = server_auth.exposure();
    let public_no_auth = exposure.public_no_auth();
    let cancellation = tokio_util::sync::CancellationToken::new();
    // `--port 0` takes a port the system assigns; every origin, host and log
    // line below uses the bound port.
    let listener = tokio::net::TcpListener::bind((bind_address, port))
        .await
        .map_err(|error| LabError::InvalidConfig(format!("bind {bind_address}:{port}: {error}")))?;
    let port = listener
        .local_addr()
        .map_err(|error| LabError::Internal(format!("read bound address: {error}")))?
        .port();
    let mut config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(backcraft_interface::transport::MAX_REQUEST_BODY_BYTES)
        .with_cancellation_token(cancellation.child_token());
    // RMCP treats an empty Origin allowlist as disabled validation.
    // Requests without Origin remain valid; present Origins must match exactly.
    config.allowed_origins = vec![
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ];
    config
        .allowed_origins
        .extend(allow_hosts.iter().map(|host| format!("https://{host}")));
    config.allowed_hosts.extend(allow_hosts.iter().cloned());
    let allowed_origins: std::sync::Arc<[String]> = config.allowed_origins.clone().into();
    let listener = backcraft_interface::transport::BoundedListener::new(
        listener,
        backcraft_interface::transport::TransportLimits::default(),
    );
    let state = listener.state();
    // Published before the job runtime starts so no concurrent storage scan can
    // observe the descriptor's temporary file; removed after every lane joins.
    let cli_endpoint = if cli_endpoint_enabled(exposure) {
        Some(bind_cli_endpoint(&data_root).await?)
    } else {
        None
    };
    // Claimed before any listener serves a request; only the MCP services'
    // verifier issues approvals with it.
    let approval_issuer =
        std::sync::Arc::new(backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?);
    let (public_exchange, public_controllers) =
        backcraft_upbit::upbit::UpbitExchangeService::credential_free_mock();
    let public_upbit_exchange = ControlledExchange::new(
        &database,
        (public_exchange, &public_controllers),
        &approval_issuer,
    );
    let desktop_upbit_exchange = if let Some((exchange, controllers)) = private_exchange {
        let controlled =
            ControlledExchange::new(&database, (exchange, &controllers), &approval_issuer);
        controlled
            .controls
            .trading()
            .synchronize_from_storage()
            .await?;
        Some((controlled, controllers))
    } else {
        None
    };
    if trading_mcp && live_order_control {
        let ServerAuth::OAuth(oauth) = &server_auth else {
            return Err(LabError::InvalidConfig(
                "managed trading consent requires OAuth authentication".into(),
            ));
        };
        let (controlled, controllers) = desktop_upbit_exchange.as_ref().ok_or_else(|| {
            LabError::InvalidConfig(
                "managed OAuth trading requires the credential-backed exchange service".into(),
            )
        })?;
        if controllers.send().is_none() {
            return Err(LabError::InvalidConfig(
                "managed OAuth trading requires the shared live-order send gate".into(),
            ));
        }
        oauth
            .bind_managed_live_order_control(controlled.controls.live_order().clone())
            .map_err(LabError::InvalidConfig)?;
    }
    let automation_private_venue = desktop_upbit_exchange.as_ref().map_or_else(
        backcraft_upbit::upbit::client::UpbitPrivateClient::new_mock,
        |(controlled, _)| controlled.exchange.client().clone(),
    );
    let automation_risk_control = desktop_upbit_exchange.as_ref().map_or_else(
        || public_controllers.risk(),
        |(_, controllers)| controllers.risk(),
    );
    let desktop_upbit_exchange = desktop_upbit_exchange.map(|(controlled, _)| controlled);
    let jobs = backcraft_runtime::jobs::JobRuntime::start_with_venue_and_risk_control(
        database.clone(),
        upbit.clone(),
        automation_private_venue,
        automation_risk_control,
        data_root.clone(),
        git_revision.clone(),
    )
    .await?;
    let job_service = jobs.service();
    let realtime_tasks = RealtimeEventTasks::default();
    let realtime_router =
        build_public_realtime_router(&server_auth, &job_service, &cancellation, &realtime_tasks);
    let (mcp_router, oauth_routes) = build_public_mcp_and_oauth_routers(
        &server_auth,
        trading_mcp,
        &database,
        &upbit,
        &job_service,
        &public_upbit_exchange,
        desktop_upbit_exchange.as_ref(),
        config,
    )?;

    let (merged_desktop_router, merged_desktop_token, dedicated_desktop) =
        if let (Some(expected_token), Some(desktop_exchange)) =
            (desktop_access_token, desktop_upbit_exchange)
        {
            if let Some(requested_desktop_port) = desktop_port {
                let desktop_tcp = tokio::net::TcpListener::bind((
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    requested_desktop_port,
                ))
                .await
                .map_err(|error| {
                    LabError::InvalidConfig(format!(
                        "bind 127.0.0.1:{requested_desktop_port} for desktop listener: {error}"
                    ))
                })?;
                let actual_desktop_port = desktop_tcp
                    .local_addr()
                    .map_err(|error| {
                        LabError::Internal(format!("read desktop listener address: {error}"))
                    })?
                    .port();
                let desktop_listener = backcraft_interface::transport::BoundedListener::new(
                    desktop_tcp,
                    backcraft_interface::transport::TransportLimits::desktop_loopback(),
                );
                let desktop_state = desktop_listener.state();
                let desktop_router = build_desktop_router(
                    actual_desktop_port,
                    &expected_token,
                    &database,
                    &upbit,
                    &job_service,
                    &desktop_exchange,
                    oauth_state_for_desktop,
                    &cancellation,
                    &realtime_tasks,
                );
                let desktop_app = apply_desktop_access_layer(
                    backcraft_interface::transport::apply_limits(
                        desktop_router,
                        desktop_state.clone(),
                    ),
                    actual_desktop_port,
                    expected_token,
                );
                tracing::info!(
                    event = "desktop_mcp_listening",
                    bind = "127.0.0.1",
                    desktop_port = actual_desktop_port,
                );
                (
                    axum::Router::new(),
                    None,
                    Some((desktop_listener, desktop_app, desktop_state)),
                )
            } else {
                let desktop_router = build_desktop_router(
                    port,
                    &expected_token,
                    &database,
                    &upbit,
                    &job_service,
                    &desktop_exchange,
                    oauth_state_for_desktop,
                    &cancellation,
                    &realtime_tasks,
                );
                (desktop_router, Some(expected_token), None)
            }
        } else {
            (axum::Router::new(), None, None)
        };

    let allowed_hosts: std::sync::Arc<[String]> = [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
    .into_iter()
    .chain(allow_hosts)
    .collect::<Vec<_>>()
    .into();
    let app = oauth_routes
        .merge(mcp_router)
        .merge(merged_desktop_router)
        .merge(realtime_router);
    let app = apply_public_host_origin_and_desktop_gate(
        backcraft_interface::transport::apply_limits(app, state.clone()),
        allowed_hosts,
        allowed_origins,
        port,
        merged_desktop_token,
    );
    record_lifecycle_phase(LifecyclePhase::Startup, &state);
    tracing::info!(event = "mcp_listening", bind = %bind_address, port, public_no_auth, auth = exposure.auth_name(), transport = "STATELESS_JSON");
    let graceful = cancellation.clone();
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(graceful.cancelled_owned())
        .into_future();
    tokio::pin!(server);
    let (mut desktop_handle, desktop_state) = match dedicated_desktop {
        Some((desktop_listener, desktop_app, desktop_state)) => {
            let desktop_graceful = cancellation.clone();
            let handle = tokio::spawn(async move {
                axum::serve(desktop_listener, desktop_app)
                    .with_graceful_shutdown(desktop_graceful.cancelled_owned())
                    .await
            });
            (Some(handle), Some(desktop_state))
        }
        None => (None, None),
    };
    let (mut cli_handle, cli_state, cli_endpoint_file) = match cli_endpoint {
        Some((cli_tcp, cli_port, published)) => {
            let cli_listener = backcraft_interface::transport::BoundedListener::new(
                cli_tcp,
                backcraft_interface::transport::TransportLimits::cli_loopback(),
            );
            let cli_state = cli_listener.state();
            let cli_router = build_cli_router(
                cli_port,
                &database,
                &upbit,
                &job_service,
                &public_upbit_exchange,
                &cancellation,
            );
            let cli_app = apply_cli_access_layer(
                backcraft_interface::transport::apply_limits(cli_router, cli_state.clone()),
                cli_port,
                published.token().into(),
            );
            tracing::info!(event = "cli_mcp_listening", bind = "127.0.0.1", cli_port);
            let cli_graceful = cancellation.clone();
            let handle = tokio::spawn(async move {
                axum::serve(cli_listener, cli_app)
                    .with_graceful_shutdown(cli_graceful.cancelled_owned())
                    .await
            });
            (Some(handle), Some(cli_state), Some(published))
        }
        None => (None, None, None),
    };
    let job_stopped = job_service.stopped();
    let mut job_runtime_stopped = false;
    let (server_outcome, desktop_outcome, cli_outcome) = tokio::select! {
        result = &mut server => (Some(result), None, None),
        result = dedicated_lane_finished(desktop_handle.as_mut()) => {
            desktop_handle = None;
            (None, Some(result), None)
        }
        result = dedicated_lane_finished(cli_handle.as_mut()) => {
            cli_handle = None;
            (None, None, Some(result))
        }
        () = wait_for_shutdown_signal() => (None, None, None),
        () = job_stopped.cancelled() => {
            tracing::error!(event = "job_runtime_stopped_unexpectedly");
            job_runtime_stopped = true;
            (None, None, None)
        }
    };
    state.stop_admission();
    for dedicated_state in [&desktop_state, &cli_state].into_iter().flatten() {
        dedicated_state.stop_admission();
    }
    record_lifecycle_phase(LifecyclePhase::StopAdmission, &state);
    cancellation.cancel();
    record_lifecycle_phase(LifecyclePhase::Cancel, &state);
    let joined_server = async {
        if let Some(outcome) = server_outcome {
            return outcome.map_err(|e| LabError::Internal(format!("MCP server: {e}")));
        }
        if let Ok(result) =
            tokio::time::timeout(std::time::Duration::from_secs(30), &mut server).await
        {
            result.map_err(|error| LabError::Internal(format!("MCP server: {error}")))
        } else {
            record_lifecycle_phase(LifecyclePhase::Timeout, &state);
            // Retain ownership; a late join is explicitly failed graceful shutdown.
            server
                .await
                .map_err(|error| LabError::Internal(format!("MCP late join: {error}")))?;
            Err(LabError::ResourceLimit(
                "MCP graceful shutdown exceeded 30 seconds".into(),
            ))
        }
    };
    let (server_result, desktop_result, cli_result, jobs_result, realtime_result) = tokio::join!(
        joined_server,
        join_dedicated_lane(desktop_outcome, desktop_handle, "desktop"),
        join_dedicated_lane(cli_outcome, cli_handle, "CLI"),
        jobs.shutdown(),
        realtime_tasks.shutdown()
    );
    record_lifecycle_phase(LifecyclePhase::Drain, &state);
    // Every lane and the job runtime have joined; nothing can still scan the root.
    let cli_endpoint_removed = cli_endpoint_file.map_or(
        Ok(()),
        backcraft_cli::cli_endpoint::PublishedEndpoint::remove,
    );
    server_result?;
    desktop_result?;
    cli_result?;
    jobs_result?;
    realtime_result?;
    cli_endpoint_removed?;
    if job_runtime_stopped {
        return Err(LabError::Internal(
            "job runtime stopped unexpectedly".into(),
        ));
    }
    if !matches!(
        state
            .wait_for_drain(std::time::Duration::from_secs(1))
            .await,
        backcraft_interface::transport::DrainOutcome::Drained
    ) {
        return Err(LabError::Internal(
            "transport resources remain after server join".into(),
        ));
    }
    if let Some(desktop_state) = desktop_state
        && !matches!(
            desktop_state
                .wait_for_drain(std::time::Duration::from_secs(1))
                .await,
            backcraft_interface::transport::DrainOutcome::Drained
        )
    {
        return Err(LabError::Internal(
            "desktop transport resources remain after server join".into(),
        ));
    }
    if let Some(cli_state) = cli_state
        && !matches!(
            cli_state
                .wait_for_drain(std::time::Duration::from_secs(1))
                .await,
            backcraft_interface::transport::DrainOutcome::Drained
        )
    {
        return Err(LabError::Internal(
            "CLI transport resources remain after server join".into(),
        ));
    }
    record_lifecycle_phase(LifecyclePhase::Join, &state);
    Ok(())
}

/// What start-up builds once for the MCP services of one exchange service:
/// the exchange service, its control services and the process's operator
/// approval issuer. The services built from it per MCP session share these;
/// none of them names a controller.
#[derive(Clone)]
struct ControlledExchange {
    exchange: backcraft_upbit::upbit::UpbitExchangeService,
    controls: backcraft_runtime::control_services::ExchangeControlServices,
    approval: std::sync::Arc<backcraft_runtime::control_services::OperatorApprovalIssuer>,
}

impl ControlledExchange {
    /// Build the control services of `exchange` from the controllers its
    /// constructor returned.
    fn new(
        database: &DatabaseHandle,
        (exchange, controllers): (
            backcraft_upbit::upbit::UpbitExchangeService,
            &backcraft_upbit::upbit::ExchangeControllers,
        ),
        approval: &std::sync::Arc<backcraft_runtime::control_services::OperatorApprovalIssuer>,
    ) -> Self {
        let controls = backcraft_runtime::control_services::ExchangeControlServices::new(
            database.with_priority_default(),
            &exchange,
            controllers,
        );
        Self {
            exchange,
            controls,
            approval: approval.clone(),
        }
    }
}
type DedicatedLaneHandle = tokio::task::JoinHandle<std::io::Result<()>>;
type DedicatedLaneOutcome = Result<std::io::Result<()>, tokio::task::JoinError>;

/// Resolve when a spawned dedicated listener ends; never resolves when absent.
async fn dedicated_lane_finished(handle: Option<&mut DedicatedLaneHandle>) -> DedicatedLaneOutcome {
    match handle {
        Some(handle) => handle.await,
        None => std::future::pending().await,
    }
}

/// Join one dedicated listener after cancellation within the shutdown deadline.
async fn join_dedicated_lane(
    outcome: Option<DedicatedLaneOutcome>,
    handle: Option<DedicatedLaneHandle>,
    label: &str,
) -> Result<(), LabError> {
    if let Some(outcome) = outcome {
        return outcome
            .map_err(|error| LabError::Internal(format!("{label} server join: {error}")))?
            .map_err(|error| LabError::Internal(format!("{label} MCP server: {error}")));
    }
    let Some(mut handle) = handle else {
        return Ok(());
    };
    if let Ok(result) = tokio::time::timeout(std::time::Duration::from_secs(30), &mut handle).await
    {
        result
            .map_err(|error| LabError::Internal(format!("{label} server join: {error}")))?
            .map_err(|error| LabError::Internal(format!("{label} MCP server: {error}")))
    } else {
        handle
            .await
            .map_err(|error| LabError::Internal(format!("{label} late join: {error}")))?
            .map_err(|error| LabError::Internal(format!("{label} MCP late join: {error}")))?;
        Err(LabError::ResourceLimit(format!(
            "{label} MCP graceful shutdown exceeded 30 seconds"
        )))
    }
}

/// The CLI endpoint exists on every exposure except the isolated public demo root.
const fn cli_endpoint_enabled(exposure: mcp::McpExposure) -> bool {
    !exposure.public_no_auth()
}

/// Bind the CLI listener to `127.0.0.1` on an OS-assigned port and publish its
/// descriptor. Independent of `--bind`, `--port` and `--allow-network-bind`.
async fn bind_cli_endpoint(
    data_root: &std::path::Path,
) -> Result<
    (
        tokio::net::TcpListener,
        u16,
        backcraft_cli::cli_endpoint::PublishedEndpoint,
    ),
    LabError,
> {
    let tcp = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|error| LabError::InvalidConfig(format!("bind 127.0.0.1:0 for CLI: {error}")))?;
    let port = tcp
        .local_addr()
        .map_err(|error| LabError::Internal(format!("read CLI listener address: {error}")))?
        .port();
    let published = backcraft_cli::cli_endpoint::PublishedEndpoint::publish(data_root, port)?;
    Ok((tcp, port, published))
}

/// `/mcp` on the CLI listener: the existing handlers under `McpExposure::Cli`
/// with the credential-free exchange service.
fn build_cli_router(
    cli_port: u16,
    database: &DatabaseHandle,
    upbit: &UpbitClient,
    job_service: &backcraft_runtime::jobs::JobService,
    public_upbit_exchange: &ControlledExchange,
    cancellation: &tokio_util::sync::CancellationToken,
) -> axum::Router {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    };

    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(backcraft_interface::transport::MAX_REQUEST_BODY_BYTES)
        .with_cancellation_token(cancellation.child_token())
        .with_allowed_hosts(desktop_allowed_hosts(cli_port));
    let cli_db = database.clone();
    let cli_upbit = upbit.clone();
    let cli_jobs = job_service.clone();
    let cli_exchange = public_upbit_exchange.clone();
    let service = StreamableHttpService::new(
        move || {
            Ok(LabMcpService::new_with_exchange(
                cli_db.clone(),
                cli_upbit.clone(),
                cli_jobs.clone(),
                mcp::McpExposure::Cli,
                cli_exchange.exchange.clone(),
                cli_exchange.controls.clone(),
            ))
        },
        LocalSessionManager::default().into(),
        config,
    );
    axum::Router::new().nest_service("/mcp", service)
}

fn apply_cli_access_layer(
    router: axum::Router,
    cli_port: u16,
    expected_token: std::sync::Arc<str>,
) -> axum::Router {
    router.layer(axum::middleware::from_fn(
        move |request: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
            let expected_token = expected_token.clone();
            async move {
                // Like the desktop gate, a rejection writes no per-request log line,
                // so a local process without the token cannot flood the server log.
                match cli_request_rejection(request.headers(), cli_port, &expected_token) {
                    None => next.run(request).await,
                    Some(status) => axum::http::Response::builder()
                        .status(status)
                        .body(axum::body::Body::empty())
                        .unwrap_or_else(|_| axum::response::Response::default()),
                }
            }
        },
    ))
}

/// CLI gate: no browser Origin, loopback Host with this listener's port, and the
/// exact bearer token through the shared constant-time comparison.
fn cli_request_rejection(
    headers: &axum::http::HeaderMap,
    cli_port: u16,
    expected_token: &str,
) -> Option<axum::http::StatusCode> {
    if headers.contains_key(axum::http::header::ORIGIN) || !desktop_host_allowed(headers, cli_port)
    {
        return Some(axum::http::StatusCode::FORBIDDEN);
    }
    if !backcraft_interface::oauth::accepts_legacy_bearer(headers, expected_token) {
        return Some(axum::http::StatusCode::UNAUTHORIZED);
    }
    None
}

#[cfg(unix)]
async fn wait_for_shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = match signal(SignalKind::terminate()) {
        Ok(stream) => Some(stream),
        Err(error) => {
            tracing::error!(event = "sigterm_register_failed", %error);
            None
        }
    };
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            if result.is_err() {
                tracing::error!(event = "shutdown_signal_failed");
            }
        }
        () = async {
            match terminate.as_mut() {
                Some(stream) => {
                    let _ = stream.recv().await;
                }
                None => std::future::pending::<()>().await,
            }
        } => {
            tracing::info!(event = "sigterm_received");
        }
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown_signal() {
    if tokio::signal::ctrl_c().await.is_err() {
        tracing::error!(event = "shutdown_signal_failed");
    }
}

fn build_public_realtime_router(
    server_auth: &ServerAuth,
    job_service: &backcraft_runtime::jobs::JobService,
    cancellation: &tokio_util::sync::CancellationToken,
    realtime_tasks: &RealtimeEventTasks,
) -> axum::Router {
    let realtime_clients =
        std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_REALTIME_EVENT_CLIENTS));
    let realtime_authorization = match server_auth {
        ServerAuth::OAuth(oauth) => RealtimeEventAuthorization::OAuth(oauth.clone()),
        ServerAuth::Bearer(secret) => RealtimeEventAuthorization::Bearer {
            expected: std::sync::Arc::new(secret.clone()),
            visibility: RealtimeVisibility::MarketOnly,
        },
        ServerAuth::None | ServerAuth::PublicNoAuth => RealtimeEventAuthorization::PublicMarket,
    };
    let primary = RealtimeEvents::new(
        job_service.subscribe_realtime_status(),
        realtime_authorization,
        cancellation.child_token(),
        realtime_clients,
        realtime_tasks.clone(),
    )
    .router("/realtime/events");
    if matches!(server_auth, ServerAuth::None | ServerAuth::PublicNoAuth) {
        let public_realtime_clients = std::sync::Arc::new(tokio::sync::Semaphore::new(2));
        let public = RealtimeEvents::new(
            job_service.subscribe_realtime_status(),
            RealtimeEventAuthorization::PublicMarket,
            cancellation.child_token(),
            public_realtime_clients,
            realtime_tasks.clone(),
        )
        .router("/public/realtime/events");
        primary.merge(public)
    } else {
        primary
    }
}

#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "router composition binds explicit process-owned auth, storage, exchange and transport handles across auth modes"
)]
fn build_public_mcp_and_oauth_routers(
    server_auth: &ServerAuth,
    trading_mcp: bool,
    database: &DatabaseHandle,
    upbit: &UpbitClient,
    job_service: &backcraft_runtime::jobs::JobService,
    public_upbit_exchange: &ControlledExchange,
    desktop_upbit_exchange: Option<&ControlledExchange>,
    config: rmcp::transport::streamable_http_server::StreamableHttpServerConfig,
) -> Result<(axum::Router, axum::Router), LabError> {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpService, session::local::LocalSessionManager,
    };

    let exposure = server_auth.exposure();
    match server_auth {
        ServerAuth::OAuth(oauth) => {
            let oauth_resource_metadata_url = trading_mcp.then(|| oauth.resource_metadata_url());
            let oauth_db = database.clone();
            let oauth_upbit = upbit.clone();
            let oauth_jobs = job_service.clone();
            let oauth_exchange = if trading_mcp {
                desktop_upbit_exchange
                    .ok_or_else(|| {
                        LabError::InvalidConfig(
                            "trading MCP requires the credential-backed exchange service".into(),
                        )
                    })?
                    .clone()
            } else {
                public_upbit_exchange.clone()
            };
            let oauth_service = StreamableHttpService::new(
                move || {
                    let service = LabMcpService::new_with_exchange(
                        oauth_db.clone(),
                        oauth_upbit.clone(),
                        oauth_jobs.clone(),
                        mcp::McpExposure::OAuth,
                        oauth_exchange.exchange.clone(),
                        oauth_exchange.controls.clone(),
                    )
                    .with_operator_approval(oauth_exchange.approval.clone());
                    Ok(match &oauth_resource_metadata_url {
                        Some(url) => service.with_remote_trading_oauth(url.clone()),
                        None => service,
                    })
                },
                LocalSessionManager::default().into(),
                config,
            );
            let oauth_state = oauth.clone();
            let protected_oauth = axum::Router::new()
                .nest_service("/mcp", oauth_service)
                .route_layer(axum::middleware::from_fn(
                    move |mut request: axum::http::Request<axum::body::Body>,
                          next: axum::middleware::Next| {
                        let state = oauth_state.clone();
                        async move {
                            match state.authenticate_request_headers(request.headers()) {
                                Ok(permissions) => {
                                    request.extensions_mut().insert(permissions);
                                    next.run(request).await
                                }
                                Err(diagnostic) => {
                                    backcraft_interface::oauth::diagnostic_to_http_response(
                                        &diagnostic,
                                        &state.resource_metadata_url(),
                                    )
                                }
                            }
                        }
                    },
                ));
            Ok((protected_oauth, oauth.router()))
        }
        ServerAuth::Bearer(expected) => {
            let bearer_secret = expected.clone();
            let bearer_db = database.clone();
            let bearer_upbit = upbit.clone();
            let bearer_jobs = job_service.clone();
            let bearer_exchange = public_upbit_exchange.clone();
            let service = StreamableHttpService::new(
                move || {
                    Ok(LabMcpService::new_with_exchange(
                        bearer_db.clone(),
                        bearer_upbit.clone(),
                        bearer_jobs.clone(),
                        exposure,
                        bearer_exchange.exchange.clone(),
                        bearer_exchange.controls.clone(),
                    ))
                },
                LocalSessionManager::default().into(),
                config,
            );
            let protected = axum::Router::new()
                .nest_service("/mcp", service)
                .route_layer(axum::middleware::from_fn(
                    move |request: axum::http::Request<axum::body::Body>,
                          next: axum::middleware::Next| {
                        let secret = bearer_secret.clone();
                        async move {
                            if backcraft_interface::oauth::accepts_legacy_bearer(request.headers(), &secret) {
                                next.run(request).await
                            } else {
                                let diagnostic = backcraft_cli::contracts::McpDiagnosticError {
                                    error_code: backcraft_cli::contracts::McpDiagnosticErrorCode::AuthenticationFailed,
                                    rfc_error: "invalid_token".into(),
                                    error_description: "Bearer token does not match server secret".into(),
                                    remediation: "Verify MCP bearer token secret configured in client environment.".into(),
                                    retry_after_secs: None,
                                    required_scope: None,
                                };
                                let body = serde_json::to_string_pretty(&diagnostic).unwrap_or_default();
                                axum::http::Response::builder()
                                    .status(axum::http::StatusCode::UNAUTHORIZED)
                                    .header(axum::http::header::CONTENT_TYPE, "application/json; charset=utf-8")
                                    .header(
                                        axum::http::header::WWW_AUTHENTICATE,
                                        "Bearer error=\"invalid_token\", error_description=\"Invalid bearer token\"",
                                    )
                                    .body(axum::body::Body::from(body))
                                    .unwrap_or_else(|_| axum::response::Response::default())
                            }
                        }
                    },
                ));
            Ok((protected, axum::Router::new()))
        }
        ServerAuth::None | ServerAuth::PublicNoAuth => {
            let mcp_db = database.clone();
            let mcp_upbit = upbit.clone();
            let mcp_jobs = job_service.clone();
            let mcp_exchange = public_upbit_exchange.clone();
            let service = StreamableHttpService::new(
                move || {
                    Ok(LabMcpService::new_with_exchange(
                        mcp_db.clone(),
                        mcp_upbit.clone(),
                        mcp_jobs.clone(),
                        exposure,
                        mcp_exchange.exchange.clone(),
                        mcp_exchange.controls.clone(),
                    ))
                },
                LocalSessionManager::default().into(),
                config.clone(),
            );
            let public_db = database.clone();
            let public_upbit = upbit.clone();
            let public_jobs = job_service.clone();
            let public_exchange = public_upbit_exchange.clone();
            let public_service = StreamableHttpService::new(
                move || {
                    Ok(LabMcpService::new_with_exchange(
                        public_db.clone(),
                        public_upbit.clone(),
                        public_jobs.clone(),
                        mcp::McpExposure::PublicNoAuth,
                        public_exchange.exchange.clone(),
                        public_exchange.controls.clone(),
                    ))
                },
                LocalSessionManager::default().into(),
                config,
            );
            let router = axum::Router::new()
                .nest_service("/mcp", service)
                .nest_service("/public/mcp", public_service);
            Ok((router, axum::Router::new()))
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "desktop router binds explicit local MCP, realtime SSE and batch UI routes"
)]
fn build_desktop_router(
    desktop_listen_port: u16,
    expected_token: &str,
    database: &DatabaseHandle,
    upbit: &UpbitClient,
    job_service: &backcraft_runtime::jobs::JobService,
    desktop_exchange: &ControlledExchange,
    oauth_state: Option<backcraft_interface::oauth::OAuthState>,
    cancellation: &tokio_util::sync::CancellationToken,
    realtime_tasks: &RealtimeEventTasks,
) -> axum::Router {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    };

    let mut desktop_config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(backcraft_interface::transport::MAX_REQUEST_BODY_BYTES)
        .with_cancellation_token(cancellation.child_token());
    desktop_config.allowed_origins = desktop_allowed_origins(desktop_listen_port);
    desktop_config
        .allowed_hosts
        .extend(desktop_allowed_hosts(desktop_listen_port));

    let desktop_db = database.clone();
    let desktop_upbit = upbit.clone();
    let desktop_jobs = job_service.clone();
    let desktop_exchange_clone = desktop_exchange.clone();
    let desktop_service = StreamableHttpService::new(
        move || {
            Ok(LabMcpService::new_with_exchange(
                desktop_db.clone(),
                desktop_upbit.clone(),
                desktop_jobs.clone(),
                mcp::McpExposure::Desktop,
                desktop_exchange_clone.exchange.clone(),
                desktop_exchange_clone.controls.clone(),
            )
            .with_operator_approval(desktop_exchange_clone.approval.clone()))
        },
        LocalSessionManager::default().into(),
        desktop_config,
    );
    let desktop_realtime_clients = std::sync::Arc::new(tokio::sync::Semaphore::new(
        backcraft_interface::transport::MAX_DESKTOP_INFLIGHT_REQUESTS.saturating_sub(1),
    ));
    let desktop_events = RealtimeEvents::new(
        job_service.subscribe_realtime_status(),
        RealtimeEventAuthorization::Bearer {
            expected: std::sync::Arc::new(expected_token.to_owned()),
            visibility: RealtimeVisibility::TradingObservations,
        },
        cancellation.child_token(),
        desktop_realtime_clients,
        realtime_tasks.clone(),
    )
    .router("/desktop/realtime/events");
    let desktop_ui = mcp::desktop_api::router_with_runtime(
        database.clone(),
        oauth_state,
        job_service.clone(),
        desktop_exchange.exchange.clone(),
        desktop_exchange.controls.clone(),
        desktop_exchange.approval.clone(),
    );
    axum::Router::new()
        .nest_service("/desktop/mcp", desktop_service)
        .merge(desktop_events)
        .merge(desktop_ui)
}

fn apply_desktop_access_layer(
    router: axum::Router,
    desktop_port: u16,
    expected_token: String,
) -> axum::Router {
    router.layer(axum::middleware::from_fn(
        move |request: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
            let expected_token = expected_token.clone();
            async move { handle_desktop_gate(request, next, desktop_port, &expected_token).await }
        },
    ))
}

fn apply_public_host_origin_and_desktop_gate(
    router: axum::Router,
    allowed_hosts: std::sync::Arc<[String]>,
    allowed_origins: std::sync::Arc<[String]>,
    port: u16,
    merged_desktop_token: Option<String>,
) -> axum::Router {
    let merged_desktop_token = merged_desktop_token.map(std::sync::Arc::<str>::from);
    router.layer(axum::middleware::from_fn(
        move |request: axum::http::Request<axum::body::Body>, next: axum::middleware::Next| {
            let allowed_hosts = allowed_hosts.clone();
            let allowed_origins = allowed_origins.clone();
            let merged_desktop_token = merged_desktop_token.clone();
            async move {
                let path = request.uri().path();
                if path.starts_with("/desktop/") {
                    if let Some(expected_token) = merged_desktop_token.as_deref() {
                        return handle_desktop_gate(request, next, port, expected_token).await;
                    }
                    if !desktop_host_allowed(request.headers(), port) {
                        return axum::http::Response::builder()
                            .status(axum::http::StatusCode::FORBIDDEN)
                            .body(axum::body::Body::empty())
                            .unwrap_or_else(|_| axum::response::Response::default());
                    }
                }

                if public_host_origin_allowed(
                    request.method(),
                    path,
                    request.headers(),
                    &allowed_hosts,
                    &allowed_origins,
                ) {
                    next.run(request).await
                } else {
                    let host = request
                        .headers()
                        .get(axum::http::header::HOST)
                        .and_then(|value| value.to_str().ok());
                    let origin = request
                        .headers()
                        .get(axum::http::header::ORIGIN)
                        .and_then(|value| value.to_str().ok());
                    tracing::warn!(
                        event = "host_or_origin_rejected",
                        host = ?host,
                        origin = ?origin,
                        path = %path,
                        target = "backcraft::security"
                    );
                    axum::http::Response::builder()
                        .status(axum::http::StatusCode::FORBIDDEN)
                        .header(
                            axum::http::header::CONTENT_TYPE,
                            "text/plain; charset=utf-8",
                        )
                        .body(axum::body::Body::from(
                            "접근 거부: 허용되지 않은 Host 또는 Origin입니다.",
                        ))
                        .unwrap_or_else(|_| axum::response::Response::default())
                }
            }
        },
    ))
}

async fn handle_desktop_gate(
    request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
    desktop_port: u16,
    expected_token: &str,
) -> axum::response::Response {
    if request.method() == axum::http::Method::OPTIONS {
        return desktop_preflight_response(request.headers(), desktop_port);
    }
    if !desktop_host_allowed(request.headers(), desktop_port) {
        return axum::http::Response::builder()
            .status(axum::http::StatusCode::FORBIDDEN)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| axum::response::Response::default());
    }
    if !desktop_request_allowed(request.headers(), desktop_port, expected_token) {
        return axum::http::Response::builder()
            .status(axum::http::StatusCode::UNAUTHORIZED)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| axum::response::Response::default());
    }
    let allowed_origin = request
        .headers()
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    // The evidence the desktop exposure's operator approval requires.
    let mut request = request;
    request
        .extensions_mut()
        .insert(mcp::DesktopGateAttestation::after_gate_checks());
    let mut response = next.run(request).await;
    if let Some(origin) = allowed_origin {
        apply_desktop_cors_headers(&mut response, &origin);
    }
    response
}

fn authority_matches(candidate: &str, allowed: &str) -> bool {
    candidate == allowed
        || candidate.strip_suffix(":443").is_some_and(|h| h == allowed)
        || candidate.strip_suffix(":80").is_some_and(|h| h == allowed)
        || allowed.strip_suffix(":443").is_some_and(|h| h == candidate)
        || allowed.strip_suffix(":80").is_some_and(|h| h == candidate)
}

fn public_host_origin_allowed(
    method: &axum::http::Method,
    path: &str,
    headers: &axum::http::HeaderMap,
    allowed_hosts: &[String],
    allowed_origins: &[String],
) -> bool {
    let host = headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok());
    let origin = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok());

    let host_ok = host.is_some_and(|h| {
        allowed_hosts
            .iter()
            .any(|allowed| authority_matches(h, allowed))
    });
    // Only GET /authorize is exempted from Origin matching (browser redirect from OAuth client).
    // POST /authorize/approve must match an allowed origin whenever Origin is present, except
    // when a browser privacy policy emits `Origin: null` on a verified `Sec-Fetch-Site: same-origin`
    // form submission (cross-site sandboxed iframes emit `Sec-Fetch-Site: cross-site` and are rejected).
    let is_oauth_authorize_get = *method == axum::http::Method::GET && path == "/authorize";
    let is_same_origin_null_form_post = *method == axum::http::Method::POST
        && path == "/authorize/approve"
        && headers
            .get("sec-fetch-site")
            .and_then(|value| value.to_str().ok())
            == Some("same-origin");
    let origin_ok = origin.is_none_or(|orig| {
        is_oauth_authorize_get
            || (orig == "null" && is_same_origin_null_form_post)
            || allowed_origins
                .iter()
                .any(|allowed| authority_matches(orig, allowed))
    });
    host_ok && origin_ok
}

fn desktop_allowed_hosts(port: u16) -> Vec<String> {
    vec![
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
}

fn desktop_allowed_origins(port: u16) -> Vec<String> {
    vec![
        "tauri://localhost".to_owned(),
        "http://tauri.localhost".to_owned(),
        "http://localhost:5173".to_owned(),
        "http://127.0.0.1:5173".to_owned(),
        format!("http://127.0.0.1:{port}"),
        format!("http://localhost:{port}"),
        format!("http://[::1]:{port}"),
    ]
}

fn desktop_host_allowed(headers: &axum::http::HeaderMap, port: u16) -> bool {
    headers
        .get(axum::http::header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| {
            host == format!("127.0.0.1:{port}")
                || host == format!("localhost:{port}")
                || host == format!("[::1]:{port}")
        })
}

fn desktop_origin_allowed(origin: &str, port: u16) -> bool {
    origin == "tauri://localhost"
        || origin == "http://tauri.localhost"
        || origin == "http://localhost:5173"
        || origin == "http://127.0.0.1:5173"
        || origin == format!("http://127.0.0.1:{port}")
        || origin == format!("http://localhost:{port}")
        || origin == format!("http://[::1]:{port}")
}

fn desktop_request_allowed(
    headers: &axum::http::HeaderMap,
    port: u16,
    expected_token: &str,
) -> bool {
    if !desktop_host_allowed(headers, port) {
        return false;
    }
    let origin_ok = match headers.get(axum::http::header::ORIGIN) {
        None => true,
        Some(value) => value
            .to_str()
            .is_ok_and(|origin| desktop_origin_allowed(origin, port)),
    };
    origin_ok && backcraft_interface::oauth::accepts_legacy_bearer(headers, expected_token)
}

fn desktop_preflight_response(
    headers: &axum::http::HeaderMap,
    port: u16,
) -> axum::response::Response {
    if !desktop_host_allowed(headers, port) {
        return axum::http::Response::builder()
            .status(axum::http::StatusCode::FORBIDDEN)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| axum::response::Response::default());
    }
    let Some(origin) = headers
        .get(axum::http::header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .filter(|origin| desktop_origin_allowed(origin, port))
    else {
        return axum::http::Response::builder()
            .status(axum::http::StatusCode::FORBIDDEN)
            .body(axum::body::Body::empty())
            .unwrap_or_else(|_| axum::response::Response::default());
    };
    let mut response = axum::http::Response::builder()
        .status(axum::http::StatusCode::NO_CONTENT)
        .header(
            axum::http::header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET, POST, DELETE, OPTIONS",
        )
        .header(
            axum::http::header::ACCESS_CONTROL_ALLOW_HEADERS,
            "Authorization, Content-Type, Accept, Cache-Control, Mcp-Session-Id, Last-Event-ID",
        )
        .header(axum::http::header::ACCESS_CONTROL_MAX_AGE, "600")
        .body(axum::body::Body::empty())
        .unwrap_or_else(|_| axum::response::Response::default());
    apply_desktop_cors_headers(&mut response, origin);
    response
}

fn apply_desktop_cors_headers(response: &mut axum::response::Response, origin: &str) {
    let headers = response.headers_mut();
    if let Ok(value) = axum::http::HeaderValue::from_str(origin) {
        headers.insert(axum::http::header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
    }
    headers.insert(
        axum::http::header::VARY,
        axum::http::HeaderValue::from_static("Origin"),
    );
    headers.insert(
        axum::http::header::ACCESS_CONTROL_EXPOSE_HEADERS,
        axum::http::HeaderValue::from_static("Mcp-Session-Id, X-Request-Id"),
    );
}

/// Real MCP client round trip (initialize -> tools/list -> tools/call) using
/// the official SDK client transport against a running server URL.
async fn run_mcp_selfcheck(args: &[String]) -> Result<(), LabError> {
    use rmcp::model::CallToolRequestParams;

    let url = flag_value(args, "--url").unwrap_or_else(|| "http://127.0.0.1:8130/mcp".into());
    let market = flag_value(args, "--market").unwrap_or_else(|| "KRW-BTC".into());
    let interval = flag_value(args, "--interval").unwrap_or_else(|| "h1".into());
    CandleInterval::parse_code(&interval)?;
    let count = parse_count(args)?;

    let client = backcraft_cli::cli_endpoint::client::connect(&url, None)
        .await
        .map_err(|error| LabError::NetworkUnavailable(format!("mcp initialize {url}: {error}")))?;
    let check = async {
        if let Some(info) = client.peer_info() {
            let (name, version) =
                info.server_info
                    .as_ref()
                    .map_or(("<unknown>", "<unknown>"), |implementation| {
                        (
                            implementation.name.as_str(),
                            implementation.version.as_str(),
                        )
                    });
            println!(
                "initialize: server={name} version={version} protocol={}",
                info.protocol_version
            );
        } else {
            println!("initialize: peer info unavailable");
        }

        let tools = client
            .list_all_tools()
            .await
            .map_err(|error| LabError::NetworkUnavailable(format!("mcp tools/list: {error}")))?;
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
        require_selfcheck_tools(&names)?;
        println!("tools/list: {}", names.join(", "));

        for name in ["lab_status", "probe_upbit"] {
            let arguments = (name == "probe_upbit").then(|| {
                let mut object = serde_json::Map::new();
                object.insert(
                    "market".to_owned(),
                    serde_json::Value::String(market.clone()),
                );
                object.insert(
                    "interval".to_owned(),
                    serde_json::Value::String(interval.clone()),
                );
                object.insert("count".to_owned(), serde_json::Value::from(count.get()));
                object
            });
            let mut params = CallToolRequestParams::default();
            params.name = name.into();
            params.arguments = arguments;
            let result = client.call_tool(params).await.map_err(|error| {
                LabError::NetworkUnavailable(format!("mcp call {name}: {error}"))
            })?;
            let is_error = result.is_error.unwrap_or(false);
            let text = require_tool_success(name, result)?;
            println!("tools/call {name} (is_error={is_error}):\n{text}");
        }
        Ok(())
    }
    .await;

    let cancelled = client
        .cancel()
        .await
        .map_err(|error| LabError::Internal(format!("cancel MCP selfcheck client: {error}")));
    match (check, cancelled) {
        (Ok(()), Ok(_)) => Ok(()),
        (Err(error), Ok(_)) | (Ok(()), Err(error)) => Err(error),
        (Err(check_error), Err(cancel_error)) => Err(LabError::Internal(format!(
            "selfcheck failed ({check_error}); client cancellation also failed ({cancel_error})"
        ))),
    }
}

fn require_selfcheck_tools(names: &[&str]) -> Result<(), LabError> {
    let missing: Vec<&str> = ["lab_status", "probe_upbit"]
        .into_iter()
        .filter(|expected| !names.contains(expected))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(LabError::BlockedEvidence(format!(
            "mcp tools/list missing expected tools: {}",
            missing.join(", ")
        )))
    }
}

fn require_tool_success(
    name: &str,
    result: rmcp::model::CallToolResult,
) -> Result<String, LabError> {
    let is_error = result.is_error.unwrap_or(false);
    let text = mcp::result_text(result);
    if is_error {
        Err(LabError::BlockedEvidence(format!(
            "mcp call {name} returned a tool error: {text}"
        )))
    } else {
        Ok(text)
    }
}

/// Generate the public typed input, ledger and result JSON Schemas.
#[expect(
    clippy::too_many_lines,
    reason = "declarative public DTO schema catalog; no repeated behavioral logic"
)]
fn run_schemas(args: &[String]) -> Result<(), LabError> {
    let out = PathBuf::from(flag_value(args, "--out").unwrap_or_else(|| "docs/schema".into()));
    std::fs::create_dir_all(&out)
        .map_err(|error| LabError::InvalidConfig(format!("create {}: {error}", out.display())))?;
    let schemas = [
        (
            "decision-analysis-tool-input",
            serde_json::to_string(
                backcraft_interface::mcp::decision_analysis_tool_input_schema().as_ref(),
            )?,
        ),
        (
            "decision-analysis-query",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DecisionAnalysisQuery
            ))?,
        ),
        (
            "decision-analysis-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DecisionAnalysisResponse
            ))?,
        ),
        (
            "recorded-decision-explanation",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::RecordedDecisionExplanation
            ))?,
        ),
        (
            "decision-preparation",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DecisionPreparation
            ))?,
        ),
        (
            "admission-deferred-fact",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AdmissionDeferredFact
            ))?,
        ),
        (
            "paper-review-tool-input",
            serde_json::to_string(
                backcraft_interface::mcp::paper_review_tool_input_schema().as_ref(),
            )?,
        ),
        (
            "paper-review-query",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperReviewQuery
            ))?,
        ),
        (
            "paper-decision-review",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperDecisionReview
            ))?,
        ),
        (
            "paper-review-audit-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperReviewAuditResponse
            ))?,
        ),
        (
            "counterfactual-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::CounterfactualReport
            ))?,
        ),
        (
            "live-order-control-request",
            schema_json(&schemars::schema_for!(
                backcraft_upbit::upbit::live_order_control::LiveOrderControlRequest
            ))?,
        ),
        (
            "live-order-control-response",
            schema_json(&schemars::schema_for!(
                backcraft_upbit::upbit::live_order_control::LiveOrderControlResponse
            ))?,
        ),
        (
            "sweep-preflight-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::SweepPreflightReport
            ))?,
        ),
        (
            "schedule-recovery-state",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ScheduleRecoveryState
            ))?,
        ),
        (
            "portfolio-result-summary",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioResultSummary,
                >
            ))?,
        ),
        (
            "portfolio-equity",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioProjectionPage<
                        backcraft_cli::contracts::PortfolioEquityPoint,
                    >,
                >
            ))?,
        ),
        (
            "portfolio-allocations",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioProjectionPage<
                        backcraft_cli::contracts::PortfolioAllocationPoint,
                    >,
                >
            ))?,
        ),
        (
            "portfolio-rebalances",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioProjectionPage<
                        backcraft_cli::contracts::PortfolioRebalancePoint,
                    >,
                >
            ))?,
        ),
        (
            "portfolio-contributions",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioContributions,
                >
            ))?,
        ),
        (
            "portfolio-regime-timeline",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioProjectionPage<
                        backcraft_cli::contracts::PortfolioRegimeTimelinePoint,
                    >,
                >
            ))?,
        ),
        (
            "portfolio-regime-summary",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioRegimeResult,
                >
            ))?,
        ),
        (
            "research-suite-action",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ResearchSuiteAction
            ))?,
        ),
        (
            "research-suite-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ResearchSuiteRequest
            ))?,
        ),
        (
            "research-suite-summary",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::SuiteSummary
            ))?,
        ),
        (
            "research-suite-case",
            schema_json(&schemars::schema_for!(backcraft_cli::contracts::SuiteCase))?,
        ),
        (
            "research-comparison-row",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::SuiteComparisonRow
            ))?,
        ),
        (
            "collection-schedule-action",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::CollectionScheduleAction
            ))?,
        ),
        (
            "collection-schedule-record",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::CollectionScheduleRecord
            ))?,
        ),
        (
            "collection-freshness",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::CollectionFreshness
            ))?,
        ),
        (
            "storage-maintenance-action",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::StorageMaintenanceAction
            ))?,
        ),
        (
            "storage-maintenance-result",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::StorageMaintenanceResult
            ))?,
        ),
        (
            "artifact-query",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ArtifactQuery
            ))?,
        ),
        (
            "artifact-query-result",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ArtifactQueryResult
            ))?,
        ),
        (
            "limit-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::LimitReport
            ))?,
        ),
        (
            "run-result-summary",
            schema_json(&schemars::schema_for!(
                backcraft_storage::storage::RunResultSummary
            ))?,
        ),
        (
            "model-cost-summary",
            schema_json(&schemars::schema_for!(
                backcraft_storage::storage::ModelCostSummary
            ))?,
        ),
        (
            "quality-issue-view",
            schema_json(&schemars::schema_for!(
                backcraft_engine::quality::QualityIssueView
            ))?,
        ),
        (
            "policy-definition",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDefinition
            ))?,
        ),
        (
            "policy-write",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyWrite
            ))?,
        ),
        (
            "policy-query",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyQuery
            ))?,
        ),
        (
            "policy-revision",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyRevision
            ))?,
        ),
        (
            "automation-session-write",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationSessionWrite
            ))?,
        ),
        (
            "automation-adoption-write",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationAdoptionWrite
            ))?,
        ),
        (
            "automation-adoption-write-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationAdoptionWriteResponse
            ))?,
        ),
        (
            "automation-adoption-approval",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationAdoptionApproval
            ))?,
        ),
        (
            "automation-capital-write",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationCapitalWrite
            ))?,
        ),
        (
            "automation-capital-write-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationCapitalWriteResponse
            ))?,
        ),
        (
            "automation-capital-allocation-projection",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationCapitalAllocationProjection
            ))?,
        ),
        (
            "automation-session-query",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationSessionQuery
            ))?,
        ),
        (
            "automation-session-view",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationSessionView
            ))?,
        ),
        (
            "automation-session-command-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationSessionCommandResponse
            ))?,
        ),
        (
            "automation-session-request-readback",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationSessionRequestReadback
            ))?,
        ),
        (
            "automation-event-page",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationEventPage
            ))?,
        ),
        (
            "automation-ledger-page",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationLedgerPage
            ))?,
        ),
        (
            "automation-decision-page",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationDecisionPage
            ))?,
        ),
        (
            "automation-decision-detail",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationDecisionDetail
            ))?,
        ),
        (
            "automation-performance-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationPerformanceReport
            ))?,
        ),
        (
            "automation-trade-episodes-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationTradeEpisodesReport
            ))?,
        ),
        (
            "automation-review-snapshot",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationReviewSnapshot
            ))?,
        ),
        (
            "automation-review-export-manifest",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationReviewExportManifest
            ))?,
        ),
        (
            "automation-review-export-chunk",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationReviewExportChunk
            ))?,
        ),
        (
            "history-query",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::HistoryQuery
            ))?,
        ),
        (
            "delete-resource",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DeleteResource
            ))?,
        ),
        (
            "delete-preview",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DeletePreview
            ))?,
        ),
        (
            "hard-delete-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::HardDeleteRequest
            ))?,
        ),
        (
            "delete-outcome",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DeleteOutcome
            ))?,
        ),
        (
            "policy-delete-preview-echo",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeletePreviewEcho
            ))?,
        ),
        (
            "policy-delete-item-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteItemRequest
            ))?,
        ),
        (
            "policy-delete-write-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteWriteRequest
            ))?,
        ),
        (
            "policy-delete-query-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteQueryRequest
            ))?,
        ),
        (
            "policy-delete-item-status",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteItemStatus
            ))?,
        ),
        (
            "policy-delete-request-state",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteRequestState
            ))?,
        ),
        (
            "policy-delete-reason-code",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteReasonCode
            ))?,
        ),
        (
            "policy-delete-remediation-code",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteRemediationCode
            ))?,
        ),
        (
            "policy-delete-effect",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteEffect
            ))?,
        ),
        (
            "policy-delete-write-error-code",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteWriteErrorCode
            ))?,
        ),
        (
            "policy-delete-write-error-detail",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteWriteErrorDetail
            ))?,
        ),
        (
            "policy-delete-write-error",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteWriteError
            ))?,
        ),
        (
            "policy-delete-item-readback",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteItemReadback
            ))?,
        ),
        (
            "policy-delete-counts",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteCounts
            ))?,
        ),
        (
            "policy-delete-readback",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteReadback
            ))?,
        ),
        (
            "candle-record",
            schema_json(&schemars::schema_for!(CandleRecord))?,
        ),
        (
            "probe-report",
            schema_json(&schemars::schema_for!(ProbeReport))?,
        ),
        (
            "probe-params",
            schema_json(&schemars::schema_for!(mcp::ProbeParams))?,
        ),
        ("market-id", schema_json(&schemars::schema_for!(MarketId))?),
        (
            "collect-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::CollectRequest
            ))?,
        ),
        (
            "dataset-snapshot",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DatasetSnapshot
            ))?,
        ),
        (
            "experiment-spec",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ExperimentSpec
            ))?,
        ),
        (
            "backtest-preflight-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::BacktestPreflightResponse
            ))?,
        ),
        (
            "kst-daily-debrief-request",
            schema_json(&schemars::schema_for!(
                backcraft_reporting::reporting::metrics::KstDailyDebriefRequest
            ))?,
        ),
        (
            "alexandria-debrief-receipt",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AlexandriaDebriefReceipt
            ))?,
        ),
        (
            "automation-account-daily-settlement",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationAccountDailySettlement
            ))?,
        ),
        (
            "debrief-receipt-import-result",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DebriefReceiptImportResult
            ))?,
        ),
        (
            "automation-operational-dashboard",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationOperationalDashboard
            ))?,
        ),
        (
            "paper-shadow-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperShadowRequest
            ))?,
        ),
        (
            "paper-shadow-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperShadowReport
            ))?,
        ),
        (
            "plan-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PlanRequest
            ))?,
        ),
        (
            "resolved-plan",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ResolvedPlan
            ))?,
        ),
        (
            "run-request",
            schema_json(&schemars::schema_for!(backcraft_cli::contracts::RunRequest))?,
        ),
        (
            "run-bundle",
            schema_json(&schemars::schema_for!(backcraft_cli::contracts::RunBundle))?,
        ),
        (
            "model-ledger",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ModelLedger
            ))?,
        ),
        (
            "evidence-import",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::EvidenceImport
            ))?,
        ),
        (
            "job-submission",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::JobSubmission
            ))?,
        ),
        (
            "job-control",
            schema_json(&schemars::schema_for!(backcraft_cli::contracts::JobControl))?,
        ),
        (
            "job-record",
            schema_json(&schemars::schema_for!(backcraft_cli::contracts::JobRecord))?,
        ),
        (
            "result-query",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ResultQuery
            ))?,
        ),
        (
            "validation-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ValidationReport
            ))?,
        ),
        (
            "artifact-ref",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ArtifactRef
            ))?,
        ),
        (
            "mcp-dataset-query",
            schema_json(&schemars::schema_for!(mcp::DatasetQueryParams))?,
        ),
        (
            "mcp-job-control",
            schema_json(&schemars::schema_for!(mcp::JobControlParams))?,
        ),
        (
            "mcp-result-query",
            schema_json(&schemars::schema_for!(mcp::ResultQueryParams))?,
        ),
        (
            "mcp-export-report",
            schema_json(&schemars::schema_for!(mcp::ExportReportParams))?,
        ),
        (
            "mcp-verify-run",
            schema_json(&schemars::schema_for!(mcp::VerifyRunParams))?,
        ),
        (
            "mcp-trading-control-request",
            schema_json(&schemars::schema_for!(
                backcraft_upbit::upbit::control::TradingControlRequest
            ))?,
        ),
        (
            "mcp-trading-control-status",
            schema_json(&schemars::schema_for!(
                backcraft_upbit::upbit::control::TradingControlStatus
            ))?,
        ),
        (
            "policy-compile-preview-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyCompilePreviewReport
            ))?,
        ),
        (
            "run-diagnostic-digest",
            schema_json(&schemars::schema_for!(
                backcraft_reporting::reporting::diagnostic_digest::RunDiagnosticDigest
            ))?,
        ),
        (
            "actionable-error-hint",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ActionableErrorHint
            ))?,
        ),
    ];
    for (name, text) in &schemas {
        std::fs::write(out.join(format!("{name}.json")), format!("{text}\n"))
            .map_err(|error| LabError::Internal(format!("write schema {name}: {error}")))?;
    }
    println!("wrote {} schemas to {}", schemas.len(), out.display());
    Ok(())
}

fn schema_json(schema: &schemars::Schema) -> Result<String, LabError> {
    serde_json::to_string_pretty(schema).map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{CallToolResult, ContentBlock};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Result<Self, Box<dyn std::error::Error>> {
            let nonce = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("backcraft-{label}-{}-{nonce}", std::process::id()));
            std::fs::create_dir_all(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ignored = std::fs::remove_dir_all(&self.0);
        }
    }

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn desktop_access_requires_exact_token_loopback_host_and_allowed_origin()
    -> Result<(), Box<dyn std::error::Error>> {
        let token = "a".repeat(64);
        assert!(validate_desktop_access_token(&token).is_ok());
        assert!(validate_desktop_access_token("short").is_err());
        assert!(validate_desktop_access_token(&"z".repeat(64)).is_err());

        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_static("127.0.0.1:8130"),
        );
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}"))?,
        );
        // Absent Origin is allowed.
        assert!(desktop_request_allowed(&headers, 8130, &token));

        // Tauri webview, Vite dev, and exact desktop loopback origins are allowed with valid Bearer.
        for allowed_origin in [
            "tauri://localhost",
            "http://tauri.localhost",
            "http://localhost:5173",
            "http://127.0.0.1:5173",
            "http://127.0.0.1:8130",
            "http://localhost:8130",
        ] {
            headers.insert(
                axum::http::header::ORIGIN,
                axum::http::HeaderValue::from_str(allowed_origin)?,
            );
            assert!(
                desktop_request_allowed(&headers, 8130, &token),
                "expected allowed desktop origin {allowed_origin}"
            );
        }

        // Arbitrary web origins and mismatched local ports must be rejected.
        for denied_origin in [
            "https://evil.example",
            "http://127.0.0.1:9999",
            "http://localhost:9999",
            "null",
        ] {
            headers.insert(
                axum::http::header::ORIGIN,
                axum::http::HeaderValue::from_str(denied_origin)?,
            );
            assert!(
                !desktop_request_allowed(&headers, 8130, &token),
                "expected denied desktop origin {denied_origin}"
            );
        }

        headers.remove(axum::http::header::ORIGIN);
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_static("example.invalid:8130"),
        );
        assert!(!desktop_request_allowed(&headers, 8130, &token));
        headers.insert(
            axum::http::header::HOST,
            axum::http::HeaderValue::from_static("localhost:8130"),
        );
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_static("Bearer wrong"),
        );
        assert!(!desktop_request_allowed(&headers, 8130, &token));
        Ok(())
    }

    #[test]
    fn public_origin_middleware_exempts_only_get_authorize_and_guards_approve_post() {
        use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, header};
        let allowed_hosts = vec!["skybackcraft.store".to_owned(), "127.0.0.1:8130".to_owned()];
        let allowed_origins = vec![
            "https://skybackcraft.store".to_owned(),
            "http://127.0.0.1:8130".to_owned(),
        ];
        let check = |method: Method, path: &str, headers: &HeaderMap| {
            public_host_origin_allowed(&method, path, headers, &allowed_hosts, &allowed_origins)
        };

        let mut foreign = HeaderMap::new();
        foreign.insert(header::HOST, HeaderValue::from_static("skybackcraft.store"));
        foreign.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert!(check(Method::GET, "/authorize", &foreign));
        assert!(!check(Method::POST, "/authorize/approve", &foreign));
        assert!(!check(Method::POST, "/authorize", &foreign));

        let mut matching = HeaderMap::new();
        matching.insert(header::HOST, HeaderValue::from_static("skybackcraft.store"));
        matching.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://skybackcraft.store"),
        );
        assert!(check(Method::POST, "/authorize/approve", &matching));

        let mut absent = HeaderMap::new();
        absent.insert(header::HOST, HeaderValue::from_static("skybackcraft.store"));
        assert!(check(Method::POST, "/authorize/approve", &absent));

        let mut null_same_origin = HeaderMap::new();
        null_same_origin.insert(header::HOST, HeaderValue::from_static("skybackcraft.store"));
        null_same_origin.insert(header::ORIGIN, HeaderValue::from_static("null"));
        assert!(!check(
            Method::POST,
            "/authorize/approve",
            &null_same_origin
        ));
        null_same_origin.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_static("cross-site"),
        );
        assert!(!check(
            Method::POST,
            "/authorize/approve",
            &null_same_origin
        ));
        null_same_origin.insert(
            HeaderName::from_static("sec-fetch-site"),
            HeaderValue::from_static("same-origin"),
        );
        assert!(check(Method::POST, "/authorize/approve", &null_same_origin));
    }

    #[test]
    fn cli_rejects_malformed_options_and_only_repeats_allow_host() {
        let malformed = [
            strings(&["--out"]),
            strings(&["--out", "one", "--out", "two"]),
            strings(&["--unknown"]),
            strings(&["stray"]),
        ];
        for args in &malformed {
            assert!(validate_args(args, &["--out"], &[], &[]).is_err());
        }

        let hosts = strings(&["--allow-host", "one", "--allow-host", "two"]);
        assert!(validate_args(&hosts, &[], &[], &["--allow-host"]).is_ok());
    }

    #[test]
    fn invalid_listener_configuration_does_not_create_research_storage()
    -> Result<(), Box<dyn std::error::Error>> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "backcraft-invalid-listener-{}-{nonce}",
            std::process::id()
        ));
        let args = vec![
            "mcp-serve".into(),
            "--public-no-auth".into(),
            "--port".into(),
            "not-a-port".into(),
            "--data-root".into(),
            root.to_string_lossy().into_owned(),
        ];
        let result = dispatch(&args);
        let storage_created = root.exists();
        if storage_created {
            std::fs::remove_dir_all(&root)?;
        }
        assert!(result.is_err());
        assert!(!storage_created, "invalid listener settings opened storage");
        Ok(())
    }

    #[test]
    fn server_auth_modes_reject_conflicts_before_runtime_effects() {
        assert!(server_auth_config(&strings(&["--public-no-auth", "--oauth"]), None).is_err());
        assert!(
            server_auth_config(
                &strings(&["--public-url", "https://skybackcraft.store"]),
                None
            )
            .is_err()
        );
        assert!(
            server_auth_config(
                &strings(&[
                    "--oauth",
                    "--public-url",
                    "https://skybackcraft.store",
                    "--allow-host",
                    "other.example",
                ]),
                Some("synthetic-owner-code-123456".into())
            )
            .is_err()
        );
        assert!(server_auth_config(&strings(&["--auth-token", "too-short"]), None).is_err());
        assert!(matches!(
            server_auth_config(&strings(&["--auth-token", "long-enough-secret"]), None),
            Ok(ServerAuth::Bearer(_))
        ));
        assert!(
            McpServeConfig::parse(&strings(&["--bind", "0.0.0.0", "--allow-network-bind",]))
                .is_err()
        );
        assert!(
            McpServeConfig::parse(&strings(&[
                "--bind",
                "0.0.0.0",
                "--allow-network-bind",
                "--public-no-auth",
                "--data-root",
                "isolated-public-test-root",
            ]))
            .is_ok()
        );
    }

    #[test]
    fn oauth_client_registry_file_is_optional_and_fails_closed()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempRoot::new("oauth-client-registry")?;
        assert!(read_oauth_client_registry(&temporary.0)?.is_none());

        let registry_path = temporary.0.join("oauth-clients.json");
        std::fs::write(
            &registry_path,
            serde_json::json!({
                "issuer": "https://fixture.invalid",
                "clients": [{
                    "client_id": "8F0StuL0EU12ERL2cVoTZW0ZrvGYB0MJ",
                    "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
                    "client_name": "ChatGPT"
                }]
            })
            .to_string(),
        )?;
        let registry = read_oauth_client_registry(&temporary.0)?
            .ok_or("present oauth-clients.json was ignored")?;
        assert_eq!(registry.issuer, "https://fixture.invalid");
        assert_eq!(registry.clients.len(), 1);

        std::fs::write(&registry_path, b"{")?;
        assert!(read_oauth_client_registry(&temporary.0).is_err());
        std::fs::remove_file(&registry_path)?;
        std::fs::create_dir(&registry_path)?;
        assert!(read_oauth_client_registry(&temporary.0).is_err());
        Ok(())
    }

    #[test]
    fn trading_operator_flags_fail_closed_before_storage_open()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempRoot::new("trading-operator-config")?;
        for flags in [
            vec!["--trading-mcp"],
            vec!["--allow-live-orders"],
            vec!["--live-order-control"],
            vec!["--live-order-control", "--allow-live-orders"],
            vec!["--live-order-control", "--public-no-auth"],
            vec!["--trading-mcp", "--auth-token", "long-enough-secret"],
            vec!["--trading-mcp", "--public-no-auth"],
            vec!["--desktop-port", "0"],
        ] {
            let root = temporary.0.join("unopened");
            let mut args = strings(&["mcp-serve", "--data-root"]);
            args.push(root.to_string_lossy().into_owned());
            args.extend(strings(&flags));
            assert!(dispatch(&args).is_err());
            assert!(!root.exists(), "invalid financial exposure opened storage");
        }
        // Retired setup-gui subcommand must be rejected as an unknown command.
        assert!(dispatch(&strings(&["setup-gui"])).is_err());
        let default_config =
            McpServeConfig::parse(&strings(&["--auth-token", "long-enough-secret"]))?;
        assert!(!default_config.trading_mcp);
        assert!(!default_config.live_order_control);
        assert!(!default_config.live_policy.is_enabled());
        assert_eq!(default_config.port, 8130);
        // Port 0 binds a port the system assigns.
        assert_eq!(McpServeConfig::parse(&strings(&["--port", "0"]))?.port, 0);
        Ok(())
    }

    #[test]
    fn trading_operator_config_child() -> Result<(), Box<dyn std::error::Error>> {
        if std::env::var_os("SKY_TEST_TRADING_OPERATOR_CONFIG").is_none() {
            return Ok(());
        }
        let temporary = TempRoot::new("trading-operator-client-registry")?;
        let registry_path = temporary.0.join("oauth-clients.json");
        std::fs::write(
            &registry_path,
            serde_json::json!({
                "issuer": "https://fixture.invalid",
                "clients": [{
                    "client_id": "8F0StuL0EU12ERL2cVoTZW0ZrvGYB0MJ",
                    "redirect_uris": ["https://chatgpt.com/connector_platform_oauth_redirect"],
                    "client_name": "ChatGPT"
                }]
            })
            .to_string(),
        )?;
        let mut args = strings(&[
            "--oauth",
            "--public-url",
            "https://fixture.invalid",
            "--allow-host",
            "fixture.invalid",
            "--trading-mcp",
        ]);
        args.extend(strings(&["--data-root"]));
        args.push(temporary.0.to_string_lossy().into_owned());
        let read_control_only = McpServeConfig::parse(&args)?;
        assert!(read_control_only.trading_mcp);
        assert!(!read_control_only.live_policy.is_enabled());
        assert!(!read_control_only.live_order_control);
        assert!(matches!(read_control_only.auth, ServerAuth::OAuth(_)));
        args.push("--live-order-control".into());
        let managed = McpServeConfig::parse(&args)?;
        assert!(managed.live_order_control);
        assert!(
            managed.live_policy.is_enabled(),
            "managed ceiling requires an independent OFF gate"
        );
        std::fs::write(&registry_path, b"{")?;
        assert!(McpServeConfig::parse(&args).is_err());
        Ok(())
    }

    #[test]
    fn operator_config_requires_separate_explicit_live_opt_in()
    -> Result<(), Box<dyn std::error::Error>> {
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "tests::trading_operator_config_child",
                "--nocapture",
            ])
            .env_clear()
            .env("SKY_TEST_TRADING_OPERATOR_CONFIG", "1")
            .env("BACKCRAFT_OAUTH_OWNER_CODE", "synthetic-owner-code-123456")
            .output()?;
        assert!(
            output.status.success(),
            "synthetic operator config failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        Ok(())
    }

    #[test]
    fn desktop_bootstrap_child() -> Result<(), Box<dyn std::error::Error>> {
        let Ok(case) = std::env::var("SKY_TEST_BOOTSTRAP") else {
            return Ok(());
        };
        let mut args = strings(&["--data-root", "isolated"]);
        if case != "merged" {
            args.extend(strings(&["--desktop-port", "0"]));
        }
        if case == "network" {
            args.extend(strings(&["--bind", "0.0.0.0", "--allow-network-bind"]));
        }
        if case == "public" {
            args.push("--public-no-auth".into());
        } else {
            args.extend(strings(&[
                "--oauth",
                "--public-url",
                "https://fixture.invalid",
                "--allow-host",
                "fixture.invalid",
            ]));
        }
        let parsed = McpServeConfig::parse(&args);
        if matches!(case.as_str(), "public" | "oauth" | "keys") {
            let mut config = parsed?;
            assert_eq!(config.desktop_access_token, Some("a".repeat(64)));
            assert_eq!(
                matches!(config.auth, ServerAuth::OAuth(_)),
                case != "public"
            );
            let (service, _) = config
                .private_exchange()?
                .ok_or("missing desktop service")?;
            assert_eq!(service.client().is_live(), case == "keys");
        } else {
            let Err(error) = parsed else {
                return Err("invalid desktop bootstrap was accepted".into());
            };
            for secret in ["a".repeat(64), "b".repeat(64), "C".repeat(64)] {
                assert!(!error.to_string().contains(&secret));
            }
        }
        Ok(())
    }

    #[test]
    fn desktop_bootstrap_consumes_only_the_expected_prefix_and_rejects_mixed_sources()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write as _;
        use std::process::Command;

        let root = TempRoot::new("desktop-bootstrap")?;
        let marker = "SKY_BACKCRAFT_DESKTOP_BOOTSTRAP";
        let source = "SKY_BACKCRAFT_UPBIT_SOURCE";
        let token = "a".repeat(64);
        let prefix = format!("{token}{}", "b".repeat(64));
        for case in [
            "public",
            "oauth",
            "keys",
            "bad-token",
            "bad-owner",
            "short",
            "trailing",
            "marker",
            "source",
            "absent-source",
            "merged",
            "network",
            "env-token",
            "env-owner",
            "file",
        ] {
            let mut command = Command::new(std::env::current_exe()?);
            command
                .args(["--exact", "tests::desktop_bootstrap_child", "--nocapture"])
                .current_dir(&root.0)
                .env_clear()
                .env("SKY_TEST_BOOTSTRAP", case)
                .env(marker, "stdin-v1")
                .env(source, "disabled");
            match case {
                "marker" => command.env(marker, "bad"),
                "source" => command.env(source, "unknown"),
                "keys" => command.env(source, "stdin"),
                "absent-source" => command.env_remove(source),
                "env-token" => command.env("SERVICE_DESKTOP_ACCESS_TOKEN", &token),
                "env-owner" => command.env("BACKCRAFT_OAUTH_OWNER_CODE", &token),
                "file" => {
                    let path = root.0.join("synthetic-prefix");
                    std::fs::write(&path, &prefix)?;
                    command.stdin(std::fs::File::open(path)?)
                }
                _ => &mut command,
            };
            let frame = match case {
                "keys" => format!(
                    "{prefix}{}\n{}\n{}\n",
                    "d".repeat(32),
                    "e".repeat(32),
                    "f".repeat(64)
                ),
                "bad-token" => format!("{}{}", "C".repeat(64), "b".repeat(64)),
                "bad-owner" => format!("{token}{}", "C".repeat(64)),
                "short" => prefix[..127].to_owned(),
                "trailing" => format!("{prefix}\n"),
                "public" => token.clone(),
                _ => prefix.clone(),
            };
            if case != "file" {
                // No race with a child refusing malformed metadata before
                // the parent writes its short synthetic frame.
                let (reader, mut writer) = std::io::pipe()?;
                writer.write_all(frame.as_bytes())?;
                command.stdin(reader);
            }
            let output = command.output()?;
            assert!(
                output.status.success(),
                "{case}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
        Ok(())
    }

    #[test]
    fn desktop_upbit_source_child() -> Result<(), Box<dyn std::error::Error>> {
        let Ok(case) = std::env::var("SKY_TEST_UPBIT_PIPE") else {
            return Ok(());
        };
        let mut args = strings(&[
            "--oauth",
            "--public-url",
            "https://fixture.invalid",
            "--allow-host",
            "fixture.invalid",
        ]);
        if case == "registered" {
            // Both refusals happen before consuming the one-shot frame.
            assert!(McpServeConfig::parse(&args)?.private_exchange().is_err());
            assert!(
                McpServeConfig::parse(&strings(&[
                    "--desktop-port",
                    "0",
                    "--public-no-auth",
                    "--data-root",
                    "public",
                ]))?
                .private_exchange()
                .is_err()
            );
        }
        args.extend(strings(&["--desktop-port", "0"]));
        if case != "read-only" {
            args.push("--live-order-control".into());
        }
        let mut config = McpServeConfig::parse(&args)?;
        match case.as_str() {
            "registered" | "disabled" => {
                let (service, controllers) = config.private_exchange()?.ok_or("desktop service")?;
                assert_eq!(service.client().is_live(), case == "registered");
                assert!(
                    !controllers
                        .send()
                        .ok_or("send controller")?
                        .gate()
                        .is_enabled()
                );
                if case == "disabled" {
                    args.push("--trading-mcp".into());
                    assert!(McpServeConfig::parse(&args)?.private_exchange().is_err());
                }
            }
            "read-only" => {
                let (service, controllers) = config.private_exchange()?.ok_or("desktop service")?;
                assert!(service.client().is_live());
                assert!(!service.live_execution_policy().is_enabled());
                assert!(controllers.send().is_none());
            }
            _ => {
                let Err(error) = config.private_exchange() else {
                    return Err("bad desktop input silently selected another source".into());
                };
                assert!(!error.to_string().contains("invalid-value"));
                let expected = if case == "malformed" {
                    "invalid desktop Upbit credential payload"
                } else {
                    "unknown desktop Upbit source"
                };
                assert!(error.to_string().contains(expected));
            }
        }
        Ok(())
    }

    #[test]
    fn desktop_upbit_source_preempts_environment_and_never_downgrades_bad_input()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::Write as _;
        let temporary = TempRoot::new("desktop-credentials")?;
        std::fs::write(temporary.0.join(".env"), b"not credentials")?;
        for (case, mode) in [
            ("registered", "stdin"),
            ("read-only", "stdin"),
            ("malformed", "stdin"),
            ("disabled", "disabled"),
            ("unknown", "invalid-value"),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe()?)
                .args([
                    "--exact",
                    "tests::desktop_upbit_source_child",
                    "--nocapture",
                ])
                .current_dir(&temporary.0)
                .env_clear()
                .env("SKY_TEST_UPBIT_PIPE", case)
                .env("SKY_BACKCRAFT_UPBIT_SOURCE", mode)
                .env("SERVICE_DESKTOP_ACCESS_TOKEN", "a".repeat(64))
                .env("BACKCRAFT_OAUTH_OWNER_CODE", "synthetic-owner-code-123456")
                // A partial legacy pair would force normal CLI discovery to fail.
                .env("SERVICE_UPBIT_PRIVATE_ACCESS_KEY", "synthetic-partial")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            if mode == "stdin" {
                let mut pipe = child.stdin.take().ok_or("missing pipe")?;
                if case == "malformed" {
                    pipe.write_all(b"invalid-value\n")?;
                } else {
                    writeln!(
                        pipe,
                        "{}\n{}\n{}",
                        "a".repeat(32),
                        "b".repeat(32),
                        "c".repeat(64)
                    )?;
                }
            }
            let output = child.wait_with_output()?;
            assert!(
                output.status.success(),
                "{case}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        }
        Ok(())
    }

    #[test]
    fn managed_desktop_config_child() -> Result<(), Box<dyn std::error::Error>> {
        if std::env::var_os("SKY_TEST_MANAGED_DESKTOP_CONFIG").is_none() {
            return Ok(());
        }
        let config =
            McpServeConfig::parse(&strings(&["--live-order-control", "--desktop-port", "0"]))?;
        assert!(config.live_order_control);
        assert_eq!(config.desktop_port, Some(0));
        assert!(!config.trading_mcp);
        assert!(config.desktop_access_token.is_some());
        assert!(
            McpServeConfig::parse(&strings(&["--port", "8130", "--desktop-port", "8130"])).is_err()
        );
        assert!(
            McpServeConfig::parse(&strings(&[
                "--live-order-control",
                "--auth-token",
                "long-enough-secret"
            ]))
            .is_err()
        );
        assert!(
            McpServeConfig::parse(&strings(&[
                "--live-order-control",
                "--public-no-auth",
                "--data-root",
                "unused"
            ]))
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn managed_mode_requires_trusted_transport() -> Result<(), Box<dyn std::error::Error>> {
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "tests::managed_desktop_config_child",
                "--nocapture",
            ])
            .env_clear()
            .env("SKY_TEST_MANAGED_DESKTOP_CONFIG", "1")
            .env("SERVICE_DESKTOP_ACCESS_TOKEN", "a".repeat(64))
            .output()?;
        assert!(
            output.status.success(),
            "managed config failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        Ok(())
    }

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
                    offset: 0,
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
                "tests::readonly_research_cli_child",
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
        let value =
            owner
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

    #[test]
    fn selfcheck_requires_expected_tools_and_successful_results() {
        assert!(require_selfcheck_tools(&["lab_status"]).is_err());
        assert!(require_selfcheck_tools(&["probe_upbit", "lab_status"]).is_ok());

        let failed = CallToolResult::error(vec![ContentBlock::text("typed failure")]);
        assert!(require_tool_success("probe_upbit", failed).is_err());
        let succeeded = CallToolResult::success(vec![ContentBlock::text("ok")]);
        assert!(matches!(
            require_tool_success("probe_upbit", succeeded).as_deref(),
            Ok("ok")
        ));
    }

    #[test]
    fn cli_gate_requires_exact_token_loopback_port_host_and_no_origin()
    -> Result<(), Box<dyn std::error::Error>> {
        use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

        let token = "d".repeat(64);
        let request = |host: &str, authorization: Option<String>, origin: Option<&str>| {
            let mut headers = HeaderMap::new();
            headers.insert(header::HOST, HeaderValue::from_str(host)?);
            if let Some(value) = authorization {
                headers.insert(header::AUTHORIZATION, HeaderValue::from_str(&value)?);
            }
            if let Some(value) = origin {
                headers.insert(header::ORIGIN, HeaderValue::from_str(value)?);
            }
            Ok::<_, axum::http::header::InvalidHeaderValue>(headers)
        };
        let bearer = || Some(format!("Bearer {token}"));
        for host in ["127.0.0.1:41000", "localhost:41000", "[::1]:41000"] {
            assert_eq!(
                cli_request_rejection(&request(host, bearer(), None)?, 41_000, &token),
                None
            );
        }
        for (authorization, expected) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some("Bearer wrong".to_owned()), StatusCode::UNAUTHORIZED),
            (
                Some(format!("Bearer {}", "e".repeat(64))),
                StatusCode::UNAUTHORIZED,
            ),
            (Some(format!("Basic {token}")), StatusCode::UNAUTHORIZED),
        ] {
            assert_eq!(
                cli_request_rejection(
                    &request("127.0.0.1:41000", authorization, None)?,
                    41_000,
                    &token
                ),
                Some(expected)
            );
        }
        for host in [
            "127.0.0.1:41001",
            "127.0.0.1",
            "example.invalid:41000",
            "0.0.0.0:41000",
        ] {
            assert_eq!(
                cli_request_rejection(&request(host, bearer(), None)?, 41_000, &token),
                Some(StatusCode::FORBIDDEN),
                "{host}"
            );
        }
        // No Origin is acceptable on this endpoint, not even its own loopback origin.
        for origin in [
            "http://127.0.0.1:41000",
            "tauri://localhost",
            "null",
            "https://evil.example",
        ] {
            assert_eq!(
                cli_request_rejection(
                    &request("127.0.0.1:41000", bearer(), Some(origin))?,
                    41_000,
                    &token
                ),
                Some(StatusCode::FORBIDDEN),
                "{origin}"
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn cli_listener_binds_loopback_ephemeral_port_regardless_of_bind_flags()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = TempRoot::new("cli-bind")?;
        let mut args = strings(&[
            "--bind",
            "0.0.0.0",
            "--allow-network-bind",
            "--auth-token",
            "bearer-secret-1234567890",
            "--port",
            "9999",
            "--data-root",
        ]);
        args.push(root.0.display().to_string());
        let config = McpServeConfig::parse(&args)?;
        assert!(!config.bind_address.is_loopback());
        assert!(cli_endpoint_enabled(config.auth.exposure()));

        let (listener, port, published) = bind_cli_endpoint(&config.data_root).await?;
        let address = listener.local_addr()?;
        assert_eq!(
            address.ip(),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        );
        assert_eq!(address.port(), port);
        assert_ne!(port, 0);
        assert_ne!(port, config.port);
        let endpoint = backcraft_cli::cli_endpoint::CliEndpoint::load(&config.data_root)?;
        assert_eq!(endpoint.url(), format!("http://127.0.0.1:{port}/mcp"));
        published.remove()?;
        assert!(
            !config
                .data_root
                .join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME)
                .exists()
        );
        Ok(())
    }

    #[test]
    fn cli_endpoint_is_started_for_every_exposure_except_public_no_auth()
    -> Result<(), Box<dyn std::error::Error>> {
        let oauth = backcraft_interface::oauth::OAuthState::new(
            "https://skybackcraft.store",
            "owner-code-1234567890".into(),
        )
        .map_err(LabError::InvalidConfig)?;
        for (auth, enabled) in [
            (ServerAuth::None, true),
            (ServerAuth::Bearer("bearer-secret-1234567890".into()), true),
            (ServerAuth::OAuth(oauth), true),
            (ServerAuth::PublicNoAuth, false),
        ] {
            assert_eq!(cli_endpoint_enabled(auth.exposure()), enabled);
        }
        Ok(())
    }

    #[test]
    fn thin_client_data_root_prefers_flag_then_non_empty_environment_then_default()
    -> Result<(), Box<dyn std::error::Error>> {
        let temporary = TempRoot::new("cli-data-root")?;
        let local = temporary.0.join("data");
        let home = temporary.0.join("home");
        let desktop = desktop_data_root(Some(home.clone().into_os_string()))
            .ok_or("desktop root from an injected home")?;
        assert_eq!(
            desktop,
            home.join("Library/Application Support/Sky Backcraft/research")
        );
        assert_eq!(desktop_data_root(None), None);
        assert_eq!(desktop_data_root(Some(std::ffi::OsString::new())), None);
        let resolve = |flag: Option<&str>, env: Option<&str>| {
            cli_data_root(
                flag.map(str::to_owned),
                env.map(std::ffi::OsString::from),
                &local,
                Some(desktop.clone()),
            )
        };
        let publish = |root: &std::path::Path| -> std::io::Result<()> {
            std::fs::create_dir_all(root)?;
            std::fs::write(
                root.join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME),
                b"{}",
            )
        };

        // 5. Neither root has a descriptor: one error names both places.
        let error = resolve(None, Some("")).expect_err("no descriptor anywhere");
        let message = error.to_string();
        assert!(
            matches!(error, LabError::NetworkUnavailable(_)),
            "{message}"
        );
        assert!(
            message.contains("no running backcraft server owns data root"),
            "{message}"
        );
        assert!(message.contains(&local.display().to_string()), "{message}");
        assert!(
            message.contains(&desktop.display().to_string()),
            "{message}"
        );
        // Without a home only `data` was tried; `CliEndpoint::load` reports it.
        assert_eq!(cli_data_root(None, None, &local, None)?, local);

        // 4. Only the desktop root has a descriptor.
        publish(&desktop)?;
        assert_eq!(resolve(None, None)?, desktop);
        assert_eq!(shadowed_desktop_root(&local, Some(&desktop)), None);
        // 3. A server started from this directory wins over the desktop app,
        // and the passed-over desktop root is reported.
        publish(&local)?;
        assert_eq!(resolve(None, None)?, local);
        assert_eq!(
            shadowed_desktop_root(&local, Some(&desktop)),
            Some(desktop.as_path())
        );
        // 2. A non-empty environment value wins over both descriptors.
        assert_eq!(
            resolve(None, Some("/env root"))?,
            PathBuf::from("/env root")
        );
        // 1. The flag wins over everything.
        assert_eq!(
            resolve(Some("/flag root"), Some("/env root"))?,
            PathBuf::from("/flag root")
        );
        // Direct-open commands and mcp-serve keep their flag-or-default root.
        assert_eq!(data_root(&[]), PathBuf::from("data"));
        Ok(())
    }

    #[test]
    fn thin_client_output_treats_a_closed_reader_as_a_normal_end() {
        struct Failing(std::io::ErrorKind);
        impl std::io::Write for Failing {
            fn write(&mut self, _bytes: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(self.0))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        assert!(write_output(Failing(std::io::ErrorKind::BrokenPipe), "x\n").is_ok());
        assert!(write_output(Failing(std::io::ErrorKind::PermissionDenied), "x\n").is_err());
        let mut buffer = Vec::new();
        write_output(&mut buffer, "line\n").expect("buffer write");
        assert_eq!(buffer, b"line\n");
        let value = serde_json::json!({"a": [1, 2]});
        assert_eq!(
            render_json(&value, false).expect("compact"),
            "{\"a\":[1,2]}\n"
        );
        assert!(
            render_json(&value, true)
                .expect("pretty")
                .contains("\n  \"a\"")
        );
    }

    #[tokio::test]
    async fn authenticated_modes_do_not_mount_public_mcp_or_public_realtime_events()
    -> Result<(), Box<dyn std::error::Error>> {
        use rmcp::transport::streamable_http_server::StreamableHttpServerConfig;

        let root = TempRoot::new("auth-no-public-routes")?;
        let owner = DatabaseOwner::open(root.0.clone())?;
        let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
        // As `main` does before any runtime starts.
        backcraft_runtime::jobs::install_build_identity(&backcraft_cli::identity::BUILD_IDENTITY)?;
        let jobs = backcraft_runtime::jobs::JobRuntime::start(
            owner.handle(),
            upbit.clone(),
            root.0.clone(),
            None,
        )
        .await?;
        let (mock_exchange, mock_controllers) =
            backcraft_upbit::upbit::UpbitExchangeService::credential_free_mock();
        let public_exchange = ControlledExchange::new(
            &owner.handle(),
            (mock_exchange, &mock_controllers),
            &std::sync::Arc::new(
                backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?,
            ),
        );
        let oauth = backcraft_interface::oauth::OAuthState::new(
            "https://skybackcraft.store",
            "owner-code-1234567890".into(),
        )
        .map_err(LabError::InvalidConfig)?;

        for auth in [
            ServerAuth::OAuth(oauth),
            ServerAuth::Bearer("bearer-secret-1234567890".into()),
        ] {
            let cancellation = tokio_util::sync::CancellationToken::new();
            let realtime_tasks = RealtimeEventTasks::default();
            let config = StreamableHttpServerConfig::default()
                .with_legacy_session_mode(false)
                .with_json_response(true)
                .with_cancellation_token(cancellation.child_token());
            let (mcp_router, oauth_routes) = build_public_mcp_and_oauth_routers(
                &auth,
                false,
                &owner.handle(),
                &upbit,
                &jobs.service(),
                &public_exchange,
                None,
                config,
            )?;
            let realtime_router = build_public_realtime_router(
                &auth,
                &jobs.service(),
                &cancellation,
                &realtime_tasks,
            );
            let app = oauth_routes.merge(mcp_router).merge(realtime_router);
            let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let addr = tcp.local_addr()?;
            let stop = cancellation.clone();
            let server = tokio::spawn(async move {
                axum::serve(tcp, app)
                    .with_graceful_shutdown(stop.cancelled_owned())
                    .await
            });

            let client = reqwest::Client::new();
            let public_mcp_resp = client
                .post(format!("http://{addr}/public/mcp"))
                .send()
                .await?;
            assert_eq!(public_mcp_resp.status(), axum::http::StatusCode::NOT_FOUND);

            let public_sse_resp = client
                .get(format!("http://{addr}/public/realtime/events"))
                .send()
                .await?;
            assert_eq!(public_sse_resp.status(), axum::http::StatusCode::NOT_FOUND);

            // Authenticated /mcp remains mounted and demands credentials (401, not 404).
            let auth_mcp_resp = client.post(format!("http://{addr}/mcp")).send().await?;
            assert_eq!(auth_mcp_resp.status(), axum::http::StatusCode::UNAUTHORIZED);

            cancellation.cancel();
            server.await??;
            realtime_tasks.shutdown().await?;
        }

        jobs.shutdown().await?;
        owner.shutdown()?;
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one integration test saturates public TCP slots and proves isolated desktop CORS and batch APIs remain responsive"
    )]
    async fn dedicated_desktop_listener_serves_cors_and_batch_routes_under_public_saturation()
    -> Result<(), Box<dyn std::error::Error>> {
        use tokio::io::AsyncWriteExt as _;

        let root = TempRoot::new("dedicated-desktop")?;
        let owner = DatabaseOwner::open(root.0.clone())?;
        let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
        // As `main` does before any runtime starts.
        backcraft_runtime::jobs::install_build_identity(&backcraft_cli::identity::BUILD_IDENTITY)?;
        let jobs = backcraft_runtime::jobs::JobRuntime::start(
            owner.handle(),
            upbit.clone(),
            root.0.clone(),
            None,
        )
        .await?;
        let (mock_exchange, mock_controllers) =
            backcraft_upbit::upbit::UpbitExchangeService::credential_free_mock();
        let exchange = ControlledExchange::new(
            &owner.handle(),
            (mock_exchange, &mock_controllers),
            &std::sync::Arc::new(
                backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?,
            ),
        );
        let token = "b".repeat(64);
        let cancellation = tokio_util::sync::CancellationToken::new();
        let realtime_tasks = RealtimeEventTasks::default();

        // Public listener with 16 connection slots.
        let public_tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let public_listener = backcraft_interface::transport::BoundedListener::new(
            public_tcp,
            backcraft_interface::transport::TransportLimits::default(),
        );
        let public_state = public_listener.state();
        let public_addr = axum::serve::Listener::local_addr(&public_listener)?;
        let public_app = backcraft_interface::transport::apply_limits(
            axum::Router::new().route("/mcp", axum::routing::post(|| async { "ok" })),
            public_state.clone(),
        );

        // Dedicated desktop listener bound to ephemeral 127.0.0.1:0.
        let desktop_tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let desktop_port = desktop_tcp.local_addr()?.port();
        let desktop_listener = backcraft_interface::transport::BoundedListener::new(
            desktop_tcp,
            backcraft_interface::transport::TransportLimits::default(),
        );
        let desktop_state = desktop_listener.state();
        let desktop_router = build_desktop_router(
            desktop_port,
            &token,
            &owner.handle(),
            &upbit,
            &jobs.service(),
            &exchange,
            None,
            &cancellation,
            &realtime_tasks,
        );
        let desktop_app = apply_desktop_access_layer(
            backcraft_interface::transport::apply_limits(desktop_router, desktop_state.clone()),
            desktop_port,
            token.clone(),
        );

        let public_stop = cancellation.clone();
        let desktop_stop = cancellation.clone();
        let public_server = tokio::spawn(async move {
            axum::serve(public_listener, public_app)
                .with_graceful_shutdown(public_stop.cancelled_owned())
                .await
        });
        let desktop_server = tokio::spawn(async move {
            axum::serve(desktop_listener, desktop_app)
                .with_graceful_shutdown(desktop_stop.cancelled_owned())
                .await
        });

        // Saturate all 16 public connection slots.
        let mut saturated =
            Vec::with_capacity(backcraft_interface::transport::MAX_OPEN_CONNECTIONS);
        for _ in 0..backcraft_interface::transport::MAX_OPEN_CONNECTIONS {
            let mut stream = tokio::net::TcpStream::connect(public_addr).await?;
            stream.write_all(b"POST /mcp HTTP/1.1\r\n").await?;
            saturated.push(stream);
        }
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while public_state.snapshot().active_connections
            < backcraft_interface::transport::MAX_OPEN_CONNECTIONS as u64
        {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(2))
            .build()?;
        let base = format!("http://127.0.0.1:{desktop_port}");

        // 1. CORS preflight from tauri://localhost succeeds without Authorization header.
        let preflight = client
            .request(
                reqwest::Method::OPTIONS,
                format!("{base}/desktop/ui/oauth-grants"),
            )
            .header(reqwest::header::ORIGIN, "tauri://localhost")
            .send()
            .await?;
        assert_eq!(preflight.status(), axum::http::StatusCode::NO_CONTENT);
        assert_eq!(
            preflight
                .headers()
                .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("tauri://localhost")
        );

        // 2. Foreign Origin is rejected BEFORE touching transport request permits.
        let before_accepted = desktop_state.snapshot().accepted_requests;
        let denied = client
            .get(format!("{base}/desktop/ui/oauth-grants"))
            .header(reqwest::header::ORIGIN, "https://evil.example")
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await?;
        assert_eq!(denied.status(), axum::http::StatusCode::UNAUTHORIZED);
        assert_eq!(desktop_state.snapshot().accepted_requests, before_accepted);

        // 3. Authenticated Tauri GET /desktop/ui/oauth-grants succeeds immediately despite public saturation.
        let grants_resp = client
            .get(format!("{base}/desktop/ui/oauth-grants"))
            .header(reqwest::header::ORIGIN, "tauri://localhost")
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .await?;
        assert_eq!(grants_resp.status(), axum::http::StatusCode::OK);
        assert_eq!(
            grants_resp
                .headers()
                .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
                .and_then(|v| v.to_str().ok()),
            Some("tauri://localhost")
        );
        let grants_json: serde_json::Value = grants_resp.json().await?;
        assert_eq!(grants_json["oauth_enabled"], false);

        drop(saturated);
        drop(client);
        public_state.stop_admission();
        desktop_state.stop_admission();
        cancellation.cancel();
        public_server.await??;
        desktop_server.await??;
        realtime_tasks.shutdown().await?;
        jobs.shutdown().await?;
        owner.shutdown()?;
        Ok(())
    }

    /// The desktop gate is the evidence the desktop exposure's operator
    /// approval requires: a trading start that passed the real gate with the
    /// real token is acknowledged.
    #[tokio::test]
    async fn desktop_gate_attests_a_trading_start() -> Result<(), Box<dyn std::error::Error>> {
        let root = TempRoot::new("desktop-gate-start")?;
        let owner = DatabaseOwner::open(root.0.clone())?;
        let upbit = UpbitClient::new(backcraft_cli::identity::UPBIT_PUBLIC_USER_AGENT)?;
        backcraft_runtime::jobs::install_build_identity(&backcraft_cli::identity::BUILD_IDENTITY)?;
        let jobs = backcraft_runtime::jobs::JobRuntime::start(
            owner.handle(),
            upbit.clone(),
            root.0.clone(),
            None,
        )
        .await?;
        let (mock_exchange, mock_controllers) =
            backcraft_upbit::upbit::UpbitExchangeService::new_mock_with_policy_and_send_gate(
                backcraft_upbit::upbit::execution::LiveExecutionPolicy::OperatorEnabled,
            );
        let exchange = ControlledExchange::new(
            &owner.handle(),
            (mock_exchange, &mock_controllers),
            &std::sync::Arc::new(
                backcraft_runtime::control_services::OperatorApprovalIssuer::claim()?,
            ),
        );
        let token = "c".repeat(64);
        let cancellation = tokio_util::sync::CancellationToken::new();
        let realtime_tasks = RealtimeEventTasks::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let app = apply_desktop_access_layer(
            build_desktop_router(
                port,
                &token,
                &owner.handle(),
                &upbit,
                &jobs.service(),
                &exchange,
                None,
                &cancellation,
                &realtime_tasks,
            ),
            port,
            token.clone(),
        );
        let stop = cancellation.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(stop.cancelled_owned())
                .await
        });
        let client = reqwest::Client::builder().no_proxy().build()?;
        let start = client
            .post(format!("http://127.0.0.1:{port}/desktop/mcp"))
            .bearer_auth(&token)
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .json(&serde_json::json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "trading_control",
                    "arguments": {
                        "action": "start",
                        "request_id": "desktop-gate-start",
                        "expected_sequence": 0
                    }
                }
            }))
            .send()
            .await?;
        assert_eq!(start.status(), reqwest::StatusCode::OK);
        let body: serde_json::Value = start.json().await?;
        let text = body["result"]["content"][0]["text"]
            .as_str()
            .ok_or("trading_control returned no text")?;
        let control: serde_json::Value = serde_json::from_str(text)?;
        assert_eq!(control["receipt"]["outcome"], "ACKNOWLEDGED", "{control}");
        assert_eq!(control["state"], "RUNNING");

        cancellation.cancel();
        server.await??;
        realtime_tasks.shutdown().await?;
        jobs.shutdown().await?;
        owner.shutdown()?;
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "proves backcraft daily-debrief-receipt routes through a live CLI endpoint server holding the exclusive DB lock and fails closed on forged or partial receipts"
    )]
    fn daily_debrief_receipt_routes_through_running_cli_endpoint_owner_while_db_locked()
    -> Result<(), Box<dyn std::error::Error>> {
        use backcraft_cli::contracts::{
            AlexandriaDebriefReceipt, AlexandriaSessionDigest, AutomationAccountDailySettlement,
            AutomationRiskPolicy, AutomationSessionId, AutomationSessionMode,
            AutomationSessionQuery, ContentHash, DebriefSourceDigestVersion, FrozenPolicyRevision,
            PolicyId, PolicyOrigin, PolicyRevisionId, PolicyRevisionRef, QuoteAmount,
            alexandria_daily_debrief_logical_key,
        };
        use rust_decimal::Decimal;
        use std::str::FromStr as _;

        let _ = rustls::crypto::ring::default_provider().install_default();
        let root = TempRoot::new("daily-debrief-cli-owner")?;
        let data_dir = root.0.clone();

        // Seed 2 MOCK sessions before starting the server owner.
        {
            let store = backcraft_storage::storage::Store::open(&data_dir)?;
            let (_, family, definition) = backcraft_cli::contracts::builtin_policy_definitions()?
                .into_iter()
                .next()
                .ok_or("missing builtin policy")?;
            let policy = FrozenPolicyRevision {
                reference: PolicyRevisionRef {
                    policy_id: PolicyId::new("cli-owner-policy")?,
                    revision_id: PolicyRevisionId::new("cli-owner-rev")?,
                    definition_digest: ContentHash::of_value(&definition)?,
                },
                revision_number: 1,
                parent_revision_id: None,
                family,
                origin: PolicyOrigin::Builtin,
                definition,
            };
            let risk = AutomationRiskPolicy {
                activation_loss_limit_krw: None,
                hard_stop_loss_bps: None,
                reentry_cooldown_bars: None,
                max_order_notional_krw: QuoteAmount::new(Decimal::from_str("50000")?)?,
                max_daily_notional_krw: QuoteAmount::new(Decimal::from_str("500000")?)?,
                max_asset_exposure_krw: QuoteAmount::new(Decimal::from_str("100000")?)?,
                max_daily_loss_krw: QuoteAmount::new(Decimal::from_str("10000")?)?,
                max_open_orders: 2,
                max_orders_per_interval: 1,
                max_balance_age_seconds: 3_600,
                max_feed_age_seconds: 3_600,
                max_spread_bps: None,
                max_estimated_slippage_bps: None,
                max_orderbook_age_seconds: None,
                block_warning_market_entries: false,
            };
            let conn = rusqlite::Connection::open(data_dir.join("lab.sqlite"))?;
            for (sid, market) in [("cli-sess-btc", "KRW-BTC"), ("cli-sess-eth", "KRW-ETH")] {
                conn.execute(
                    "INSERT INTO automation_sessions(\
                         session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                         frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                     ) VALUES (?1,?2,'mock:upbit-default','MOCK','RUNNING',1,?3,?4,?5,'h1',?6,'{}',\
                               '2026-10-14T00:00:00Z','2026-10-14T16:00:00Z')",
                    rusqlite::params![
                        sid,
                        format!("start-{sid}"),
                        serde_json::to_string(&policy.reference)?,
                        serde_json::to_string(&policy)?,
                        market,
                        serde_json::to_string(&risk)?,
                    ],
                )?;
            }
            drop(conn);
            store.close()?;
        }

        // Start a real server owner holding the exclusive DatabaseOwner lock and publishing `.cli-endpoint.json`.
        let (ready_tx, ready_rx) =
            std::sync::mpsc::channel::<Result<AutomationAccountDailySettlement, String>>();
        let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
        let server_root = data_dir.clone();
        let server_thread = std::thread::spawn(move || -> Result<(), String> {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| error.to_string())?;
            rt.block_on(async move {
                let owner = DatabaseOwner::open(server_root.clone()).map_err(|e| e.to_string())?;
                let upbit = UpbitClient::synthetic_local("http://127.0.0.1:9")
                    .map_err(|e| e.to_string())?;
                let jobs = backcraft_runtime::jobs::JobRuntime::start(
                    owner.handle(),
                    upbit.clone(),
                    server_root.clone(),
                    None,
                )
                .await
                .map_err(|e| e.to_string())?;
                let issuer = std::sync::Arc::new(
                    backcraft_runtime::control_services::OperatorApprovalIssuer::claim()
                        .map_err(|e| e.to_string())?,
                );
                let (exchange, controllers) = UpbitExchangeService::credential_free_mock();
                let controlled =
                    ControlledExchange::new(&owner.handle(), (exchange, &controllers), &issuer);
                let (listener, port, published) = bind_cli_endpoint(&server_root)
                    .await
                    .map_err(|e| e.to_string())?;
                let token: std::sync::Arc<str> = std::sync::Arc::from(published.token());
                let cancellation = tokio_util::sync::CancellationToken::new();
                let app = apply_cli_access_layer(
                    build_cli_router(
                        port,
                        &owner.handle(),
                        &upbit,
                        &jobs.service(),
                        &controlled,
                        &cancellation,
                    ),
                    port,
                    token,
                );
                let cancel_serve = cancellation.clone();
                let server = tokio::spawn(async move {
                    axum::serve(listener, app)
                        .with_graceful_shutdown(cancel_serve.cancelled_owned())
                        .await
                });
                let settlement_raw = jobs
                    .service()
                    .automation_session_query(AutomationSessionQuery::DailySettlement {
                        account_identity: "mock:upbit-default".into(),
                        mode: AutomationSessionMode::Mock,
                        kst_date: Some("2026-10-14".into()),
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                let settlement: AutomationAccountDailySettlement =
                    serde_json::from_value(settlement_raw).map_err(|e| e.to_string())?;
                let _ = ready_tx.send(Ok(settlement));
                let _ = stop_rx.await;
                cancellation.cancel();
                let _ = server.await;
                published.remove().map_err(|e| e.to_string())?;
                jobs.shutdown().await.map_err(|e| e.to_string())?;
                owner.shutdown().map_err(|e| e.to_string())?;
                Ok(())
            })
        });

        let settlement = ready_rx.recv()?.map_err(LabError::Internal)?;
        assert!(
            data_dir
                .join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME)
                .exists()
        );
        // Confirm direct DB open fails while the server holds the exclusive owner lock!
        assert!(DatabaseOwner::open(data_dir.clone()).is_err());

        let options = vec!["--data-root".to_owned(), data_dir.display().to_string()];
        let logical_key = alexandria_daily_debrief_logical_key("mock:upbit-default", "2026-10-14")?;
        let now = UtcTimestamp::now();

        // 1. Forged digest is rejected fail-closed through the running CLI endpoint server.
        let forged = AlexandriaDebriefReceipt {
            mode: AutomationSessionMode::Mock,
            account_identity: "mock:upbit-default".into(),
            kst_date: "2026-10-14".into(),
            logical_key: logical_key.clone(),
            source_digest: ContentHash::of_bytes(b"forged digest"),
            source_digest_version: Some(DebriefSourceDigestVersion::AccountCompositeV1),
            session_digests: Vec::new(),
            supersedes_source_digest: None,
            note_id: "alex-cli-owner-note".into(),
            note_content_hash: ContentHash::of_bytes(b"forged note"),
            canonical_identity_resolved: Some(true),
            source_readable: Some(true),
            indexed: Some(true),
            duplicate_safe: Some(true),
            vector_indexed: None,
            graph_linked: None,
            temporal_linked: None,
            provider_verified_at_utc: Some(now),
            observed_at_utc: now,
        };
        assert!(execute_daily_debrief_receipt(&options, forged.clone()).is_err());

        // 2. Partial session coverage (1 of 2 sessions) is rejected fail-closed through the server.
        let partial = AlexandriaDebriefReceipt {
            source_digest: settlement.sessions[0].source_digest.clone(),
            source_digest_version: Some(settlement.sessions[0].source_digest_version),
            session_digests: vec![AlexandriaSessionDigest {
                session_id: AutomationSessionId::new("cli-sess-btc")?,
                source_digest: settlement.sessions[0].source_digest.clone(),
                source_digest_version: Some(settlement.sessions[0].source_digest_version),
            }],
            ..forged.clone()
        };
        assert!(execute_daily_debrief_receipt(&options, partial).is_err());

        // 3. Valid composite receipt succeeds while the server owns the SQLite DB lock!
        let valid = AlexandriaDebriefReceipt {
            source_digest: settlement.source_digest.clone(),
            source_digest_version: Some(DebriefSourceDigestVersion::AccountCompositeV1),
            session_digests: settlement
                .sessions
                .iter()
                .map(|item| AlexandriaSessionDigest {
                    session_id: item.session_id.clone(),
                    source_digest: item.source_digest.clone(),
                    source_digest_version: Some(item.source_digest_version),
                })
                .collect(),
            note_content_hash: ContentHash::of_bytes(b"valid composite note"),
            ..forged.clone()
        };
        let first = execute_daily_debrief_receipt(&options, valid.clone())?;
        assert_eq!(first["stored"], true);
        assert_eq!(first["session_count"], 2);
        assert_eq!(first["logical_key"], logical_key);

        // 4. Re-importing the exact same receipt through the server is idempotent (`stored: false`).
        let second = execute_daily_debrief_receipt(&options, valid)?;
        assert_eq!(second["stored"], false);

        // Shut down the server (removing `.cli-endpoint.json`) and verify offline fallback also rejects forged digests.
        let _ = stop_tx.send(());
        server_thread
            .join()
            .map_err(|_| "server thread panicked")?
            .map_err(LabError::Internal)?;
        assert!(
            !data_dir
                .join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME)
                .exists()
        );
        assert!(execute_daily_debrief_receipt(&options, forged).is_err());

        Ok(())
    }
}
