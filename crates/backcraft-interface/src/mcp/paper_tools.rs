//! Paper session and saved-evidence tools: session reads and writes, paper
//! decision review, and saved decision analysis within the wire byte budget.

mod diagnostics;

use super::LabMcpService;
use super::schema::tagged_schema;
use super::tool_result::{
    invalid_params, parse_arguments, result_or_error, tool_error, validate_history_limit,
};
use crate::contracts::{
    DecisionAnalysisDetailFormat, DecisionAnalysisQuery, LabError, PaperReviewQuery,
    PaperSessionQuery, PaperSessionWrite,
};
use diagnostics::{
    PaperQueryDiagnosticTool, complete_paper_query_dispatch, parse_and_validate_paper_query,
};
use rmcp::{
    ErrorData as McpError, RoleServer,
    model::{CallToolResult, JsonObject},
    service::RequestContext,
    tool, tool_router,
};

// Reserve framing space after measuring the real JSON-RPC id and encoded result.
const MAX_DECISION_ANALYSIS_ENCODED_BYTES: usize = crate::transport::MAX_RESPONSE_BYTES - 1_024;

fn decision_analysis_result(
    result: Result<serde_json::Value, LabError>,
    request_id: &rmcp::model::RequestId,
) -> Result<CallToolResult, McpError> {
    let result = result_or_error(result)?;
    let envelope = rmcp::model::JsonRpcResponse {
        jsonrpc: rmcp::model::JsonRpcVersion2_0,
        id: request_id.clone(),
        result: &result,
    };
    let encoded = serde_json::to_vec(&envelope)
        .map_err(|_| McpError::internal_error("serialize analysis response envelope", None))?;
    if encoded.len() > MAX_DECISION_ANALYSIS_ENCODED_BYTES {
        return tool_error(&LabError::ResourceLimit(
            "decision analysis encoded response exceeds wire byte budget; request a smaller list page or source population; no partial totals were returned".into(),
        ));
    }
    Ok(result)
}

fn decision_analysis_summary_result(
    result: Result<serde_json::Value, LabError>,
    request_id: &rmcp::model::RequestId,
) -> Result<CallToolResult, McpError> {
    let result = result.and_then(|mut value| {
        let detail_value = value.get_mut("decision").ok_or_else(|| {
            LabError::Internal("decision summary response omitted the decision detail".into())
        })?;
        let detail: crate::contracts::DecisionAnalysisDecisionDetail =
            serde_json::from_value(detail_value.clone()).map_err(|_| {
                LabError::Internal("decision summary response detail had an invalid shape".into())
            })?;
        *detail_value = serde_json::to_value(detail.summary_only())?;
        update_decision_analysis_response_bytes(&mut value)?;
        Ok(value)
    });
    decision_analysis_result(result, request_id)
}

fn update_decision_analysis_response_bytes(value: &mut serde_json::Value) -> Result<(), LabError> {
    for _ in 0..6 {
        let size = u64::try_from(serde_json::to_vec(value)?.len())
            .map_err(|_| LabError::ResourceLimit("decision response byte count overflow".into()))?;
        let measurement = value
            .pointer_mut("/measurement")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(|| {
                LabError::Internal("decision response measurement was missing".into())
            })?;
        if measurement
            .get("response_bytes")
            .and_then(serde_json::Value::as_u64)
            == Some(size)
        {
            return Ok(());
        }
        measurement.insert("response_bytes".into(), serde_json::json!(size));
    }
    let size = u64::try_from(serde_json::to_vec(value)?.len())
        .map_err(|_| LabError::ResourceLimit("decision response byte count overflow".into()))?;
    let response_bytes = value
        .pointer("/measurement/response_bytes")
        .and_then(serde_json::Value::as_u64);
    if response_bytes == Some(size) {
        Ok(())
    } else {
        Err(LabError::Internal(
            "decision response byte measurement did not converge".into(),
        ))
    }
}

