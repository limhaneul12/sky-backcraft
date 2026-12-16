//! Private strategy automation tools: session reads and lifecycle, adoption
//! approvals, capital allocation, daily debrief receipts, the live order-send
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
    LabError, alexandria_daily_debrief_logical_key, validate_automation_account_identity,
};
use backcraft_upbit::upbit::control::TradingControlRequest;
use backcraft_upbit::upbit::live_order_control::LiveOrderControlRequest;
use rmcp::{
    ErrorData as McpError, RoleServer,
    model::{CallToolResult, JsonObject},
    service::RequestContext,
    tool, tool_router,
};

#[tool_router(router = automation_tool_router, vis = "pub(super)")]
impl LabMcpService {
    #[tool(
        description = "Read private strategy automation sessions, the bounded dashboard summary, account-level composite KST daily settlements (daily_settlement), daily starting baseline, exact decision candles and saved evaluations, linked order/fill events, deterministic performance reports, individual trade episodes (trade_episodes), version-pinned bounded period reviews, strategy adoption approval checks/records/policy/audit (approval_check, approval_get, approvals, adoption_policy, adoption_audit), and hash-pinned CSV/JSON export chunks",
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
            return self.trading_permission_error(error);
        }
        let query: AutomationSessionQuery = parse_arguments(arguments)?;
        validate_automation_query(&query).map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.automation_session_query(query).await)
    }

    #[tool(
        description = "Verify an Alexandria daily debrief receipt against the server's persisted KST daily settlement digest and session_digests coverage, then import it idempotently through the sole database owner (CLI loopback and Desktop only; never exposed on remote OAuth or public exposures)",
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
        if self.exposure.public_no_auth() {
            return tool_error(&LabError::Conflict(
                "daily debrief receipt import is disabled when public_no_auth is enabled; authenticated local, desktop, or CLI owner access required".into(),
            ));
        }
        let receipt: AlexandriaDebriefReceipt = parse_arguments(arguments)?;
        receipt.validate().map_err(|error| invalid_params(&error))?;
        validate_automation_account_identity(receipt.mode, &receipt.account_identity)
            .map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.import_daily_debrief_receipt(receipt).await)
    }

    #[tool(
        description = "Register an immutable strategy adoption approval (register_approval: freezes policy revision, dataset digest, market, interval, cost assumptions, capital, warmup, window, stop-loss/cooldown, risk ceilings, pre-result criteria timestamp <= evaluation timestamp, and validity range), update per-account adoption enforcement policy (set_adoption_policy: OBSERVE_LEGACY vs ENFORCE_LIVE_APPROVAL; relaxing back to OBSERVE_LEGACY requires Desktop authority), or explicitly bind an existing non-stopped session to a matching valid approval under expected_sequence CAS (bind_approval after observe-first approval_check). Independent of live_order_control send permission.",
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
            return self.trading_permission_error(error);
        }
        let write: AutomationAdoptionWrite = parse_arguments(arguments)?;
        if !matches!(self.exposure, McpExposure::Desktop)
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
        result_or_error(self.jobs.automation_adoption_write(write).await)
    }

    #[tool(
        description = "Configure account-wide shared capital caps and held funds (set_account_cap: hard upper bound over active strategy allocations + account_held_funds_krw, monotonic version CAS), allocate approval-backed per-strategy capital and risk limits (allocate_capital: verified against Stage D Item 08 approval_id and account cap), update an active allocation (update_allocation), recall unreserved strategy capital (recall_capital: refused atomically if exceeding unreserved cash or while unresolved orders exist), or bind an unassigned allocation to a fresh matching session (bind_allocation_session).",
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
            return self.trading_permission_error(error);
        }
        let write: AutomationCapitalWrite = parse_arguments(arguments)?;
        write.validate().map_err(|error| invalid_params(&error))?;
        result_or_error(self.jobs.automation_capital_write(write).await)
    }

    #[tool(
        description = "Start a frozen-policy LIVE strategy automation session (MOCK mode is retired; real-time paper trading uses paper_session_write on the desktop or via `backcraft call`; optional approval_id is verified field-by-field before session creation and required when ENFORCE_LIVE_APPROVAL policy is active), record/verify an account daily starting baseline, acknowledge an exact external KRW or coin flow on a LIVE account (acknowledge_account_flow: fresh account read, confirmation ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW, coins named in expected_asset_deltas; outflows such as a withdrawal or a coin sold outside the app only from the desktop app; every running or flow-fenced LIVE session on the account becomes PAUSED and needs an explicit resume, listed in account_flow_acknowledgement.affected_sessions; sessions holding a position are unprotected while paused, so resume them (or close the position) right after acknowledging), or pause, resume, stop, or cancel an owned automation order. Optional active_from/active_until (UTC) on start, or set_window on any non-stopped session (replaces both; omitted = unbounded; starts or resumes nothing), bound when the strategy acts (setting either bound requires risk hard_stop_loss_bps; clearing both does not): a decision candle closing outside [active_from, active_until) holds with reason OUTSIDE_ACTIVE_WINDOW (no entry, no strategy exit) while the hard stop-loss is still judged, and a buy is sent only while now is inside the window; once past active_until a session with no position and no open order is stopped, one holding a position keeps running and is never force-sold",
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
            return self.trading_permission_error(error);
        }
        let write: AutomationSessionWrite = parse_arguments(arguments)?;
        if !matches!(self.exposure, McpExposure::Desktop)
            && !matches!(
                &write,
                AutomationSessionWrite::Start { .. }
                    | AutomationSessionWrite::Pause { .. }
                    | AutomationSessionWrite::Resume { .. }
                    | AutomationSessionWrite::Stop { .. }
                    | AutomationSessionWrite::AcknowledgeAccountFlow { .. }
                    | AutomationSessionWrite::SetWindow { .. }
            )
        {
            return tool_error(&LabError::Conflict("OAuth trading control permits only start, pause, resume, stop, set_window and acknowledge_account_flow; order cancellation and baseline changes require Desktop authority".into()));
        }
        // An outflow (KRW or coin) lowers the activation loss reference, so
        // only the desktop app may acknowledge one; an inflow can only tighten it.
        if !matches!(self.exposure, McpExposure::Desktop) && write.acknowledges_an_outflow() {
            return tool_error(&LabError::Conflict("OAuth trading control may acknowledge only inflows (no negative expected_delta_krw or expected_asset_deltas); an outflow, including a coin sold or withdrawn outside the app, must be acknowledged from the desktop app because it lowers the activation loss reference".into()));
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
        description = "Read or explicitly enable/disable the shared live order-sending gate. Starts and restarts OFF in managed mode. Enable requires confirmation ENABLE_LIVE_ORDER_SENDING, request_id, expected_sequence and expected_epoch; disable blocks new sends and never cancels exchange orders. This does not start/resume strategies or clear emergency admission. Read a request receipt after uncertain replies.",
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
            return self.trading_permission_error(error);
        }
        let request: LiveOrderControlRequest = parse_arguments(arguments)?;
        if request.action.is_mutation()
            && let Err(error) = self.require_trading_permission(&context, true)
        {
            return self.trading_permission_error(error);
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
            return self.trading_permission_error(error);
        }
        let request: TradingControlRequest = parse_arguments(arguments)?;
        if request.action.is_mutation() {
            if let Err(error) = self.require_trading_permission(&context, true) {
                return self.trading_permission_error(error);
            }
            if let Some(approval) =
                self.operator_approver
                    .approve(self.exposure, self.remote_trading_enabled, &context)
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
        | AutomationSessionQuery::CapitalAllocations { limit, .. }
        | AutomationSessionQuery::CapitalEvents { limit, .. } => validate_history_limit(*limit),
        AutomationSessionQuery::AdoptionPolicy {
            account_identity,
            mode,
        }
        | AutomationSessionQuery::AccountCapitalCap {
            account_identity,
            mode,
        } => validate_automation_account_identity(*mode, account_identity),
        AutomationSessionQuery::Decisions { limit, .. } => {
            if (1..=100).contains(limit) {
                Ok(())
            } else {
                Err(LabError::InvalidConfig(
                    "automation decision page limit must be in 1..=100".into(),
                ))
            }
        }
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
