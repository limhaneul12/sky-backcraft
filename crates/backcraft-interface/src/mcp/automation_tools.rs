//! Private strategy automation tools: session reads and lifecycle, the LIVE
//! status and portfolio overview projections, adoption approvals, capital allocation, daily debrief receipts, the live order-send
//! gate and durable trading admission.

use super::LabMcpService;
use super::access::McpExposure;
use super::schema::tagged_schema;
use super::tool_result::{
    invalid_params, parse_arguments, result_or_error, tool_error, validate_history_limit,
};
use crate::contracts::{
    AlexandriaDebriefReceipt, AutomationAdoptionEnforcementMode, AutomationAdoptionWrite,
    AutomationCapitalWrite, AutomationSessionMode, AutomationSessionQuery, AutomationSessionWrite,
    LabError, LiveStatusQuery, RefusalReasonCode, UtcTimestamp,
    alexandria_daily_debrief_logical_key, validate_automation_account_identity,
};
use backcraft_upbit::upbit::control::{TradingControlAction, TradingControlRequest};
use backcraft_upbit::upbit::live_order_control::{LiveOrderControlAction, LiveOrderControlRequest};
use rmcp::{
    ErrorData as McpError, RoleServer,
    model::{CallToolResult, JsonObject},
    service::RequestContext,
    tool, tool_router,
};

