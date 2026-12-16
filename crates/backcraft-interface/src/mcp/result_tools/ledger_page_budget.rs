//! Fits a `result_query` ledger page into the transport response byte cap.
//!
//! Large records, such as signals carrying a policy trace, can make a page of
//! an accepted size exceed the HTTP response cap, which the transport answers
//! with HTTP 500. Like the equity chart, the page degrades explicitly instead:
//! it keeps the longest record prefix that fits, says `BYTE_BUDGET` in
//! `truncated_reason`, and its `next_cursor` resumes at the first record left
//! out. A single record that cannot fit is refused; no partial record is sent,
//! but the refusal names the record (offset, `context`, encoded size) and
//! carries `skip_cursor`, the cursor of the record after it, so a reader can
//! continue past it.

use crate::contracts::{LabError, ModelId};
use crate::mcp::tool_result::{public_error_text, text_result};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, ContentBlock},
};

/// Room left in the transport cap for the JSON-RPC envelope, request id and
/// stream framing around the tool result.
pub(super) const ENVELOPE_RESERVE_BYTES: usize = 4 * 1024;

/// `truncated_reason` of a page cut short by the response byte budget.
const BYTE_BUDGET_TRUNCATION: &str = "BYTE_BUDGET";

/// Return a projected ledger page `{"section", "page"}` as a tool result
/// whose encoding is at most `max_result_bytes`. `start_offset` is the
/// page's first record offset and `model_id` the model it was read for.
pub(super) fn ledger_page_result(
    value: &serde_json::Value,
    start_offset: u64,
    model_id: &ModelId,
    max_result_bytes: usize,
) -> Result<CallToolResult, McpError> {
    let full = text_result(value)?;
    if encoded_len(&full)? <= max_result_bytes {
        return Ok(full);
    }
    let record_count = value["page"]["records"].as_array().map_or(0, Vec::len);
    // Largest kept count whose result fits; the encoding grows with it.
    let (mut fits, mut over) = (0_usize, record_count);
    let mut best = None;
    while over - fits > 1 {
        let middle = fits + (over - fits) / 2;
        let result = text_result(&cut(value, middle, start_offset, model_id)?)?;
        if encoded_len(&result)? <= max_result_bytes {
            fits = middle;
            best = Some(result);
        } else {
            over = middle;
        }
    }
    if let Some(result) = best {
        return Ok(result);
    }
    oversized_record_error(value, start_offset, model_id, max_result_bytes)
}

/// The refusal for a first record that cannot fit on its own: names it and
/// gives the cursor that resumes after it.
fn oversized_record_error(
    value: &serde_json::Value,
    start_offset: u64,
    model_id: &ModelId,
    max_result_bytes: usize,
) -> Result<CallToolResult, McpError> {
    let section = value["section"].as_str().unwrap_or("ledger");
    let record = &value["page"]["records"][0];
    let record_bytes = serde_json::to_vec(record)
        .map_err(|_| McpError::internal_error("serialize ledger record", None))?
        .len();
    let skip_offset = start_offset
        .checked_add(1)
        .ok_or_else(|| McpError::internal_error("ledger cursor overflow", None))?;
    let skip_cursor = serde_json::json!({"model_id": model_id.as_str(), "offset": skip_offset});
    let error = LabError::ResourceLimit(format!(
        "one {section} record at offset {start_offset} ({record_bytes} bytes encoded) exceeds \
         the {max_result_bytes}-byte response budget on its own; it cannot be returned through \
         result_query; resume after it with cursor {skip_cursor}"
    ));
    let mut hint = error.actionable_hint();
    hint.offending_field = Some(format!("{section}[{start_offset}]"));
    hint.requested = Some(format!("{record_bytes} bytes"));
    hint.allowed = Some(format!("{max_result_bytes} bytes"));
    hint.minimal_fix_hint =
        "repeat the query with skip_cursor as cursor to continue after this record".into();
    let mut structured = serde_json::to_value(hint)
        .map_err(|_| McpError::internal_error("serialize ledger hint", None))?;
    structured["skip_cursor"] = skip_cursor;
    structured["record"] = serde_json::json!({
        "section": section,
        "offset": start_offset,
        "context": record.get("context").cloned().unwrap_or(serde_json::Value::Null),
        "encoded_bytes": record_bytes,
    });
    let mut result = CallToolResult::error(vec![ContentBlock::text(public_error_text(&error))]);
    result.structured_content = Some(structured);
    Ok(result)
}

/// `value` with only its first `kept` records, marked as cut by the budget.
fn cut(
    value: &serde_json::Value,
    kept: usize,
    start_offset: u64,
    model_id: &ModelId,
) -> Result<serde_json::Value, McpError> {
    let mut value = value.clone();
    let page = &mut value["page"];
    if let Some(records) = page["records"].as_array_mut() {
        records.truncate(kept);
    }
    let kept = u64::try_from(kept)
        .map_err(|_| McpError::internal_error("ledger page count exceeds u64", None))?;
    let next_offset = start_offset
        .checked_add(kept)
        .ok_or_else(|| McpError::internal_error("ledger cursor overflow", None))?;
    page["returned_count"] = kept.into();
    page["next_cursor"] = serde_json::json!({
        "model_id": model_id.as_str(),
        "offset": next_offset,
    });
    page["truncated_reason"] = BYTE_BUDGET_TRUNCATION.into();
    Ok(value)
}

fn encoded_len(result: &CallToolResult) -> Result<usize, McpError> {
    serde_json::to_vec(result)
        .map(|encoded| encoded.len())
        .map_err(|_| McpError::internal_error("serialize ledger page result", None))
}

#[cfg(test)]
mod tests;