#[tool_router(router = paper_tool_router, vis = "pub(super)")]
impl LabMcpService {
    #[tool(
        description = "Read paper start options, sessions, receipts or events. For query-only saved facts use review_events: pins as_of_sequence, returns original configuration and bounded events without polling/reconciliation. Send next_cursor unchanged to continue: it carries the as_of_sequence fence, so no other field is needed (an explicit as_of_sequence must match it). Pages are cut at 128 KiB, so fewer than limit items with a next_cursor is normal. Closed episodes on a page are explained in episode_exits (closing signal, strategy_exit_rule_id) even when that signal is on another page. Legacy list/get/events may advance paper processing. Policy AST is resolved by exact configuration.policy_ref; condition evaluation and independent strategy/indicator audits are not provided by review_events.",
        input_schema = tagged_schema::<PaperSessionQuery>(),
        annotations(
            title = "Paper Session Query",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn paper_session_query(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let (query, shape, started_at) = parse_and_validate_paper_query::<PaperSessionQuery>(
            PaperQueryDiagnosticTool::Session,
            arguments,
            &context,
            validate_paper_session_query,
        )?;
        let response = result_or_error(self.jobs.paper_session_query(query).await);
        complete_paper_query_dispatch(&context, shape, started_at, &response);
        response
    }

    #[tool(
        description = "Read-only saved paper decisions, audits, virtual counterfactuals and policy shadow comparison. Shadow pins a paper session sequence, baseline revision and latest finalized market cutoff, then replays a candidate in a separate virtual account. Decision review pins event_sequence/as_of_sequence; missing trace remains unknown. compare_contract takes caller expectations and resolves observed facts from storage. No polling, reconciliation, policy writes or order admission.",
        input_schema = tagged_schema::<PaperReviewQuery>(),
        annotations(
            title = "Paper Saved Evidence Review",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn paper_review_query(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let (query, shape, started_at) = parse_and_validate_paper_query::<PaperReviewQuery>(
            PaperQueryDiagnosticTool::Review,
            arguments,
            &context,
            PaperReviewQuery::validate,
        )?;
        let response = result_or_error(self.jobs.paper_review_query(query).await);
        complete_paper_query_dispatch(&context, shape, started_at, &response);
        response
    }

    #[tool(
        description = "Read complete bounded period decision counts, exact matching saved decisions, original explanation, or previous/selected recorded-decision comparisons. Uses one explicit PAPER or AUTOMATION session and immutable policy identity. Follow-ups require the overview selection fence: paper event prefix or unchanged saved automation snapshot digest. Changed automation evidence requires explicit refresh. On the decision action, detail=trace (default) returns full condition rows; detail=summary keeps the unified rationale and capture status while omitting raw condition rows. No AI, replay, polling, reconciliation or order effects. AUTOMATION requires the existing private trading-read permission.",
        input_schema = tagged_schema::<DecisionAnalysisQuery>(),
        annotations(
            title = "Saved Decision Analysis",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn decision_analysis_query(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        let query: DecisionAnalysisQuery = parse_arguments("decision_analysis_query", arguments)?;
        let detail = match &query {
            DecisionAnalysisQuery::Decision { detail, .. } => *detail,
            _ => DecisionAnalysisDetailFormat::Trace,
        };
        query.validate().map_err(|error| invalid_params(&error))?;
        if query.requires_trading_read()
            && let Err(error) = self.require_trading_read(&context)
        {
            return Self::trading_permission_error(error);
        }
        let result = self.jobs.decision_analysis_query(query).await;
        match detail {
            DecisionAnalysisDetailFormat::Summary => {
                decision_analysis_summary_result(result, &context.id)
            }
            DecisionAnalysisDetailFormat::Trace => decision_analysis_result(result, &context.id),
        }
    }

    #[tool(
        description = "Create-and-start, pause, resume, or stop a persistent virtual paper investment session with request_id idempotency and expected_sequence CAS",
        input_schema = tagged_schema::<PaperSessionWrite>(),
        annotations(
            title = "Paper Session Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn paper_session_write(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let write: PaperSessionWrite = parse_arguments("paper_session_write", arguments)?;
        result_or_error(self.jobs.paper_session_write(write).await)
    }
}

fn validate_paper_session_query(query: &PaperSessionQuery) -> Result<(), LabError> {
    match query {
        PaperSessionQuery::List { limit, .. }
        | PaperSessionQuery::Events { limit, .. }
        | PaperSessionQuery::ReviewEvents { limit, .. } => validate_history_limit(*limit),
        PaperSessionQuery::StartOptions
        | PaperSessionQuery::Get { .. }
        | PaperSessionQuery::Request { .. } => Ok(()),
    }
}

#[cfg(test)]
mod tests;
