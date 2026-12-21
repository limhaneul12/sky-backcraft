//! Research tools: public candle probes and collection, datasets, quant
//! policies, backtest planning and jobs, research suites and schedules.

use super::LabMcpService;
use super::public_job::{public_job, public_job_result};
use super::schema::tagged_schema;
use super::tool_result::{
    invalid_params, parse_arguments, result_or_error, text_result, tool_error,
    validate_history_limit,
};
use crate::contracts::{
    CandleInterval, CandleObservation, CollectRequest, ContentHash, DatasetId, DatasetManifest,
    DatasetStatus, HistoryQuery, JobControl, JobPayload, JobSubmission, LabError, MarketDataOrigin,
    MarketId, PlanRequest, PolicyQuery, PolicyWrite, ProbeCount, QualityKind, QualitySeverity,
    RunRequest, UtcRange, UtcTimestamp, page_cursor,
};
use rmcp::{
    ErrorData as McpError,
    model::{CallToolResult, JsonObject},
    tool, tool_router,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub(super) const MAX_DATASET_PAGE_RECORDS: u32 = 100;

fn default_market() -> String {
    "KRW-BTC".to_owned()
}

fn default_interval() -> String {
    "h1".to_owned()
}

fn default_true() -> bool {
    true
}

/// Bounded tool input for `probe_upbit`; defaults keep one call small.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProbeParams {
    #[serde(default = "default_market")]
    pub market: String,
    #[serde(default = "default_interval")]
    pub interval: String,
    #[serde(default)]
    pub count: ProbeCount,
    #[serde(default = "default_true")]
    pub save_raw: bool,
}

/// Dataset catalog or bounded observation-page query.
#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DatasetQueryAction {
    List,
    Get,
    /// Aggregate the manifest's quality issues by UTC date, market, kind and severity.
    QualitySummary,
}

/// Explicit dataset action with a bounded page and no path input.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DatasetQueryParams {
    pub action: DatasetQueryAction,
    pub dataset_id: Option<DatasetId>,
    /// The previous answer's `next_cursor`, unchanged; absent for the first page.
    pub cursor: Option<u64>,
    /// Deprecated name of `cursor`; send one of them, not both.
    pub offset: Option<u64>,
    /// Page size; 50 when omitted.
    #[serde(default = "crate::contracts::default_page_limit")]
    pub limit: u32,
}

#[derive(Debug, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
enum DatasetQueryResult {
    List {
        items: Vec<DatasetId>,
        returned_count: u64,
        total_count: u64,
        next_cursor: Option<u64>,
    },
    Snapshot {
        manifest: Box<DatasetSummary>,
        items: Vec<CandleObservation>,
        returned_count: u64,
        total_count: u64,
        next_cursor: Option<u64>,
        /// Deprecated: the same value as `next_cursor`.
        next_offset: Option<u64>,
        truncated_reason: Option<String>,
    },
    QualitySummary {
        dataset_id: DatasetId,
        rows: Vec<QualitySummaryRow>,
        returned_count: u64,
        /// Number of (date, market, kind, severity) groups.
        total_count: u64,
        total_quality_issues: u64,
        next_cursor: Option<u64>,
    },
}

/// One group of quality issues; an issue belongs to the UTC date of its `start`.
#[derive(Debug, Serialize)]
struct QualitySummaryRow {
    date: String,
    market: MarketId,
    kind: QualityKind,
    severity: QualitySeverity,
    issue_count: u64,
    /// Sum of the issues' own `count` (missing or affected bars).
    affected_count: u64,
    first_start: UtcTimestamp,
    last_end: UtcTimestamp,
}

/// An embedded issue with its raw-object list bounded to the first ids plus the full count.
#[derive(Debug, Serialize)]
struct QualityIssueSummary {
    #[serde(flatten)]
    view: backcraft_engine::quality::QualityIssueView,
    raw_object_id_count: u64,
}

/// Raw ids embedded per issue; the collector attaches every raw object of the market to each issue.
const MAX_ISSUE_RAW_OBJECT_IDS: usize = 3;

