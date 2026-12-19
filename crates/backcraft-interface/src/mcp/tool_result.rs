//! Argument parsing and the mapping of lab outcomes onto MCP tool results and
//! protocol errors, shared by every tool group.

use crate::contracts::{
    LabError, McpDiagnosticError, argument_parse_hint, conflicting_legacy_input, cursor_conflict,
};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, ContentBlock, JsonObject, MetaObject},
};
use serde::{Serialize, de::DeserializeOwned};

/// Deserialize `tool`'s arguments. A failure carries the `CONTRACT_PARSE` hint:
/// the field the parser names and the schema command for the request's action.
/// A request that sends `cursor` together with its legacy paging input is refused
/// here, before any handler or database call, as `invalid_params` like a bad limit.
pub(super) fn parse_arguments<T: DeserializeOwned>(
    tool: &str,
    arguments: JsonObject,
) -> Result<T, McpError> {
    // `kind` selects the action only where it is the tool's tag; elsewhere it is data.
    let tag_keys: &[&str] = if tool == "resource_delete_preview" {
        &["kind"]
    } else {
        &["action"]
    };
    let action = tag_keys.iter().copied().find_map(|key| {
        let value = arguments.get(key)?.as_str()?;
        Some((key, value.to_owned()))
    });
    let conflict = conflicting_legacy_input(&arguments);
    let parsed = serde_json::from_value(serde_json::Value::Object(arguments)).map_err(|error| {
        let message = error.to_string();
        // A mistyped action has no schema of its own: point at the tool and the tag.
        let unknown_action = action
            .as_ref()
            .filter(|(_, value)| message.contains(&format!("unknown variant `{value}`")));
        let mut hint = argument_parse_hint(
            &message,
            tool,
            action
                .as_ref()
                .filter(|_| unknown_action.is_none())
                .map(|(_, value)| value.as_str()),
        );
        if let Some((key, _)) = unknown_action {
            hint.offending_field = Some((*key).to_owned());
        }
        McpError::invalid_params(message, serde_json::to_value(hint).ok())
    })?;
    match conflict {
        Some(legacy) => Err(invalid_params(&cursor_conflict(legacy))),
        None => Ok(parsed),
    }
}

/// Protocol `invalid_params` error. Its data is the actionable hint; a request
/// limit keeps its report fields at the top level and adds the same hint as
/// `hint`, as the tool-error path does.
pub(super) fn invalid_params(error: &LabError) -> McpError {
    let details = match error {
        LabError::RequestLimit(report) => serde_json::to_value(report).ok().map(|mut value| {
            if let (Some(object), Ok(hint)) = (
                value.as_object_mut(),
                serde_json::to_value(error.actionable_hint()),
            ) {
                object.insert("hint".to_owned(), hint);
            }
            value
        }),
        _ => serde_json::to_value(error.actionable_hint()).ok(),
    };
    McpError::invalid_params(error.to_string(), details)
}

pub(super) fn public_error_text(error: &LabError) -> String {
    match error {
        LabError::Internal(_) => "INTERNAL: operation failed".to_owned(),
        LabError::DataCorrupt(_) => "DATA_CORRUPT: stored data failed integrity checks".to_owned(),
        LabError::NetworkUnavailable(_) => {
            "NETWORK_UNAVAILABLE: Upbit public data request failed".to_owned()
        }
        LabError::OutcomeUnknown(_) => {
            "OUTCOME_UNKNOWN: admitted storage outcome requires durable ID read-back".to_owned()
        }
        _ => error.to_string().chars().take(1_024).collect(),
    }
}

pub(super) fn tool_error(error: &LabError) -> Result<CallToolResult, McpError> {
    if let LabError::RequestLimit(report) = error {
        let text = serde_json::to_string(&serde_json::json!({
            "code": "RESOURCE_LIMIT",
            "details": report,
            "hint": error.actionable_hint(),
        }))
        .map_err(|_| McpError::internal_error("serialize limit report", None))?;
        return Ok(CallToolResult::error(vec![ContentBlock::text(text)]));
    }
    if matches!(error, LabError::Internal(_)) {
        tracing::warn!(
            target: "backcraft::mcp",
            internal_error = %error,
            "redacting internal error at MCP boundary"
        );
        Err(McpError::internal_error(public_error_text(error), None))
    } else {
        let mut res = CallToolResult::error(vec![ContentBlock::text(public_error_text(error))]);
        res.structured_content = serde_json::to_value(error.actionable_hint()).ok();
        Ok(res)
    }
}

/// Tool error whose text is the pretty diagnostic, also carried as `_meta.diagnostic`.
pub(super) fn diagnostic_tool_error(
    diagnostic: &McpDiagnosticError,
    fallback_text: impl FnOnce() -> String,
) -> CallToolResult {
    let json_text = serde_json::to_string_pretty(diagnostic).unwrap_or_else(|_| fallback_text());
    let mut meta = MetaObject::new();
    meta.0.insert(
        "diagnostic".to_owned(),
        serde_json::to_value(diagnostic).unwrap_or_default(),
    );
    CallToolResult::error(vec![ContentBlock::text(json_text)]).with_meta(Some(meta))
}

pub(super) fn typed_tool_error(value: &impl Serialize) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|_| McpError::internal_error("serialize typed tool error", None))?;
    Ok(CallToolResult::error(vec![ContentBlock::text(text)]))
}

pub(super) fn upbit_invalid_params(msg: impl std::fmt::Display) -> McpError {
    McpError::invalid_params(msg.to_string(), None)
}

pub(super) fn text_result(value: &impl Serialize) -> Result<CallToolResult, McpError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|_| McpError::internal_error("serialize tool result", None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

pub(super) fn result_or_error<T: Serialize>(
    result: Result<T, LabError>,
) -> Result<CallToolResult, McpError> {
    match result {
        Ok(value) => text_result(&value),
        Err(error) => tool_error(&error),
    }
}

pub(super) fn validate_history_limit(limit: u32) -> Result<(), LabError> {
    crate::contracts::validate_page_limit(limit, 100)
}

/// Flatten a tool result into its text content blocks.
#[must_use]
pub fn result_text(result: CallToolResult) -> String {
    let mut text = String::new();
    for block in result.content {
        if let ContentBlock::Text(content) = block {
            text.push_str(&content.text);
        }
    }
    text
}

#[cfg(test)]
mod tests;
