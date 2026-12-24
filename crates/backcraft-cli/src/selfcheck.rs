//! `mcp-selfcheck`: an MCP client round trip against a running server.

use crate::args::flag_value;
use backcraft_cli::contracts::LabError;
use backcraft_interface::mcp;

/// The one tool a tokenless client can call. Selfcheck sends no token, so it only passes
/// against a Local server's `/mcp`; a `--trading-mcp` `/mcp` answers 401.
const SELFCHECK_TOOL: &str = "realtime_status";

/// Real MCP client round trip (initialize -> tools/list -> tools/call) using
/// the official SDK client transport against a running server URL.
pub(super) async fn run_mcp_selfcheck(args: &[String]) -> Result<(), LabError> {
    use rmcp::model::CallToolRequestParams;

    let url = flag_value(args, "--url").unwrap_or_else(|| "http://127.0.0.1:8130/mcp".into());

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
        println!("tools/list: {}", names.join(", "));
        require_selfcheck_tool(&names)?;

        let mut params = CallToolRequestParams::default();
        params.name = SELFCHECK_TOOL.into();
        let result = client.call_tool(params).await.map_err(|error| {
            LabError::NetworkUnavailable(format!("mcp call {SELFCHECK_TOOL}: {error}"))
        })?;
        let text = require_tool_success(SELFCHECK_TOOL, result)?;
        println!("tools/call {SELFCHECK_TOOL}:\n{text}");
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

fn require_selfcheck_tool(names: &[&str]) -> Result<(), LabError> {
    if names.contains(&SELFCHECK_TOOL) {
        Ok(())
    } else {
        Err(LabError::BlockedEvidence(format!(
            "mcp tools/list does not list {SELFCHECK_TOOL}"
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
    fn selfcheck_requires_realtime_status_and_a_successful_call() {
        assert!(require_selfcheck_tool(&["realtime_status"]).is_ok());
        assert!(require_selfcheck_tool(&["lab_status", "realtime_status"]).is_ok());
        assert!(require_selfcheck_tool(&[]).is_err());
        assert!(require_selfcheck_tool(&["lab_status", "probe_upbit"]).is_err());

        let failed = CallToolResult::error(vec![ContentBlock::text("typed failure")]);
        assert!(require_tool_success("realtime_status", failed).is_err());
        let succeeded = CallToolResult::success(vec![ContentBlock::text("ok")]);
        assert!(matches!(
            require_tool_success("realtime_status", succeeded).as_deref(),
            Ok("ok")
        ));
    }
}
