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
    DatasetStatus, HistoryQuery, JobControl, JobId, JobPayload, JobSubmission, LabError,
    MarketDataOrigin, MarketId, PlanRequest, PolicyQuery, PolicyWrite, ProbeCount, RunRequest,
    UtcRange, page_cursor,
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

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum JobControlAction {
    Get,
    Cancel,
    Retry,
}

/// Explicit job action by opaque ID.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobControlParams {
    pub action: JobControlAction,
    pub job_id: JobId,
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
}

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
    quality_issues: Vec<backcraft_engine::quality::QualityIssueView>,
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
        let database =
            (params.save_raw && !self.exposure.public_no_auth()).then_some(&self.database);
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
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "data collection submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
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
        description = "List dataset IDs or read one bounded immutable snapshot page",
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
                let dataset_id = params.dataset_id.ok_or_else(|| {
                    invalid_params(&LabError::InvalidConfig(
                        "dataset get requires dataset_id".into(),
                    ))
                })?;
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
                if self.exposure.public_no_auth() {
                    return tool_error(&LabError::Conflict(
                        "portfolio backtest submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
                    ));
                }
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
        if self.exposure.public_no_auth()
            && !matches!(
                &write,
                PolicyWrite::Preflight { .. } | PolicyWrite::CompilePreview { .. }
            )
        {
            return tool_error(&LabError::Conflict(
                "policy mutation is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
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
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "backtest planning is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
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
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "backtest job submission is disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
        let submission = JobSubmission {
            request_id: request.request_id.clone(),
            payload: JobPayload::Backtest { request },
        };
        public_job_result(self.jobs.submit(submission).await, &self.database).await
    }

    #[tool(
        description = "Get, request cancellation of, or retry one durable job by opaque ID",
        input_schema = rmcp::handler::server::common::schema_for_type::<JobControlParams>(),
        annotations(
            title = "Job Control",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    async fn job_control(&self, arguments: JsonObject) -> Result<CallToolResult, McpError> {
        let params: JobControlParams = parse_arguments("job_control", arguments)?;
        if self.exposure.public_no_auth()
            && matches!(
                params.action,
                JobControlAction::Cancel | JobControlAction::Retry
            )
        {
            return tool_error(&LabError::Conflict(
                "job mutations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
        let control = match params.action {
            JobControlAction::Get => JobControl::Get {
                job_id: params.job_id,
            },
            JobControlAction::Cancel => JobControl::Cancel {
                job_id: params.job_id,
            },
            JobControlAction::Retry => JobControl::Retry {
                job_id: params.job_id,
            },
        };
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
        if self.exposure.public_no_auth()
            && matches!(
                &action,
                crate::contracts::ResearchSuiteAction::Create { .. }
                    | crate::contracts::ResearchSuiteAction::Pause { .. }
                    | crate::contracts::ResearchSuiteAction::Resume { .. }
            )
        {
            return tool_error(&LabError::Conflict(
                "research suite mutations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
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
        if self.exposure.public_no_auth()
            && matches!(
                &action,
                crate::contracts::CollectionScheduleAction::Create { .. }
                    | crate::contracts::CollectionScheduleAction::Pause { .. }
                    | crate::contracts::CollectionScheduleAction::Resume { .. }
            )
        {
            return tool_error(&LabError::Conflict(
                "schedule mutations are disabled when public_no_auth is enabled; authenticated local or bearer access required".into(),
            ));
        }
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
            .map(backcraft_engine::quality::classify_issue)
            .collect::<Result<_, _>>()?,
        total_quality_issues,
        quality_truncated_reason,
    })
}
