//! Desktop UI `LiveOps` single-round-trip bundle (`POST /desktop/ui/live-ops-bundle`).
//!
//! Consolidates the `LiveOps` domain logic and read waterfall into Rust:
//! - `condition_format`: Rules Policy AST expression compiler
//!   (UI formats outcome labels, tones, and screen-reader strings)
//! - `gate_roster`: anomaly-first `LIVE`-only roster ranker and 6-cell readiness gate evaluator
//! - `desktop_liveops`: HTTP handler, bundle DTOs, concurrent typed read orchestration,
//!   authoritative position management, trading-control permits, and session decision projection

#[path = "desktop_liveops/condition_format.rs"]
mod condition_format;
#[path = "desktop_liveops/gate_roster.rs"]
mod gate_roster;
#[path = "live_status_builder.rs"]
pub(in crate::mcp) mod live_status_builder;

use crate::contracts::{
    AutomationAccountCapitalSummaryView, AutomationAccountDayBaselineStatus, AutomationFillView,
    AutomationOperationalDashboard, AutomationOrderView, AutomationRejectedAdoptionRequestPage,
    AutomationSessionMode, AutomationSessionState, AutomationSessionView,
    DecisionAnalysisDecisionDetail, DecisionAnalysisDecisionId, DecisionAnalysisDecisionRow,
    DecisionAnalysisPeriod, DecisionAnalysisPopulation, DecisionAnalysisQuery,
    DecisionAnalysisResponse, DecisionAnalysisSource, DecisionAnalysisTotals, EntryBlockCategory,
    LabError, LiveStatusProjection, PolicyConditionRole, PolicyConditionTrace, PolicyRevision,
    TradableReadinessBreakdown, UtcTimestamp,
};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response};
use backcraft_reporting::reporting::metrics::{kst_day_utc_bounds, utc_to_kst_date_string};
use backcraft_runtime::jobs::JobService;
use backcraft_storage::storage::Store;
use backcraft_upbit::upbit::control::{
    ControlDecisionContext, PersistedControlSnapshot, TradingControlAction,
    TradingControlDeniedCode, TradingControlRequest, TradingControlState, TradingControlStatus,
    decide_transition,
};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use backcraft_upbit::upbit::live_order_control::{
    LiveOrderControlAction, LiveOrderControlRequest, LiveOrderControlResponse,
};
use condition_format::resolve_condition_rows;
#[cfg(test)]
use gate_roster::{build_control_cell, session_status_view};
use gate_roster::{build_gate_model, build_live_roster, is_emergency_latched};
use live_status_builder::{LiveStatusFacts, project_live_status_with_management};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Non-KRW Upbit asset balance row returned in `LiveOpsBundleResponse::direct_account_read`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DirectUpbitAssetHoldingDto {
    pub currency: String,
    pub total: String,
    pub free: String,
    pub locked: String,
    pub avg_buy_price_krw: String,
}

/// Direct Upbit live balance snapshot shown on the `계좌` tab even when zero LIVE sessions exist.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DirectUpbitAccountReadDto {
    pub observed_at_utc: String,
    pub quote_total_krw: String,
    pub quote_free_krw: String,
    pub quote_locked_krw: String,
    pub assets: Vec<DirectUpbitAssetHoldingDto>,
}

const DIRECT_ACCOUNT_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(5);

/// LIVE sessions the roster lists, newest first, before reporting
/// `roster_truncated`.
const LIVEOPS_LIVE_SESSION_LIMIT: usize = 100;
const LIVEOPS_LEDGER_LIMIT: u32 = 50;
const LIVEOPS_DECISION_LIMIT: usize = 20;
const LIVEOPS_DECISION_LOOKBACK_HOURS: i64 = 48;

/// Request payload for `POST /desktop/ui/live-ops-bundle`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveOpsBundleRequest {
    #[serde(default)]
    pub selected_session_id: Option<String>,
    #[serde(default)]
    pub kst_date: Option<String>,
    #[serde(default)]
    pub selected_intent_id: Option<String>,
}

/// Shared 7-shape operational vocabulary across `LiveOps` readiness gate (UI renders symbols).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveOpsGlyphDto {
    Ok,
    Off,
    Warn,
    Error,
    Estop,
    Live,
    Unknown,
}

/// Authoritative position management status evaluated by Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PositionManagementStatusDto {
    Managed,
    Unmanaged,
    AtRisk,
    Flat,
}

/// Whether the account holds the session's base asset (`unknown` is its own answer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionHoldingDto {
    Held,
    None,
    Unknown,
}

/// Severity of one position-management reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PositionReasonSeverityDto {
    Unmanaged,
    AtRisk,
}

/// Hard stop-loss arming state evaluated by Rust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopLossStateDto {
    Armed,
    None,
    Inactive,
    Unknown,
}

/// Whether the server's protective hard stop still runs outside `RUNNING`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HardStopRunsDto {
    Runs,
    DoesNotRun,
    Unknown,
}

