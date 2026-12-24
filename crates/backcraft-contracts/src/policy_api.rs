//! Bounded policy authoring and immutable execution-history JSON interfaces.
use super::{
    AttemptId, CandleInterval, ContentHash, JobId, JobStatus, MarketId, PlanId,
    PolicyConditionRole, PolicyDefinition, PolicyId, PolicyOrigin, PolicyRevisionId,
    PolicyRevisionRef, PolicySignalExpiry, PolicyStateScope, RequestId, RunId, StrategyKind,
    UtcTimestamp,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Compact indicator specification using expression syntax such as
/// `ema(close, 20, interval=h1)` or `rsi(14, market=KRW-BTC)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactIndicatorSpec {
    pub id: String,
    pub expr: String,
}

/// Compact state slot specification with a numeric expression for `next`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactStateSpec {
    pub id: String,
    pub initial: f64,
    #[serde(default)]
    pub scope: PolicyStateScope,
    pub next: String,
}

/// Compact ordered rule specification with optional semantic condition role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactRuleSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<PolicyConditionRole>,
    pub when: String,
    pub target: String,
}

/// Compact Policy DSL specification compiled into a canonical [`PolicyDefinition`].
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompactPolicySpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub indicators: Vec<CompactIndicatorSpec>,
    #[serde(default)]
    pub states: Vec<CompactStateSpec>,
    pub rules: Vec<CompactRuleSpec>,
    pub fallback: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal_expiry: Option<PolicySignalExpiry>,
}

/// Exact structural AST metrics computed over the compiled rules program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompiledAstMetrics {
    pub node_count: usize,
    pub max_depth: usize,
    pub indicator_count: usize,
    pub state_count: usize,
    pub rule_count: usize,
    pub window_slots: usize,
}

/// Required completed-bar warmup for one source candle stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompiledSourceWarmup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_market: Option<MarketId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_interval: Option<CandleInterval>,
    pub warmup_bars: usize,
}

/// Non-fatal static analysis finding detected on a compiled rules policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyStaticWarning {
    pub code: String,
    pub path: String,
    pub message: String,
}

/// Compiled canonical policy definition plus digest, AST metrics, warmup, and lint warnings.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyCompilePreviewReport {
    pub definition: PolicyDefinition,
    pub definition_digest: ContentHash,
    pub ast_metrics: CompiledAstMetrics,
    pub required_warmup: Vec<CompiledSourceWarmup>,
    pub static_warnings: Vec<PolicyStaticWarning>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PolicyWrite {
    Create {
        request_id: RequestId,
        definition: PolicyDefinition,
    },
    Revise {
        request_id: RequestId,
        policy_id: PolicyId,
        expected_parent_revision_id: PolicyRevisionId,
        definition: PolicyDefinition,
    },
    /// Expand a deterministic custom `RULES` parameter sweep into one immutable
    /// policy per candidate; identical parameter sets reuse the existing policy.
    Sweep {
        request_id: RequestId,
        rules_template: CompactPolicySpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision_interval: Option<CandleInterval>,
        mode: super::ParameterSweepMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        research: Option<super::SweepResearchContext>,
    },
    /// Calculate candidate and optional research-suite resource counts for a
    /// custom `RULES` parameter sweep without creating policy revisions.
    Preflight {
        request_id: RequestId,
        rules_template: CompactPolicySpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision_interval: Option<CandleInterval>,
        mode: super::ParameterSweepMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        research: Option<super::SweepResearchContext>,
    },
    /// Compile a compact human/AI-readable expression spec into a validated
    /// canonical `PolicyDefinition`, compute per-stream required warmups, and
    /// run static lints without writing to storage.
    CompilePreview {
        spec: CompactPolicySpec,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision_interval: Option<CandleInterval>,
    },
}

/// Sweep plan plus the exact policy revisions it froze or reused.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicySweepResult {
    pub plan: super::SweepPlan,
    pub revisions: Vec<PolicyRevisionSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum PolicyQuery {
    List {
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<PolicyId>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    Get {
        reference: PolicyRevisionRef,
    },
    History {
        policy_id: PolicyId,
        /// The previous answer's `next_cursor`, unchanged; absent for the first page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cursor: Option<u32>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    Runs {
        reference: PolicyRevisionRef,
        cursor: Option<RunHistoryCursor>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyHeader {
    pub policy_id: PolicyId,
    pub family: StrategyKind,
    pub origin: PolicyOrigin,
    pub created_at: UtcTimestamp,
    pub name: String,
    pub head: PolicyRevisionRef,
    pub revision_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyRevisionSummary {
    pub reference: PolicyRevisionRef,
    pub revision_number: u32,
    pub parent_revision_id: Option<PolicyRevisionId>,
    pub name: String,
    pub created_at: UtcTimestamp,
    pub request_id: RequestId,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryPage<T, C> {
    pub items: Vec<T>,
    pub returned_count: u64,
    pub total_count: u64,
    pub next_cursor: Option<C>,
    pub truncated_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunHistoryCursor {
    pub created_at: UtcTimestamp,
    pub run_id: RunId,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobHistoryCursor {
    pub created_at: UtcTimestamp,
    pub job_id: JobId,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryQuery {
    Runs {
        cursor: Option<RunHistoryCursor>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
    Jobs {
        cursor: Option<JobHistoryCursor>,
        /// Page size; 50 when omitted.
        #[serde(default = "super::default_page_limit")]
        limit: u32,
    },
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HistoryJobKind {
    Collect,
    Backtest,
    PortfolioBacktest,
    Export,
    Verify,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RunHistoryEntry {
    pub run_id: RunId,
    pub job_id: JobId,
    pub attempt_id: AttemptId,
    pub plan_id: PlanId,
    pub created_at: UtcTimestamp,
    pub status: JobStatus,
    pub input_digest: ContentHash,
    pub semantic_digest: Option<ContentHash>,
    pub completed_models: u64,
    pub blocked_models: u64,
    pub failed_models: u64,
    pub model_count: u64,
    pub policy_revisions: Vec<PolicyRevisionRef>,
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JobHistoryEntry {
    pub job_id: JobId,
    pub request_id: RequestId,
    pub created_at: UtcTimestamp,
    pub kind: HistoryJobKind,
    pub status: JobStatus,
    pub attempt_count: u32,
    pub current_attempt_id: AttemptId,
}

#[cfg(test)]
mod tests {
    use super::PolicyWrite;

    #[test]
    fn test_daytrader_rules_example_validates_against_policy_contract() {
        const FIXTURE_RAW: &str =
            include_str!("../tests/fixtures/policy-create-daytrader-rules.json");
        let docs_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/operator/examples/policy-create-daytrader-rules.json");
        if docs_path.exists() {
            let docs_raw = std::fs::read_to_string(&docs_path).unwrap();
            assert_eq!(
                docs_raw.trim(),
                FIXTURE_RAW.trim(),
                "docs/operator/examples/policy-create-daytrader-rules.json drifted from committed CI fixture"
            );
        }
        let write: PolicyWrite = serde_json::from_str(FIXTURE_RAW).unwrap();
        match write {
            PolicyWrite::Create { definition, .. } => {
                definition.validate().unwrap();
            }
            PolicyWrite::Revise { .. }
            | PolicyWrite::Sweep { .. }
            | PolicyWrite::Preflight { .. }
            | PolicyWrite::CompilePreview { .. } => {
                panic!("expected PolicyWrite::Create in policy-create-daytrader-rules.json");
            }
        }
    }
}
