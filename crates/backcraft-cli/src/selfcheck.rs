//! `mcp-selfcheck`: an MCP client round trip against a running server.

use crate::args::{flag_value, parse_count};
use backcraft_cli::contracts::{CandleInterval, LabError};
use backcraft_interface::mcp;

/// Real MCP client round trip (initialize -> tools/list -> tools/call) using
/// the official SDK client transport against a running server URL.
pub(super) async fn run_mcp_selfcheck(args: &[String]) -> Result<(), LabError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{CallToolResult, ContentBlock};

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
}