/// One structured reason why a held position is unmanaged or at risk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionManagementReasonDto {
    pub code: String,
    pub severity: PositionReasonSeverityDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Authoritative position-management assessment computed in Rust (`live_status_builder::management`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionManagementDto {
    pub status: PositionManagementStatusDto,
    pub position: PositionHoldingDto,
    pub reasons: Vec<PositionManagementReasonDto>,
    pub stop_loss: StopLossStateDto,
    pub protective_stop: bool,
    pub max_feed_age_seconds: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_finalized_age_seconds: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_finalized_candle_at: Option<UtcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_reason: Option<String>,
    pub session_state: AutomationSessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_resume: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_control_available: Option<bool>,
}

/// Server-decided denial reason for a trading-control transition (`decide_transition`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TradingControlPermitDeniedDto {
    EmergencyLatched,
    PolicyOff,
    SendOff,
    StateRefused,
}

/// Server permit for one global trading-control action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TradingControlActionPermitDto {
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denied_code: Option<TradingControlPermitDeniedDto>,
}

/// Authoritative per-action trading-control transition permits from `upbit::control::decide_transition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TradingControlPermitsDto {
    pub start: TradingControlActionPermitDto,
    pub resume: TradingControlActionPermitDto,
    pub pause: TradingControlActionPermitDto,
}

/// Whether live orders are being sent, as the control services report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LiveSendStateDto {
    On,
    Off,
    /// No control service answered; neither ON nor OFF may be shown.
    Unknown,
}

/// Live-send state with the control read it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveSendStatusDto {
    pub state: LiveSendStateDto,
    /// Why the state is `UNKNOWN`; absent when a control answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The control that answered: `LIVE_ORDER_CONTROL` or `TRADING_CONTROL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// When that control read was taken.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_utc: Option<String>,
}

/// Reason given when no control service is running in this process.
const LIVE_SEND_UNKNOWN_REASON: &str =
    "CONTROL_UNAVAILABLE: no trading or live-order control service answered in this process";

/// The live-send state from the live-order control, else the trading control.
/// A missing read is `UNKNOWN`, never `OFF`.
fn live_send_status(
    live_order_control: Option<&LiveOrderControlResponse>,
    trading_control: Option<&TradingControlStatus>,
) -> LiveSendStatusDto {
    let read = live_order_control
        .map(|control| {
            (
                control.live_trading_enabled,
                "LIVE_ORDER_CONTROL",
                &control.observed_at_utc,
            )
        })
        .or_else(|| {
            trading_control.map(|control| {
                (
                    control.live_trading_enabled,
                    "TRADING_CONTROL",
                    &control.observed_at_utc,
                )
            })
        });
    match read {
        Some((enabled, source, observed_at)) => LiveSendStatusDto {
            state: if enabled {
                LiveSendStateDto::On
            } else {
                LiveSendStateDto::Off
            },
            reason: None,
            source: Some(source.to_owned()),
            observed_at_utc: Some(observed_at.clone()),
        },
        None => LiveSendStatusDto {
            state: LiveSendStateDto::Unknown,
            reason: Some(LIVE_SEND_UNKNOWN_REASON.to_owned()),
            source: None,
            observed_at_utc: None,
        },
    }
}

/// The bundle's one live-send answer: the control read, else the selected
/// LIVE session's own readiness (read under the runtime's live execution
/// policy, `source: SESSION_READINESS`), else `UNKNOWN`. The roster and the
/// gate cell both use it, so one bundle never gives two answers.
fn resolve_live_send(
    control: LiveSendStatusDto,
    session: Option<&AutomationSessionView>,
    entry_readiness: Option<&TradableReadinessBreakdown>,
) -> LiveSendStatusDto {
    if control.state != LiveSendStateDto::Unknown
        || !session.is_some_and(|value| value.mode == AutomationSessionMode::Live)
    {
        return control;
    }
    let Some(readiness) = entry_readiness else {
        return control;
    };
    LiveSendStatusDto {
        state: if readiness.transmission_permitted {
            LiveSendStateDto::On
        } else {
            LiveSendStateDto::Off
        },
        reason: None,
        source: Some("SESSION_READINESS".to_owned()),
        observed_at_utc: None,
    }
}

/// Operational severity flags for one `LiveOps` roster row (UI renders state/mode labels and icons).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveRosterStatusViewDto {
    pub stop_only: bool,
    pub has_row_warning: bool,
    pub has_error: bool,
}

/// Anomaly-first sorted `LIVE` session entry in the `LiveOps` roster.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveRosterRowDto {
    pub session: AutomationSessionView,
    pub strategy_name: String,
    pub sort_rank: u8,
    pub status_view: LiveRosterStatusViewDto,
    pub holding: PositionHoldingDto,
    pub hard_stop_runs: HardStopRunsDto,
}

/// Stable identifier for each of the 6 readiness gate cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateCellIdDto {
    ControlTransmission,
    RealtimeMarket,
    OrderReconciliation,
    DailyLoss,
    DailyNotionalOpenOrders,
    EntryQuota,
}

/// Preserves both typed `EntryBlockCategory` variants and raw block codes on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GateRawReasonDto {
    Category(EntryBlockCategory),
    Code(String),
}

