//! Typed local CLI and owned runtime composition for public-data research.

mod args;
mod local_request;
mod policy_command;
mod research_command;
mod schemas;
mod selfcheck;
mod serve;
#[cfg(test)]
mod test_support;
mod thin_client;

use args::{data_root, flag_flag, flag_value, parse_count, read_config, validate_args};
use backcraft_cli::contracts::{
    CandleInterval, CollectRequest, DatasetStatus, LabError, MarketId, ProbeCount, UtcTimestamp,
};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::{DatabaseHandle, DatabaseOwner};
use local_request::{parse_local_request, run_local_request};
use policy_command::run_policy_command;
use research_command::run_research_command;
use schemas::run_schemas;
use selfcheck::run_mcp_selfcheck;
use std::path::PathBuf;
use thin_client::{execute_daily_debrief_receipt, run_cli_client_command};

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
                print_json(&serde_json::json!({
                    "dataset_id": snapshot.manifest.id,
                    "status": snapshot.manifest.status,
                    "row_count": snapshot.manifest.row_count,
                    "semantic_digest": snapshot.manifest.semantic_digest,
                    "raw_objects": snapshot.manifest.raw_objects.len(),
                    "quality_issues": snapshot.manifest.quality_issues.len(),
                    "origin": snapshot.manifest.origin,
                }))?;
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
        Some("mcp-serve") => serve::run(&args[1..]),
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

fn print_json(value: &impl serde::Serialize) -> Result<(), LabError> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// How long a `--wait` CLI command keeps polling before it requests
/// cancellation or a pause, and how often it polls.
const CLI_WAIT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1900);
const CLI_WAIT_POLL: std::time::Duration = std::time::Duration::from_millis(100);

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
    print_json(&report)
}
