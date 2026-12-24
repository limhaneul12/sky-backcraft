//! Side-effect profiles and minimal invocation examples of the MCP tools.

use serde::{Deserialize, Serialize};

/// Explicit side-effect and safety annotation profile for an MCP tool (Requirement 3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors the 4 MCP tool annotation booleans plus side-effect classification"
)]
pub struct McpToolSideEffectProfile {
    pub tool_name: String,
    pub read_only_hint: bool,
    pub destructive_hint: bool,
    pub idempotent_hint: bool,
    pub open_world_hint: bool,
    pub mutates_state: bool,
    pub side_effect_summary: String,
}

/// Return the canonical side-effect profile for a registered MCP tool.
#[must_use]
pub fn tool_side_effect_profile(tool_name: &str) -> Option<McpToolSideEffectProfile> {
    let read_only = mcp_tool_is_read_only(tool_name);
    let destructive = mcp_tool_is_destructive(tool_name);
    let open_world = mcp_tool_is_open_world(tool_name);
    let known = read_only || destructive || open_world || mcp_tool_is_state_write(tool_name);
    if !known {
        return None;
    }
    let idempotent = read_only || mcp_tool_state_write_is_idempotent(tool_name);
    let mutates_state = !read_only;
    let side_effect_summary = if read_only {
        "Pure read-only query; never mutates policies, sessions, ledgers, or trading control."
            .to_owned()
    } else if tool_name == "realtime_private_restart" {
        "Restarts the native private account WebSocket and refreshes its REST baseline without changing order or trading controls."
            .to_owned()
    } else if destructive {
        "Non-additive state change or deletion; tool-specific authorization and safety gates apply."
            .to_owned()
    } else {
        "Bounded lab state write or background job submission.".to_owned()
    };
    Some(McpToolSideEffectProfile {
        tool_name: tool_name.to_owned(),
        read_only_hint: read_only,
        destructive_hint: destructive,
        idempotent_hint: idempotent,
        open_world_hint: open_world,
        mutates_state,
        side_effect_summary,
    })
}

fn mcp_tool_is_read_only(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "lab_status"
            | "market_catalog_query"
            | "market_microstructure_query"
            | "market_screener_query"
            | "realtime_status"
            | "preflight_backtest"
            | "automation_session_query"
            | "live_status"
            | "portfolio_overview"
            | "dataset_query"
            | "decision_analysis_query"
            | "history_query"
            | "policy_query"
            | "policy_delete_query"
            | "paper_review_query"
            | "result_query"
            | "artifact_query"
            | "resource_delete_preview"
            | "upbit_account_balances"
            | "upbit_order_chance"
            | "upbit_order_get"
            | "upbit_orders_open"
            | "upbit_orders_closed"
            | "upbit_order_preview"
            | "upbit_order_reconcile"
    )
}

fn mcp_tool_is_destructive(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "resource_hard_delete"
            | "storage_maintenance"
            | "policy_delete_write"
            | "live_order_control"
            | "trading_control"
    )
}

fn mcp_tool_is_open_world(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "realtime_private_restart"
            | "market_catalog_query"
            | "market_microstructure_query"
            | "market_screener_query"
            | "probe_upbit"
            | "collect_data"
            | "collection_schedule"
            | "upbit_account_balances"
            | "upbit_order_chance"
            | "upbit_order_get"
            | "upbit_orders_open"
            | "upbit_orders_closed"
            | "upbit_order_reconcile"
            | "automation_session_write"
    )
}

fn mcp_tool_is_state_write(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "automation_adoption_write"
            | "automation_capital_write"
            | "daily_debrief_receipt"
            | "policy_write"
            | "plan_backtest"
            | "run_backtests"
            | "portfolio_backtest"
            | "verify_run"
            | "export_report"
            | "job_control"
            | "research_suite"
            | "paper_session_query"
            | "paper_session_write"
    )
}