/// Headline summary for the 6-cell readiness gate (UI owns glyph-prefix rendering).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateHeadlineDto {
    pub glyph: LiveOpsGlyphDto,
    pub text: String,
    pub reason_count: usize,
    pub reasons: Vec<String>,
    pub raw_reasons: Vec<GateRawReasonDto>,
    pub can_enter: bool,
}

/// One cell of the 6-cell `LiveOps` readiness gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateCellDto {
    pub id: GateCellIdDto,
    pub title: String,
    pub glyph: Option<LiveOpsGlyphDto>,
    pub headline: String,
    pub detail: String,
    pub masked_sensitive: bool,
    pub raw_value_krw: Option<String>,
    pub raw_limit_krw: Option<String>,
    pub ratio_pct: Option<f64>,
}

/// Complete 6-cell readiness gate model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateModelDto {
    pub headline: GateHeadlineDto,
    pub cells: Vec<GateCellDto>,
    pub raw_reasons: Vec<GateRawReasonDto>,
    /// Entry-only refusals storage enforces at admission (e.g., missing exit guarantee or unbound allocation).
    pub buy_refusals: Vec<String>,
}

/// Tier 1 (AST/builtin formula-resolved) or Tier 2 (role-ordinal fallback) condition trace row.
/// UI owns Korean role/outcome/evidence labels, tones, and screen-reader strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedConditionRowDto {
    pub ast_path: String,
    pub tier: u8,
    pub role: PolicyConditionRole,
    pub role_ordinal: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub builtin_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    pub raw_trace: PolicyConditionTrace,
}

/// Selected decision row, full explanation detail, frozen policy revision, and resolved conditions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SelectedDecisionBundleDto {
    pub row: DecisionAnalysisDecisionRow,
    pub detail: DecisionAnalysisDecisionDetail,
    pub policy_revision: Option<PolicyRevision>,
    pub resolved_conditions: Vec<ResolvedConditionRowDto>,
}

/// Single-round-trip response payload for `POST /desktop/ui/live-ops-bundle`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveOpsBundleResponse {
    pub server_kst_date: String,
    pub server_utc_date: String,
    /// True only when a control read says ON; also false when the state is
    /// unknown. Read `live_send_state` to tell OFF from unknown.
    pub live_send_enabled: bool,
    pub live_send_state: LiveSendStatusDto,
    pub emergency_latched: bool,
    pub trading_control: Option<TradingControlStatus>,
    /// Server-evaluated transition permits from `upbit::control::decide_transition`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trading_control_permits: Option<TradingControlPermitsDto>,
    pub live_order_control: Option<LiveOrderControlResponse>,
    pub roster: Vec<LiveRosterRowDto>,
    /// True when more LIVE sessions exist than the roster bound
    /// (`LIVEOPS_LIVE_SESSION_LIMIT`, newest first), so older LIVE sessions
    /// are missing from `roster`.
    pub roster_truncated: bool,
    pub active_session: Option<AutomationSessionView>,
    pub active_strategy_name: Option<String>,
    pub dashboard: Option<AutomationOperationalDashboard>,
    pub gate_model: Option<GateModelDto>,
    pub orders: Vec<AutomationOrderView>,
    pub fills: Vec<AutomationFillView>,
    pub baseline: Option<AutomationAccountDayBaselineStatus>,
    pub decision_totals: Option<DecisionAnalysisTotals>,
    pub decisions: Vec<DecisionAnalysisDecisionRow>,
    pub selected_decision: Option<SelectedDecisionBundleDto>,
    /// The server-computed status band, from the same builder as the `live_status` tool;
    /// always set by this server, null from an older one.
    #[serde(default)]
    pub live_status: Option<LiveStatusProjection>,
    /// Authoritative position-management assessment for `active_session` computed by Rust.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position_management: Option<PositionManagementDto>,
    /// Configured LIVE Upbit account identity (even when zero LIVE sessions exist).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_account_identity: Option<String>,
    /// Account-wide LIVE capital cap and segregation summary for `live_account_identity`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_capital_summary: Option<AutomationAccountCapitalSummaryView>,
    /// Pending rejected `register_approval` requests (`DESKTOP_APPROVAL_REQUIRED`) awaiting
    /// owner confirmation in the native desktop app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_adoption_requests: Option<AutomationRejectedAdoptionRequestPage>,
    /// Direct live Upbit balance read used on the Account tab when zero LIVE sessions exist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_account_read: Option<DirectUpbitAccountReadDto>,
}

struct SessionDetailBundle {
    orders: Vec<AutomationOrderView>,
    fills: Vec<AutomationFillView>,
    decision_totals: Option<DecisionAnalysisTotals>,
    decisions: Vec<DecisionAnalysisDecisionRow>,
    selected_decision: Option<SelectedDecisionBundleDto>,
}

struct SelectedSessionPayload {
    active_session: Option<AutomationSessionView>,
    dashboard: Option<AutomationOperationalDashboard>,
    orders: Vec<AutomationOrderView>,
    fills: Vec<AutomationFillView>,
    baseline: Option<AutomationAccountDayBaselineStatus>,
    decision_totals: Option<DecisionAnalysisTotals>,
    decisions: Vec<DecisionAnalysisDecisionRow>,
    selected_decision: Option<SelectedDecisionBundleDto>,
}

