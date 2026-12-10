//! Typed units and linked read projections derived from immutable ledger facts.

use super::{ReasonCode, SignalId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PriceCostAttributionUnit {
    /// Correct quantity-weighted signed quote-currency amount.
    Krw,
    /// Immutable `FillRecord.price_cost_attribution` signed price delta.
    KrwPerBaseUnit,
    /// Historical review values summed signed KRW-per-base-unit deltas without quantity weights.
    #[default]
    LegacySumKrwPerBaseUnit,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EpisodeExitDetails {
    pub execution_result: Option<ReasonCode>,
    pub closing_signal_id: Option<SignalId>,
    pub strategy_exit_reasons: Vec<ReasonCode>,
    /// The policy rule that fired the closing signal, from that decision's
    /// own trace. Absent when no rule did: built-in strategies, protection
    /// exits, the policy fallback and end-of-run liquidation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy_exit_rule_id: Option<String>,
}

/// Canonical MCP and OAuth connection diagnostic error codes per PROJECT.md.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "code", rename_all = "PascalCase")]
pub enum McpDiagnosticErrorCode {
    TokenExpired,
    AuthenticationFailed,
    InsufficientPermissions,
    ServerOutage,
    ToolMismatch,
    RateLimitExceeded { retry_after_secs: u64 },
    ReconnectNeeded,
}

/// Structured diagnostic error response for MCP HTTP and JSON-RPC transport layers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpDiagnosticError {
    /// Canonical diagnostic error code.
    pub error_code: McpDiagnosticErrorCode,
    /// RFC 6750 or OAuth 2.0 error attribute string (e.g. "`invalid_token`", "`insufficient_scope`").
    pub rfc_error: String,
    /// Human-readable description of the failure reason.
    pub error_description: String,
    /// Concrete actionable remediation instruction for the operator or LLM agent.
    pub remediation: String,
    /// Optional retry interval in seconds when rate-limited or temporarily unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
    /// Optional required scope name when access is denied due to insufficient permissions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_scope: Option<String>,
}
