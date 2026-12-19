//! Run result tools: bounded ledger and portfolio projections, equity charts,
//! diagnostic digests, report export, artifact chunks and verification jobs.

mod ledger_page_budget;

use super::LabMcpService;
use super::public_job::public_job_result;
use super::schema::tagged_schema;
use super::tool_result::{invalid_params, parse_arguments, result_or_error, tool_error};
use crate::contracts::{
    ArtifactId, JobPayload, JobSubmission, LabError, MarketId, RequestId, ResultQuery, RunId,
    page_cursor,
};
use backcraft_storage::storage::ResultPage;
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, ContentBlock, JsonObject},
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;

/// Bounded result projection selected without optional-field ambiguity.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResultQueryParams {
    Ledger {
        query: ResultQuery,
    },
    Summary {
        run_id: RunId,
    },
    Costs {
        run_id: RunId,
        model_id: crate::contracts::ModelId,
    },
    EquityChart {
        run_id: RunId,
        model_id: crate::contracts::ModelId,
        /// Upper bound on returned marks, 4..=4096; first and last are always
        /// kept. A smaller count is returned with `byte_budget_limited` when
        /// the marks would exceed the response byte budget.
        max_points: u32,
    },
    DiagnosticDigest {
        run_id: RunId,
        #[serde(default)]
        model_id: Option<crate::contracts::ModelId>,
        #[serde(default)]
        trial_count: Option<u32>,
    },
    PortfolioSummary {
        run_id: RunId,
    },
    PortfolioEquity {
        run_id: RunId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        cursor: Option<u64>,
        /// Deprecated name of `cursor`; send one of them, not both.
        offset: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::contracts::default_page_limit")]
        limit: u32,
    },
    PortfolioAllocations {
        run_id: RunId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        cursor: Option<u64>,
        /// Deprecated name of `cursor`; send one of them, not both.
        offset: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::contracts::default_page_limit")]
        limit: u32,
    },
    PortfolioRebalances {
        run_id: RunId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        cursor: Option<u64>,
        /// Deprecated name of `cursor`; send one of them, not both.
        offset: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::contracts::default_page_limit")]
        limit: u32,
    },
    PortfolioContributions {
        run_id: RunId,
    },
    RegimeTimeline {
        run_id: RunId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        cursor: Option<u64>,
        /// Deprecated name of `cursor`; send one of them, not both.
        offset: Option<u64>,
        /// Page size; 50 when omitted.
        #[serde(default = "crate::contracts::default_page_limit")]
        limit: u32,
    },
    RegimeSummary {
        run_id: RunId,
    },
}

/// Submit creation of a full or one-market report package by opaque run ID.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportReportParams {
    pub request_id: RequestId,
    pub run_id: RunId,
    pub market: Option<MarketId>,
}

/// Submit independent verification, optionally including deterministic replay.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VerifyRunParams {
    pub request_id: RequestId,
    pub artifact_id: ArtifactId,
    pub replay: bool,
}

/// Compact JSON, the encoding storage budgets the chart by; pretty printing a
/// chart at that budget exceeds the transport cap.
fn equity_chart_result(
    result: Result<backcraft_storage::storage::EquityChartProjection, LabError>,
) -> Result<CallToolResult, McpError> {
    let chart = match result {
        Ok(chart) => chart,
        Err(error) => return tool_error(&error),
    };
    let text = serde_json::to_string(&chart)
        .map_err(|_| McpError::internal_error("serialize equity chart", None))?;
    let result = CallToolResult::success(vec![ContentBlock::text(text)]);
    let encoded = serde_json::to_vec(&result)
        .map_err(|_| McpError::internal_error("serialize equity chart result", None))?;
    if encoded.len()
        > crate::transport::MAX_RESPONSE_BYTES - ledger_page_budget::ENVELOPE_RESERVE_BYTES
    {
        return tool_error(&LabError::ResourceLimit(
            "equity chart encoded response exceeds the wire byte budget; request fewer max_points"
                .into(),
        ));
    }
    Ok(result)
}