#[derive(Debug, Serialize)]
struct DatasetSummary {
    schema_version: String,
    id: DatasetId,
    request: CollectRequest,
    coverage: UtcRange,
    status: DatasetStatus,
    row_count: u64,
    normalizer_version: String,
    gap_policy: String,
    semantic_digest: ContentHash,
    provenance_digest: ContentHash,
    origin: MarketDataOrigin,
    raw_object_count: u64,
    /// Present when part of this snapshot reused previously stored observations.
    reuse: Option<crate::contracts::CollectionReuse>,
    quality_issues: Vec<QualityIssueSummary>,
    total_quality_issues: u64,
    quality_truncated_reason: Option<String>,
}

#[tool_router(router = research_tool_router, vis = "pub(super)")]
impl LabMcpService {
    #[tool(
        description = "Fetch completed candles from the fixed Upbit public quotation endpoint",
        input_schema = rmcp::handler::server::common::schema_for_type::<ProbeParams>(),
        annotations(
            title = "Probe Upbit",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        )
    )]
    async fn probe_upbit(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: ProbeParams = parse_arguments("probe_upbit", arguments)?;
        let market =
            MarketId::parse_upbit(&params.market).map_err(|error| invalid_params(&error))?;
        let interval =
            CandleInterval::parse_code(&params.interval).map_err(|error| invalid_params(&error))?;
        let database = params.save_raw.then_some(&self.database);
        match backcraft_runtime::ingest::fetch_completed_candles(
            &self.upbit,
            &market,
            interval,
            params.count,
            database,
        )
        .await
        {
            Ok(report) => text_result(&report),
            Err(error) => tool_error(&error),
        }
    }

    #[tool(
        description = "Submit a bounded durable Upbit public-data collection job",
        input_schema = rmcp::handler::server::common::schema_for_type::<CollectRequest>(),
        annotations(
            title = "Collect Data",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn collect_data(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let request: CollectRequest = parse_arguments("collect_data", arguments)?;
        request
            .validate(crate::contracts::UtcTimestamp::now())
            .map_err(|error| invalid_params(&error))?;
        let submission = JobSubmission {
            request_id: request.request_id.clone(),
            payload: JobPayload::Collect { request },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }

    #[tool(
        description = "List dataset IDs, read one bounded immutable snapshot page, or quality_summary: page quality issues aggregated by UTC date, market, kind and severity",
        input_schema = rmcp::handler::server::common::schema_for_type::<DatasetQueryParams>(),
        annotations(
            title = "Dataset Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn dataset_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: DatasetQueryParams = parse_arguments("dataset_query", arguments)?;
        validate_page_limit(params.limit).map_err(|error| invalid_params(&error))?;
        let offset = page_cursor(params.cursor, params.offset, "offset")
            .map_err(|error| invalid_params(&error))?
            .unwrap_or(0);
        let result = match params.action {
            DatasetQueryAction::List => {
                if params.dataset_id.is_some() {
                    return Err(invalid_params(&LabError::InvalidConfig(
                        "dataset list does not accept dataset_id".into(),
                    )));
                }
                let limit = params.limit;
                self.database
                    .call("mcp_list_datasets", move |store| {
                        let (ids, total_count) = store.list_datasets(
                            offset,
                            usize::try_from(limit).map_err(|_| {
                                LabError::ResourceLimit(
                                    "dataset limit exceeds platform capacity".into(),
                                )
                            })?,
                        )?;
                        let returned_count = u64::try_from(ids.len()).map_err(|_| {
                            LabError::ResourceLimit(
                                "dataset result count exceeds platform capacity".into(),
                            )
                        })?;
                        let next = offset.saturating_add(returned_count);
                        Ok(DatasetQueryResult::List {
                            items: ids,
                            returned_count,
                            total_count,
                            next_cursor: (next < total_count).then_some(next),
                        })
                    })
                    .await
            }
            DatasetQueryAction::Get => {
                let dataset_id = required_dataset_id(params.dataset_id, "get")?;
                let limit = params.limit;
                self.database
                    .call("mcp_get_dataset", move |store| {
                        let snapshot = store
                            .load_dataset(&dataset_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown dataset ID".into()))?;
                        dataset_page(snapshot, offset, limit)
                    })
                    .await
            }
            DatasetQueryAction::QualitySummary => {
                let dataset_id = required_dataset_id(params.dataset_id, "quality_summary")?;
                let limit = params.limit;
                self.database
                    .call("mcp_dataset_quality_summary", move |store| {
                        let manifest = store
                            .load_dataset_manifest(&dataset_id)?
                            .ok_or_else(|| LabError::InvalidConfig("unknown dataset ID".into()))?;
                        quality_summary_page(&manifest, offset, limit)
                    })
                    .await
            }
        };
        result_or_error(result)
    }

    #[tool(
        description = "Run and query shared-capital portfolio backtests over frozen plans. Optional request.split_at_utc is an interior shared decision-grid close. Cash, pending intents, policy and regime state continue into the second segment of the same run.",
        input_schema = tagged_schema::<crate::contracts::PortfolioAction>(),
        annotations(
            title = "Portfolio Backtest",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn portfolio_backtest(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let action: crate::contracts::PortfolioAction =
            parse_arguments("portfolio_backtest", arguments)?;
        match action {
            crate::contracts::PortfolioAction::Create { request } => {
                let submission = JobSubmission {
                    request_id: request.request_id.clone(),
                    payload: JobPayload::PortfolioBacktest { request },
                };
                result_or_error(
                    self.jobs
                        .submit(submission)
                        .await
                        .and_then(|job| Ok(public_job(job)?.job)),
                )
            }
            crate::contracts::PortfolioAction::Get { run_id } => result_or_error(
                self.database
                    .call("portfolio_summary", move |store| {
                        store.portfolio_run_summary(&run_id)
                    })
                    .await,
            ),
            crate::contracts::PortfolioAction::Facts {
                run_id,
                kind,
                cursor,
                offset,
                limit,
            } => {
                validate_portfolio_page_limit(limit).map_err(|error| invalid_params(&error))?;
                let offset = page_cursor(cursor, offset, "offset")
                    .map_err(|error| invalid_params(&error))?
                    .unwrap_or(0);
                result_or_error(
                    self.database
                        .call("portfolio_facts", move |store| {
                            store.portfolio_facts(&run_id, kind, offset, limit)
                        })
                        .await,
                )
            }
            crate::contracts::PortfolioAction::List {
                cursor,
                offset,
                limit,
            } => {
                validate_portfolio_page_limit(limit).map_err(|error| invalid_params(&error))?;
                let offset = page_cursor(cursor, offset, "offset")
                    .map_err(|error| invalid_params(&error))?
                    .unwrap_or(0);
                result_or_error(
                    self.database
                        .call("portfolio_list", move |store| {
                            store.list_portfolio_runs(offset, limit)
                        })
                        .await,
                )
            }
        }
    }

    #[tool(
        description = "Create or revise one validated immutable quant policy revision",
        input_schema = tagged_schema::<PolicyWrite>(),
        annotations(
            title = "Policy Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn policy_write(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let write: PolicyWrite = parse_arguments("policy_write", arguments)?;
        match &write {
            PolicyWrite::Create { definition, .. } | PolicyWrite::Revise { definition, .. } => {
                definition
                    .validate()
                    .map_err(|error| invalid_params(&error))?;
            }
            // Sweep and compile-preview inputs are validated during expansion/compilation.
            PolicyWrite::Sweep { .. }
            | PolicyWrite::Preflight { .. }
            | PolicyWrite::CompilePreview { .. } => {}
        }
        let now = crate::contracts::UtcTimestamp::now();
        let result = match write {
            PolicyWrite::Sweep {
                request_id,
                family,
                template,
                mode,
                research,
            } => {
                self.database
                    .call("mcp_policy_sweep", move |store| {
                        Ok(serde_json::to_value(store.sweep_policy(
                            &request_id,
                            family,
                            &template,
                            &mode,
                            research.as_ref(),
                            now,
                        )?)?)
                    })
                    .await
            }
            PolicyWrite::Preflight {
                family,
                template,
                mode,
                research,
                ..
            } => crate::contracts::preflight_parameter_sweep(
                family,
                &template,
                &mode,
                research.as_ref(),
            )
            .and_then(|report| serde_json::to_value(report).map_err(LabError::from)),
            PolicyWrite::CompilePreview {
                spec,
                decision_interval,
            } => {
                backcraft_engine::policy_compiler::compile_compact_policy(&spec, decision_interval)
                    .and_then(|report| serde_json::to_value(report).map_err(LabError::from))
            }
            write => {
                self.database
                    .call("mcp_policy_write", move |store| {
                        Ok(serde_json::to_value(store.write_policy(&write, now)?)?)
                    })
                    .await
            }
        };
        result_or_error(result)
    }

    #[tool(
        description = "List policies, read an exact revision, inspect revision history, or list runs using it",
        input_schema = tagged_schema::<PolicyQuery>(),
        annotations(
            title = "Policy Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn policy_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let query: PolicyQuery = parse_arguments("policy_query", arguments)?;
        validate_policy_query(&query).map_err(|error| invalid_params(&error))?;
        let result = self
            .database
            .call("mcp_policy_query", move |store| match query {
                PolicyQuery::List {
                    cursor,
                    after_policy_id,
                    limit,
                } => {
                    let cursor = page_cursor(cursor, after_policy_id, "after_policy_id")?;
                    serde_json::to_value(store.list_policies(cursor.as_ref(), limit)?)
                        .map_err(Into::into)
                }
                PolicyQuery::Get { reference } => store
                    .load_policy_revision(&reference)?
                    .ok_or_else(|| LabError::InvalidConfig("unknown policy revision".into()))
                    .and_then(|revision| serde_json::to_value(revision).map_err(Into::into)),
                PolicyQuery::History {
                    policy_id,
                    cursor,
                    before_revision_number,
                    limit,
                } => {
                    let cursor =
                        page_cursor(cursor, before_revision_number, "before_revision_number")?;
                    serde_json::to_value(store.policy_history(&policy_id, cursor, limit)?)
                        .map_err(Into::into)
                }
                PolicyQuery::Runs {
                    reference,
                    cursor,
                    limit,
                } => serde_json::to_value(store.policy_runs(&reference, cursor.as_ref(), limit)?)
                    .map_err(Into::into),
            })
            .await;
        result_or_error(result)
    }

    #[tool(
        description = "List bounded durable run or job history using stable opaque cursors",
        input_schema = tagged_schema::<HistoryQuery>(),
        annotations(
            title = "History Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn history_query(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let query: HistoryQuery = parse_arguments("history_query", arguments)?;
        validate_history_query(&query).map_err(|error| invalid_params(&error))?;
        let result = self
            .database
            .call("mcp_history_query", move |store| match query {
                HistoryQuery::Runs { cursor, limit } => {
                    serde_json::to_value(store.run_history(cursor.as_ref(), limit)?)
                        .map_err(Into::into)
                }
                HistoryQuery::Jobs { cursor, limit } => {
                    serde_json::to_value(store.job_history(cursor.as_ref(), limit)?)
                        .map_err(Into::into)
                }
            })
            .await;
        result_or_error(result)
    }

    #[tool(
        description = "Resolve and freeze an explicit backtest plan with immutable input digests",
        input_schema = rmcp::handler::server::common::schema_for_type::<PlanRequest>(),
        annotations(
            title = "Plan Backtest",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn plan_backtest(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let request: PlanRequest = parse_arguments("plan_backtest", arguments)?;
        request
            .spec
            .validate()
            .map_err(|error| invalid_params(&error))?;
        let result = backcraft_runtime::plan_preparation::prepare(&self.database, request)
            .await
            .and_then(|plan| {
                let size = crate::contracts::plan_size(&plan)?;
                let mut value = serde_json::to_value(plan)?;
                value["active_limits"] = serde_json::to_value(crate::contracts::active_limits())?;
                value["request_size"] = serde_json::to_value(size)?;
                Ok(value)
            });
        result_or_error(result)
    }

    #[tool(
        description = "Estimate bounded backtest event counts and active limits from a top-level ExperimentSpec. Pure computation only; does not read or write datasets, policies, plans, or jobs. Use the returned segment guidance before planning a run.",
        input_schema = rmcp::handler::server::common::schema_for_type::<crate::contracts::ExperimentSpec>(),
        annotations(
            title = "Backtest Preflight",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn preflight_backtest(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let spec: crate::contracts::ExperimentSpec =
            parse_arguments("preflight_backtest", arguments)?;
        result_or_error(backcraft_research::planning::preflight_experiment_spec(
            &spec,
        ))
    }

    #[tool(
        description = "Submit a durable backtest job for a frozen plan and exact input digest; plans come from plan_backtest on the desktop or via `backcraft call`",
        input_schema = rmcp::handler::server::common::schema_for_type::<RunRequest>(),
        annotations(
            title = "Run Backtests",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn run_backtests(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let request: RunRequest = parse_arguments("run_backtests", arguments)?;
        let submission = JobSubmission {
            request_id: request.request_id.clone(),
            payload: JobPayload::Backtest { request },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }

    #[tool(
        description = "Get, request cancellation of, or retry one durable job by opaque ID",
        input_schema = tagged_schema::<JobControl>(),
        annotations(
            title = "Job Control",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn job_control(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let control: JobControl = parse_arguments("job_control", arguments)?;
        public_job_result(self.jobs.control(control).await, &self.database).await
    }

    #[tool(
        description = "Create, pause, resume or page durable batch/walk-forward suites. Candidates are exact policy revisions; selection uses past data, evaluation uses the committed winner, and results retain scenario/fold context.",
        input_schema = tagged_schema::<crate::contracts::ResearchSuiteAction>(),
        annotations(title = "Research Suite", read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn research_suite(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let action: crate::contracts::ResearchSuiteAction =
            parse_arguments("research_suite", arguments)?;
        match &action {
            crate::contracts::ResearchSuiteAction::Create { request } => {
                backcraft_research::research::expand_geometry(request)
                    .map_err(|e| invalid_params(&e))?;
            }
            crate::contracts::ResearchSuiteAction::List { limit, .. }
            | crate::contracts::ResearchSuiteAction::Cases { limit, .. }
            | crate::contracts::ResearchSuiteAction::Comparisons { limit, .. } => {
                crate::contracts::validate_research_page(*limit).map_err(|e| invalid_params(&e))?;
            }
            _ => {}
        }
        result_or_error(self.jobs.research_suite(action).await)
    }

    #[tool(
        description = "Manage persistent completed-candle collection schedules and per-market freshness. Cadence coalesces missed ticks; collection and bounded retries use the owned durable runner.",
        input_schema = tagged_schema::<crate::contracts::CollectionScheduleAction>(),
        annotations(title = "Collection Schedule", read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = true)
    )]
    async fn collection_schedule(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let action: crate::contracts::CollectionScheduleAction =
            parse_arguments("collection_schedule", arguments)?;
        match &action {
            crate::contracts::CollectionScheduleAction::Create { request } => {
                request.validate().map_err(|e| invalid_params(&e))?;
            }
            crate::contracts::CollectionScheduleAction::List { limit, .. } => {
                crate::contracts::validate_research_page(*limit).map_err(|e| invalid_params(&e))?;
            }
            _ => {}
        }
        result_or_error(self.jobs.collection_schedule(action).await)
    }
}

/// Portfolio fact and run pages share the projection page cap.
pub(super) fn validate_portfolio_page_limit(limit: u32) -> Result<(), LabError> {
    crate::contracts::validate_page_limit(limit, crate::contracts::MAX_PORTFOLIO_PROJECTION_PAGE)
}

fn required_dataset_id(id: Option<DatasetId>, action: &str) -> Result<DatasetId, McpError> {
    id.ok_or_else(|| {
        invalid_params(&LabError::InvalidConfig(format!(
            "dataset {action} requires dataset_id"
        )))
    })
}

fn validate_page_limit(limit: u32) -> Result<(), LabError> {
    crate::contracts::validate_page_limit(limit, MAX_DATASET_PAGE_RECORDS)
}

fn validate_policy_query(query: &PolicyQuery) -> Result<(), LabError> {
    match query {
        PolicyQuery::List { limit, .. }
        | PolicyQuery::History { limit, .. }
        | PolicyQuery::Runs { limit, .. } => validate_history_limit(*limit),
        PolicyQuery::Get { .. } => Ok(()),
    }
}

fn validate_history_query(query: &HistoryQuery) -> Result<(), LabError> {
    match query {
        HistoryQuery::Runs { limit, .. } | HistoryQuery::Jobs { limit, .. } => {
            validate_history_limit(*limit)
        }
    }
}

fn dataset_page(
    snapshot: crate::contracts::DatasetSnapshot,
    offset: u64,
    limit: u32,
) -> Result<DatasetQueryResult, LabError> {
    let offset = usize::try_from(offset)
        .map_err(|_| LabError::ResourceLimit("dataset offset exceeds platform capacity".into()))?;
    let limit = usize::try_from(limit)
        .map_err(|_| LabError::ResourceLimit("dataset limit exceeds platform capacity".into()))?;
    let total = snapshot.observations.len();
    let start = offset.min(total);
    let end = start.saturating_add(limit).min(total);
    let observations = snapshot.observations[start..end].to_vec();
    let next_offset = if end < total {
        Some(u64::try_from(end).map_err(|_| {
            LabError::ResourceLimit("dataset cursor exceeds platform capacity".into())
        })?)
    } else {
        None
    };
    Ok(DatasetQueryResult::Snapshot {
        manifest: Box::new(dataset_summary(snapshot.manifest)?),
        returned_count: u64::try_from(observations.len()).map_err(|_| {
            LabError::ResourceLimit("dataset page count exceeds platform capacity".into())
        })?,
        total_count: u64::try_from(total).map_err(|_| {
            LabError::ResourceLimit("dataset row count exceeds platform capacity".into())
        })?,
        truncated_reason: next_offset
            .is_some()
            .then(|| "page limit reached; continue with next_cursor".into()),
        items: observations,
        next_cursor: next_offset,
        next_offset,
    })
}

/// Group issues by (UTC date of start, market, kind, severity), ascending, and page the groups.
fn quality_summary_page(
    manifest: &DatasetManifest,
    offset: u64,
    limit: u32,
) -> Result<DatasetQueryResult, LabError> {
    let overflow =
        || LabError::ResourceLimit("quality summary count exceeds platform capacity".into());
    let mut groups: std::collections::BTreeMap<_, QualitySummaryRow> =
        std::collections::BTreeMap::new();
    for issue in &manifest.quality_issues {
        let date = issue.start.0.date_naive().to_string();
        let key = (
            date.clone(),
            issue.market.clone(),
            issue.kind,
            issue.severity,
        );
        let row = groups.entry(key).or_insert_with(|| QualitySummaryRow {
            date,
            market: issue.market.clone(),
            kind: issue.kind,
            severity: issue.severity,
            issue_count: 0,
            affected_count: 0,
            first_start: issue.start,
            last_end: issue.end,
        });
        row.issue_count += 1;
        row.affected_count = row
            .affected_count
            .checked_add(issue.count)
            .ok_or_else(overflow)?;
        row.first_start = row.first_start.min(issue.start);
        row.last_end = row.last_end.max(issue.end);
    }
    let total = groups.len();
    let start = usize::try_from(offset).map_or(total, |offset| offset.min(total));
    let rows: Vec<_> = groups
        .into_values()
        .skip(start)
        .take(usize::try_from(limit).map_err(|_| overflow())?)
        .collect();
    let end = start + rows.len();
    Ok(DatasetQueryResult::QualitySummary {
        dataset_id: manifest.id.clone(),
        returned_count: u64::try_from(rows.len()).map_err(|_| overflow())?,
        total_count: u64::try_from(total).map_err(|_| overflow())?,
        total_quality_issues: u64::try_from(manifest.quality_issues.len())
            .map_err(|_| overflow())?,
        next_cursor: if end < total {
            Some(u64::try_from(end).map_err(|_| overflow())?)
        } else {
            None
        },
        rows,
    })
}

fn dataset_summary(manifest: DatasetManifest) -> Result<DatasetSummary, LabError> {
    let total_quality_issues = u64::try_from(manifest.quality_issues.len()).map_err(|_| {
        LabError::ResourceLimit("quality issue count exceeds platform capacity".into())
    })?;
    let raw_object_count = u64::try_from(manifest.raw_objects.len()).map_err(|_| {
        LabError::ResourceLimit("raw object count exceeds platform capacity".into())
    })?;
    let mut quality_issues = manifest.quality_issues;
    let quality_limit = usize::try_from(MAX_DATASET_PAGE_RECORDS)
        .map_err(|_| LabError::ResourceLimit("quality issue limit is unsupported".into()))?;
    let quality_truncated_reason = if quality_issues.len() > quality_limit {
        quality_issues.truncate(quality_limit);
        Some(format!(
            "quality issue limit reached; first {MAX_DATASET_PAGE_RECORDS} returned"
        ))
    } else {
        None
    };
    Ok(DatasetSummary {
        schema_version: manifest.schema_version,
        id: manifest.id,
        request: manifest.request,
        coverage: manifest.coverage,
        status: manifest.status,
        row_count: manifest.row_count,
        normalizer_version: manifest.normalizer_version,
        gap_policy: manifest.gap_policy,
        semantic_digest: manifest.semantic_digest,
        provenance_digest: manifest.provenance_digest,
        origin: manifest.origin,
        raw_object_count,
        reuse: manifest.reuse,
        quality_issues: quality_issues
            .iter()
            .map(|issue| {
                let mut view = backcraft_engine::quality::classify_issue(issue)?;
                view.issue.raw_object_ids.truncate(MAX_ISSUE_RAW_OBJECT_IDS);
                Ok(QualityIssueSummary {
                    view,
                    raw_object_id_count: u64::try_from(issue.raw_object_ids.len()).map_err(
                        |_| {
                            LabError::ResourceLimit(
                                "raw object id count exceeds platform capacity".into(),
                            )
                        },
                    )?,
                })
            })
            .collect::<Result<_, LabError>>()?,
        total_quality_issues,
        quality_truncated_reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{
        CandleInterval, QualityIssue, QualityKind, QualitySeverity, RawObjectId, RequestId,
        UtcTimestamp,
    };

    /// The tool parses `JobControl` directly; the former `{action, job_id}` params
    /// shapes keep their meaning, and the shapes they refused stay refused.
    #[test]
    fn job_control_accepts_exactly_the_former_params_shapes() {
        for (shape, accepted) in [
            (
                serde_json::json!({"action": "get", "job_id": "job-1"}),
                true,
            ),
            (
                serde_json::json!({"job_id": "job-1", "action": "cancel"}),
                true,
            ),
            (
                serde_json::json!({"action": "retry", "job_id": "job-1"}),
                true,
            ),
            (
                serde_json::json!({"action": "status", "job_id": "job-1"}),
                false,
            ),
            (
                serde_json::json!({"action": "Get", "job_id": "job-1"}),
                false,
            ),
            (serde_json::json!({"action": "get"}), false),
            (serde_json::json!({"job_id": "job-1"}), false),
            (
                serde_json::json!({"action": "get", "job_id": "job-1", "extra": 1}),
                false,
            ),
            (serde_json::json!({"action": "get", "job_id": null}), false),
            (serde_json::json!({"action": "get", "job_id": 7}), false),
        ] {
            let arguments = shape.as_object().cloned().expect("object shape");
            let parsed = parse_arguments::<JobControl>("job_control", arguments);
            assert_eq!(parsed.is_ok(), accepted, "{shape}");
            if let Ok(control) = parsed {
                assert_eq!(serde_json::to_value(control).expect("serialize"), shape);
            }
        }
    }

    fn time(text: &str) -> UtcTimestamp {
        UtcTimestamp::parse_rfc3339(text).expect("fixture time")
    }

    fn issue(
        kind: QualityKind,
        start: &str,
        end: &str,
        count: u64,
        raw_ids: usize,
    ) -> QualityIssue {
        QualityIssue {
            kind,
            severity: QualitySeverity::Warning,
            market: MarketId::parse_upbit("KRW-BTC").expect("fixture market"),
            start: time(start),
            end: time(end),
            count,
            // Same shape the collector writes: every raw object of the market per issue.
            raw_object_ids: (0..raw_ids)
                .map(|index| {
                    RawObjectId::from_seed(&format!("raw-{index}")) // "raw-" + 64 hex
                })
                .collect(),
            detail: "fixture".into(),
        }
    }

    fn manifest(quality_issues: Vec<QualityIssue>) -> DatasetManifest {
        let digest = ContentHash::of_bytes(b"fixture");
        DatasetManifest {
            schema_version: "1".into(),
            id: DatasetId::new("dataset-fixture").expect("fixture id"),
            request: CollectRequest {
                request_id: RequestId::new("request-fixture").expect("fixture id"),
                markets: vec![MarketId::parse_upbit("KRW-BTC").expect("fixture market")],
                range: UtcRange::new(time("2026-01-01T00:00:00Z"), time("2026-01-28T00:00:00Z"))
                    .expect("fixture range"),
                data_resolution: CandleInterval::M1,
                warmup_bars: 0,
                completed_only: true,
            },
            coverage: UtcRange::new(time("2026-01-01T00:00:00Z"), time("2026-01-28T00:00:00Z"))
                .expect("fixture range"),
            status: DatasetStatus::BlockedData,
            row_count: 0,
            normalizer_version: "fixture".into(),
            gap_policy: "REJECT".into(),
            semantic_digest: digest.clone(),
            provenance_digest: digest,
            origin: MarketDataOrigin::SyntheticTestOnly,
            raw_objects: Vec::new(),
            quality_issues,
            reuse: None,
        }
    }

    /// Live failure: 1,206 issues each carrying every raw id of the market overflowed the
    /// 524,288-byte transport cap even at `limit=1`.
    #[test]
    fn get_summary_with_many_issues_and_raw_ids_stays_under_the_response_cap()
    -> Result<(), Box<dyn std::error::Error>> {
        let issues = (0..1_206)
            .map(|_| {
                issue(
                    QualityKind::UnknownSourceGap,
                    "2026-01-02T00:00:00Z",
                    "2026-01-02T00:05:00Z",
                    5,
                    200,
                )
            })
            .collect();
        let summary = serde_json::to_value(dataset_summary(manifest(issues))?)?;
        let bytes = serde_json::to_vec(&summary)?.len();
        assert!(
            bytes < crate::transport::MAX_RESPONSE_BYTES / 2,
            "summary is {bytes} bytes"
        );
        assert_eq!(summary["total_quality_issues"], 1_206);
        assert_eq!(
            summary["quality_issues"].as_array().map(Vec::len),
            Some(100)
        );
        assert_eq!(summary["quality_issues"][0]["raw_object_id_count"], 200);
        Ok(())
    }

    #[test]
    fn quality_summary_groups_by_utc_date_market_kind_and_severity_and_pages()
    -> Result<(), Box<dyn std::error::Error>> {
        let manifest = manifest(vec![
            issue(
                QualityKind::ZeroVolume,
                "2026-01-02T23:58:00Z",
                "2026-01-03T00:02:00Z",
                4,
                3,
            ),
            issue(
                QualityKind::ZeroVolume,
                "2026-01-02T01:00:00Z",
                "2026-01-02T01:03:00Z",
                3,
                3,
            ),
            issue(
                QualityKind::ZeroVolume,
                "2026-01-02T05:00:00Z",
                "2026-01-02T05:01:00Z",
                1,
                3,
            ),
            issue(
                QualityKind::UnknownSourceGap,
                "2026-01-02T07:00:00Z",
                "2026-01-02T07:10:00Z",
                10,
                3,
            ),
            issue(
                QualityKind::ZeroVolume,
                "2026-01-03T09:00:00Z",
                "2026-01-03T09:02:00Z",
                2,
                3,
            ),
        ]);
        let first = serde_json::to_value(quality_summary_page(&manifest, 0, 2)?)?;
        assert_eq!(first["total_quality_issues"], 5);
        assert_eq!(first["total_count"], 3);
        assert_eq!(first["returned_count"], 2);
        assert_eq!(first["next_cursor"], 2);
        let rows = first["rows"].as_array().expect("rows");
        // Date ascending, then kind order; an issue is attributed to the UTC date of its start.
        assert_eq!(rows[0]["date"], "2026-01-02");
        assert_eq!(rows[0]["kind"], "UNKNOWN_SOURCE_GAP");
        assert_eq!(rows[1]["date"], "2026-01-02");
        assert_eq!(rows[1]["kind"], "ZERO_VOLUME");
        assert_eq!(rows[1]["issue_count"], 3);
        assert_eq!(rows[1]["affected_count"], 8);
        assert_eq!(rows[1]["first_start"], "2026-01-02T01:00:00Z");
        assert_eq!(rows[1]["last_end"], "2026-01-03T00:02:00Z");
        let last = serde_json::to_value(quality_summary_page(&manifest, 2, 2)?)?;
        assert_eq!(last["returned_count"], 1);
        assert_eq!(last["rows"][0]["date"], "2026-01-03");
        assert!(last["next_cursor"].is_null());
        Ok(())
    }
}