impl SelectedSessionPayload {
    const fn empty() -> Self {
        Self {
            active_session: None,
            dashboard: None,
            orders: Vec::new(),
            fills: Vec::new(),
            baseline: None,
            decision_totals: None,
            decisions: Vec::new(),
            selected_decision: None,
        }
    }
}

fn resolve_effective_kst_date(
    requested: Option<&str>,
    server_kst_date: &str,
    now: UtcTimestamp,
) -> Result<String, LabError> {
    let Some(requested_date) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(server_kst_date.to_owned());
    };
    let (kst_start, _) = kst_day_utc_bounds(requested_date)?;
    if kst_start > now {
        return Err(LabError::InvalidConfig(
            "dashboard debrief day is in the future".into(),
        ));
    }
    Ok(requested_date.to_owned())
}

async fn load_control_statuses(
    state: &super::DesktopApiState,
) -> Result<
    (
        Option<TradingControlStatus>,
        Option<LiveOrderControlResponse>,
    ),
    LabError,
> {
    let trading_control = match &state.trading_control {
        Some(service) => Some(
            service
                .execute(TradingControlRequest {
                    action: TradingControlAction::Status,
                    request_id: None,
                    expected_sequence: None,
                    approval_token: None,
                })
                .await?,
        ),
        None => None,
    };
    let live_order_control = match &state.live_order_control {
        Some(service) => Some(
            service
                .execute(LiveOrderControlRequest {
                    action: LiveOrderControlAction::Status,
                    request_id: None,
                    expected_sequence: None,
                    expected_epoch: None,
                    confirmation: None,
                })
                .await?,
        ),
        None => None,
    };
    Ok((trading_control, live_order_control))
}

async fn load_policy_names(
    state: &super::DesktopApiState,
    sessions: &[AutomationSessionView],
) -> Result<HashMap<String, String>, LabError> {
    if sessions.is_empty() {
        return Ok(HashMap::new());
    }
    let overview = state
        .database
        .call("desktop_ui_live_ops_policy_names", |store| {
            store.list_policies_overview()
        })
        .await?;
    Ok(overview
        .items
        .into_iter()
        .map(|entry| (entry.policy_id, entry.name))
        .collect())
}

async fn load_selected_session_bundle(
    state: &super::DesktopApiState,
    selected: &LiveRosterRowDto,
    effective_kst_date: String,
    server_utc_date: &str,
    now: UtcTimestamp,
    selected_intent_id: Option<&str>,
) -> Result<SelectedSessionPayload, LabError> {
    let session_id = selected.session.session_id.clone();
    let market = selected.session.market.clone();
    let intent_id = selected_intent_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);

    let dash_session_id = session_id.clone();
    let base_session_id = session_id.clone();
    let base_utc_date = server_utc_date.to_owned();

    let (dash_result, baseline, details_result) = tokio::join!(
        load_dashboard(state, dash_session_id, effective_kst_date),
        load_baseline(state, base_session_id, base_utc_date, now),
        state
            .database
            .call("desktop_ui_live_ops_session_details", move |store| {
                load_session_details(store, &session_id, &market, now, intent_id.as_deref())
            }),
    );

    let dashboard = dash_result?;
    let details = details_result?;
    let merged_session = merge_session_with_dashboard(&selected.session, dashboard.as_ref());
    Ok(SelectedSessionPayload {
        active_session: Some(merged_session),
        dashboard,
        orders: details.orders,
        fills: details.fills,
        baseline,
        decision_totals: details.decision_totals,
        decisions: details.decisions,
        selected_decision: details.selected_decision,
    })
}

fn parse_live_ops_request(body: &Bytes) -> Result<LiveOpsBundleRequest, Box<Response>> {
    if body.is_empty() {
        return Ok(LiveOpsBundleRequest::default());
    }
    serde_json::from_slice(body).map_err(|error| {
        Box::new(super::error_response(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            &format!("invalid live-ops-bundle payload: {error}"),
        ))
    })
}