fn result_page_value(
    store: &backcraft_storage::storage::Store,
    page: ResultPage,
) -> Result<serde_json::Value, LabError> {
    let (section, value) = match page {
        ResultPage::Signals(page) => ("signals", serde_json::to_value(page)?),
        ResultPage::Orders(page) => ("orders", serde_json::to_value(page)?),
        ResultPage::OrderEvents(page) => ("order_events", serde_json::to_value(page)?),
        ResultPage::Fills(page) => {
            let mut value = serde_json::to_value(&page)?;
            let records = value["items"].as_array_mut().ok_or_else(|| {
                LabError::Internal("serialized fill page has no record array".into())
            })?;
            if records.len() != page.items.len() {
                return Err(LabError::Internal(
                    "serialized fill page count changed".into(),
                ));
            }
            for (value, fill) in records.iter_mut().zip(&page.items) {
                value["price_cost_attribution_unit"] = serde_json::json!("KRW_PER_BASE_UNIT");
                value["price_difference_per_unit"] =
                    serde_json::to_value(fill.price_cost_attribution)?;
                value["embedded_price_cost_quote"] = serde_json::to_value(
                    backcraft_reporting::reporting::fill_price_cost_quote(fill)?,
                )?;
                value["embedded_price_cost_quote_unit"] = serde_json::json!("KRW");
            }
            ("fills", value)
        }
        ResultPage::Episodes(page) => {
            let mut value = serde_json::to_value(&page)?;
            let records = value["items"].as_array_mut().ok_or_else(|| {
                LabError::Internal("serialized episode page has no record array".into())
            })?;
            if records.len() != page.items.len() {
                return Err(LabError::Internal(
                    "serialized episode page count changed".into(),
                ));
            }
            for (value, episode) in records.iter_mut().zip(&page.items) {
                value["exit_reason_meaning"] = serde_json::json!("EXECUTION_RESULT_LEGACY_NAME");
                value["exit_details"] = serde_json::to_value(store.episode_exit_details(episode)?)?;
            }
            ("episodes", value)
        }
        ResultPage::Equity(page) => ("equity", serde_json::to_value(page)?),
    };
    let mut result = serde_json::Map::new();
    result.insert("section".into(), serde_json::Value::String(section.into()));
    result.insert("page".into(), value);
    Ok(serde_json::Value::Object(result))
}

