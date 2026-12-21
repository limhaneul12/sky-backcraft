//! `policy-write`, `policy-query` and `history-query` against a directly opened storage owner.

use crate::args::{data_root, flag_value, read_config, validate_args};
use crate::{finish_database, print_json};
use backcraft_cli::contracts::{LabError, UtcTimestamp, page_cursor};
use backcraft_storage::storage::owner::DatabaseOwner;

pub(super) fn run_policy_command(args: &[String]) -> Result<(), LabError> {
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
                    cursor,
                    after_policy_id,
                    limit,
                }) => {
                    let cursor = page_cursor(cursor, after_policy_id, "after_policy_id")?;
                    serde_json::to_value(store.list_policies(cursor.as_ref(), limit)?)?
                }
                Request::Query(PolicyQuery::Get { reference }) => {
                    serde_json::to_value(store.load_policy_revision(&reference)?.ok_or_else(
                        || LabError::InvalidConfig("unknown policy revision".into()),
                    )?)?
                }
                Request::Query(PolicyQuery::History {
                    policy_id,
                    cursor,
                    before_revision_number,
                    limit,
                }) => {
                    let cursor =
                        page_cursor(cursor, before_revision_number, "before_revision_number")?;
                    serde_json::to_value(store.policy_history(&policy_id, cursor, limit)?)?
                }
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