fn evaluate_trading_control_permits(
    trading_control: Option<&TradingControlStatus>,
    live_order_control: Option<&LiveOrderControlResponse>,
) -> Option<TradingControlPermitsDto> {
    let tc = trading_control?;
    let order_control_available =
        live_order_control.is_some_and(|control| control.live_order_control_available);
    let current = PersistedControlSnapshot {
        state: tc.state,
        sequence: tc.sequence,
        observed_at_utc: tc.observed_at_utc.clone(),
        order_admission_blocked: tc.order_admission_blocked,
        emergency_latched: tc.emergency_latched,
    };
    let context = ControlDecisionContext {
        live_trading_enabled: tc.live_trading_enabled,
        approval_valid: true,
    };
    let permit = |action: TradingControlAction| -> TradingControlActionPermitDto {
        if tc.emergency_latched || tc.state == TradingControlState::EmergencyStopActive {
            return TradingControlActionPermitDto {
                allowed: false,
                denied_code: Some(TradingControlPermitDeniedDto::EmergencyLatched),
            };
        }
        if tc.state == TradingControlState::DisabledByConfig {
            return TradingControlActionPermitDto {
                allowed: false,
                denied_code: Some(if order_control_available {
                    TradingControlPermitDeniedDto::SendOff
                } else {
                    TradingControlPermitDeniedDto::PolicyOff
                }),
            };
        }
        let decision = decide_transition(action, &current, context);
        match decision.denied_code() {
            None => TradingControlActionPermitDto {
                allowed: true,
                denied_code: None,
            },
            Some(TradingControlDeniedCode::LiveTradingDisabled) => TradingControlActionPermitDto {
                allowed: false,
                denied_code: Some(if order_control_available {
                    TradingControlPermitDeniedDto::SendOff
                } else {
                    TradingControlPermitDeniedDto::PolicyOff
                }),
            },
            Some(
                TradingControlDeniedCode::InvalidState | TradingControlDeniedCode::ApprovalRequired,
            ) => TradingControlActionPermitDto {
                allowed: false,
                denied_code: Some(TradingControlPermitDeniedDto::StateRefused),
            },
        }
    };
    Some(TradingControlPermitsDto {
        start: permit(TradingControlAction::Start),
        resume: permit(TradingControlAction::Resume),
        pause: permit(TradingControlAction::Pause),
    })
}

struct BundleAssemblyContext<'a> {
    now: UtcTimestamp,
    server_kst_date: String,
    server_utc_date: String,
    control_live_send: LiveSendStatusDto,
    trading_control: Option<TradingControlStatus>,
    live_order_control: Option<LiveOrderControlResponse>,
    realtime_status: Option<&'a crate::contracts::RealtimeStatus>,
    roster_truncated: bool,
    roster: Vec<LiveRosterRowDto>,
    active_strategy_name: Option<String>,
    selected_payload: SelectedSessionPayload,
    live_account_identity: Option<String>,
    account_capital_summary: Option<AutomationAccountCapitalSummaryView>,
    rejected_adoption_requests: Option<AutomationRejectedAdoptionRequestPage>,
    direct_account_read: Option<DirectUpbitAccountReadDto>,
}

fn assemble_live_ops_response(ctx: BundleAssemblyContext<'_>) -> LiveOpsBundleResponse {
    let BundleAssemblyContext {
        now,
        server_kst_date,
        server_utc_date,
        control_live_send,
        trading_control,
        live_order_control,
        realtime_status,
        roster_truncated,
        roster,
        active_strategy_name,
        selected_payload,
        live_account_identity,
        account_capital_summary,
        rejected_adoption_requests,
        direct_account_read,
    } = ctx;
    let live_send_state = resolve_live_send(
        control_live_send,
        selected_payload.active_session.as_ref(),
        selected_payload
            .dashboard
            .as_ref()
            .and_then(|dash| dash.entry_readiness.as_ref()),
    );
    let live_send_enabled = live_send_state.state == LiveSendStateDto::On;

    let emergency_latched = is_emergency_latched(
        selected_payload.active_session.as_ref(),
        selected_payload.dashboard.as_ref(),
        trading_control.as_ref(),
        live_order_control.as_ref(),
    );
    let trading_control_permits =
        evaluate_trading_control_permits(trading_control.as_ref(), live_order_control.as_ref());

    let gate_model = build_gate_model(
        selected_payload.active_session.as_ref(),
        selected_payload.dashboard.as_ref(),
        trading_control.as_ref(),
        live_order_control.as_ref(),
        realtime_status,
    );
    // The same builder as the `live_status` tool, over the reads this bundle already made.
    let (live_status, position_management) =
        project_live_status_with_management(&LiveStatusFacts {
            now,
            roster: &roster,
            roster_truncated,
            session: selected_payload.active_session.as_ref(),
            gate: &gate_model,
            emergency_latched,
            live_send: live_send_state.state,
            trading_control: trading_control.as_ref(),
            live_order_control: live_order_control.as_ref(),
            realtime: realtime_status,
        });

    LiveOpsBundleResponse {
        server_kst_date,
        server_utc_date,
        live_send_enabled,
        live_send_state,
        emergency_latched,
        trading_control,
        trading_control_permits,
        live_order_control,
        roster,
        roster_truncated,
        active_session: selected_payload.active_session,
        active_strategy_name,
        dashboard: selected_payload.dashboard,
        gate_model: Some(gate_model),
        orders: selected_payload.orders,
        fills: selected_payload.fills,
        baseline: selected_payload.baseline,
        decision_totals: selected_payload.decision_totals,
        decisions: selected_payload.decisions,
        selected_decision: selected_payload.selected_decision,
        live_status: Some(live_status),
        position_management,
        live_account_identity,
        account_capital_summary,
        rejected_adoption_requests,
        direct_account_read,
    }
}

