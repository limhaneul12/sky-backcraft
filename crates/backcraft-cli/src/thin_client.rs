//! Thin clients of the server that owns a data root (`call`, `tools`, `tool-schema`,
//! and `daily-debrief-receipt` when a server runs), plus their data-root discovery.

use crate::args::{flag_flag, flag_value, read_bounded_configuration, read_config, validate_args};
use crate::runtime;
use backcraft_cli::contracts::{LabError, UtcTimestamp};
use backcraft_storage::storage::owner::DatabaseOwner;
use std::path::PathBuf;

/// `call`, `tools` and `tool-schema`: thin clients of the server that owns the
/// data root. They read only `<data-root>/.cli-endpoint.json`, never the database.
pub(super) fn run_cli_client_command(args: &[String]) -> Result<(), LabError> {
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
        "tool-schema" => (&["--action", "--data-root"], &["--pretty", "--actions"]),
        _ => (&["--data-root"], &[]),
    };
    validate_args(options, value_flags, switches, &[])?;
    let pretty = flag_flag(options, "--pretty");
    let (flag, environment, local, desktop) = discovery_inputs(options);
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
            if flag_flag(options, "--actions") {
                if flag_value(options, "--action").is_some() {
                    return Err(LabError::InvalidConfig(
                        "--actions lists every action; it cannot be combined with --action".into(),
                    ));
                }
                return write_output(
                    std::io::stdout().lock(),
                    &client::action_listing(tool, &listed.input_schema)?,
                );
            }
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
pub(super) fn execute_daily_debrief_receipt(
    options: &[String],
    receipt: backcraft_cli::contracts::AlexandriaDebriefReceipt,
) -> Result<serde_json::Value, LabError> {
    let (flag, environment, local, desktop) = discovery_inputs(options);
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
        .get("error")
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| payload.to_string(), ToOwned::to_owned)
}

/// Environment fallback for the thin-client data root, so repeated `backcraft call`
/// invocations need not repeat a long `--data-root` path.
const CLI_DATA_ROOT_ENV: &str = "BACKCRAFT_DATA_ROOT";

/// Discovery inputs: `--data-root`, a non-empty `BACKCRAFT_DATA_ROOT`, the
/// working-directory root `data` and the desktop app's root. Reports on stderr when
/// automatic discovery passes over a desktop root that also has a running server.
fn discovery_inputs(
    options: &[String],
) -> (
    Option<String>,
    Option<std::ffi::OsString>,
    &'static std::path::Path,
    Option<PathBuf>,
) {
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
    (flag, environment, local, desktop)
}

/// Whether `root` holds a CLI endpoint descriptor; its content is validated
/// later by `CliEndpoint::load`.
fn has_endpoint(root: &std::path::Path) -> bool {
    std::fs::symlink_metadata(root.join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME)).is_ok()
}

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
    desktop.filter(|desktop| has_endpoint(local) && has_endpoint(desktop))
}

/// `<support dir>/research`, where the desktop app runs its OAuth-mode server, or
/// `<support dir>/public-research`, where it runs its no-auth Local server, when
/// only that one holds an endpoint descriptor. Must stay in step with
/// `default_support_directory()` and `ConfigurationStore::new` in
/// `desktop/src-tauri/src/config.rs`: on macOS `dirs::data_local_dir()` is
/// `$HOME/Library/Application Support`, the same join that file falls back to, so
/// this derives it from `HOME` without `dirs`.
fn desktop_data_root(home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    home.filter(|home| !home.is_empty()).map(|home| {
        let support = PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Sky Backcraft");
        let research = support.join("research");
        let local = support.join("public-research");
        if !has_endpoint(&research) && has_endpoint(&local) {
            local
        } else {
            research
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::data_root;
    use crate::test_support::TempRoot;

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
        // The desktop's no-auth Local root is found when only it runs a server.
        let local_mode = home.join("Library/Application Support/Sky Backcraft/public-research");
        publish(&local_mode)?;
        let found = desktop_data_root(Some(home.clone().into_os_string()));
        assert_eq!(found.as_deref(), Some(desktop.as_path()), "research wins");
        std::fs::remove_file(desktop.join(backcraft_cli::cli_endpoint::ENDPOINT_FILE_NAME))?;
        let found = desktop_data_root(Some(home.clone().into_os_string()));
        assert_eq!(found, Some(local_mode));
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
}
