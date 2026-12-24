//! `schemas`: the published public DTO and MCP JSON Schema catalog.

use crate::args::flag_value;
use backcraft_cli::contracts::{CandleRecord, LabError, MarketId, ProbeReport};
use backcraft_interface::mcp;
use std::path::PathBuf;

/// The committed schema tree the CLI skill guide links; the drift test pins it to the generator.
const SCHEMA_DIR: &str = "skill_backcraft/cli_skill_guide/schema";

/// Generate the public typed input, ledger and result JSON Schemas.
#[expect(
    clippy::too_many_lines,
    reason = "declarative public DTO schema catalog; no repeated behavioral logic"
)]
pub(super) fn run_schemas(args: &[String]) -> Result<(), LabError> {
    let out = PathBuf::from(flag_value(args, "--out").unwrap_or_else(|| SCHEMA_DIR.into()));
    std::fs::create_dir_all(&out)
        .map_err(|error| LabError::InvalidConfig(format!("create {}: {error}", out.display())))?;
    let schemas = [
        (
            "decision-analysis-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DecisionAnalysisResponse
            ))?,
        ),
        (
            "recorded-decision-explanation",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::RecordedDecisionExplanation
            ))?,
        ),
        (
            "decision-preparation",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DecisionPreparation
            ))?,
        ),
        (
            "admission-deferred-fact",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AdmissionDeferredFact
            ))?,
        ),
        (
            "paper-decision-review",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperDecisionReview
            ))?,
        ),
        (
            "paper-review-audit-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperReviewAuditResponse
            ))?,
        ),
        (
            "counterfactual-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::CounterfactualReport
            ))?,
        ),
        (
            "live-order-control-response",
            schema_json(&schemars::schema_for!(
                backcraft_upbit::upbit::live_order_control::LiveOrderControlResponse
            ))?,
        ),
        (
            "sweep-preflight-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::SweepPreflightReport
            ))?,
        ),
        (
            "schedule-recovery-state",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ScheduleRecoveryState
            ))?,
        ),
        (
            "portfolio-result-summary",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioResultSummary,
                >
            ))?,
        ),
        (
            "portfolio-equity",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioProjectionPage<
                        backcraft_cli::contracts::PortfolioEquityPoint,
                    >,
                >
            ))?,
        ),
        (
            "portfolio-allocations",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioProjectionPage<
                        backcraft_cli::contracts::PortfolioAllocationPoint,
                    >,
                >
            ))?,
        ),
        (
            "portfolio-rebalances",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioProjectionPage<
                        backcraft_cli::contracts::PortfolioRebalancePoint,
                    >,
                >
            ))?,
        ),
        (
            "portfolio-contributions",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioContributions,
                >
            ))?,
        ),
        (
            "portfolio-regime-timeline",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioProjectionPage<
                        backcraft_cli::contracts::PortfolioRegimeTimelinePoint,
                    >,
                >
            ))?,
        ),
        (
            "portfolio-regime-summary",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioProjection<
                    backcraft_cli::contracts::PortfolioRegimeResult,
                >
            ))?,
        ),
        (
            "research-suite-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ResearchSuiteRequest
            ))?,
        ),
        (
            "research-suite-summary",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::SuiteSummary
            ))?,
        ),
        (
            "research-suite-case",
            schema_json(&schemars::schema_for!(backcraft_cli::contracts::SuiteCase))?,
        ),
        (
            "research-comparison-row",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::SuiteComparisonRow
            ))?,
        ),
        (
            "collection-schedule-record",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::CollectionScheduleRecord
            ))?,
        ),
        (
            "collection-freshness",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::CollectionFreshness
            ))?,
        ),
        (
            "storage-maintenance-result",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::StorageMaintenanceResult
            ))?,
        ),
        (
            "artifact-query-result",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ArtifactQueryResult
            ))?,
        ),
        (
            "limit-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::LimitReport
            ))?,
        ),
        (
            "run-result-summary",
            schema_json(&schemars::schema_for!(
                backcraft_storage::storage::RunResultSummary
            ))?,
        ),
        (
            "model-cost-summary",
            schema_json(&schemars::schema_for!(
                backcraft_storage::storage::ModelCostSummary
            ))?,
        ),
        (
            "quality-issue-view",
            schema_json(&schemars::schema_for!(
                backcraft_engine::quality::QualityIssueView
            ))?,
        ),
        (
            "policy-definition",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDefinition
            ))?,
        ),
        (
            "policy-revision",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyRevision
            ))?,
        ),
        (
            "automation-adoption-write-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationAdoptionWriteResponse
            ))?,
        ),
        (
            "automation-adoption-approval",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationAdoptionApproval
            ))?,
        ),
        (
            "automation-capital-write-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationCapitalWriteResponse
            ))?,
        ),
        (
            "automation-capital-allocation-projection",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationCapitalAllocationProjection
            ))?,
        ),
        (
            "automation-session-view",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationSessionView
            ))?,
        ),
        (
            "automation-session-command-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationSessionCommandResponse
            ))?,
        ),
        (
            "automation-session-request-readback",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationSessionRequestReadback
            ))?,
        ),
        (
            "automation-event-page",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationEventPage
            ))?,
        ),
        (
            "automation-ledger-page",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationLedgerPage
            ))?,
        ),
        (
            "automation-decision-page",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationDecisionPage
            ))?,
        ),
        (
            "automation-decision-detail",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationDecisionDetail
            ))?,
        ),
        (
            "automation-performance-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationPerformanceReport
            ))?,
        ),
        (
            "automation-trade-episodes-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationTradeEpisodesReport
            ))?,
        ),
        (
            "automation-rejected-adoption-request-page",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationRejectedAdoptionRequestPage
            ))?,
        ),
        (
            "live-status-projection",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::LiveStatusProjection
            ))?,
        ),
        (
            "portfolio-overview",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PortfolioOverview
            ))?,
        ),
        (
            "session-chart-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::SessionChartRequest
            ))?,
        ),
        (
            "session-chart-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::SessionChartResponse
            ))?,
        ),
        (
            "pnl-waveform-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PnlWaveformRequest
            ))?,
        ),
        (
            "pnl-waveform-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PnlWaveformResponse
            ))?,
        ),
        (
            "automation-review-snapshot",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationReviewSnapshot
            ))?,
        ),
        (
            "automation-review-export-manifest",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationReviewExportManifest
            ))?,
        ),
        (
            "automation-review-export-chunk",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationReviewExportChunk
            ))?,
        ),
        (
            "delete-preview",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DeletePreview
            ))?,
        ),
        (
            "delete-outcome",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DeleteOutcome
            ))?,
        ),
        (
            "policy-delete-preview-echo",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeletePreviewEcho
            ))?,
        ),
        (
            "policy-delete-item-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteItemRequest
            ))?,
        ),
        (
            "policy-delete-item-status",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteItemStatus
            ))?,
        ),
        (
            "policy-delete-request-state",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteRequestState
            ))?,
        ),
        (
            "policy-delete-reason-code",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteReasonCode
            ))?,
        ),
        (
            "policy-delete-remediation-code",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteRemediationCode
            ))?,
        ),
        (
            "policy-delete-effect",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteEffect
            ))?,
        ),
        (
            "policy-delete-write-error-code",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteWriteErrorCode
            ))?,
        ),
        (
            "policy-delete-write-error-detail",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteWriteErrorDetail
            ))?,
        ),
        (
            "policy-delete-write-error",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteWriteError
            ))?,
        ),
        (
            "policy-delete-item-readback",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteItemReadback
            ))?,
        ),
        (
            "policy-delete-counts",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteCounts
            ))?,
        ),
        (
            "policy-delete-readback",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyDeleteReadback
            ))?,
        ),
        (
            "candle-record",
            schema_json(&schemars::schema_for!(CandleRecord))?,
        ),
        (
            "probe-report",
            schema_json(&schemars::schema_for!(ProbeReport))?,
        ),
        ("market-id", schema_json(&schemars::schema_for!(MarketId))?),
        (
            "dataset-snapshot",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DatasetSnapshot
            ))?,
        ),
        (
            "backtest-preflight-response",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::BacktestPreflightResponse
            ))?,
        ),
        (
            "kst-daily-debrief-request",
            schema_json(&schemars::schema_for!(
                backcraft_reporting::reporting::metrics::KstDailyDebriefRequest
            ))?,
        ),
        (
            "automation-account-daily-settlement",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationAccountDailySettlement
            ))?,
        ),
        (
            "debrief-receipt-import-result",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::DebriefReceiptImportResult
            ))?,
        ),
        (
            "automation-operational-dashboard",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::AutomationOperationalDashboard
            ))?,
        ),
        (
            "paper-shadow-request",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperShadowRequest
            ))?,
        ),
        (
            "paper-shadow-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PaperShadowReport
            ))?,
        ),
        (
            "resolved-plan",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ResolvedPlan
            ))?,
        ),
        (
            "run-bundle",
            schema_json(&schemars::schema_for!(backcraft_cli::contracts::RunBundle))?,
        ),
        (
            "model-ledger",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ModelLedger
            ))?,
        ),
        (
            "job-submission",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::JobSubmission
            ))?,
        ),
        (
            "job-record",
            schema_json(&schemars::schema_for!(backcraft_cli::contracts::JobRecord))?,
        ),
        (
            "result-query",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ResultQuery
            ))?,
        ),
        (
            "validation-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ValidationReport
            ))?,
        ),
        (
            "artifact-ref",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ArtifactRef
            ))?,
        ),
        (
            "mcp-trading-control-status",
            schema_json(&schemars::schema_for!(
                backcraft_upbit::upbit::control::TradingControlStatus
            ))?,
        ),
        (
            "policy-compile-preview-report",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::PolicyCompilePreviewReport
            ))?,
        ),
        (
            "run-diagnostic-digest",
            schema_json(&schemars::schema_for!(
                backcraft_reporting::reporting::diagnostic_digest::RunDiagnosticDigest
            ))?,
        ),
        (
            "actionable-error-hint",
            schema_json(&schemars::schema_for!(
                backcraft_cli::contracts::ActionableErrorHint
            ))?,
        ),
    ];
    for (name, text) in &schemas {
        std::fs::write(out.join(format!("{name}.json")), format!("{text}\n"))
            .map_err(|error| LabError::Internal(format!("write schema {name}: {error}")))?;
    }
    // Tool inputs come only from the served catalog, so every lane and file is one schema.
    let tools_out = out.join("tools");
    std::fs::create_dir_all(&tools_out).map_err(|error| {
        LabError::InvalidConfig(format!("create {}: {error}", tools_out.display()))
    })?;
    let tools = mcp::LabMcpService::tool_catalog();
    for tool in &tools {
        let text = serde_json::to_string_pretty(tool.input_schema.as_ref())?;
        std::fs::write(
            tools_out.join(format!("{}.json", tool.name)),
            format!("{text}\n"),
        )
        .map_err(|error| LabError::Internal(format!("write tool schema {}: {error}", tool.name)))?;
    }
    // A retired or renamed tool must not leave a second, stale schema behind in tools/.
    let served: std::collections::BTreeSet<String> = tools
        .iter()
        .map(|tool| format!("{}.json", tool.name))
        .collect();
    let entries = std::fs::read_dir(&tools_out)
        .map_err(|error| LabError::Internal(format!("read {}: {error}", tools_out.display())))?;
    for entry in entries {
        let path = entry
            .map_err(|error| LabError::Internal(format!("read tool schema entry: {error}")))?
            .path();
        let stale = path
            .extension()
            .is_some_and(|extension| extension == "json")
            && path.is_file()
            && !path
                .file_name()
                .is_some_and(|name| served.contains(name.to_string_lossy().as_ref()));
        if stale {
            std::fs::remove_file(&path).map_err(|error| {
                LabError::Internal(format!("remove stale {}: {error}", path.display()))
            })?;
        }
    }
    println!(
        "wrote {} schemas and {} tool input schemas to {}",
        schemas.len(),
        tools.len(),
        out.display()
    );
    Ok(())
}