/// Single-round-trip handler for `POST /desktop/ui/live-ops-bundle`.
pub(super) async fn live_ops_bundle(
    State(state): State<super::DesktopApiState>,
    body: Bytes,
) -> Response {
    let request = match parse_live_ops_request(&body) {
        Ok(parsed) => parsed,
        Err(response) => return *response,
    };

    let now = UtcTimestamp::now();
    let server_utc_date = now.0.format("%Y-%m-%d").to_string();
    let server_kst_date = match utc_to_kst_date_string(now) {
        Ok(date) => date,
        Err(error) => return super::lab_error_response(&error),
    };
    let effective_kst_date =
        match resolve_effective_kst_date(request.kst_date.as_deref(), &server_kst_date, now) {
            Ok(date) => date,
            Err(error) => return super::lab_error_response(&error),
        };

    let (trading_control, live_order_control) = match load_control_statuses(&state).await {
        Ok(controls) => controls,
        Err(error) => return super::lab_error_response(&error),
    };
    let control_live_send = live_send_status(live_order_control.as_ref(), trading_control.as_ref());
    let realtime_status = state.jobs.as_ref().map(JobService::realtime_status);

    let (sessions, roster_truncated) = match load_automation_sessions(&state, now).await {
        Ok(read) => read,
        Err(error) => return super::lab_error_response(&error),
    };
    let policy_names = match load_policy_names(&state, &sessions).await {
        Ok(names) => names,
        Err(error) => return super::lab_error_response(&error),
    };

    let roster = build_live_roster(&sessions, &policy_names);
    let selected_row = select_active_roster_row(&roster, request.selected_session_id.as_deref());
    let active_strategy_name = selected_row.map(|row| row.strategy_name.clone());

    let selected_payload = if let Some(selected) = selected_row {
        match load_selected_session_bundle(
            &state,
            selected,
            effective_kst_date,
            &server_utc_date,
            now,
            request.selected_intent_id.as_deref(),
        )
        .await
        {
            Ok(payload) => payload,
            Err(error) => return super::lab_error_response(&error),
        }
    } else {
        SelectedSessionPayload::empty()
    };

    let live_account_identity = state
        .exchange
        .as_ref()
        .filter(|ex| ex.client().is_live())
        .map(|ex| backcraft_engine::automation::VenueAdapter::account_identity(ex.client()))
        .or_else(|| {
            sessions
                .iter()
                .find(|s| s.mode == AutomationSessionMode::Live)
                .map(|s| s.account_identity.clone())
        });
    let (account_capital_summary, rejected_adoption_requests) =
        load_account_governance_bundle(&state, live_account_identity.as_deref(), now).await;
    let direct_account_read = if selected_payload.active_session.is_none() {
        load_direct_upbit_account_read(&state, now).await
    } else {
        None
    };

    let response = assemble_live_ops_response(BundleAssemblyContext {
        now,
        server_kst_date,
        server_utc_date,
        control_live_send,
        trading_control,
        live_order_control,
        realtime_status: realtime_status.as_ref(),
        roster_truncated,
        roster,
        active_strategy_name,
        selected_payload,
        live_account_identity,
        account_capital_summary,
        rejected_adoption_requests,
        direct_account_read,
    });

    super::json_response(StatusCode::OK, &response)
}

async fn load_direct_upbit_account_read(
    state: &super::DesktopApiState,
    now: UtcTimestamp,
) -> Option<DirectUpbitAccountReadDto> {
    let exchange = state.exchange.as_ref().filter(|ex| ex.client().is_live())?;
    {
        let cache = state
            .direct_account_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((fetched_at, snapshot)) = cache.as_ref()
            && fetched_at.elapsed() < DIRECT_ACCOUNT_CACHE_TTL
        {
            return Some(snapshot.clone());
        }
    }
    let accounts = exchange.client().get_accounts().await.ok()?;
    let mut quote_free = rust_decimal::Decimal::ZERO;
    let mut quote_locked = rust_decimal::Decimal::ZERO;
    let mut assets = Vec::new();
    for row in accounts {
        let total = row.balance.checked_add(row.locked).unwrap_or(row.balance);
        if row.currency.eq_ignore_ascii_case("KRW") {
            quote_free = quote_free.checked_add(row.balance).unwrap_or(quote_free);
            quote_locked = quote_locked.checked_add(row.locked).unwrap_or(quote_locked);
        } else if total > rust_decimal::Decimal::ZERO {
            assets.push(DirectUpbitAssetHoldingDto {
                currency: row.currency,
                total: total.normalize().to_string(),
                free: row.balance.normalize().to_string(),
                locked: row.locked.normalize().to_string(),
                avg_buy_price_krw: row.avg_buy_price.normalize().to_string(),
            });
        }
    }
    let quote_total = quote_free.checked_add(quote_locked).unwrap_or(quote_free);
    let snapshot = DirectUpbitAccountReadDto {
        observed_at_utc: now.0.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        quote_total_krw: quote_total.normalize().to_string(),
        quote_free_krw: quote_free.normalize().to_string(),
        quote_locked_krw: quote_locked.normalize().to_string(),
        assets,
    };
    let mut cache = state
        .direct_account_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *cache = Some((std::time::Instant::now(), snapshot.clone()));
    Some(snapshot)
}