fn mcp_tool_state_write_is_idempotent(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "collect_data"
            | "daily_debrief_receipt"
            | "portfolio_backtest"
            | "policy_write"
            | "policy_delete_write"
            | "plan_backtest"
            | "run_backtests"
            | "verify_run"
            | "export_report"
            | "paper_session_write"
            | "automation_adoption_write"
            | "automation_capital_write"
            | "automation_session_write"
            | "live_order_control"
            | "trading_control"
    )
}

/// Return a minimal, schema-valid invocation example for an MCP tool (Requirement 3.2).
#[must_use]
pub fn tool_minimal_invocation_example(tool_name: &str) -> Option<serde_json::Value> {
    match tool_name {
        "market_catalog_query" => Some(serde_json::json!({
            "limit": 50
        })),
        "market_screener_query" => Some(serde_json::json!({
            "limit": 20,
            "sort_by": "acc_trade_price24h_desc"
        })),
        "market_microstructure_query" => Some(serde_json::json!({
            "market": "KRW-BTC",
            "orderbook_levels": 15,
            "trade_limit": 20
        })),
        "probe_upbit" => Some(serde_json::json!({
            "market": "KRW-BTC",
            "interval": "m1",
            "count": 2
        })),
        "lab_status"
        | "live_status"
        | "portfolio_overview"
        | "realtime_status"
        | "realtime_private_restart"
        | "upbit_account_balances" => Some(serde_json::json!({})),
        "dataset_query" | "policy_query" => Some(serde_json::json!({
            "action": "list"
        })),
        "decision_analysis_query" => Some(serde_json::json!({
            "action": "overview",
            "population": {
                "source": { "family": "paper", "session_id": "paper-session-example" },
                "period": { "start": "2026-11-01T00:00:00Z", "end": "2026-11-02T00:00:00Z" }
            }
        })),
        "automation_session_query" => Some(serde_json::json!({
            "action": "dashboard",
            "session_id": "automation-session-example"
        })),
        "preflight_backtest" => Some(serde_json::json!({
            "schema_version": "2.0",
            "dataset_ids": ["dataset-example"],
            "markets": ["KRW-BTC"],
            "range": { "start": "2026-11-10T00:00:00Z", "end": "2026-11-10T04:00:00Z" },
            "policy_selections": [{
                "policy_id": "policy-example",
                "revision_id": "revision-example",
                "definition_digest": "0000000000000000000000000000000000000000000000000000000000000000"
            }],
            "decision_interval": "h1",
            "execution_resolution": "h1",
            "latency_ms": 0,
            "initial_cash": "300000",
            "costs": {
                "buy_fee_bps": "0",
                "sell_fee_bps": "0",
                "maker_fee_bps": "0",
                "half_spread_bps": "0",
                "slippage_bps": "0",
                "impact_bps": "0",
                "assumption_label": "Synthetic schema example",
                "dynamic": null
            },
            "execution": { "kind": "NEXT_BAR_OPEN", "participation_cap": "1" },
            "market_rules": {
                "id": "example-rules",
                "provenance": "EXPLICIT_SCENARIO",
                "valid_range": { "start": "2026-11-10T00:00:00Z", "end": "2026-11-10T04:00:00Z" },
                "observed_at": "2026-11-10T00:00:00Z",
                "source_refs": ["schema-example"],
                "assumption_label": "Synthetic schema example",
                "min_notional": "1",
                "quantity_step": "0.0001",
                "ticks": [{ "lower_bound": "0", "tick": "1" }],
                "fee_schedule": null,
                "trading_state": null,
                "maintenance_windows": []
            },
            "terminal_policy": "LIQUIDATE_SCENARIO",
            "report_clock": { "timezone": "UTC", "min_annualization_days": 1, "risk_free_annual": 0.0 },
            "seed": 42
        })),
        "upbit_orders_closed" => Some(serde_json::json!({
            "market": "KRW-BTC",
            "limit": 25,
            "page": 1,
            "snapshot_end_time_utc": "2026-11-10T00:00:00Z"
        })),
        "trading_control" | "live_order_control" => Some(serde_json::json!({
            "action": "status"
        })),
        _ => None,
    }
}
