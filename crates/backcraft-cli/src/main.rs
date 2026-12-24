//! Typed local CLI and owned runtime composition for public-data research.

mod args;
mod mcp_stdio;
mod schemas;
mod selfcheck;
mod serve;
#[cfg(test)]
mod test_support;
mod thin_client;

use args::{data_root, flag_value, parse_count, read_config, validate_args};
use backcraft_cli::contracts::{CandleInterval, LabError, MarketId, ProbeCount};
use backcraft_market::market_data::UpbitClient;
use backcraft_storage::storage::owner::DatabaseOwner;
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
        Some("call" | "tools" | "tool-schema" | "mcp-stdio")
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
                &["--market", "--interval", "--count"],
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
            runtime()?.block_on(run_probe(market, interval, count, client))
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
        Some("mcp-serve") => serve::run(&args[1..]),
        Some("mcp-stdio") => runtime()?.block_on(mcp_stdio::run_mcp_stdio(&args[1..])),
        Some("mcp-selfcheck") => {
            validate_args(&args[1..], &["--url"], &[], &[])?;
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
            "unknown command: {other} (try: call | tools | tool-schema | mcp-stdio | mcp-serve | mcp-selfcheck | schemas)"
        ))),
    }
}

fn print_json(value: &impl serde::Serialize) -> Result<(), LabError> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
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
        "backcraft <call|tools|tool-schema|mcp-stdio|mcp-serve|mcp-selfcheck|probe|preflight|daily-debrief|daily-debrief-receipt|verify-export|replay-export|backup|restore|schemas>"
    );
    println!(
        "  call <tool> --request <json-or-toml-file | -> [--data-root data] [--pretty] # '-' reads JSON from stdin; one-line result JSON on stdout"
    );
    println!(
        "  tools [--data-root data]               # one line per tool: name, read|write|destructive, summary"
    );
    println!(
        "  tool-schema <tool> [--action <name> | --actions] [--data-root data] [--pretty] # one-line input JSON Schema; --action keeps the variant whose tag (action, kind, ...) has that value; --actions prints one `name<TAB>summary` line per variant"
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
    println!("  probe [--market KRW-BTC] [--interval h1] [--count 2]");
    println!(
        "  mcp-stdio --role <read|control> [--data-root data] # stdio-to-loopback-HTTP bridge using <data-root>/.mcp-endpoint.json"
    );
    println!(
        "  mcp-serve [--bind 127.0.0.1] [--port 8130] [--desktop-port <port>] [--data-root data]"
    );
    println!(
        "            [--max-model-events 100000..=1000000] [--max-run-events 400000..=1000000]"
    );
    println!(
        "            [--trading-mcp] [--live-order-control] # loopback role tokens (.mcp-endpoint.json) and default-OFF live effect gate"
    );
    println!(
        "  mcp-selfcheck [--url http://127.0.0.1:8130/mcp] # tokenless: calls realtime_status"
    );
    println!("  preflight --request <experiment-spec.json-or-toml>");
    println!("  daily-debrief --request <kst-evidence.json-or-toml>");
    println!(
        "  daily-debrief-receipt --request <alexandria-readback.json-or-toml> [--data-root data]"
    );
    println!("  verify-export|replay-export --directory <local-export-directory>");
    println!("  backup --destination <new-directory> [--data-root data]");
    println!("  restore --backup <backup-directory> --data-root <new-directory>");
    println!("  schemas [--out skill_backcraft/cli_skill_guide/schema]");
}

/// Real Upbit probe over the public API (stateless; never opens storage).
async fn run_probe(
    market: MarketId,
    interval: CandleInterval,
    completed_count: ProbeCount,
    client: UpbitClient,
) -> Result<(), LabError> {
    let report = backcraft_runtime::ingest::fetch_completed_candles(
        &client,
        &market,
        interval,
        completed_count,
        None,
    )
    .await?;
    print_json(&report)
}