async fn load_account_governance_bundle(
    state: &super::DesktopApiState,
    live_account_identity: Option<&str>,
    now: UtcTimestamp,
) -> (
    Option<AutomationAccountCapitalSummaryView>,
    Option<AutomationRejectedAdoptionRequestPage>,
) {
    let account_id = live_account_identity.map(ToOwned::to_owned);
    match state
        .database
        .call("desktop_ui_live_ops_governance", move |store| {
            let cap = match account_id.as_deref() {
                Some(id) => store
                    .automation_account_capital_summary(id, AutomationSessionMode::Live, now)
                    .ok(),
                None => None,
            };
            let rejected = store
                .automation_list_rejected_adoption_requests(account_id.as_deref(), 0, 50)
                .ok();
            Ok((cap, rejected))
        })
        .await
    {
        Ok(pair) => pair,
        Err(error) => {
            tracing::warn!(
                target: "backcraft::mcp::desktop_liveops",
                event = "desktop_liveops_governance_unavailable",
                %error,
            );
            (None, None)
        }
    }
}

/// The roster's LIVE sessions, newest first, at most
/// `LIVEOPS_LIVE_SESSION_LIMIT`, selected by mode and built in one owner call;
/// the flag is true when more LIVE sessions exist.
async fn load_automation_sessions(
    state: &super::DesktopApiState,
    now: UtcTimestamp,
) -> Result<(Vec<AutomationSessionView>, bool), LabError> {
    if let Some(jobs) = &state.jobs {
        return jobs
            .automation_live_sessions(LIVEOPS_LIVE_SESSION_LIMIT)
            .await;
    }
    state
        .database
        .call("desktop_ui_live_ops_sessions", move |store| {
            store.automation_live_session_views(
                LIVEOPS_LIVE_SESSION_LIMIT,
                now,
                LiveExecutionPolicy::Disabled,
            )
        })
        .await
}

async fn load_dashboard(
    state: &super::DesktopApiState,
    session_id: crate::contracts::AutomationSessionId,
    kst_date: String,
) -> Result<Option<AutomationOperationalDashboard>, LabError> {
    let Some(jobs) = &state.jobs else {
        return Ok(None);
    };
    match jobs
        .automation_operational_dashboard_typed(session_id.clone(), Some(kst_date))
        .await
    {
        Ok(dashboard) => Ok(Some(dashboard)),
        Err(error @ LabError::InvalidConfig(_)) => Err(error),
        Err(error) => {
            tracing::warn!(
                target: "backcraft::mcp::desktop_liveops",
                event = "desktop_liveops_dashboard_unavailable",
                %session_id,
                %error,
            );
            Ok(None)
        }
    }
}

async fn load_baseline(
    state: &super::DesktopApiState,
    session_id: crate::contracts::AutomationSessionId,
    server_utc_date: String,
    now: UtcTimestamp,
) -> Option<AutomationAccountDayBaselineStatus> {
    if let Some(jobs) = &state.jobs {
        match jobs
            .automation_baseline_status_typed(session_id.clone(), Some(server_utc_date))
            .await
        {
            Ok(status) => return Some(status),
            Err(error) => {
                tracing::warn!(
                    target: "backcraft::mcp::desktop_liveops",
                    event = "desktop_liveops_baseline_unavailable",
                    %session_id,
                    %error,
                );
                return None;
            }
        }
    }
    let session_for_log = session_id.clone();
    match state
        .database
        .call("desktop_ui_live_ops_baseline", move |store| {
            store.automation_baseline_status_with_policy(
                &session_id,
                Some(&server_utc_date),
                now,
                LiveExecutionPolicy::Disabled,
            )
        })
        .await
    {
        Ok(status) => Some(status),
        Err(error) => {
            tracing::warn!(
                target: "backcraft::mcp::desktop_liveops",
                event = "desktop_liveops_baseline_unavailable",
                session_id = %session_for_log,
                %error,
            );
            None
        }
    }
}

fn load_session_details(
    store: &mut Store,
    session_id: &crate::contracts::AutomationSessionId,
    market: &crate::contracts::MarketId,
    now: UtcTimestamp,
    selected_intent_id: Option<&str>,
) -> Result<SessionDetailBundle, LabError> {
    let ledger = store.automation_ledger(session_id, None, LIVEOPS_LEDGER_LIMIT)?;
    let decision_start =
        UtcTimestamp(now.0 - chrono::Duration::hours(LIVEOPS_DECISION_LOOKBACK_HOURS));
    let population = DecisionAnalysisPopulation {
        source: DecisionAnalysisSource::Automation {
            session_id: session_id.clone(),
        },
        period: DecisionAnalysisPeriod {
            start: decision_start,
            end: now,
        },
        market: Some(market.clone()),
        policy_ref: None,
    };
    let overview_query = DecisionAnalysisQuery::Overview { population };

    let (decision_totals, decisions, selected_decision) =
        match store.decision_analysis_snapshot(&overview_query) {
            Ok(snapshot) => project_session_decisions(
                store,
                session_id,
                snapshot,
                overview_query,
                selected_intent_id,
            ),
            Err(error) => {
                tracing::warn!(
                    target: "backcraft::mcp::desktop_liveops",
                    event = "desktop_liveops_decision_analysis_unavailable",
                    %session_id,
                    %error,
                );
                (None, Vec::new(), None)
            }
        };

    Ok(SessionDetailBundle {
        orders: ledger.orders,
        fills: ledger.fills,
        decision_totals,
        decisions,
        selected_decision,
    })
}