fn schema_json(schema: &schemars::Schema) -> Result<String, LabError> {
    serde_json::to_string_pretty(schema).map_err(Into::into)
}

#[cfg(test)]
mod cli_manual_tests;

#[cfg(test)]
mod tests {
    use super::{SCHEMA_DIR, mcp, run_schemas};
    use crate::test_support::{TempRoot, strings};
    use std::collections::BTreeMap;
    use std::path::Path;

    /// Every `*.json` under `root` and `root/tools`, by relative path, with its bytes.
    fn schema_files(root: &Path) -> Result<BTreeMap<String, Vec<u8>>, std::io::Error> {
        let mut files = BTreeMap::new();
        for folder in ["", "tools"] {
            for entry in std::fs::read_dir(root.join(folder))? {
                let path = entry?.path();
                if path.is_file()
                    && path
                        .extension()
                        .is_some_and(|extension| extension == "json")
                {
                    let name = path.file_name().unwrap_or_default().to_string_lossy();
                    let relative = if folder.is_empty() {
                        name.into_owned()
                    } else {
                        format!("{folder}/{name}")
                    };
                    files.insert(relative, std::fs::read(&path)?);
                }
            }
        }
        Ok(files)
    }

    #[test]
    fn committed_schema_tree_equals_the_generator_output() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = TempRoot::new("schemas-drift")?;
        run_schemas(&strings(&["--out", &root.0.to_string_lossy()]))?;
        let generated = schema_files(&root.0)?;
        let committed = schema_files(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join(SCHEMA_DIR),
        )?;
        let mut drift = Vec::new();
        for (name, bytes) in &generated {
            match committed.get(name) {
                None => drift.push(format!("missing {name}")),
                Some(stored) if stored != bytes => drift.push(format!("stale {name}")),
                Some(_) => {}
            }
        }
        // The generator prunes only tools/, so a top-level orphan must be deleted by hand.
        drift.extend(
            committed
                .keys()
                .filter(|name| !generated.contains_key(*name))
                .map(|name| format!("not generated (delete it) {name}")),
        );
        assert!(
            drift.is_empty(),
            "{SCHEMA_DIR} drifted from the code; run `backcraft schemas --out {SCHEMA_DIR}`:\n{}",
            drift.join("\n")
        );
        Ok(())
    }

    #[test]
    fn tool_schema_files_equal_the_served_input_schemas() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = TempRoot::new("schemas")?;
        std::fs::create_dir_all(root.0.join("tools"))?;
        std::fs::write(root.0.join("tools/retired_tool.json"), "{}\n")?;
        run_schemas(&strings(&["--out", &root.0.to_string_lossy()]))?;
        let mut served = std::collections::BTreeMap::new();
        let mut titles = std::collections::BTreeSet::new();
        for tool in mcp::LabMcpService::tool_catalog() {
            if let Some(title) = tool.input_schema.get("title").and_then(|t| t.as_str()) {
                titles.insert(title.to_owned());
            }
            served.insert(
                format!("{}.json", tool.name),
                serde_json::to_value(tool.input_schema.as_ref())?,
            );
        }
        let mut written = std::collections::BTreeMap::new();
        for entry in std::fs::read_dir(root.0.join("tools"))? {
            let path = entry?.path();
            let text = std::fs::read_to_string(&path)?;
            written.insert(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                serde_json::from_str::<serde_json::Value>(&text)?,
            );
        }
        assert!(!served.is_empty());
        assert_eq!(
            written, served,
            "tools/ holds exactly the served input schemas"
        );
        // One schema per tool: no top-level DTO file may restate a whole tool input.
        for entry in std::fs::read_dir(&root.0)? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let schema: serde_json::Value =
                    serde_json::from_str(&std::fs::read_to_string(&path)?)?;
                assert!(
                    schema
                        .get("title")
                        .and_then(serde_json::Value::as_str)
                        .is_none_or(|title| !titles.contains(title)),
                    "{} duplicates a tool input; use tools/<tool>.json",
                    path.display()
                );
            }
        }
        Ok(())
    }
}