fn portfolio_result_value(
    store: &backcraft_storage::storage::Store,
    query: ResultQueryParams,
) -> Result<serde_json::Value, LabError> {
    let value = match query {
        ResultQueryParams::PortfolioSummary { run_id } => store
            .portfolio_summary_projection(&run_id)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::PortfolioEquity {
            run_id,
            cursor,
            offset,
            limit,
        } => store
            .portfolio_equity(
                &run_id,
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::PortfolioAllocations {
            run_id,
            cursor,
            offset,
            limit,
        } => store
            .portfolio_allocations(
                &run_id,
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::PortfolioRebalances {
            run_id,
            cursor,
            offset,
            limit,
        } => store
            .portfolio_rebalances(
                &run_id,
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::PortfolioContributions { run_id } => store
            .portfolio_contributions(&run_id)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::RegimeTimeline {
            run_id,
            cursor,
            offset,
            limit,
        } => store
            .portfolio_regime_timeline(
                &run_id,
                page_cursor(cursor, offset, "offset")?.unwrap_or(0),
                limit,
            )?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::RegimeSummary { run_id } => store
            .portfolio_regime_summary(&run_id)?
            .map(serde_json::to_value)
            .transpose(),
        ResultQueryParams::Ledger { .. }
        | ResultQueryParams::Summary { .. }
        | ResultQueryParams::Costs { .. }
        | ResultQueryParams::EquityChart { .. }
        | ResultQueryParams::DiagnosticDigest { .. } => {
            return Err(LabError::Internal(
                "ordinary results cannot enter the portfolio projection adapter".into(),
            ));
        }
    }?;
    value.ok_or_else(|| LabError::InvalidConfig("unknown portfolio run ID".into()))
}

#[tool_router(router = result_tool_router, vis = "pub(super)")]
impl LabMcpService {
    #[tool(
        description = "Read bounded model-ledger or shared-portfolio equity, allocation, attribution and regime results",
        input_schema = tagged_schema::<ResultQueryParams>(),
        annotations(
            title = "Result Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn result_query(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let params: ResultQueryParams = parse_arguments("result_query", arguments)?;
        match params {
            ResultQueryParams::Ledger { query } => {
                crate::contracts::validate_page_limit(query.limit, 100)
                    .map_err(|error| invalid_params(&error))?;
                let start_offset = query.cursor.as_ref().map_or(0, |cursor| cursor.offset);
                let result = self
                    .database
                    .call("mcp_result_query", move |store| {
                        let value = result_page_value(store, store.query_result(&query)?)?;
                        Ok((value, store.result_query_model(&query)?))
                    })
                    .await;
                match result {
                    Ok((value, model_id)) => ledger_page_budget::ledger_page_result(
                        &value,
                        start_offset,
                        &model_id,
                        crate::transport::MAX_RESPONSE_BYTES
                            - ledger_page_budget::ENVELOPE_RESERVE_BYTES,
                    ),
                    Err(error) => tool_error(&error),
                }
            }
            ResultQueryParams::Summary { run_id } => {
                let result = self
                    .database
                    .call("mcp_run_summary", move |store| {
                        store
                            .load_run_summary(&run_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown run ID".into()))
                    })
                    .await;
                result_or_error(result)
            }
            ResultQueryParams::Costs { run_id, model_id } => {
                let result = self
                    .database
                    .call("mcp_model_costs", move |store| {
                        store
                            .load_model_cost_summary(&run_id, &model_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown run/model ID".into()))
                    })
                    .await;
                result_or_error(result)
            }
            ResultQueryParams::EquityChart {
                run_id,
                model_id,
                max_points,
            } => {
                let result = self
                    .database
                    .call("mcp_equity_chart", move |store| {
                        store.equity_chart_projection(&run_id, &model_id, max_points)
                    })
                    .await;
                equity_chart_result(result)
            }
            ResultQueryParams::DiagnosticDigest {
                run_id,
                model_id,
                trial_count,
            } => {
                let result = self
                    .database
                    .call("mcp_diagnostic_digest", move |store| {
                        let bundle = store
                            .load_run_bundle(&run_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown run ID".into()))?;
                        backcraft_reporting::reporting::diagnostic_digest::build_run_diagnostic_digest(
                            &bundle,
                            model_id.as_ref(),
                            trial_count,
                        )
                    })
                    .await;
                result_or_error(result)
            }
            query @ (ResultQueryParams::PortfolioSummary { .. }
            | ResultQueryParams::PortfolioEquity { .. }
            | ResultQueryParams::PortfolioAllocations { .. }
            | ResultQueryParams::PortfolioRebalances { .. }
            | ResultQueryParams::PortfolioContributions { .. }
            | ResultQueryParams::RegimeTimeline { .. }
            | ResultQueryParams::RegimeSummary { .. }) => {
                if let ResultQueryParams::PortfolioEquity { limit, .. }
                | ResultQueryParams::PortfolioAllocations { limit, .. }
                | ResultQueryParams::PortfolioRebalances { limit, .. }
                | ResultQueryParams::RegimeTimeline { limit, .. } = &query
                {
                    super::research_tools::validate_portfolio_page_limit(*limit)
                        .map_err(|error| invalid_params(&error))?;
                }
                let result = self
                    .database
                    .call("mcp_portfolio_result", move |store| {
                        portfolio_result_value(store, query)
                    })
                    .await;
                result_or_error(result)
            }
        }
    }

    #[tool(
        description = "Submit creation of a complete or one-market immutable report package",
        input_schema = rmcp::handler::server::common::schema_for_type::<ExportReportParams>(),
        annotations(
            title = "Export Report",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn export_report(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: ExportReportParams = parse_arguments("export_report", arguments)?;
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "export job submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
        let submission = JobSubmission {
            request_id: params.request_id,
            payload: JobPayload::Export {
                run_id: params.run_id,
                market: params.market,
            },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }

    #[tool(
        description = "Receive full exported files: list metadata by run_id, then read pinned-hash HEX chunks using each retrieval.read_arguments and next_offset; concatenate bytes and verify the full SHA-256",
        input_schema = tagged_schema::<crate::contracts::ArtifactQuery>(),
        annotations(title = "Receive Exported Files", read_only_hint = true, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn artifact_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        use crate::contracts::{
            ArtifactChunk, ArtifactEncoding, ArtifactQuery, ArtifactQueryResult,
            MAX_ARTIFACT_CHUNK_BYTES,
        };
        let query: ArtifactQuery = parse_arguments("artifact_query", arguments)?;
        match query {
            ArtifactQuery::List { run_id } => {
                let result = self
                    .database
                    .call("artifact_catalog", move |store| {
                        let items = store.artifact_catalog(&run_id)?;
                        let returned_count = u64::try_from(items.len()).map_err(|_| {
                            LabError::ResourceLimit("artifact count overflow".into())
                        })?;
                        Ok(ArtifactQueryResult::Catalog {
                            run_id,
                            items,
                            returned_count,
                            total_count: returned_count,
                            next_cursor: None,
                        })
                    })
                    .await;
                result_or_error(result)
            }
            ArtifactQuery::Read {
                artifact_id,
                expected_sha256,
                offset,
                limit,
            } => {
                if !(1..=MAX_ARTIFACT_CHUNK_BYTES).contains(&limit) {
                    return Err(invalid_params(&LabError::InvalidConfig(
                        "artifact limit must be in 1..=131072 bytes".into(),
                    )));
                }
                let result = self
                    .database
                    .call("artifact_chunk", move |store| {
                        store.read_artifact_chunk(&artifact_id, &expected_sha256, offset, limit)
                    })
                    .await
                    .and_then(|read| {
                        let raw_bytes = u32::try_from(read.data.len())
                            .map_err(|_| LabError::ResourceLimit("chunk size overflow".into()))?;
                        let data_hex = encode_hex(&read.data);
                        Ok(ArtifactQueryResult::Chunk {
                            chunk: Box::new(ArtifactChunk {
                                artifact: read.artifact,
                                offset: read.offset,
                                raw_bytes,
                                encoding: ArtifactEncoding::Hex,
                                data_hex,
                                chunk_sha256: read.chunk_sha256,
                                next_offset: read.next_offset,
                            }),
                        })
                    });
                result_or_error(result)
            }
        }
    }

    #[tool(
        description = "Submit independent verification or replay for a catalogued export artifact",
        input_schema = rmcp::handler::server::common::schema_for_type::<VerifyRunParams>(),
        annotations(
            title = "Verify Run",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn verify_run(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: VerifyRunParams = parse_arguments("verify_run", arguments)?;
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "verification job submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
        let submission = JobSubmission {
            request_id: params.request_id,
            payload: JobPayload::Verify {
                artifact_id: params.artifact_id,
                replay: params.replay,
            },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        result.push(char::from(DIGITS[usize::from(byte >> 4)]));
        result.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    result
}

#[cfg(test)]
mod tests;