fn project_session_decisions(
    store: &Store,
    session_id: &crate::contracts::AutomationSessionId,
    snapshot: backcraft_reporting::reporting::decision_analysis::DecisionAnalysisReadSnapshot,
    overview_query: DecisionAnalysisQuery,
    selected_intent_id: Option<&str>,
) -> (
    Option<DecisionAnalysisTotals>,
    Vec<DecisionAnalysisDecisionRow>,
    Option<SelectedDecisionBundleDto>,
) {
    let (decision_rows, chosen_detail) = {
        let decisions = &snapshot.selected.decisions;
        let mut top_indices = (0..decisions.len()).collect::<Vec<_>>();
        let cmp_desc = |&left_idx: &usize, &right_idx: &usize| match (
            decisions.get(left_idx),
            decisions.get(right_idx),
        ) {
            (Some(left), Some(right)) => right
                .row
                .decision_time
                .cmp(&left.row.decision_time)
                .then_with(|| decision_key(&right.row).cmp(decision_key(&left.row)))
                .then_with(|| left_idx.cmp(&right_idx)),
            _ => left_idx.cmp(&right_idx),
        };
        if let Some(pivot) = LIVEOPS_DECISION_LIMIT.checked_sub(1)
            && top_indices.len() > LIVEOPS_DECISION_LIMIT
        {
            top_indices.select_nth_unstable_by(pivot, cmp_desc);
            top_indices.truncate(LIVEOPS_DECISION_LIMIT);
        }
        top_indices.sort_by(cmp_desc);

        let decision_rows = top_indices
            .iter()
            .filter_map(|&idx| decisions.get(idx).map(|detail| detail.row.clone()))
            .collect::<Vec<_>>();

        let chosen_detail = selected_intent_id
            .and_then(|wanted| {
                top_indices.iter().find_map(|&idx| {
                    decisions
                        .get(idx)
                        .filter(|detail| decision_key(&detail.row) == wanted)
                })
            })
            .or_else(|| top_indices.first().and_then(|&idx| decisions.get(idx)))
            .cloned();
        (decision_rows, chosen_detail)
    };

    let totals = match backcraft_reporting::reporting::decision_analysis::analyze(
        snapshot,
        overview_query,
    ) {
        Ok(DecisionAnalysisResponse::Overview { totals, .. }) => Some(totals),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(
                target: "backcraft::mcp::desktop_liveops",
                event = "desktop_liveops_decision_totals_failed",
                %session_id,
                %error,
            );
            None
        }
    };

    let selected_bundle = chosen_detail.map(|detail| {
        let effective_ref = detail
            .explanation
            .policy_ref
            .as_ref()
            .unwrap_or(&detail.row.policy_ref);
        let policy_revision = match store.load_policy_revision(effective_ref) {
            Ok(revision) => revision,
            Err(error) => {
                tracing::warn!(
                    target: "backcraft::mcp::desktop_liveops",
                    event = "desktop_liveops_policy_revision_unavailable",
                    %session_id,
                    %error,
                );
                None
            }
        };
        let resolved_conditions = resolve_condition_rows(
            &detail.explanation.condition_trace,
            policy_revision.as_ref(),
        );
        SelectedDecisionBundleDto {
            row: detail.row.clone(),
            detail,
            policy_revision,
            resolved_conditions,
        }
    });

    (totals, decision_rows, selected_bundle)
}

fn merge_session_with_dashboard(
    base: &AutomationSessionView,
    dashboard: Option<&AutomationOperationalDashboard>,
) -> AutomationSessionView {
    let Some(dash) = dashboard else {
        return base.clone();
    };
    if dash.session.session_id != base.session_id {
        return base.clone();
    }
    let mut merged = dash.session.clone();
    if merged.account_risk.is_none() {
        merged.account_risk.clone_from(&base.account_risk);
    }
    merged
}

fn select_active_roster_row<'a>(
    roster: &'a [LiveRosterRowDto],
    selected_session_id: Option<&str>,
) -> Option<&'a LiveRosterRowDto> {
    if let Some(wanted) = selected_session_id
        .map(str::trim)
        .filter(|value| !value.is_empty())
        && let Some(hit) = roster
            .iter()
            .find(|row| row.session.session_id.as_str() == wanted)
    {
        return Some(hit);
    }
    roster.first()
}

fn decision_key(row: &DecisionAnalysisDecisionRow) -> &str {
    match &row.decision_id {
        DecisionAnalysisDecisionId::Automation { intent_id } => intent_id.as_str(),
        DecisionAnalysisDecisionId::Paper { signal_id, .. } => signal_id.as_str(),
    }
}

#[cfg(test)]
#[path = "desktop_liveops/tests.rs"]
mod tests;