#[tool_router(router = automation_tool_router, vis = "pub(super)")]
impl LabMcpService {
    #[tool(
        description = "Read private strategy automation sessions, the bounded dashboard summary, account-level composite KST daily settlements (daily_settlement), daily starting baseline, exact decision candles and saved evaluations, linked order/fill events, deterministic performance reports, individual trade episodes (trade_episodes), version-pinned bounded period reviews, strategy adoption approval checks/records/policy/audit/pending desktop requests (approval_check, approval_get, approvals, adoption_policy, adoption_audit, rejected_adoption_requests), account and strategy capital allocation status, and hash-pinned CSV/JSON export chunks",
        input_schema = tagged_schema::<AutomationSessionQuery>(),
        annotations(
            title = "Strategy Automation Query",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn automation_session_query(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return Self::trading_permission_error(error);
        }
        let query: AutomationSessionQuery = parse_arguments("automation_session_query", arguments)?;
        validate_automation_query(&query).map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.automation_session_query(query).await)
    }

    #[tool(
        description = "Read the server-computed LIVE status of one session, or of the account's LIVE view when session_id is omitted: state, plain-language headline and cause, strategy window, the one next action with who can take it (AI or owner desktop) and the MCP tool an AI would call, actual account holdings versus strategy-bought quantity, and raw detail codes. The desktop live band reads the same value. Requires private trading-read permission.",
        input_schema = rmcp::handler::server::common::schema_for_type::<LiveStatusQuery>(),
        annotations(
            title = "Live Status",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn live_status(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return Self::trading_permission_error(error);
        }
        let query: LiveStatusQuery = parse_arguments("live_status", arguments)?;
        let trading_control = match self
            .trading_control
            .execute(TradingControlRequest {
                action: TradingControlAction::Status,
                request_id: None,
                expected_sequence: None,
                approval_token: None,
            })
            .await
        {
            Ok(status) => status,
            Err(error) => return tool_error(&error),
        };
        let live_order_control = match self
            .live_order_control
            .execute(LiveOrderControlRequest {
                action: LiveOrderControlAction::Status,
                request_id: None,
                expected_sequence: None,
                expected_epoch: None,
                confirmation: None,
            })
            .await
        {
            Ok(status) => status,
            Err(error) => return tool_error(&error),
        };
        result_or_error(
            super::desktop_api::desktop_liveops::live_status_builder::load_live_status(
                &self.jobs,
                query.session_id.as_ref(),
                Some(&trading_control),
                Some(&live_order_control),
            )
            .await,
        )
    }

    #[tool(
        description = "Read the cross-session portfolio overview: per mode (LIVE and PAPER, never summed) session counts by state, realized/unrealized/total P&L in KRW, and closed-trade statistics net of fees (wins, losses, win rate, gross profit and loss, profit factor, payoff ratio, expectancy). Unknown values are null with a reason. Requires private trading-read permission.",
        annotations(
            title = "Portfolio Overview",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) async fn portfolio_overview(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return Self::trading_permission_error(error);
        }
        result_or_error(self.jobs.portfolio_overview().await)
    }

    #[tool(
        description = "Verify an Alexandria daily debrief receipt against the server's persisted KST daily settlement digest and session_digests coverage, then import it idempotently through the sole database owner (CLI loopback and Desktop only; never exposed on the trading or local MCP lane)",
        input_schema = tagged_schema::<AlexandriaDebriefReceipt>(),
        annotations(
            title = "Import Alexandria Daily Debrief Receipt",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn daily_debrief_receipt(
        &self,
        arguments: JsonObject,
    ) -> Result<CallToolResult, McpError> {
        let receipt: AlexandriaDebriefReceipt =
            parse_arguments("daily_debrief_receipt", arguments)?;
        receipt.validate().map_err(|error| invalid_params(&error))?;
        validate_automation_account_identity(receipt.mode, &receipt.account_identity)
            .map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.import_daily_debrief_receipt(receipt).await)
    }

    #[tool(
        description = "Register an immutable strategy adoption approval (register_approval: freezes policy revision, dataset digest, market, interval, cost assumptions, capital, warmup, window, stop-loss/cooldown, risk ceilings, pre-result criteria timestamp <= evaluation timestamp, and validity range; non-Desktop LIVE callers are bounded to <= 100,000 KRW approved capital, required hard_stop_loss_bps, and approved_capital_krw * stop_loss <= 20,000 KRW — requests above this boundary are refused with DESKTOP_APPROVAL_REQUIRED and queued for native Desktop confirmation), update per-account adoption enforcement policy (set_adoption_policy: OBSERVE_LEGACY vs ENFORCE_LIVE_APPROVAL; relaxing back to OBSERVE_LEGACY requires Desktop authority), or explicitly bind an existing non-stopped session to a matching valid approval under expected_sequence CAS (bind_approval after observe-first approval_check). Independent of live_order_control send permission.",
        input_schema = tagged_schema::<AutomationAdoptionWrite>(),
        annotations(
            title = "Strategy Adoption Approval Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn automation_adoption_write(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_permission(&context, true) {
            return Self::trading_permission_error(error);
        }
        let write: AutomationAdoptionWrite =
            parse_arguments("automation_adoption_write", arguments)?;
        let desktop_authority = matches!(self.exposure, McpExposure::Desktop);
        if !desktop_authority
            && matches!(
                &write,
                AutomationAdoptionWrite::SetAdoptionPolicy {
                    enforcement: AutomationAdoptionEnforcementMode::ObserveLegacy,
                    ..
                }
            )
        {
            return tool_error(&LabError::Conflict(
                "relaxing adoption enforcement policy to OBSERVE_LEGACY requires Desktop authority"
                    .into(),
            ));
        }
        result_or_error(
            self.jobs
                .automation_adoption_write_for_caller(write, desktop_authority)
                .await,
        )
    }

    #[tool(
        description = "Configure account-wide shared capital caps and held funds (set_account_cap: hard upper bound over active strategy allocations + account_held_funds_krw, monotonic version CAS; non-Desktop callers may only tighten an existing cap — creating an initial cap, raising any max_* limit, or lowering account_held_funds_krw requires Desktop confirmation and returns DESKTOP_APPROVAL_REQUIRED), allocate approval-backed per-strategy capital and risk limits (allocate_capital: verified against approval_id, account cap, and session market/interval/stop-loss; non-Desktop LIVE callers are bounded to <= 100,000 KRW allocated and <= 20,000 KRW max_loss_krw), update an active allocation (update_allocation), recall unreserved strategy capital (recall_capital: refused atomically if exceeding unreserved cash or while unresolved orders exist), or bind an unassigned allocation to a fresh matching session (bind_allocation_session).",
        input_schema = tagged_schema::<AutomationCapitalWrite>(),
        annotations(
            title = "Strategy Capital Allocation Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn automation_capital_write(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_permission(&context, true) {
            return Self::trading_permission_error(error);
        }
        let write: AutomationCapitalWrite = parse_arguments("automation_capital_write", arguments)?;
        write.validate().map_err(|error| invalid_params(&error))?;
        let desktop_authority = matches!(self.exposure, McpExposure::Desktop);
        if !desktop_authority
            && let AutomationCapitalWrite::SetAccountCap {
                account_identity,
                mode,
                expected_version,
                max_account_capital_krw,
                max_account_order_notional_krw,
                max_account_daily_notional_krw,
                max_account_asset_exposure_krw,
                max_account_daily_loss_krw,
                account_held_funds_krw,
                ..
            } = &write
        {
            let account = account_identity.clone();
            let target_mode = *mode;
            let current_cap = match self
                .database
                .call("automation_account_cap_read", move |store| {
                    Ok(store
                        .automation_account_capital_summary(
                            &account,
                            target_mode,
                            UtcTimestamp::now(),
                        )?
                        .account_cap)
                })
                .await
            {
                Ok(cap) => cap,
                Err(error) => return tool_error(&error),
            };
            let current_version = current_cap.as_ref().map_or(0, |cap| cap.version);
            if current_version == *expected_version {
                let refusal = match current_cap {
                    None => Some(
                        "creating an initial account capital cap requires native Desktop confirmation",
                    ),
                    Some(existing)
                        if *max_account_capital_krw > existing.max_account_capital_krw
                            || *max_account_order_notional_krw
                                > existing.max_account_order_notional_krw
                            || *max_account_daily_notional_krw
                                > existing.max_account_daily_notional_krw
                            || *max_account_asset_exposure_krw
                                > existing.max_account_asset_exposure_krw
                            || *max_account_daily_loss_krw
                                > existing.max_account_daily_loss_krw =>
                    {
                        Some(
                            "raising any account capital cap limit requires native Desktop confirmation",
                        )
                    }
                    Some(existing) if *account_held_funds_krw < existing.account_held_funds_krw => {
                        Some("lowering account_held_funds_krw requires native Desktop confirmation")
                    }
                    Some(_) => None,
                };
                if let Some(detail) = refusal {
                    return tool_error(
                        &RefusalReasonCode::DesktopApprovalRequired.conflict(detail),
                    );
                }
            }
        }
        result_or_error(
            self.jobs
                .automation_capital_write_for_caller(write, desktop_authority)
                .await,
        )
    }

    #[tool(
        description = "Start a frozen-policy LIVE strategy automation session, record/verify an account daily starting baseline, acknowledge an exact external KRW or coin flow on a LIVE account (acknowledge_account_flow), place an AI-directed tactical order on a RUNNING LIVE session (tactical_order: Bid with quote_amount_krw or Ask with volume XOR sell_fraction plus rationale, routed through capital-allocation, liquidity-guard, risk-limit, and stop-loss rails), or pause, resume, stop, set_window on, or cancel an owned automation order. A LIVE start requires risk hard_stop_loss_bps, max_orderbook_age_seconds, max_spread_bps and max_estimated_slippage_bps (recommended 5 s, 30, 30; hard_stop_loss_bps is the strategy's stop; optional trailing_stop_bps, breakeven_trigger_bps, and breakeven_offset_bps ratchet intrabar on live WebSocket orderbook bids); approval_id is verified field-by-field and is required when ENFORCE_LIVE_APPROVAL is active. A LIVE session buys only with a bound capital allocation, and its own hard stop keeps running while it is PAUSED or NEEDS_RECONCILIATION. acknowledge_account_flow needs confirmation ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW and coins named in expected_asset_deltas, pauses every RUNNING LIVE session on the account (resume them afterwards), and over local MCP control accepts inflows only (outflows, position release and order cancellation are desktop-only); a pure KRW deposit is normally acknowledged by the server itself. active_from/active_until (UTC) bound when the strategy acts and require hard_stop_loss_bps. Refusal codes such as LIVE_GRANT_INACTIVE, LIVE_MARKET_HELD_BY_STOPPED_SESSION, CAPITAL_ALLOCATION_REQUIRED, LIVE_ENTRY_EXIT_GUARANTEE_MISSING, EXIT_ESTIMATE_* and OUTSIDE_ACTIVE_WINDOW are explained in the backcraft-connect skill",
        input_schema = tagged_schema::<AutomationSessionWrite>(),
        annotations(
            title = "Strategy Automation Write",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    pub(super) async fn automation_session_write(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_permission(&context, true) {
            return Self::trading_permission_error(error);
        }
        let write: AutomationSessionWrite = parse_arguments("automation_session_write", arguments)?;
        if !matches!(self.exposure, McpExposure::Desktop)
            && !matches!(
                &write,
                AutomationSessionWrite::Start { .. }
                    | AutomationSessionWrite::Pause { .. }
                    | AutomationSessionWrite::Resume { .. }
                    | AutomationSessionWrite::Stop { .. }
                    | AutomationSessionWrite::AcknowledgeAccountFlow { .. }
                    | AutomationSessionWrite::SetWindow { .. }
                    | AutomationSessionWrite::TacticalOrder { .. }
            )
        {
            return tool_error(&LabError::Conflict("local MCP trading control permits only start, pause, resume, stop, set_window, tactical_order and acknowledge_account_flow; order cancellation and baseline changes require Desktop authority".into()));
        }
        // An outflow (KRW or coin) lowers the activation loss reference, so
        // only the desktop app may acknowledge one; an inflow can only tighten it.
        if !matches!(self.exposure, McpExposure::Desktop) && write.acknowledges_an_outflow() {
            return tool_error(&LabError::Conflict("local MCP trading control may acknowledge only inflows (no negative expected_delta_krw or expected_asset_deltas); an outflow, including a coin sold or withdrawn outside the app, must be acknowledged from the desktop app because it lowers the activation loss reference".into()));
        }
        if matches!(
            &write,
            AutomationSessionWrite::Start {
                mode: AutomationSessionMode::Mock,
                ..
            }
        ) {
            return tool_error(&LabError::InvalidConfig(
                "MOCK automation mode is retired; use paper_session_write (desktop or `backcraft call`) for real-time WebSocket + REST-backfill paper trading, and automation_session_write(mode=LIVE) for live Upbit execution".into(),
            ));
        }
        if let AutomationSessionWrite::Resume { session_id, .. } = &write {
            let session_id = session_id.clone();
            match self
                .database
                .call("automation_session_mode", move |store| {
                    store.automation_session_mode(&session_id)
                })
                .await
            {
                Ok(Some(AutomationSessionMode::Mock)) => {
                    return tool_error(&LabError::InvalidConfig(
                        "MOCK automation mode is retired; historical MOCK sessions may only be inspected, stopped, or deleted".into(),
                    ));
                }
                Ok(Some(AutomationSessionMode::Live) | None) => {}
                Err(error) => return tool_error(&error),
            }
        }
        result_or_error(self.jobs.automation_session_write(write).await)
    }

    #[tool(
        description = "Read or disable the shared live order-sending gate; enabling is Desktop-only. Starts and restarts OFF in managed mode. Desktop enable requires confirmation ENABLE_LIVE_ORDER_SENDING, request_id, expected_sequence and expected_epoch; MCP control permits status, request readback, and disable only. Disable blocks new sends and never cancels exchange orders. This does not start/resume strategies or clear emergency admission. Read a request receipt after uncertain replies.",
        input_schema = rmcp::handler::server::common::schema_for_type::<LiveOrderControlRequest>(),
        annotations(title = "Live Order Sending", read_only_hint = false, destructive_hint = true,
            idempotent_hint = true, open_world_hint = false)
    )]
    async fn live_order_control(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return Self::trading_permission_error(error);
        }
        let request: LiveOrderControlRequest = parse_arguments("live_order_control", arguments)?;
        if request.action.is_mutation()
            && let Err(error) = self.require_trading_permission(&context, true)
        {
            return Self::trading_permission_error(error);
        }
        if matches!(request.action, LiveOrderControlAction::Enable)
            && !matches!(self.exposure, McpExposure::Desktop)
        {
            return tool_error(&LabError::Conflict(
                "enabling LIVE order sending requires the owner on the Desktop app; MCP control permits status, request readback, and disable only".into(),
            ));
        }
        result_or_error(self.live_order_control.execute(request).await)
    }

    #[tool(
        description = "Read or mutate the durable server-side trading admission control. Mutations require request_id and expected_sequence; Start/Resume require the independent operator effect gate and an explicitly authorized trading-control capability. Emergency stop only latches new-order admission and never submits or cancels exchange orders. Clearing it is a desktop-only operator act, as is releasing a stopped LIVE session's position claim; neither is served here.",
        input_schema = rmcp::handler::server::common::schema_for_type::<TradingControlRequest>(),
        annotations(
            title = "Trading Control",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    async fn trading_control(
        &self,
        arguments: JsonObject,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpError> {
        if let Err(error) = self.require_trading_read(&context) {
            return Self::trading_permission_error(error);
        }
        let request: TradingControlRequest = parse_arguments("trading_control", arguments)?;
        if request.action.is_mutation() {
            if let Err(error) = self.require_trading_permission(&context, true) {
                return Self::trading_permission_error(error);
            }
            if let Some(approval) =
                self.operator_approver
                    .approve(self.exposure, self.trading_enabled, &context)
            {
                return result_or_error(
                    self.trading_control
                        .execute_with_operator_approval(request, approval)
                        .await,
                );
            }
        }
        result_or_error(self.trading_control.execute(request).await)
    }
}

fn validate_automation_query(query: &AutomationSessionQuery) -> Result<(), LabError> {
    match query {
        AutomationSessionQuery::Dashboard {
            kst_date: Some(date),
            ..
        } => backcraft_reporting::reporting::metrics::kst_day_utc_bounds(date).map(|_| ()),
        AutomationSessionQuery::DailySettlement {
            account_identity,
            mode,
            kst_date,
        } => {
            validate_automation_account_identity(*mode, account_identity)?;
            if let Some(date) = kst_date.as_deref() {
                backcraft_reporting::reporting::metrics::kst_day_utc_bounds(date)?;
                alexandria_daily_debrief_logical_key(account_identity, date)?;
            } else {
                alexandria_daily_debrief_logical_key(account_identity, "2026-01-01")?;
            }
            Ok(())
        }
        AutomationSessionQuery::List { limit, .. }
        | AutomationSessionQuery::Events { limit, .. }
        | AutomationSessionQuery::Ledger { limit, .. }
        | AutomationSessionQuery::Approvals { limit, .. }
        | AutomationSessionQuery::AdoptionAudit { limit, .. }
        | AutomationSessionQuery::RejectedAdoptionRequests { limit, .. }
        | AutomationSessionQuery::CapitalAllocations { limit, .. }
        | AutomationSessionQuery::CapitalEvents { limit, .. }
        | AutomationSessionQuery::Decisions { limit, .. } => validate_history_limit(*limit),
        AutomationSessionQuery::AdoptionPolicy {
            account_identity,
            mode,
        }
        | AutomationSessionQuery::AccountCapitalCap {
            account_identity,
            mode,
        } => validate_automation_account_identity(*mode, account_identity),
        AutomationSessionQuery::PeriodReview {
            kst_date,
            period_start_utc,
            period_end_utc,
            offset,
            limit,
            ..
        } => backcraft_contracts::validate_period_review_window(
            kst_date.as_deref(),
            *period_start_utc,
            *period_end_utc,
            *offset,
            *limit,
        )
        .map(|_| ()),
        AutomationSessionQuery::Get { .. }
        | AutomationSessionQuery::Request { .. }
        | AutomationSessionQuery::Baseline { .. }
        | AutomationSessionQuery::Decision { .. }
        | AutomationSessionQuery::Performance { .. }
        | AutomationSessionQuery::TradeEpisodes { .. }
        | AutomationSessionQuery::Dashboard { .. }
        | AutomationSessionQuery::ExportManifest { .. }
        | AutomationSessionQuery::ExportRead { .. }
        | AutomationSessionQuery::ApprovalCheck { .. }
        | AutomationSessionQuery::ApprovalGet { .. }
        | AutomationSessionQuery::SessionCapital { .. } => Ok(()),
    }
}
