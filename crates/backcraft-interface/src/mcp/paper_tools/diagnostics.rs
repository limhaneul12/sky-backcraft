//! Redacted entry and completion events for paper query calls, correlated by
//! the transport request ID, recording only argument shapes.

use crate::contracts::LabError;
use crate::mcp::tool_result::{invalid_params, parse_arguments};
use rmcp::{
    ErrorData as McpError, RoleServer,
    model::{CallToolResult, JsonObject},
    service::RequestContext,
};

#[derive(Clone, Copy)]
pub(super) enum PaperQueryDiagnosticTool {
    Session,
    Review,
}

impl PaperQueryDiagnosticTool {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "paper_session_query",
            Self::Review => "paper_review_query",
        }
    }
}

#[derive(Clone, Copy)]
enum PaperQueryDiagnosticAction {
    StartOptions,
    List,
    Get,
    Events,
    ReviewEvents,
    Request,
    Decision,
    AuditRules,
    AuditIndicators,
    CompareContract,
    Counterfactual,
    Shadow,
    Other,
    Missing,
}

impl PaperQueryDiagnosticAction {
    fn from_arguments(tool: PaperQueryDiagnosticTool, arguments: &JsonObject) -> Self {
        let Some(action) = arguments.get("action") else {
            return Self::Missing;
        };
        let Some(action) = action.as_str() else {
            return Self::Other;
        };
        match (tool, action) {
            (PaperQueryDiagnosticTool::Session, "start_options") => Self::StartOptions,
            (PaperQueryDiagnosticTool::Session, "list") => Self::List,
            (PaperQueryDiagnosticTool::Session, "get") => Self::Get,
            (PaperQueryDiagnosticTool::Session, "events") => Self::Events,
            (PaperQueryDiagnosticTool::Session, "review_events") => Self::ReviewEvents,
            (PaperQueryDiagnosticTool::Session, "request") => Self::Request,
            (PaperQueryDiagnosticTool::Review, "decision") => Self::Decision,
            (PaperQueryDiagnosticTool::Review, "audit_rules") => Self::AuditRules,
            (PaperQueryDiagnosticTool::Review, "audit_indicators") => Self::AuditIndicators,
            (PaperQueryDiagnosticTool::Review, "compare_contract") => Self::CompareContract,
            (PaperQueryDiagnosticTool::Review, "counterfactual") => Self::Counterfactual,
            (PaperQueryDiagnosticTool::Review, "shadow") => Self::Shadow,
            _ => Self::Other,
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::StartOptions => "start_options",
            Self::List => "list",
            Self::Get => "get",
            Self::Events => "events",
            Self::ReviewEvents => "review_events",
            Self::Request => "request",
            Self::Decision => "decision",
            Self::AuditRules => "audit_rules",
            Self::AuditIndicators => "audit_indicators",
            Self::CompareContract => "compare_contract",
            Self::Counterfactual => "counterfactual",
            Self::Shadow => "shadow",
            Self::Other => "other",
            Self::Missing => "missing",
        }
    }
}

fn paper_query_selection_shape(value: Option<&serde_json::Value>) -> &'static str {
    match value {
        Some(serde_json::Value::Object(_)) => "object",
        Some(serde_json::Value::Null) => "null",
        Some(_) => "other",
        None => "missing",
    }
}

fn paper_query_number_repr(value: Option<&serde_json::Value>) -> &'static str {
    match value {
        Some(serde_json::Value::Number(number)) if number.is_u64() => "unsigned_integer",
        Some(serde_json::Value::Number(number)) if number.is_i64() => "signed_integer",
        Some(serde_json::Value::Number(number)) if number.is_f64() => "floating_point",
        Some(serde_json::Value::String(_)) => "string",
        Some(serde_json::Value::Null) => "null",
        Some(_) => "other",
        None => "missing",
    }
}

struct PaperQueryTraceContext<'a> {
    request_id: &'a str,
    origin: &'static str,
    protocol_header: &'static str,
}

