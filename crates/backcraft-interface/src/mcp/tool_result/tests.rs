use super::*;
use rmcp::model::ErrorCode;

#[test]
fn actionable_error_hint_attaches_to_mcp_tool_error_structured_content()
-> Result<(), Box<dyn std::error::Error>> {
    let err_res = tool_error(&LabError::Conflict(
        "expected parent revision mismatch".into(),
    ))?;
    assert_eq!(err_res.is_error, Some(true));
    assert!(
        err_res.meta.is_none(),
        "_meta must remain reserved for role-permission diagnostics"
    );
    let hint = err_res
        .structured_content
        .as_ref()
        .ok_or("expected structured_content error hint on tool error")?;
    assert_eq!(hint["error_code"], "CONFLICT");
    assert!(
        hint["minimal_fix_hint"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    Ok(())
}

#[test]
fn request_limit_protocol_error_carries_report_and_actionable_hint()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{LimitItem, LimitReport, RequestSize};
    let error = LabError::RequestLimit(Box::new(LimitReport::exceeded(
        RequestSize {
            evaluation_seconds: Some(40_000_000),
            ..RequestSize::default()
        },
        LimitItem::CollectionEvaluationSeconds,
        40_000_000,
        31_622_400,
        &["shorten range so end-start is at most 366 days"],
    )));
    let protocol = invalid_params(&error);
    assert_eq!(protocol.code, ErrorCode::INVALID_PARAMS);
    let data = protocol.data.ok_or("request limit data")?;
    assert!(data["exceeded"].is_object(), "{data}");
    assert_eq!(data["hint"]["error_code"], "RESOURCE_LIMIT");
    assert_eq!(data["hint"]["offending_field"], "range");
    assert_eq!(
        data["hint"],
        serde_json::to_value(error.actionable_hint())?,
        "same hint as the tool-error path"
    );
    Ok(())
}