impl<'a> PaperQueryTraceContext<'a> {
    fn from_request_context(context: &'a RequestContext<RoleServer>) -> Self {
        let Some(parts) = context.extensions.get::<axum::http::request::Parts>() else {
            return Self {
                request_id: "unavailable",
                origin: "local",
                protocol_header: "unavailable",
            };
        };
        let request_id = parts
            .extensions
            .get::<crate::transport::RequestCorrelationId>()
            .map_or("unavailable", |correlation| correlation.0.as_ref());
        let protocol_header = match parts.headers.get("mcp-protocol-version") {
            None => "missing",
            Some(value) => match value.to_str() {
                Ok("2025-03-26") => "known_2025_03_26",
                Ok(_) => "other",
                Err(_) => "invalid",
            },
        };
        Self {
            request_id,
            origin: "http",
            protocol_header,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PaperQueryDiagnosticShape {
    tool: PaperQueryDiagnosticTool,
    action: PaperQueryDiagnosticAction,
    selection: &'static str,
    event_sequence: &'static str,
    as_of_sequence: &'static str,
    after_sequence: &'static str,
    limit: &'static str,
}

impl PaperQueryDiagnosticShape {
    fn from_arguments(tool: PaperQueryDiagnosticTool, arguments: &JsonObject) -> Self {
        let action = PaperQueryDiagnosticAction::from_arguments(tool, arguments);
        match tool {
            PaperQueryDiagnosticTool::Review => {
                let selection = arguments.get("selection");
                let selection_object = selection.and_then(serde_json::Value::as_object);
                Self {
                    tool,
                    action,
                    selection: paper_query_selection_shape(selection),
                    event_sequence: paper_query_number_repr(
                        selection_object.and_then(|selection| selection.get("event_sequence")),
                    ),
                    as_of_sequence: paper_query_number_repr(
                        selection_object.and_then(|selection| selection.get("as_of_sequence")),
                    ),
                    after_sequence: "not_applicable",
                    limit: "not_applicable",
                }
            }
            PaperQueryDiagnosticTool::Session => Self {
                tool,
                action,
                selection: "not_applicable",
                event_sequence: "not_applicable",
                as_of_sequence: paper_query_number_repr(arguments.get("as_of_sequence")),
                after_sequence: paper_query_number_repr(arguments.get("after_sequence")),
                limit: paper_query_number_repr(arguments.get("limit")),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum PaperQueryDiagnosticStage {
    ParseError,
    ValidationError,
    Dispatch,
}

impl PaperQueryDiagnosticStage {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ParseError => "parse_error",
            Self::ValidationError => "validation_error",
            Self::Dispatch => "dispatch",
        }
    }
}

#[derive(Clone, Copy)]
enum PaperQueryDiagnosticOutcome {
    InvalidParams,
    Success,
    ToolError,
    RpcError,
}

impl PaperQueryDiagnosticOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidParams => "invalid_params",
            Self::Success => "success",
            Self::ToolError => "tool_error",
            Self::RpcError => "rpc_error",
        }
    }
}

fn record_paper_query_entry(
    context: &RequestContext<RoleServer>,
    shape: PaperQueryDiagnosticShape,
) {
    let trace_context = PaperQueryTraceContext::from_request_context(context);
    tracing::info!(
        target: "backcraft::mcp::paper_query_diagnostics",
        event = "paper_query_entry",
        request_id = trace_context.request_id,
        context_origin = trace_context.origin,
        protocol_version_header = trace_context.protocol_header,
        tool = shape.tool.as_str(),
        action = shape.action.as_str(),
        selection_shape = shape.selection,
        event_sequence_repr = shape.event_sequence,
        as_of_sequence_repr = shape.as_of_sequence,
        after_sequence_repr = shape.after_sequence,
        limit_repr = shape.limit,
        elapsed_ms = 0_u64,
    );
}

fn record_paper_query_completion(
    context: &RequestContext<RoleServer>,
    shape: PaperQueryDiagnosticShape,
    stage: PaperQueryDiagnosticStage,
    outcome: PaperQueryDiagnosticOutcome,
    started_at: std::time::Instant,
) {
    let trace_context = PaperQueryTraceContext::from_request_context(context);
    let elapsed_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    tracing::info!(
        target: "backcraft::mcp::paper_query_diagnostics",
        event = "paper_query_completion",
        request_id = trace_context.request_id,
        context_origin = trace_context.origin,
        protocol_version_header = trace_context.protocol_header,
        tool = shape.tool.as_str(),
        action = shape.action.as_str(),
        stage = stage.as_str(),
        outcome = outcome.as_str(),
        elapsed_ms,
    );
}

pub(super) fn parse_and_validate_paper_query<T>(
    tool: PaperQueryDiagnosticTool,
    arguments: JsonObject,
    context: &RequestContext<RoleServer>,
    validate: fn(&T) -> Result<(), LabError>,
) -> Result<(T, PaperQueryDiagnosticShape, std::time::Instant), McpError>
where
    T: serde::de::DeserializeOwned,
{
    let started_at = std::time::Instant::now();
    let shape = PaperQueryDiagnosticShape::from_arguments(tool, &arguments);
    record_paper_query_entry(context, shape);
    let query: T = match parse_arguments(tool.as_str(), arguments) {
        Ok(query) => query,
        Err(error) => {
            record_paper_query_completion(
                context,
                shape,
                PaperQueryDiagnosticStage::ParseError,
                PaperQueryDiagnosticOutcome::InvalidParams,
                started_at,
            );
            return Err(error);
        }
    };
    if let Err(error) = validate(&query) {
        record_paper_query_completion(
            context,
            shape,
            PaperQueryDiagnosticStage::ValidationError,
            PaperQueryDiagnosticOutcome::InvalidParams,
            started_at,
        );
        return Err(invalid_params(&error));
    }
    Ok((query, shape, started_at))
}

pub(super) fn complete_paper_query_dispatch(
    context: &RequestContext<RoleServer>,
    shape: PaperQueryDiagnosticShape,
    started_at: std::time::Instant,
    response: &Result<CallToolResult, McpError>,
) {
    let outcome = match response {
        Ok(result) if result.is_error == Some(true) => PaperQueryDiagnosticOutcome::ToolError,
        Ok(_) => PaperQueryDiagnosticOutcome::Success,
        Err(_) => PaperQueryDiagnosticOutcome::RpcError,
    };
    record_paper_query_completion(
        context,
        shape,
        PaperQueryDiagnosticStage::Dispatch,
        outcome,
        started_at,
    );
}
