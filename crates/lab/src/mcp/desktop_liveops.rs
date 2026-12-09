//! Desktop UI `LiveOps` single-round-trip bundle (`POST /desktop/ui/live-ops-bundle`).
//!
//! Consolidates the `LiveOps` domain logic and 8-query waterfall into Rust:
//! - Rules Policy AST expression compiler (`:and` / `:or` / `:not` / `:left` / `:right` / `[interval]`)
//! - Builtin strategy (`S1`..`S5`, `S1CoverageControl`, `BuyAndHold`) 12-path formula synthesizer
//! - Korean condition outcome and evidence formatter (negated inequality symbols & short-circuit labels)
//! - Anomaly-first `LIVE`-only roster ranker (`MOCK` excluded, global switches never promote to `warn`)
//! - 6-cell readiness gate evaluator (`제어·전송` / `실시간 시세` / `주문·대조` / `일일 손실` / `일일 주문·미체결` / `진입 한도`)

use crate::contracts::{
    AutomationAccountDayBaselineStatus, AutomationFillView, AutomationFreshness,
    AutomationLossReferenceBasis, AutomationOperationalDashboard, AutomationOrderView,
    AutomationSessionMode, AutomationSessionPage, AutomationSessionQuery, AutomationSessionState,
    AutomationSessionView, BoolExpr, CandleInterval, CompareOp, DecisionAnalysisDecisionDetail,
    DecisionAnalysisDecisionId, DecisionAnalysisDecisionRow, DecisionAnalysisPeriod,
    DecisionAnalysisPopulation, DecisionAnalysisQuery, DecisionAnalysisResponse,
    DecisionAnalysisSource, DecisionAnalysisTotals, EntryBlockCategory, LabError, NumericExpr,
    PolicyConditionEvidence, PolicyConditionOutcome, PolicyConditionReason, PolicyConditionRole,
    PolicyConditionTrace, PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyRevision,
    PolicyTarget, PositionState, QuoteAmount, RealtimeConnectionState, RealtimeStatus,
    RulesProgram, StateParameters, StrategySpec, UtcTimestamp,
};
use crate::jobs::JobService;
use crate::storage::Store;
use crate::upbit::control::{TradingControlAction, TradingControlRequest, TradingControlStatus};
use crate::upbit::execution::LiveExecutionPolicy;
use crate::upbit::live_order_control::{
    LiveOrderControlAction, LiveOrderControlRequest, LiveOrderControlResponse,
};
use axum::{body::Bytes, extract::State, http::StatusCode, response::Response};
use backcraft_reporting::reporting::metrics::{kst_day_utc_bounds, utc_to_kst_date_string};
use rust_decimal::{Decimal, RoundingStrategy, prelude::ToPrimitive};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

const LIVEOPS_SESSION_LIST_LIMIT: u32 = 50;
/// Session pages the roster reads before reporting `roster_truncated`.
const LIVEOPS_SESSION_SCAN_PAGES: usize = 20;
const LIVEOPS_LEDGER_LIMIT: u32 = 50;
const LIVEOPS_DECISION_LIMIT: usize = 20;
const LIVEOPS_DECISION_LOOKBACK_HOURS: i64 = 48;
const MAX_AST_FORMAT_DEPTH: usize = 16;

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

/// Shared 7-shape operational vocabulary across `LiveOps` roster and readiness gate.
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

impl LiveOpsGlyphDto {
    const fn symbol(self) -> char {
        match self {
            Self::Ok => '●',
            Self::Off => '○',
            Self::Warn => '▲',
            Self::Error => '◆',
            Self::Estop => '■',
            Self::Live => '▶',
            Self::Unknown => '?',
        }
    }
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
    entry_readiness: Option<&crate::contracts::TradableReadinessBreakdown>,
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

/// 6-state x mode presentation view for one `LiveOps` roster row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveRosterStatusViewDto {
    pub glyph: Option<LiveOpsGlyphDto>,
    pub state_label: String,
    pub mode_glyph: Option<LiveOpsGlyphDto>,
    pub mode_label: String,
    pub combined_label: String,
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

/// Headline summary for the 6-cell readiness gate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateHeadlineDto {
    pub glyph: LiveOpsGlyphDto,
    pub text: String,
    pub text_with_glyph: String,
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
}

/// Presentation tone for a normalized policy condition outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionOutcomeToneDto {
    Ok,
    Err,
    Muted,
    Warn,
}

/// Normalized status discriminant for a policy condition outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConditionOutcomeStatusDto {
    True,
    False,
    Unknown,
    NotEvaluated,
    NotCaptured,
}

/// Korean-formatted outcome for one evaluated or skipped policy condition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedConditionOutcomeDto {
    pub status: ConditionOutcomeStatusDto,
    pub reason: Option<PolicyConditionReason>,
    pub label: String,
    pub detail_label: String,
    pub tone: ConditionOutcomeToneDto,
    pub is_short_circuited: bool,
}

/// Korean-formatted comparison/state evidence without currency units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedConditionEvidenceDto {
    pub text: String,
    pub sr_text: String,
    pub kind_label: String,
}

/// Tier 1 (formula-resolved) or Tier 2 (role-ordinal fallback) condition trace row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedConditionRowDto {
    pub ast_path: String,
    pub tier: u8,
    pub role: PolicyConditionRole,
    pub role_label: String,
    pub display_name: String,
    pub expression: Option<String>,
    pub outcome: ResolvedConditionOutcomeDto,
    pub evidence: ResolvedConditionEvidenceDto,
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
    pub live_order_control: Option<LiveOrderControlResponse>,
    pub roster: Vec<LiveRosterRowDto>,
    /// True when sessions beyond the scan bound (`LIVEOPS_SESSION_SCAN_PAGES`
    /// pages of `LIVEOPS_SESSION_LIST_LIMIT`, newest first) were not read, so
    /// older LIVE sessions may be missing from `roster`.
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InequalityNotationMode {
    NegatedSymbol,
    #[cfg_attr(not(test), allow(dead_code))]
    ObservedClause,
}

struct SessionDetailBundle {
    orders: Vec<AutomationOrderView>,
    fills: Vec<AutomationFillView>,
    decision_totals: Option<DecisionAnalysisTotals>,
    decisions: Vec<DecisionAnalysisDecisionRow>,
    selected_decision: Option<SelectedDecisionBundleDto>,
}

/// Single-round-trip handler for `POST /desktop/ui/live-ops-bundle`.
#[expect(
    clippy::too_many_lines,
    reason = "orchestrates the unified LiveOps read waterfall in one request"
)]
pub(super) async fn live_ops_bundle(
    State(state): State<super::DesktopApiState>,
    body: Bytes,
) -> Response {
    let request: LiveOpsBundleRequest = if body.is_empty() {
        LiveOpsBundleRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(error) => {
                return super::error_response(
                    StatusCode::BAD_REQUEST,
                    "INVALID_REQUEST",
                    &format!("invalid live-ops-bundle payload: {error}"),
                );
            }
        }
    };

    let now = UtcTimestamp::now();
    let server_utc_date = now.0.format("%Y-%m-%d").to_string();
    let server_kst_date = match utc_to_kst_date_string(now) {
        Ok(date) => date,
        Err(error) => return super::lab_error_response(&error),
    };
    let effective_kst_date = match request
        .kst_date
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(requested_date) => match kst_day_utc_bounds(requested_date) {
            Ok((kst_start, _)) if kst_start <= now => requested_date.to_owned(),
            Ok(_) => {
                return super::lab_error_response(&LabError::InvalidConfig(
                    "dashboard debrief day is in the future".into(),
                ));
            }
            Err(error) => return super::lab_error_response(&error),
        },
        None => server_kst_date.clone(),
    };

    let trading_control = match &state.trading_control {
        Some(service) => match service
            .execute(TradingControlRequest {
                action: TradingControlAction::Status,
                request_id: None,
                expected_sequence: None,
                approval_token: None,
            })
            .await
        {
            Ok(status) => Some(status),
            Err(error) => return super::lab_error_response(&error),
        },
        None => None,
    };

    let live_order_control = match &state.live_order_control {
        Some(service) => match service
            .execute(LiveOrderControlRequest {
                action: LiveOrderControlAction::Status,
                request_id: None,
                expected_sequence: None,
                expected_epoch: None,
                confirmation: None,
            })
            .await
        {
            Ok(status) => Some(status),
            Err(error) => return super::lab_error_response(&error),
        },
        None => None,
    };

    let control_live_send = live_send_status(live_order_control.as_ref(), trading_control.as_ref());

    let realtime_status = state.jobs.as_ref().map(JobService::realtime_status);

    let (sessions, roster_truncated) = match load_automation_sessions(&state, now).await {
        Ok(read) => read,
        Err(error) => return super::lab_error_response(&error),
    };

    let policy_names = match state
        .database
        .call("desktop_ui_live_ops_policy_names", |store| {
            store.list_policies_overview()
        })
        .await
    {
        Ok(overview) => overview
            .items
            .into_iter()
            .map(|entry| (entry.policy_id, entry.name))
            .collect::<HashMap<_, _>>(),
        Err(error) => return super::lab_error_response(&error),
    };

    let control_state = control_live_send.state;
    let mut roster = build_live_roster(&sessions, &policy_names, control_state);

    let selected_row = select_active_roster_row(&roster, request.selected_session_id.as_deref());
    let active_strategy_name = selected_row.map(|row| row.strategy_name.clone());

    let (
        active_session,
        dashboard,
        orders,
        fills,
        baseline,
        decision_totals,
        decisions,
        selected_decision,
    ) = if let Some(selected) = selected_row {
        let session_id = selected.session.session_id.clone();
        let market = selected.session.market.clone();

        let dashboard = match load_dashboard(&state, session_id.clone(), effective_kst_date).await {
            Ok(dash) => dash,
            Err(error) => return super::lab_error_response(&error),
        };
        let baseline =
            load_baseline(&state, session_id.clone(), server_utc_date.clone(), now).await;

        let selected_intent_id = request
            .selected_intent_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);

        let details = match state
            .database
            .call("desktop_ui_live_ops_session_details", move |store| {
                load_session_details(
                    store,
                    &session_id,
                    &market,
                    now,
                    selected_intent_id.as_deref(),
                )
            })
            .await
        {
            Ok(bundle) => bundle,
            Err(error) => return super::lab_error_response(&error),
        };

        let merged_session = merge_session_with_dashboard(&selected.session, dashboard.as_ref());
        (
            Some(merged_session),
            dashboard,
            details.orders,
            details.fills,
            baseline,
            details.decision_totals,
            details.decisions,
            details.selected_decision,
        )
    } else {
        (
            None,
            None,
            Vec::new(),
            Vec::new(),
            None,
            None,
            Vec::new(),
            None,
        )
    };

    let live_send_state = resolve_live_send(
        control_live_send,
        active_session.as_ref(),
        dashboard
            .as_ref()
            .and_then(|dash| dash.entry_readiness.as_ref()),
    );
    let live_send_enabled = live_send_state.state == LiveSendStateDto::On;
    if live_send_state.state != control_state {
        roster = build_live_roster(&sessions, &policy_names, live_send_state.state);
    }

    let emergency_latched = is_emergency_latched(
        active_session.as_ref(),
        dashboard.as_ref(),
        trading_control.as_ref(),
        live_order_control.as_ref(),
    );

    let gate_model = Some(build_gate_model(
        active_session.as_ref(),
        dashboard.as_ref(),
        trading_control.as_ref(),
        live_order_control.as_ref(),
        realtime_status.as_ref(),
    ));

    let response = LiveOpsBundleResponse {
        server_kst_date,
        server_utc_date,
        live_send_enabled,
        live_send_state,
        emergency_latched,
        trading_control,
        live_order_control,
        roster,
        roster_truncated,
        active_session,
        active_strategy_name,
        dashboard,
        gate_model,
        orders,
        fills,
        baseline,
        decision_totals,
        decisions,
        selected_decision,
    };

    super::json_response(StatusCode::OK, &response)
}

/// Sessions of every mode, newest first, read page by page so LIVE sessions
/// behind newer MOCK ones are not dropped. Reads at most
/// `LIVEOPS_SESSION_SCAN_PAGES` pages; the flag is true when sessions remain
/// unread. A session seen twice (pages shift when one starts meanwhile) is
/// kept once.
async fn load_automation_sessions(
    state: &super::DesktopApiState,
    now: UtcTimestamp,
) -> Result<(Vec<AutomationSessionView>, bool), LabError> {
    let mut sessions = Vec::new();
    let mut seen = HashSet::new();
    let mut offset = 0;
    for _ in 0..LIVEOPS_SESSION_SCAN_PAGES {
        let page = load_automation_session_page(state, offset, now).await?;
        for session in page.items {
            if seen.insert(session.session_id.clone()) {
                sessions.push(session);
            }
        }
        match page.next_offset {
            Some(next) if next > offset => offset = next,
            Some(_) => {
                return Err(LabError::DataCorrupt(
                    "automation session page did not advance".into(),
                ));
            }
            None => return Ok((sessions, false)),
        }
    }
    Ok((sessions, true))
}

async fn load_automation_session_page(
    state: &super::DesktopApiState,
    offset: u32,
    now: UtcTimestamp,
) -> Result<AutomationSessionPage, LabError> {
    if let Some(jobs) = &state.jobs {
        let value = jobs
            .automation_session_query(AutomationSessionQuery::List {
                offset,
                limit: LIVEOPS_SESSION_LIST_LIMIT,
            })
            .await?;
        return serde_json::from_value(value).map_err(LabError::from);
    }
    state
        .database
        .call("desktop_ui_live_ops_sessions", move |store| {
            store.automation_list_sessions_with_policy(
                offset,
                LIVEOPS_SESSION_LIST_LIMIT,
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
        .automation_session_query(AutomationSessionQuery::Dashboard {
            session_id: session_id.clone(),
            kst_date: Some(kst_date),
        })
        .await
    {
        Ok(value) => Ok(Some(serde_json::from_value(value)?)),
        Err(error @ LabError::InvalidConfig(_)) => Err(error),
        Err(error) => {
            tracing::warn!(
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
            .automation_session_query(AutomationSessionQuery::Baseline {
                session_id: session_id.clone(),
                day_utc: Some(server_utc_date),
            })
            .await
        {
            Ok(value) => match serde_json::from_value(value) {
                Ok(parsed) => return Some(parsed),
                Err(error) => {
                    tracing::warn!(
                        event = "desktop_liveops_baseline_decode_failed",
                        %session_id,
                        %error,
                    );
                    return None;
                }
            },
            Err(error) => {
                tracing::warn!(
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
    let mut ordered_details = snapshot.selected.decisions.clone();
    let totals = match backcraft_reporting::reporting::decision_analysis::analyze(
        snapshot,
        overview_query,
    ) {
        Ok(DecisionAnalysisResponse::Overview { totals, .. }) => Some(totals),
        Ok(_) => None,
        Err(error) => {
            tracing::warn!(
                event = "desktop_liveops_decision_totals_failed",
                %session_id,
                %error,
            );
            None
        }
    };
    ordered_details.sort_by(|left, right| {
        right
            .row
            .decision_time
            .cmp(&left.row.decision_time)
            .then_with(|| decision_key(&right.row).cmp(decision_key(&left.row)))
    });
    ordered_details.truncate(LIVEOPS_DECISION_LIMIT);
    let decision_rows = ordered_details
        .iter()
        .map(|detail| detail.row.clone())
        .collect::<Vec<_>>();

    let chosen_detail = selected_intent_id
        .and_then(|wanted| {
            ordered_details
                .iter()
                .find(|detail| decision_key(&detail.row) == wanted)
        })
        .or_else(|| ordered_details.first())
        .cloned();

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
            InequalityNotationMode::NegatedSymbol,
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

// ===========================================================================
// Roster: LIVE-only filtering, 6-state x mode view, and anomaly-first sorting
// ===========================================================================

fn is_roster_global_switch_code(code: &str) -> bool {
    matches!(
        code,
        "SESSION_NOT_RUNNING"
            | "ORDER_ADMISSION_BLOCKED"
            | "EMERGENCY_STOP_LATCHED"
            | "LIVE_TRADING_DISABLED"
    )
}

fn detect_session_row_warning(session: &AutomationSessionView) -> bool {
    if matches!(
        session.state,
        AutomationSessionState::Stopped
            | AutomationSessionState::NeedsReconciliation
            | AutomationSessionState::Faulted
    ) {
        return false;
    }
    if session.state == AutomationSessionState::BlockedApproval {
        return true;
    }
    if session.unresolved_order_count > 0
        || session
            .recovery_reason
            .as_deref()
            .is_some_and(|reason| !reason.is_empty())
    {
        return true;
    }
    let Some(account_risk) = &session.account_risk else {
        return false;
    };
    if matches!(
        account_risk.feed.freshness,
        AutomationFreshness::Delayed | AutomationFreshness::Stale
    ) || matches!(
        account_risk.balance.freshness,
        AutomationFreshness::Delayed | AutomationFreshness::Stale
    ) {
        return true;
    }
    if ratio_percent_quote(
        account_risk.effective_loss.used_krw,
        account_risk.effective_loss.limit_krw,
    )
    .is_some_and(|pct| pct >= 100.0)
    {
        return true;
    }
    if ratio_percent_quote(
        account_risk.risk.daily_notional_used_krw,
        Some(account_risk.risk.daily_notional_limit_krw),
    )
    .is_some_and(|pct| pct >= 100.0)
    {
        return true;
    }
    if account_risk.risk.open_order_limit > 0
        && account_risk.risk.open_order_count >= account_risk.risk.open_order_limit
    {
        return true;
    }
    // Global switches (live send OFF, emergency stop, trading paused) never promote a row to warn.
    account_risk
        .admission_block_reasons
        .iter()
        .any(|code| !is_roster_global_switch_code(code))
}

fn session_status_view(
    session: &AutomationSessionView,
    live_send: LiveSendStateDto,
) -> LiveRosterStatusViewDto {
    let mode_label = label_of_session_mode(session.mode, live_send);
    let mode_glyph = match (session.mode, live_send) {
        (AutomationSessionMode::Live, LiveSendStateDto::On) => Some(LiveOpsGlyphDto::Live),
        (AutomationSessionMode::Live, LiveSendStateDto::Unknown) => Some(LiveOpsGlyphDto::Unknown),
        (AutomationSessionMode::Live, LiveSendStateDto::Off) | (AutomationSessionMode::Mock, _) => {
            None
        }
    };

    let has_error = matches!(
        session.state,
        AutomationSessionState::NeedsReconciliation | AutomationSessionState::Faulted
    );
    let has_row_warning = !has_error && detect_session_row_warning(session);

    let (glyph, state_label, stop_only) = match session.state {
        AutomationSessionState::NeedsReconciliation => (
            Some(LiveOpsGlyphDto::Error),
            "대조 필요 · 종료만 가능",
            true,
        ),
        AutomationSessionState::Faulted => (
            Some(LiveOpsGlyphDto::Error),
            label_of_session_state(AutomationSessionState::Faulted),
            true,
        ),
        AutomationSessionState::BlockedApproval => (
            Some(LiveOpsGlyphDto::Warn),
            label_of_session_state(AutomationSessionState::BlockedApproval),
            false,
        ),
        AutomationSessionState::Running => (
            Some(if has_row_warning {
                LiveOpsGlyphDto::Warn
            } else {
                LiveOpsGlyphDto::Ok
            }),
            label_of_session_state(AutomationSessionState::Running),
            false,
        ),
        AutomationSessionState::Paused => (
            Some(if has_row_warning {
                LiveOpsGlyphDto::Warn
            } else {
                LiveOpsGlyphDto::Off
            }),
            label_of_session_state(AutomationSessionState::Paused),
            false,
        ),
        AutomationSessionState::Stopped => (
            None,
            label_of_session_state(AutomationSessionState::Stopped),
            false,
        ),
    };

    LiveRosterStatusViewDto {
        glyph,
        state_label: state_label.to_owned(),
        mode_glyph,
        mode_label: mode_label.to_owned(),
        combined_label: format!("{mode_label} · {state_label}"),
        stop_only,
        has_row_warning,
        has_error,
    }
}

const fn compute_sort_rank(
    session: &AutomationSessionView,
    status_view: &LiveRosterStatusViewDto,
) -> u8 {
    if status_view.has_error {
        return 0;
    }
    if status_view.has_row_warning {
        return 1;
    }
    match session.state {
        AutomationSessionState::Running => 2,
        AutomationSessionState::Paused => 3,
        AutomationSessionState::Stopped
        | AutomationSessionState::NeedsReconciliation
        | AutomationSessionState::BlockedApproval
        | AutomationSessionState::Faulted => 4,
    }
}

/// Filter to `LIVE` sessions only and sort anomaly-first with stable tie ordering.
fn build_live_roster(
    sessions: &[AutomationSessionView],
    policy_names: &HashMap<String, String>,
    live_send: LiveSendStateDto,
) -> Vec<LiveRosterRowDto> {
    let mut rows = sessions
        .iter()
        .filter(|session| session.mode == AutomationSessionMode::Live)
        .map(|session| {
            let status_view = session_status_view(session, live_send);
            let sort_rank = compute_sort_rank(session, &status_view);
            let strategy_name = policy_names
                .get(session.policy_ref.policy_id.as_str())
                .cloned()
                .unwrap_or_else(|| session.policy_ref.policy_id.as_str().to_owned());
            LiveRosterRowDto {
                session: session.clone(),
                strategy_name,
                sort_rank,
                status_view,
            }
        })
        .collect::<Vec<_>>();
    rows.sort_by_key(|row| row.sort_rank);
    rows
}

// ===========================================================================
// 6-Cell Readiness Gate Evaluator (`readiness.ts`)
// ===========================================================================

fn is_global_switch_only_reason(reason: &GateRawReasonDto) -> bool {
    match reason {
        GateRawReasonDto::Category(
            EntryBlockCategory::TransmissionBlocked | EntryBlockCategory::TradingControlPaused,
        ) => true,
        GateRawReasonDto::Category(EntryBlockCategory::AdmissionBlocked { reason: code }) => {
            matches!(
                code.as_str(),
                "LIVE_TRADING_DISABLED" | "ORDER_ADMISSION_BLOCKED" | "EMERGENCY_STOP_LATCHED"
            )
        }
        GateRawReasonDto::Code(code) => matches!(
            code.as_str(),
            "TRANSMISSION_BLOCKED"
                | "TRADING_CONTROL_PAUSED"
                | "LIVE_TRADING_DISABLED"
                | "ORDER_ADMISSION_BLOCKED"
                | "EMERGENCY_STOP_LATCHED"
        ),
        GateRawReasonDto::Category(_) => false,
    }
}

fn is_row_warning_reason(reason: &GateRawReasonDto) -> bool {
    if is_global_switch_only_reason(reason) {
        return false;
    }
    match reason {
        GateRawReasonDto::Category(
            EntryBlockCategory::EntryEvidenceUnavailable
            | EntryBlockCategory::PolicyEntryLimitExhausted { .. }
            | EntryBlockCategory::DataBlockedOrStale { .. }
            | EntryBlockCategory::InsufficientRiskBudget { .. }
            | EntryBlockCategory::AdmissionBlocked { .. },
        ) => true,
        GateRawReasonDto::Code(code) => code == "ENTRY_EVIDENCE_UNAVAILABLE",
        GateRawReasonDto::Category(_) => false,
    }
}

fn is_error_reason(reason: &GateRawReasonDto) -> bool {
    match reason {
        GateRawReasonDto::Category(EntryBlockCategory::ReconciliationRequired) => true,
        GateRawReasonDto::Code(code) => code == "RECONCILIATION_REQUIRED",
        GateRawReasonDto::Category(EntryBlockCategory::AdmissionBlocked { reason: code }) => {
            code == "UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED" || code.starts_with("RECOVERY:")
        }
        GateRawReasonDto::Category(_) => false,
    }
}

fn is_emergency_latched(
    session: Option<&AutomationSessionView>,
    dashboard: Option<&AutomationOperationalDashboard>,
    trading_control: Option<&TradingControlStatus>,
    live_order_control: Option<&LiveOrderControlResponse>,
) -> bool {
    let account_risk = session
        .and_then(|value| value.account_risk.as_ref())
        .or_else(|| dashboard.and_then(|dash| dash.session.account_risk.as_ref()));
    trading_control.is_some_and(|control| control.emergency_latched)
        || live_order_control.is_some_and(|control| control.emergency_latched)
        || account_risk.is_some_and(|ar| ar.risk.emergency_latched)
        || account_risk.is_some_and(|ar| {
            ar.admission_block_reasons
                .iter()
                .any(|code| code == "EMERGENCY_STOP_LATCHED")
        })
}

fn build_gate_model(
    session: Option<&AutomationSessionView>,
    dashboard: Option<&AutomationOperationalDashboard>,
    trading_control: Option<&TradingControlStatus>,
    live_order_control: Option<&LiveOrderControlResponse>,
    realtime_status: Option<&RealtimeStatus>,
) -> GateModelDto {
    let entry_readiness = dashboard.and_then(|dash| dash.entry_readiness.as_ref());
    let account_risk = session
        .and_then(|value| value.account_risk.as_ref())
        .or_else(|| dashboard.and_then(|dash| dash.session.account_risk.as_ref()));

    let emergency_latched =
        is_emergency_latched(session, dashboard, trading_control, live_order_control);
    let live_send = resolve_live_send(
        live_send_status(live_order_control, trading_control),
        session,
        entry_readiness,
    )
    .state;

    let mut raw_reasons = entry_readiness
        .map(|readiness| {
            readiness
                .entry_block_reasons
                .iter()
                .cloned()
                .map(GateRawReasonDto::Category)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    if emergency_latched
        && !raw_reasons
            .iter()
            .any(|reason| matches!(reason, GateRawReasonDto::Code(code) if code == "EMERGENCY_STOP_LATCHED"))
    {
        raw_reasons.insert(0, GateRawReasonDto::Code("EMERGENCY_STOP_LATCHED".to_owned()));
    }

    let mut deduped_reasons = Vec::new();
    for reason in &raw_reasons {
        let label = label_of_block_reason(reason);
        if !deduped_reasons.contains(&label) {
            deduped_reasons.push(label);
        }
    }

    let headline = build_gate_headline(
        session,
        entry_readiness,
        emergency_latched,
        &raw_reasons,
        &deduped_reasons,
    );

    let control_cell = build_control_cell(session, entry_readiness, emergency_latched, live_send);
    let market_cell = build_market_cell(
        entry_readiness,
        account_risk.map(|ar| &ar.feed),
        realtime_status,
    );
    let order_cell = build_order_cell(
        session,
        entry_readiness,
        account_risk.map(|ar| &ar.capabilities),
        &raw_reasons,
    );
    let loss_cell = build_loss_cell(session, account_risk.map(|ar| &ar.effective_loss));
    let notional_cell = build_notional_cell(session, account_risk.map(|ar| &ar.risk));
    let quota_cell = build_quota_cell(entry_readiness);

    GateModelDto {
        headline,
        cells: vec![
            control_cell,
            market_cell,
            order_cell,
            loss_cell,
            notional_cell,
            quota_cell,
        ],
        raw_reasons,
    }
}

fn build_gate_headline(
    session: Option<&AutomationSessionView>,
    entry_readiness: Option<&crate::contracts::TradableReadinessBreakdown>,
    emergency_latched: bool,
    raw_reasons: &[GateRawReasonDto],
    deduped_reasons: &[String],
) -> GateHeadlineDto {
    let (glyph, text, can_enter) = if emergency_latched {
        let reasons_joined = if deduped_reasons.is_empty() {
            "긴급 정지 걸림".to_owned()
        } else {
            deduped_reasons.join(", ")
        };
        let count = deduped_reasons.len().max(1);
        (
            LiveOpsGlyphDto::Estop,
            format!("신규 진입 차단 · 사유 {count}건 — {reasons_joined}"),
            false,
        )
    } else if let (Some(sess), Some(readiness)) = (session, entry_readiness) {
        if readiness.can_enter_new_position && raw_reasons.is_empty() {
            (LiveOpsGlyphDto::Ok, "신규 진입 가능".to_owned(), true)
        } else {
            let reasons_joined = if deduped_reasons.is_empty() {
                "진입 조건 미충족".to_owned()
            } else {
                deduped_reasons.join(", ")
            };
            let count = deduped_reasons.len().max(1);
            let has_err = matches!(
                sess.state,
                AutomationSessionState::NeedsReconciliation | AutomationSessionState::Faulted
            ) || raw_reasons.iter().any(is_error_reason);
            // Global switch alone never promotes headline to warn.
            let has_warn = !has_err && raw_reasons.iter().any(is_row_warning_reason);
            if has_err {
                (
                    LiveOpsGlyphDto::Error,
                    format!("신규 진입 차단 · 사유 {count}건 — {reasons_joined}"),
                    false,
                )
            } else if has_warn {
                (
                    LiveOpsGlyphDto::Warn,
                    format!("신규 진입 보류 · 사유 {count}건 — {reasons_joined}"),
                    false,
                )
            } else {
                (
                    LiveOpsGlyphDto::Off,
                    format!("신규 진입 보류 · 사유 {count}건 — {reasons_joined}"),
                    false,
                )
            }
        }
    } else {
        (
            LiveOpsGlyphDto::Unknown,
            "진입 가능 여부 확인 중 — 준비도 조회 대기".to_owned(),
            false,
        )
    };

    GateHeadlineDto {
        glyph,
        text_with_glyph: format!("{} {text}", glyph.symbol()),
        text,
        reason_count: deduped_reasons.len(),
        reasons: deduped_reasons.to_vec(),
        raw_reasons: raw_reasons.to_vec(),
        can_enter,
    }
}

fn build_control_cell(
    session: Option<&AutomationSessionView>,
    entry_readiness: Option<&crate::contracts::TradableReadinessBreakdown>,
    emergency_latched: bool,
    live_send: LiveSendStateDto,
) -> GateCellDto {
    let mode = session.map_or(AutomationSessionMode::Live, |value| value.mode);
    let trading_active = entry_readiness.map_or(!emergency_latched, |readiness| {
        readiness.trading_control_active
    });
    let transmission_permitted = entry_readiness.map_or(
        mode == AutomationSessionMode::Mock || live_send == LiveSendStateDto::On,
        |readiness| readiness.transmission_permitted,
    );
    let freshness_label = if live_send == LiveSendStateDto::Unknown {
        "미확인"
    } else {
        "확인됨"
    };
    let mode_label = label_of_session_mode(mode, live_send);

    let (glyph, headline, detail) = if emergency_latched {
        (
            LiveOpsGlyphDto::Estop,
            "긴급 정지 걸림".to_owned(),
            format!("{mode_label} · {freshness_label}"),
        )
    } else if !trading_active {
        (
            LiveOpsGlyphDto::Off,
            "거래 제어 일시정지".to_owned(),
            format!("{mode_label} · {freshness_label}"),
        )
    } else if mode == AutomationSessionMode::Live {
        if live_send == LiveSendStateDto::Unknown {
            (
                LiveOpsGlyphDto::Unknown,
                "LIVE · 전송 미확인".to_owned(),
                "실주문 전송 상태 미확인 · 제어 서비스 응답 없음".to_owned(),
            )
        } else if transmission_permitted && live_send == LiveSendStateDto::On {
            (
                LiveOpsGlyphDto::Live,
                "LIVE · 전송 ON".to_owned(),
                format!("거래 제어 정상 · {freshness_label}"),
            )
        } else {
            (
                LiveOpsGlyphDto::Off,
                "LIVE · 전송 OFF".to_owned(),
                format!("실주문 전송 꺼짐 · {freshness_label}"),
            )
        }
    } else {
        (
            LiveOpsGlyphDto::Ok,
            "MOCK".to_owned(),
            format!("모의 실행 · {freshness_label}"),
        )
    };

    GateCellDto {
        id: GateCellIdDto::ControlTransmission,
        title: "제어·전송".to_owned(),
        glyph: Some(glyph),
        headline,
        detail,
        masked_sensitive: false,
        raw_value_krw: None,
        raw_limit_krw: None,
        ratio_pct: None,
    }
}

fn build_market_cell(
    entry_readiness: Option<&crate::contracts::TradableReadinessBreakdown>,
    feed: Option<&crate::contracts::AutomationFeedProjection>,
    realtime_status: Option<&RealtimeStatus>,
) -> GateCellDto {
    let market_ws_state = realtime_status.map(|status| status.market.state);
    let data_ready = entry_readiness.map_or_else(
        || feed.is_some_and(|item| item.freshness == AutomationFreshness::Fresh),
        |readiness| readiness.data_ready,
    );
    let feed_freshness = feed.map(|item| item.freshness);

    let (glyph, headline, detail) = if market_ws_state == Some(RealtimeConnectionState::Idle) {
        (
            LiveOpsGlyphDto::Off,
            "시세 대기 · 구독 없음".to_owned(),
            feed_freshness.map_or_else(
                || "활성 구독 없음".to_owned(),
                |freshness| format!("확정 봉 {}", label_of_freshness(Some(freshness))),
            ),
        )
    } else if market_ws_state == Some(RealtimeConnectionState::Error) {
        (
            LiveOpsGlyphDto::Error,
            "시세 연결 오류".to_owned(),
            label_of_freshness(feed_freshness).to_owned(),
        )
    } else if data_ready
        && feed_freshness.is_none_or(|freshness| freshness == AutomationFreshness::Fresh)
    {
        (
            LiveOpsGlyphDto::Ok,
            "시세 정상".to_owned(),
            "확정 봉 최신".to_owned(),
        )
    } else if feed_freshness.is_some_and(|freshness| {
        matches!(
            freshness,
            AutomationFreshness::Delayed | AutomationFreshness::Stale
        )
    }) || matches!(
        market_ws_state,
        Some(RealtimeConnectionState::Stale | RealtimeConnectionState::Recovering)
    ) {
        let headline = if market_ws_state == Some(RealtimeConnectionState::Recovering) {
            "시세 복구 중"
        } else {
            "시세 지연"
        };
        (
            LiveOpsGlyphDto::Warn,
            headline.to_owned(),
            label_of_freshness(feed_freshness).to_owned(),
        )
    } else {
        (
            LiveOpsGlyphDto::Unknown,
            "시세 확인 중".to_owned(),
            label_of_freshness(feed_freshness).to_owned(),
        )
    };

    GateCellDto {
        id: GateCellIdDto::RealtimeMarket,
        title: "실시간 시세".to_owned(),
        glyph: Some(glyph),
        headline,
        detail,
        masked_sensitive: false,
        raw_value_krw: None,
        raw_limit_krw: None,
        ratio_pct: None,
    }
}

fn build_order_cell(
    session: Option<&AutomationSessionView>,
    entry_readiness: Option<&crate::contracts::TradableReadinessBreakdown>,
    capabilities: Option<&crate::contracts::AutomationCapabilities>,
    raw_reasons: &[GateRawReasonDto],
) -> GateCellDto {
    let unresolved_count = session.map_or(0, |value| value.unresolved_order_count);
    let needs_recon = session
        .is_some_and(|value| value.state == AutomationSessionState::NeedsReconciliation)
        || unresolved_count > 0
        || raw_reasons.iter().any(is_error_reason);
    let can_submit = capabilities.is_some_and(|cap| cap.can_submit_orders);
    let order_capable = entry_readiness.is_some_and(|readiness| readiness.order_capable);

    let (glyph, headline, detail) = if needs_recon {
        let detail = if unresolved_count > 0 {
            format!("미확정 주문 {unresolved_count}건")
        } else {
            "세션 정산 대조 필요".to_owned()
        };
        (LiveOpsGlyphDto::Error, "대조 필요".to_owned(), detail)
    } else if order_capable && can_submit {
        (
            LiveOpsGlyphDto::Ok,
            "주문 가능".to_owned(),
            "미확정 주문 없음".to_owned(),
        )
    } else {
        let detail = if can_submit {
            "진입 게이트 대기"
        } else {
            "주문 제출 비활성"
        };
        (
            LiveOpsGlyphDto::Off,
            "주문 보류".to_owned(),
            detail.to_owned(),
        )
    };

    GateCellDto {
        id: GateCellIdDto::OrderReconciliation,
        title: "주문·대조".to_owned(),
        glyph: Some(glyph),
        headline,
        detail,
        masked_sensitive: false,
        raw_value_krw: None,
        raw_limit_krw: None,
        ratio_pct: None,
    }
}

fn build_loss_cell(
    session: Option<&AutomationSessionView>,
    effective_loss: Option<&crate::contracts::AutomationEffectiveLossProjection>,
) -> GateCellDto {
    let loss_used = effective_loss.and_then(|loss| loss.used_krw);
    let loss_limit = effective_loss
        .and_then(|loss| loss.limit_krw)
        .or_else(|| session.map(|value| value.risk.max_daily_loss_krw));
    let loss_pct = ratio_percent_quote(loss_used, loss_limit);
    let loss_basis_label = label_of_loss_basis(effective_loss.map(|loss| loss.basis));

    let (glyph, headline) = if effective_loss
        .is_none_or(|loss| loss.basis == AutomationLossReferenceBasis::Unavailable)
    {
        (LiveOpsGlyphDto::Unknown, "기준선 미확보".to_owned())
    } else {
        let blocked_or_exhausted = effective_loss.is_some_and(|loss| loss.admission_blocked)
            || loss_pct.is_some_and(|pct| pct >= 100.0);
        let glyph = if blocked_or_exhausted {
            LiveOpsGlyphDto::Warn
        } else {
            LiveOpsGlyphDto::Ok
        };
        (
            glyph,
            format!(
                "{} / {}",
                format_krw_opt(loss_used),
                format_krw_opt(loss_limit)
            ),
        )
    };

    GateCellDto {
        id: GateCellIdDto::DailyLoss,
        title: "일일 손실".to_owned(),
        glyph: Some(glyph),
        headline,
        detail: loss_basis_label.to_owned(),
        masked_sensitive: true,
        raw_value_krw: loss_used.map(|value| value.get().to_string()),
        raw_limit_krw: loss_limit.map(|value| value.get().to_string()),
        ratio_pct: loss_pct,
    }
}

fn build_notional_cell(
    session: Option<&AutomationSessionView>,
    risk: Option<&crate::contracts::AutomationRiskUsageProjection>,
) -> GateCellDto {
    let notional_used = risk.and_then(|item| item.daily_notional_used_krw);
    let notional_limit = risk
        .map(|item| item.daily_notional_limit_krw)
        .or_else(|| session.map(|value| value.risk.max_daily_notional_krw));
    let notional_pct = ratio_percent_quote(notional_used, notional_limit);
    let open_orders = risk.map_or(0, |item| item.open_order_count);
    let open_limit = risk
        .map(|item| item.open_order_limit)
        .or_else(|| session.map(|value| value.risk.max_open_orders))
        .unwrap_or(0);
    let exhausted = notional_pct.is_some_and(|pct| pct >= 100.0)
        || (open_limit > 0 && open_orders >= open_limit);

    let glyph = if risk.is_some() {
        if exhausted {
            LiveOpsGlyphDto::Warn
        } else {
            LiveOpsGlyphDto::Ok
        }
    } else {
        LiveOpsGlyphDto::Unknown
    };
    let detail = if open_limit > 0 {
        format!("미체결 {open_orders} / {open_limit}건")
    } else {
        "미체결 한도 미확인".to_owned()
    };

    GateCellDto {
        id: GateCellIdDto::DailyNotionalOpenOrders,
        title: "일일 주문·미체결".to_owned(),
        glyph: Some(glyph),
        headline: format!(
            "{} / {}",
            format_krw_opt(notional_used),
            format_krw_opt(notional_limit)
        ),
        detail,
        masked_sensitive: true,
        raw_value_krw: notional_used.map(|value| value.get().to_string()),
        raw_limit_krw: notional_limit.map(|value| value.get().to_string()),
        ratio_pct: notional_pct,
    }
}

fn build_quota_cell(
    entry_readiness: Option<&crate::contracts::TradableReadinessBreakdown>,
) -> GateCellDto {
    let quota_used = entry_readiness.and_then(|readiness| readiness.cumulative_entries_used);
    let quota_limit = entry_readiness.and_then(|readiness| readiness.cumulative_entry_limit);
    let quota_pct = ratio_percent_u32(quota_used, quota_limit);

    let (glyph, headline, detail) = if let (Some(used), Some(limit)) = (quota_used, quota_limit)
        && limit > 0
    {
        let exhausted = used >= limit;
        (
            if exhausted {
                LiveOpsGlyphDto::Warn
            } else {
                LiveOpsGlyphDto::Ok
            },
            format!("{used} / {limit}회"),
            if exhausted {
                "누적 진입 한도 소진"
            } else {
                "추가 진입 가능"
            }
            .to_owned(),
        )
    } else {
        (
            LiveOpsGlyphDto::Off,
            "한도 없음".to_owned(),
            "정책 진입 한도 미설정".to_owned(),
        )
    };

    GateCellDto {
        id: GateCellIdDto::EntryQuota,
        title: "진입 한도".to_owned(),
        glyph: Some(glyph),
        headline,
        detail,
        masked_sensitive: false,
        raw_value_krw: None,
        raw_limit_krw: None,
        ratio_pct: quota_pct,
    }
}

// ===========================================================================
// Policy AST Compiler & Builtin 12-Path Formula Synthesizer
// ===========================================================================

struct BuiltinConditionResolution {
    role: PolicyConditionRole,
    display_name: &'static str,
    expression: Option<String>,
    tier: u8,
}

const fn extract_state_params(spec: &StrategySpec) -> Option<&StateParameters> {
    match spec {
        StrategySpec::S1 { state }
        | StrategySpec::S4 { state, .. }
        | StrategySpec::S5 { state }
        | StrategySpec::S1CoverageControl { state } => Some(state),
        StrategySpec::S2 { .. } | StrategySpec::S3 { .. } | StrategySpec::BuyAndHold => None,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "exhaustive 12-path builtin strategy condition dictionary"
)]
fn resolve_builtin_condition(
    ast_path: &str,
    strategy: Option<&StrategySpec>,
) -> Option<BuiltinConditionResolution> {
    let trimmed = ast_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let key = trimmed.strip_prefix("builtin:").unwrap_or(trimmed);

    let (role, display_name, fallback_name, expr) = match key {
        "entry:close_gt_upper_band" => (
            PolicyConditionRole::Entry,
            "상단 변동성 밴드 돌파",
            "종가 > 상단 변동성 밴드",
            strategy.and_then(extract_state_params).map(|st| {
                format!(
                    "종가 > EMA({}) × (1 + {} × 변동성({}))",
                    st.ema_length,
                    fmt_expr_f64(st.k),
                    st.vol_length
                )
            }),
        ),
        "entry:close_gt_prior_entry_high" => (
            PolicyConditionRole::Entry,
            "직전 구간 최고가 돌파",
            "종가 > 직전 구간 최고가",
            strategy.and_then(|spec| match spec {
                StrategySpec::S2 { entry_length, .. } => {
                    Some(format!("종가 > 직전 {entry_length}봉 최고가"))
                }
                _ => None,
            }),
        ),
        "entry:close_gt_ema" => (
            PolicyConditionRole::Entry,
            "추세 기준선 상회",
            "종가 > 추세 EMA",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 { trend_length, .. } => {
                    Some(format!("종가 > EMA({trend_length})"))
                }
                _ => None,
            }),
        ),
        "entry:rsi_lt_entry_threshold" => (
            PolicyConditionRole::Entry,
            "RSI 눌림목 진입",
            "RSI < 진입 기준값",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 {
                    rsi_length,
                    entry_threshold,
                    ..
                } => Some(format!(
                    "RSI({rsi_length}) < {}",
                    fmt_expr_f64(*entry_threshold)
                )),
                _ => None,
            }),
        ),
        "entry:starts_from_cash" => (
            PolicyConditionRole::Entry,
            "현금 상태에서 최초 진입",
            "보유 상태 = 현금",
            strategy.map(|_| "보유 상태 = 현금".to_owned()),
        ),
        "exit:close_lt_lower_band" => (
            PolicyConditionRole::Exit,
            "하단 변동성 밴드 이탈",
            "종가 < 하단 변동성 밴드",
            strategy.and_then(extract_state_params).map(|st| {
                format!(
                    "종가 < EMA({}) × (1 − {} × 변동성({}))",
                    st.ema_length,
                    fmt_expr_f64(st.k),
                    st.vol_length
                )
            }),
        ),
        "exit:close_lt_prior_exit_low" => (
            PolicyConditionRole::Exit,
            "직전 구간 최저가 이탈",
            "종가 < 직전 구간 최저가",
            strategy.and_then(|spec| match spec {
                StrategySpec::S2 { exit_length, .. } => {
                    Some(format!("종가 < 직전 {exit_length}봉 최저가"))
                }
                _ => None,
            }),
        ),
        "exit:close_lt_ema" => (
            PolicyConditionRole::Exit,
            "추세 기준선 하회",
            "종가 < 추세 EMA",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 { trend_length, .. } => {
                    Some(format!("종가 < EMA({trend_length})"))
                }
                _ => None,
            }),
        ),
        "exit:rsi_gt_exit_threshold" => (
            PolicyConditionRole::Exit,
            "RSI 회복 청산",
            "RSI > 청산 기준값",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 {
                    rsi_length,
                    exit_threshold,
                    ..
                } => Some(format!(
                    "RSI({rsi_length}) > {}",
                    fmt_expr_f64(*exit_threshold)
                )),
                _ => None,
            }),
        ),
        "exit:held_bars_gte_maximum" => (
            PolicyConditionRole::Exit,
            "최대 보유 봉 수 도달",
            "보유 봉 수 ≥ 최대 보유 한도",
            strategy.and_then(|spec| match spec {
                StrategySpec::S3 {
                    max_holding_bars, ..
                } => Some(format!("보유 봉 수 ≥ {max_holding_bars}")),
                _ => None,
            }),
        ),
        "rebalance:target_distance_within_band" => (
            PolicyConditionRole::Filter,
            "비중 재조정 허용 범위 이내",
            "|목표 비중 − 현재 비중| ≤ 재조정 허용 폭",
            strategy.and_then(|spec| match spec {
                StrategySpec::S4 { rebalance_band, .. } => Some(format!(
                    "|목표 비중 − 현재 비중| ≤ {}",
                    rebalance_band.get()
                )),
                _ => None,
            }),
        ),
        "action:target_equals_actual_weight" => (
            PolicyConditionRole::Filter,
            "목표 비중과 현재 비중 일치",
            "목표 비중 = 현재 비중",
            strategy.map(|_| "목표 비중 = 현재 비중".to_owned()),
        ),
        _ => return None,
    };

    if expr.is_some() {
        Some(BuiltinConditionResolution {
            role,
            display_name,
            expression: expr,
            tier: 1,
        })
    } else {
        Some(BuiltinConditionResolution {
            role,
            display_name: fallback_name,
            expression: None,
            tier: 2,
        })
    }
}

struct RulesAstMap {
    expressions: HashMap<String, String>,
    declared_roles: HashMap<String, PolicyConditionRole>,
}

const fn interval_code(interval: CandleInterval) -> &'static str {
    match interval {
        CandleInterval::M1 => "m1",
        CandleInterval::M5 => "m5",
        CandleInterval::M15 => "m15",
        CandleInterval::H1 => "h1",
        CandleInterval::H4 => "h4",
        CandleInterval::D1 => "d1",
    }
}

const fn compare_op_symbol(op: CompareOp) -> &'static str {
    match op {
        CompareOp::Gt => ">",
        CompareOp::Gte => "≥",
        CompareOp::Lt => "<",
        CompareOp::Lte => "≤",
        CompareOp::Eq => "=",
    }
}

fn format_indicator_label(ind: &PolicyIndicator) -> String {
    let suffix = ind.source_interval.map_or_else(String::new, |interval| {
        format!("[{}]", interval_code(interval))
    });
    match &ind.indicator {
        PolicyIndicatorKind::Open => format!("시가{suffix}"),
        PolicyIndicatorKind::High => format!("고가{suffix}"),
        PolicyIndicatorKind::Low => format!("저가{suffix}"),
        PolicyIndicatorKind::Close => format!("종가{suffix}"),
        PolicyIndicatorKind::Volume => format!("거래량{suffix}"),
        PolicyIndicatorKind::QuoteTurnover => format!("거래대금{suffix}"),
        PolicyIndicatorKind::Sma { window } => format!("SMA({window}){suffix}"),
        PolicyIndicatorKind::Ema { window } => format!("EMA({window}){suffix}"),
        PolicyIndicatorKind::Rsi { window } => format!("RSI({window}){suffix}"),
        PolicyIndicatorKind::SampleVol { window } => format!("표본변동성({window}){suffix}"),
        PolicyIndicatorKind::AnnualVol { window } => format!("연율변동성({window}){suffix}"),
        PolicyIndicatorKind::PriorHigh { window } => format!("직전최고가({window}){suffix}"),
        PolicyIndicatorKind::PriorLow { window } => format!("직전최저가({window}){suffix}"),
        PolicyIndicatorKind::Atr { window } => format!("ATR({window}){suffix}"),
        PolicyIndicatorKind::BollingerUpper { window, multiplier } => {
            format!(
                "볼린저상단({window}, {}){suffix}",
                fmt_expr_f64(*multiplier)
            )
        }
        PolicyIndicatorKind::BollingerLower { window, multiplier } => {
            format!(
                "볼린저하단({window}, {}){suffix}",
                fmt_expr_f64(*multiplier)
            )
        }
        PolicyIndicatorKind::BollingerBandwidth { window, multiplier } => {
            format!("볼린저폭({window}, {}){suffix}", fmt_expr_f64(*multiplier))
        }
        PolicyIndicatorKind::BollingerPercentB { window, multiplier } => {
            format!("볼린저%B({window}, {}){suffix}", fmt_expr_f64(*multiplier))
        }
        PolicyIndicatorKind::MacdLine {
            fast_window,
            slow_window,
        } => format!("MACD({fast_window}, {slow_window}){suffix}"),
        PolicyIndicatorKind::MacdSignal {
            fast_window,
            slow_window,
            signal_window,
        } => format!("MACD시그널({fast_window}, {slow_window}, {signal_window}){suffix}"),
        PolicyIndicatorKind::MacdHistogram {
            fast_window,
            slow_window,
            signal_window,
        } => format!("MACD히스토그램({fast_window}, {slow_window}, {signal_window}){suffix}"),
        PolicyIndicatorKind::ZScore { window } => format!("Z점수({window}){suffix}"),
        PolicyIndicatorKind::Roc { window } => format!("변화율({window}){suffix}"),
        PolicyIndicatorKind::DrawdownFromHigh { window } => {
            format!("고점대비낙폭({window}){suffix}")
        }
    }
}

fn format_numeric_expr(
    expr: &NumericExpr,
    indicators: &HashMap<&str, &PolicyIndicator>,
    state_ids: &HashSet<&str>,
    depth: usize,
) -> Option<String> {
    if depth > MAX_AST_FORMAT_DEPTH {
        return None;
    }
    match expr {
        NumericExpr::Constant { value } => value.is_finite().then(|| fmt_expr_f64(*value)),
        NumericExpr::Indicator { id } => indicators
            .get(id.as_str())
            .map(|indicator| format_indicator_label(indicator)),
        NumericExpr::State { id } => state_ids
            .contains(id.as_str())
            .then(|| "누적 상태값".to_owned()),
        NumericExpr::Add { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("({lhs} + {rhs})"))
        }
        NumericExpr::Sub { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("({lhs} − {rhs})"))
        }
        NumericExpr::Mul { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("({lhs} × {rhs})"))
        }
        NumericExpr::Div { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("({lhs} ÷ {rhs})"))
        }
        NumericExpr::Min { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("최솟값({lhs}, {rhs})"))
        }
        NumericExpr::Max { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("최댓값({lhs}, {rhs})"))
        }
        NumericExpr::Abs { value } => {
            let inner = format_numeric_expr(value, indicators, state_ids, depth + 1)?;
            Some(format!("|{inner}|"))
        }
        NumericExpr::Clamp { value, min, max } => {
            let val = format_numeric_expr(value, indicators, state_ids, depth + 1)?;
            let lo = format_numeric_expr(min, indicators, state_ids, depth + 1)?;
            let hi = format_numeric_expr(max, indicators, state_ids, depth + 1)?;
            Some(format!("범위제한({val}, {lo}..{hi})"))
        }
        NumericExpr::If {
            condition,
            then_value,
            else_value,
        } => {
            let cond = format_bool_expr(condition, indicators, state_ids, depth + 1)?;
            let then_str = format_numeric_expr(then_value, indicators, state_ids, depth + 1)?;
            let else_str = format_numeric_expr(else_value, indicators, state_ids, depth + 1)?;
            Some(format!("(조건 {cond} ? {then_str} : {else_str})"))
        }
        other => numeric_operand_ko(other).map(str::to_owned),
    }
}

const fn numeric_operand_ko(expr: &NumericExpr) -> Option<&'static str> {
    match expr {
        NumericExpr::ActualWeight => Some("현재 비중"),
        NumericExpr::ActualQty => Some("보유 수량"),
        NumericExpr::HeldBars => Some("보유 봉 수"),
        NumericExpr::HeldSeconds => Some("보유 시간(초)"),
        NumericExpr::EntryPrice => Some("진입가"),
        NumericExpr::UnrealizedReturnBps => Some("미실현 수익률(bps)"),
        NumericExpr::TrailingDrawdownBps => Some("추적 낙폭(bps)"),
        NumericExpr::AvgEntryPrice => Some("평균 진입가"),
        NumericExpr::AvgCostPrice => Some("평균 단가"),
        NumericExpr::CostBasisKrw => Some("매수 원금"),
        NumericExpr::AllocatedEntryFeeKrw => Some("진입 수수료"),
        NumericExpr::TotalCostBasisKrw => Some("총 매수 원가"),
        NumericExpr::CostReturnBps => Some("원가 수익률(bps)"),
        NumericExpr::GrossUnrealizedPnlKrw => Some("총 미실현 손익"),
        NumericExpr::NetUnrealizedPnlKrw => Some("순 미실현 손익"),
        NumericExpr::NetUnrealizedReturnBps => Some("순 미실현 수익률(bps)"),
        NumericExpr::LiquidationNetPnlKrw => Some("청산 추정 순손익"),
        NumericExpr::LiquidationNetReturnBps => Some("청산 추정 수익률(bps)"),
        NumericExpr::RoundTripCostKrw => Some("왕복 비용"),
        NumericExpr::RoundTripCostBps => Some("왕복 비용(bps)"),
        NumericExpr::EpisodePeakClose => Some("보유 중 최고 종가"),
        NumericExpr::EpisodeTroughClose => Some("보유 중 최저 종가"),
        NumericExpr::PeakCostReturnBps => Some("최고 원가 수익률(bps)"),
        NumericExpr::CostTrailingDrawdownBps => Some("원가 추적 낙폭(bps)"),
        NumericExpr::PeakLiquidationNetPnlKrw => Some("최고 청산 순손익"),
        NumericExpr::PeakLiquidationReturnBps => Some("최고 청산 수익률(bps)"),
        NumericExpr::BarRangeBps => Some("봉 고저폭(bps)"),
        NumericExpr::BarBodyBps => Some("봉 몸통폭(bps)"),
        NumericExpr::CloseLocation => Some("종가 위치"),
        NumericExpr::EpisodeFillCount => Some("보유 중 체결 횟수"),
        NumericExpr::LastFillPrice => Some("최근 체결가"),
        NumericExpr::SecondsSinceLastFill => Some("최근 체결 후 경과(초)"),
        NumericExpr::MoveSinceLastFillBps => Some("최근 체결 후 변동(bps)"),
        NumericExpr::UtcHour => Some("시각(시)"),
        NumericExpr::UtcMinute => Some("시각(분)"),
        NumericExpr::EvidenceMultiplier => Some("근거 배수"),
        NumericExpr::EvidenceCoverage => Some("근거 충족률"),
        _ => None,
    }
}

fn format_bool_expr(
    expr: &BoolExpr,
    indicators: &HashMap<&str, &PolicyIndicator>,
    state_ids: &HashSet<&str>,
    depth: usize,
) -> Option<String> {
    if depth > MAX_AST_FORMAT_DEPTH {
        return None;
    }
    match expr {
        BoolExpr::Compare {
            comparison,
            left,
            right,
        } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("{lhs} {} {rhs}", compare_op_symbol(*comparison)))
        }
        BoolExpr::CrossesAbove { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("{lhs} 상향 돌파 {rhs}"))
        }
        BoolExpr::CrossesBelow { left, right } => {
            let lhs = format_numeric_expr(left, indicators, state_ids, depth + 1)?;
            let rhs = format_numeric_expr(right, indicators, state_ids, depth + 1)?;
            Some(format!("{lhs} 하향 이탈 {rhs}"))
        }
        BoolExpr::PositionIs { state } => {
            Some(format!("보유 상태 = {}", label_of_position_state(*state)))
        }
        BoolExpr::Not { condition } => {
            let inner = format_bool_expr(condition, indicators, state_ids, depth + 1)?;
            Some(format!("아님({inner})"))
        }
        BoolExpr::And { conditions } => {
            if conditions.is_empty() {
                return None;
            }
            let mut parts = Vec::with_capacity(conditions.len());
            for child in conditions {
                parts.push(format_bool_expr(child, indicators, state_ids, depth + 1)?);
            }
            Some(parts.join(" 그리고 "))
        }
        BoolExpr::Or { conditions } => {
            if conditions.is_empty() {
                return None;
            }
            let mut parts = Vec::with_capacity(conditions.len());
            for child in conditions {
                parts.push(format_bool_expr(child, indicators, state_ids, depth + 1)?);
            }
            Some(parts.join(" 또는 "))
        }
    }
}

struct RulesAstVisitor<'a> {
    indicators: HashMap<&'a str, &'a PolicyIndicator>,
    state_ids: HashSet<&'a str>,
    expressions: HashMap<String, String>,
}

impl RulesAstVisitor<'_> {
    fn visit_numeric(&mut self, expr: &NumericExpr, path: &str, depth: usize) {
        if depth > MAX_AST_FORMAT_DEPTH {
            return;
        }
        match expr {
            NumericExpr::Add { left, right }
            | NumericExpr::Sub { left, right }
            | NumericExpr::Mul { left, right }
            | NumericExpr::Div { left, right }
            | NumericExpr::Min { left, right }
            | NumericExpr::Max { left, right } => {
                self.visit_numeric(left, &format!("{path}:left"), depth + 1);
                self.visit_numeric(right, &format!("{path}:right"), depth + 1);
            }
            NumericExpr::Abs { value } => {
                self.visit_numeric(value, &format!("{path}:value"), depth + 1);
            }
            NumericExpr::Clamp { value, min, max } => {
                self.visit_numeric(value, &format!("{path}:value"), depth + 1);
                self.visit_numeric(min, &format!("{path}:min"), depth + 1);
                self.visit_numeric(max, &format!("{path}:max"), depth + 1);
            }
            NumericExpr::If {
                condition,
                then_value,
                else_value,
            } => {
                self.visit_bool(condition, &format!("{path}:if"), depth + 1);
                self.visit_numeric(then_value, &format!("{path}:then"), depth + 1);
                self.visit_numeric(else_value, &format!("{path}:else"), depth + 1);
            }
            _ => {}
        }
    }

    fn visit_bool(&mut self, expr: &BoolExpr, path: &str, depth: usize) {
        if depth > MAX_AST_FORMAT_DEPTH {
            return;
        }
        if let Some(formatted) = format_bool_expr(expr, &self.indicators, &self.state_ids, 0) {
            self.expressions.insert(path.to_owned(), formatted);
        }
        match expr {
            BoolExpr::Compare { left, right, .. }
            | BoolExpr::CrossesAbove { left, right }
            | BoolExpr::CrossesBelow { left, right } => {
                self.visit_numeric(left, &format!("{path}:left"), depth + 1);
                self.visit_numeric(right, &format!("{path}:right"), depth + 1);
            }
            BoolExpr::And { conditions } => {
                for (idx, child) in conditions.iter().enumerate() {
                    self.visit_bool(child, &format!("{path}:and:{idx}"), depth + 1);
                }
            }
            BoolExpr::Or { conditions } => {
                for (idx, child) in conditions.iter().enumerate() {
                    self.visit_bool(child, &format!("{path}:or:{idx}"), depth + 1);
                }
            }
            BoolExpr::Not { condition } => {
                self.visit_bool(condition, &format!("{path}:not"), depth + 1);
            }
            BoolExpr::PositionIs { .. } => {}
        }
    }

    fn visit_target(&mut self, target: &PolicyTarget, path: &str) {
        if let PolicyTarget::Weight { value } = target {
            self.visit_numeric(value, path, 0);
        }
    }
}

fn build_rules_ast_map(program: &RulesProgram) -> RulesAstMap {
    let mut visitor = RulesAstVisitor {
        indicators: program
            .indicators
            .iter()
            .map(|ind| (ind.id.as_str(), ind))
            .collect(),
        state_ids: program.states.iter().map(|st| st.id.as_str()).collect(),
        expressions: HashMap::new(),
    };
    let declared_roles = program
        .condition_roles
        .iter()
        .map(|decl| (decl.ast_path.clone(), decl.role))
        .collect::<HashMap<_, _>>();

    for st in &program.states {
        visitor.visit_numeric(&st.next, &format!("state:{}:next", st.id), 0);
    }
    for rule in &program.rules {
        visitor.visit_bool(&rule.condition, &format!("rule:{}:when", rule.id), 0);
        visitor.visit_target(&rule.target, &format!("rule:{}:target", rule.id));
    }
    visitor.visit_target(&program.fallback, "fallback");

    RulesAstMap {
        expressions: visitor.expressions,
        declared_roles,
    }
}

fn strip_numeric_subpath(ast_path: &str) -> (&str, bool) {
    const SUFFIXES: [&str; 7] = [
        ":left", ":right", ":value", ":min", ":max", ":then", ":else",
    ];
    let mut current = ast_path;
    let mut stripped = false;
    loop {
        let mut matched = false;
        for suffix in SUFFIXES {
            if let Some(prefix) = current.strip_suffix(suffix) {
                current = prefix;
                stripped = true;
                matched = true;
                break;
            }
        }
        if !matched {
            return (current, stripped);
        }
    }
}

const fn role_counter_index(role: PolicyConditionRole) -> usize {
    match role {
        PolicyConditionRole::Unspecified => 0,
        PolicyConditionRole::Entry => 1,
        PolicyConditionRole::EntryQuota => 2,
        PolicyConditionRole::Filter => 3,
        PolicyConditionRole::Exit => 4,
        PolicyConditionRole::Classification => 5,
    }
}

fn resolve_condition_rows(
    traces: &[PolicyConditionTrace],
    policy_revision: Option<&PolicyRevision>,
    mode: InequalityNotationMode,
) -> Vec<ResolvedConditionRowDto> {
    if traces.is_empty() {
        return Vec::new();
    }

    let program = policy_revision.map(|rev| &rev.snapshot.definition.program);
    let rules_map = match program {
        Some(PolicyProgram::Rules { program }) => Some(build_rules_ast_map(program)),
        _ => None,
    };
    let builtin_strategy = match program {
        Some(PolicyProgram::Builtin { strategy }) => Some(strategy),
        _ => None,
    };

    let explicit_paths = traces
        .iter()
        .filter(|row| !strip_numeric_subpath(&row.ast_path).1)
        .map(|row| row.ast_path.as_str())
        .collect::<HashSet<_>>();

    let mut seen_attributed_parents = HashSet::new();
    let mut role_counters = [0_usize; 6];
    let mut rows = Vec::with_capacity(traces.len());

    for trace in traces {
        let (base_path, is_subpath) = strip_numeric_subpath(&trace.ast_path);
        if is_subpath
            && (explicit_paths.contains(base_path) || !seen_attributed_parents.insert(base_path))
        {
            continue;
        }
        rows.push(resolve_single_condition_row(
            trace,
            base_path,
            rules_map.as_ref(),
            builtin_strategy,
            &mut role_counters,
            mode,
        ));
    }

    rows
}

fn resolve_single_condition_row(
    trace: &PolicyConditionTrace,
    base_path: &str,
    rules_map: Option<&RulesAstMap>,
    builtin_strategy: Option<&StrategySpec>,
    role_counters: &mut [usize; 6],
    mode: InequalityNotationMode,
) -> ResolvedConditionRowDto {
    let outcome = normalize_outcome(&trace.outcome);
    let evidence = format_evidence(trace.evidence.as_ref(), &outcome, mode);
    let builtin_candidate = resolve_builtin_condition(base_path, builtin_strategy);

    let effective_role = if trace.role != PolicyConditionRole::Unspecified {
        trace.role
    } else if let Some(role) = rules_map.and_then(|map| map.declared_roles.get(base_path)) {
        *role
    } else if let Some(candidate) = &builtin_candidate {
        candidate.role
    } else {
        PolicyConditionRole::Unspecified
    };

    let counter_slot = &mut role_counters[role_counter_index(effective_role)];
    *counter_slot += 1;
    let next_ordinal = *counter_slot;
    let role_label = label_of_role(effective_role);

    let tier1 = if let Some(map) = rules_map {
        map.expressions.get(base_path).map(|expr| {
            let display_name = if effective_role == PolicyConditionRole::EntryQuota {
                format!("진입 한도 ({expr})")
            } else {
                expr.clone()
            };
            (expr.clone(), display_name)
        })
    } else if let Some(candidate) = &builtin_candidate
        && candidate.tier == 1
        && let Some(expr) = &candidate.expression
    {
        let display_name = if candidate.display_name == expr.as_str() {
            expr.clone()
        } else {
            format!("{} ({expr})", candidate.display_name)
        };
        Some((expr.clone(), display_name))
    } else {
        None
    };

    if let Some((expression, display_name)) = tier1 {
        return ResolvedConditionRowDto {
            ast_path: base_path.to_owned(),
            tier: 1,
            role: effective_role,
            role_label: role_label.to_owned(),
            display_name,
            expression: Some(expression),
            outcome,
            evidence,
            raw_trace: trace.clone(),
        };
    }

    let ordinal_name = format!("{role_label} {next_ordinal}");
    let display_name = trace.evidence.as_ref().map_or_else(
        || ordinal_name.clone(),
        |ev| format!("{ordinal_name} · {}", label_of_evidence_kind(ev)),
    );

    ResolvedConditionRowDto {
        ast_path: base_path.to_owned(),
        tier: 2,
        role: effective_role,
        role_label: role_label.to_owned(),
        display_name,
        expression: None,
        outcome,
        evidence,
        raw_trace: trace.clone(),
    }
}

// ===========================================================================
// Condition Outcome & Korean Evidence Formatter (`trace.ts`)
// ===========================================================================

fn normalize_outcome(outcome: &PolicyConditionOutcome) -> ResolvedConditionOutcomeDto {
    match outcome {
        PolicyConditionOutcome::True => ResolvedConditionOutcomeDto {
            status: ConditionOutcomeStatusDto::True,
            reason: None,
            label: "충족".to_owned(),
            detail_label: "충족".to_owned(),
            tone: ConditionOutcomeToneDto::Ok,
            is_short_circuited: false,
        },
        PolicyConditionOutcome::False => ResolvedConditionOutcomeDto {
            status: ConditionOutcomeStatusDto::False,
            reason: None,
            label: "미충족".to_owned(),
            detail_label: "미충족".to_owned(),
            tone: ConditionOutcomeToneDto::Err,
            is_short_circuited: false,
        },
        PolicyConditionOutcome::NotEvaluated(reason) => {
            let is_short_circuited = matches!(
                reason,
                PolicyConditionReason::AndShortCircuit | PolicyConditionReason::OrShortCircuit
            );
            let detail_label = if is_short_circuited {
                "평가 안 함 (앞 조건에서 결정)".to_owned()
            } else {
                format!("평가 안 함 ({})", label_of_condition_reason(*reason))
            };
            ResolvedConditionOutcomeDto {
                status: ConditionOutcomeStatusDto::NotEvaluated,
                reason: Some(*reason),
                label: "평가 안 함".to_owned(),
                detail_label,
                tone: ConditionOutcomeToneDto::Muted,
                is_short_circuited,
            }
        }
        PolicyConditionOutcome::NotCaptured(reason) => ResolvedConditionOutcomeDto {
            status: ConditionOutcomeStatusDto::NotCaptured,
            reason: Some(*reason),
            label: "기록 없음".to_owned(),
            detail_label: format!("기록 없음 ({})", label_of_condition_reason(*reason)),
            tone: ConditionOutcomeToneDto::Warn,
            is_short_circuited: false,
        },
        PolicyConditionOutcome::Unknown(reason) => ResolvedConditionOutcomeDto {
            status: ConditionOutcomeStatusDto::Unknown,
            reason: Some(*reason),
            label: "확인 불가".to_owned(),
            detail_label: format!("확인 불가 ({})", label_of_condition_reason(*reason)),
            tone: ConditionOutcomeToneDto::Warn,
            is_short_circuited: false,
        },
    }
}

struct CompareMeta {
    met: &'static str,
    unmet: &'static str,
    met_sr: &'static str,
    unmet_sr: &'static str,
}

const fn compare_meta(op: CompareOp) -> CompareMeta {
    match op {
        CompareOp::Gt => CompareMeta {
            met: ">",
            unmet: "≯",
            met_sr: "초과",
            unmet_sr: "초과 아님",
        },
        CompareOp::Gte => CompareMeta {
            met: "≥",
            unmet: "≱",
            met_sr: "이상",
            unmet_sr: "이상 아님",
        },
        CompareOp::Lt => CompareMeta {
            met: "<",
            unmet: "≮",
            met_sr: "미만",
            unmet_sr: "미만 아님",
        },
        CompareOp::Lte => CompareMeta {
            met: "≤",
            unmet: "≰",
            met_sr: "이하",
            unmet_sr: "이하 아님",
        },
        CompareOp::Eq => CompareMeta {
            met: "=",
            unmet: "≠",
            met_sr: "같음",
            unmet_sr: "같지 않음",
        },
    }
}

fn format_comparison_strings(
    left: &str,
    op: CompareOp,
    right: &str,
    satisfied: Option<bool>,
    mode: InequalityNotationMode,
) -> (String, String) {
    let meta = compare_meta(op);
    match satisfied {
        Some(true) => (
            format!("{left} {} {right}", meta.met),
            format!("{left}, {right} {}", meta.met_sr),
        ),
        Some(false) => match mode {
            InequalityNotationMode::ObservedClause => (
                format!("관측 {left} · 조건 {} {right}", meta.met),
                format!("{left}, {right} {}", meta.unmet_sr),
            ),
            InequalityNotationMode::NegatedSymbol => (
                format!("{left} {} {right}", meta.unmet),
                format!("{left}, {right} {}", meta.unmet_sr),
            ),
        },
        None => (
            format!("관측 {left} · 기준 {} {right}", meta.met),
            format!("관측 {left}, 기준 {right} {} 확인 불가", meta.met_sr),
        ),
    }
}

fn format_evidence(
    evidence: Option<&PolicyConditionEvidence>,
    outcome: &ResolvedConditionOutcomeDto,
    mode: InequalityNotationMode,
) -> ResolvedConditionEvidenceDto {
    let missing_sr = if outcome.is_short_circuited {
        "평가 안 함, 앞 조건에서 결정"
    } else {
        "근거 값 없음"
    };
    let Some(ev) = evidence else {
        return ResolvedConditionEvidenceDto {
            text: "—".to_owned(),
            sr_text: missing_sr.to_owned(),
            kind_label: "근거 없음".to_owned(),
        };
    };
    let kind_label = label_of_evidence_kind(ev).to_owned();
    if outcome.status == ConditionOutcomeStatusDto::NotEvaluated {
        return ResolvedConditionEvidenceDto {
            text: "—".to_owned(),
            sr_text: missing_sr.to_owned(),
            kind_label,
        };
    }

    let satisfied = match outcome.status {
        ConditionOutcomeStatusDto::True => Some(true),
        ConditionOutcomeStatusDto::False => Some(false),
        ConditionOutcomeStatusDto::Unknown
        | ConditionOutcomeStatusDto::NotEvaluated
        | ConditionOutcomeStatusDto::NotCaptured => None,
    };

    let (text, sr_text) = format_evidence_pair(ev, satisfied, mode);
    ResolvedConditionEvidenceDto {
        text,
        sr_text,
        kind_label,
    }
}

fn format_evidence_pair(
    ev: &PolicyConditionEvidence,
    satisfied: Option<bool>,
    mode: InequalityNotationMode,
) -> (String, String) {
    match ev {
        PolicyConditionEvidence::Comparison {
            left,
            comparison,
            right,
        } => {
            let lhs_val = left.get();
            let rhs_val = right.get();
            let has_fractional = !is_integer_f64(lhs_val) || !is_integer_f64(rhs_val);
            let lhs = format_operand_f64(lhs_val, has_fractional);
            let rhs = format_operand_f64(rhs_val, has_fractional);
            format_comparison_strings(&lhs, *comparison, &rhs, satisfied, mode)
        }
        PolicyConditionEvidence::CountComparison {
            left,
            comparison,
            right,
        } => {
            let lhs = group_numeric_text(&left.to_string());
            let rhs = group_numeric_text(&right.to_string());
            format_comparison_strings(&lhs, *comparison, &rhs, satisfied, mode)
        }
        PolicyConditionEvidence::WeightComparison {
            left,
            comparison,
            right,
        } => {
            let lhs = group_numeric_text(&left.get().to_string());
            let rhs = group_numeric_text(&right.get().to_string());
            format_comparison_strings(&lhs, *comparison, &rhs, satisfied, mode)
        }
        PolicyConditionEvidence::Position { expected, actual } => {
            let exp = label_of_position_state(*expected);
            let act = label_of_position_state(*actual);
            (
                format!("기대 {exp} · 실제 {act}"),
                format!("기대 상태 {exp}, 실제 상태 {act}"),
            )
        }
        PolicyConditionEvidence::WeightBand {
            target,
            actual,
            difference,
            band,
        } => {
            let target_s = group_numeric_text(&target.get().to_string());
            let actual_s = group_numeric_text(&actual.get().to_string());
            let diff_s = group_numeric_text(&difference.get().to_string());
            let band_s = group_numeric_text(&band.get().to_string());
            (
                format!("목표 {target_s} · 실제 {actual_s} (차이 {diff_s} / 허용 {band_s})"),
                format!(
                    "목표 비중 {target_s}, 실제 비중 {actual_s}, 차이 {diff_s}, 허용 범위 {band_s}"
                ),
            )
        }
        PolicyConditionEvidence::Crossing { previous, current } => {
            let cur_l = format_bare_f64(current.left.get());
            let cur_r = format_bare_f64(current.right.get());
            if let Some(prev) = previous {
                let prev_l = format_bare_f64(prev.left.get());
                let prev_r = format_bare_f64(prev.right.get());
                (
                    format!("직전 {prev_l}/{prev_r} · 현재 {cur_l}/{cur_r}"),
                    format!("직전 좌우 값 {prev_l} 대 {prev_r}, 현재 좌우 값 {cur_l} 대 {cur_r}"),
                )
            } else {
                (
                    format!("직전 이력 없음 · 현재 {cur_l}/{cur_r}"),
                    format!("직전 교차 이력 없음, 현재 좌우 값 {cur_l} 대 {cur_r}"),
                )
            }
        }
    }
}

// ===========================================================================
// Korean Vocabulary & Exact Numeric Formatting (`labels.ts`, `decimal.ts`)
// ===========================================================================

const fn label_of_session_state(state: AutomationSessionState) -> &'static str {
    match state {
        AutomationSessionState::Running => "실행 중",
        AutomationSessionState::Paused => "일시정지",
        AutomationSessionState::Stopped => "종료됨",
        AutomationSessionState::NeedsReconciliation => "대조 필요",
        AutomationSessionState::BlockedApproval => "승인 대기",
        AutomationSessionState::Faulted => "장애",
    }
}

const fn label_of_session_mode(
    mode: AutomationSessionMode,
    live_send: LiveSendStateDto,
) -> &'static str {
    match (mode, live_send) {
        (AutomationSessionMode::Mock, _) => "MOCK",
        (AutomationSessionMode::Live, LiveSendStateDto::On) => "LIVE · 전송 ON",
        (AutomationSessionMode::Live, LiveSendStateDto::Off) => "LIVE · 전송 OFF",
        (AutomationSessionMode::Live, LiveSendStateDto::Unknown) => "LIVE · 전송 미확인",
    }
}

const fn label_of_position_state(state: PositionState) -> &'static str {
    match state {
        PositionState::Cash => "현금",
        PositionState::Long => "보유",
    }
}

const fn label_of_condition_reason(reason: PolicyConditionReason) -> &'static str {
    match reason {
        PolicyConditionReason::AndShortCircuit | PolicyConditionReason::OrShortCircuit => {
            "앞 조건에서 결정"
        }
        PolicyConditionReason::IfBranchNotSelected => "선택되지 않은 분기",
        PolicyConditionReason::PriorRuleMatched => "선행 규칙 충족",
        PolicyConditionReason::RuleNotMatched => "규칙 미일치",
        PolicyConditionReason::CrossHistoryUnavailable => "이전 교차 이력 부족",
        PolicyConditionReason::TraceNotCaptured => "조건 기록 미수집",
        PolicyConditionReason::RiskLimitBlocked => "위험 한도 차단",
    }
}

const fn label_of_evidence_kind(evidence: &PolicyConditionEvidence) -> &'static str {
    match evidence {
        PolicyConditionEvidence::Comparison { .. } => "값 비교",
        PolicyConditionEvidence::Crossing { .. } => "교차 비교",
        PolicyConditionEvidence::Position { .. } => "보유 상태 비교",
        PolicyConditionEvidence::CountComparison { .. } => "횟수 비교",
        PolicyConditionEvidence::WeightBand { .. } => "비중 편차 비교",
        PolicyConditionEvidence::WeightComparison { .. } => "비중 비교",
    }
}

const fn label_of_role(role: PolicyConditionRole) -> &'static str {
    match role {
        PolicyConditionRole::Entry => "진입",
        PolicyConditionRole::EntryQuota => "진입 한도",
        PolicyConditionRole::Filter => "필터",
        PolicyConditionRole::Exit => "청산",
        PolicyConditionRole::Classification => "분류",
        PolicyConditionRole::Unspecified => "조건",
    }
}

fn label_of_raw_block_code(code: &str) -> &'static str {
    if code.starts_with("FINALIZED_FEED_NOT_FRESH") {
        return "확정 시세 지연";
    }
    if code.starts_with("BALANCE_SNAPSHOT_NOT_FRESH") {
        return "잔고 스냅샷 지연";
    }
    if code.starts_with("RECOVERY:") {
        return "세션 복구 필요";
    }
    match code {
        "EXECUTION_NOT_RUNNING" | "SESSION_NOT_RUNNING" => "세션 미실행",
        "TRADING_CONTROL_PAUSED" | "ORDER_ADMISSION_BLOCKED" => "거래 제어 일시정지",
        "EMERGENCY_STOP_LATCHED" => "긴급 정지 걸림",
        "TRANSMISSION_BLOCKED" | "LIVE_TRADING_DISABLED" => "실주문 전송 꺼짐",
        "LIVE_GRANT_INACTIVE" => "실주문 권한 비활성",
        "MARKET_CONDITION_UNMET" => "시장 진입 조건 미충족",
        "ENTRY_EVIDENCE_UNAVAILABLE" => "진입 판단 근거 미확보",
        "NO_RECORDED_ENTRY_REQUEST" => "최근 매수 요청 없음",
        "RECONCILIATION_REQUIRED" | "UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED" => {
            "미확정 주문 대조 필요"
        }
        "DAILY_NOTIONAL_LIMIT_REACHED" => "일일 주문 한도 도달",
        "ASSET_EXPOSURE_LIMIT_REACHED" => "자산 노출 한도 도달",
        "LOSS_LIMIT_REACHED" => "일일 손실 한도 도달",
        "LOSS_REFERENCE_UNAVAILABLE" => "손실 기준선 미확보",
        "OPEN_ORDER_LIMIT_REACHED" => "미체결 건수 한도 도달",
        "INTERVAL_ORDER_LIMIT_REACHED" => "봉당 주문 횟수 한도 도달",
        "ASSET_EXPOSURE_UNKNOWN" => "자산 노출 산출 불가",
        "DATA_NOT_READY" => "시세 미준비",
        "PRIVATE_ACCOUNT_RECOVERY_REQUIRED" => "계좌 상태 복구 필요",
        "EFFECT_AUTHORIZATION_BLOCKED" => "실행 권한 차단",
        _ => "기타 사유",
    }
}

fn label_of_block_reason(reason: &GateRawReasonDto) -> String {
    match reason {
        GateRawReasonDto::Code(code) => label_of_raw_block_code(code).to_owned(),
        GateRawReasonDto::Category(category) => match category {
            EntryBlockCategory::ExecutionNotRunning => "세션 미실행".to_owned(),
            EntryBlockCategory::TradingControlPaused => "거래 제어 일시정지".to_owned(),
            EntryBlockCategory::TransmissionBlocked => "실주문 전송 꺼짐".to_owned(),
            EntryBlockCategory::MarketConditionUnmet => "시장 진입 조건 미충족".to_owned(),
            EntryBlockCategory::EntryEvidenceUnavailable => "진입 판단 근거 미확보".to_owned(),
            EntryBlockCategory::NoRecordedEntryRequest => "최근 매수 요청 없음".to_owned(),
            EntryBlockCategory::ReconciliationRequired => "미확정 주문 대조 필요".to_owned(),
            EntryBlockCategory::PolicyEntryLimitExhausted { used, limit } => {
                format!("진입 한도 소진 ({used}/{limit})")
            }
            EntryBlockCategory::AdmissionBlocked { reason: code } => {
                label_of_raw_block_code(code).to_owned()
            }
            EntryBlockCategory::DataBlockedOrStale { detail } => {
                let mapped = label_of_raw_block_code(detail);
                if mapped == "기타 사유" {
                    "시세 지연 또는 중단"
                } else {
                    mapped
                }
                .to_owned()
            }
            EntryBlockCategory::InsufficientRiskBudget { reason: code } => {
                let mapped = label_of_raw_block_code(code);
                if mapped == "기타 사유" {
                    "위험 한도 소진"
                } else {
                    mapped
                }
                .to_owned()
            }
        },
    }
}

const fn label_of_loss_basis(basis: Option<AutomationLossReferenceBasis>) -> &'static str {
    match basis {
        Some(AutomationLossReferenceBasis::UtcDayBaseline) => "일일 개시 기준선",
        Some(AutomationLossReferenceBasis::LiveActivationObserved) => "활성화 시점 기준",
        Some(AutomationLossReferenceBasis::Unavailable) | None => "기준선 미확보",
    }
}

const fn label_of_freshness(freshness: Option<AutomationFreshness>) -> &'static str {
    match freshness {
        Some(AutomationFreshness::Fresh) => "최신",
        Some(AutomationFreshness::Delayed) => "지연",
        Some(AutomationFreshness::Stale) => "오래됨",
        Some(AutomationFreshness::Unavailable) | None => "확인 불가",
    }
}

fn is_zero_f64(value: f64) -> bool {
    value.to_bits() == 0.0_f64.to_bits() || value.to_bits() == (-0.0_f64).to_bits()
}

fn is_integer_f64(value: f64) -> bool {
    value.is_finite() && value.trunc().to_bits() == value.to_bits()
}

fn normalize_zero_f64(value: f64) -> f64 {
    if is_zero_f64(value) { 0.0 } else { value }
}

fn fmt_expr_f64(value: f64) -> String {
    normalize_zero_f64(value).to_string()
}

fn group_numeric_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "—".to_owned();
    }
    let (neg, unsigned) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed),
    };
    let (int_part, frac_part) = match unsigned.find('.') {
        Some(idx) => (&unsigned[..idx], &unsigned[idx..]),
        None => (unsigned, ""),
    };
    if int_part.is_empty() || !int_part.bytes().all(|byte| byte.is_ascii_digit()) {
        return trimmed.to_owned();
    }
    let mut grouped = String::with_capacity(
        usize::from(neg) * 3 + int_part.len() + int_part.len() / 3 + frac_part.len(),
    );
    if neg {
        grouped.push('−');
    }
    let len = int_part.len();
    for (idx, ch) in int_part.chars().enumerate() {
        if idx > 0 && (len - idx).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    grouped.push_str(frac_part);
    grouped
}

fn format_bare_f64(value: f64) -> String {
    if !value.is_finite() {
        return "—".to_owned();
    }
    let normalized = normalize_zero_f64(value);
    if is_integer_f64(normalized) && normalized.abs() < 1e20 {
        return group_numeric_text(&format!("{normalized:.0}"));
    }
    let prec12 = format!("{normalized:.11e}");
    let rounded = prec12.parse::<f64>().unwrap_or(normalized);
    group_numeric_text(&normalize_zero_f64(rounded).to_string())
}

fn format_operand_f64(value: f64, preserve_decimal_if_other_has_it: bool) -> String {
    if !value.is_finite() {
        return "—".to_owned();
    }
    let normalized = normalize_zero_f64(value);
    if is_integer_f64(normalized) && preserve_decimal_if_other_has_it && normalized.abs() < 1_000.0
    {
        return format!("{}.0", group_numeric_text(&format!("{normalized:.0}")));
    }
    format_bare_f64(normalized)
}

fn format_krw_opt(value: Option<QuoteAmount>) -> String {
    let Some(amount) = value else {
        return "—".to_owned();
    };
    let dec = amount.get();
    let rounded = dec
        .abs()
        .round_dp_with_strategy(0, RoundingStrategy::MidpointAwayFromZero);
    let grouped = group_numeric_text(&rounded.to_string());
    if dec.is_sign_negative() && !dec.is_zero() {
        format!("−₩{grouped}")
    } else {
        format!("₩{grouped}")
    }
}

fn ratio_percent_decimal(used: Decimal, limit: Decimal) -> Option<f64> {
    if limit <= Decimal::ZERO {
        return None;
    }
    let hundred = Decimal::from(100_u32);
    let pct = used.checked_mul(hundred)?.checked_div(limit)?;
    if pct < Decimal::ZERO {
        return Some(0.0);
    }
    if pct > hundred {
        return Some(100.0);
    }
    pct.to_f64()
}

fn ratio_percent_quote(used: Option<QuoteAmount>, limit: Option<QuoteAmount>) -> Option<f64> {
    ratio_percent_decimal(used?.get(), limit?.get())
}

fn ratio_percent_u32(used: Option<u32>, limit: Option<u32>) -> Option<f64> {
    ratio_percent_decimal(Decimal::from(used?), Decimal::from(limit?))
}

#[cfg(test)]
mod tests {
    #[path = "../desktop_liveops_live_send_tests.rs"]
    mod live_send;
    #[path = "../desktop_liveops_roster_scan_tests.rs"]
    mod roster_scan;

    use super::{
        ConditionOutcomeStatusDto, ConditionOutcomeToneDto, GateCellIdDto, GateRawReasonDto,
        InequalityNotationMode, LiveOpsGlyphDto, build_gate_model, build_live_roster,
        format_evidence, normalize_outcome, resolve_builtin_condition, resolve_condition_rows,
        session_status_view,
    };
    use crate::contracts::{
        AssetQuantity, AutomationAccountRiskProjection, AutomationBalanceProjection,
        AutomationCapabilities, AutomationDataSource, AutomationEffectiveLossProjection,
        AutomationFeedProjection, AutomationFreshness, AutomationLossReferenceBasis,
        AutomationOperationalDashboard, AutomationRiskPolicy, AutomationRiskUsageProjection,
        AutomationSessionId, AutomationSessionMode, AutomationSessionState, AutomationSessionView,
        AutomationSessionWrite, BoolExpr, CandleInterval, CompareOp, ContentHash,
        EntryBlockCategory, FinitePolicyNumber, FrozenPolicyRevision, MarketId, NumericExpr,
        PolicyConditionEvidence, PolicyConditionOutcome, PolicyConditionReason,
        PolicyConditionRole, PolicyConditionRoleDeclaration, PolicyConditionScope,
        PolicyConditionTrace, PolicyDefinition, PolicyId, PolicyIndicator, PolicyIndicatorKind,
        PolicyOperandPair, PolicyOrigin, PolicyProgram, PolicyRevision, PolicyRevisionId,
        PolicyRevisionRef, PolicyRule, PolicySignalExpiry, PolicyState, PolicyStateScope,
        PolicyTarget, PolicyWrite, PositionState, QuoteAmount, RealtimeConnectionState,
        RealtimeFeedStatus, RealtimeStatus, RequestId, RulesProgram, StateParameters, StrategyKind,
        StrategySpec, TradableReadinessBreakdown, UtcTimestamp, Weight,
    };
    use crate::storage::owner::DatabaseOwner;
    use crate::upbit::control::{ExchangeReadMode, TradingControlState, TradingControlStatus};
    use axum::http::StatusCode;
    use rust_decimal::Decimal;
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct LiveOpsTempRoot(PathBuf);

    impl LiveOpsTempRoot {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "sky-backcraft-liveops-{label}-{}-{}",
                std::process::id(),
                TEST_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).expect("create temp test dir");
            Self(path)
        }
    }

    impl Drop for LiveOpsTempRoot {
        fn drop(&mut self) {
            let _ignored = std::fs::remove_dir_all(&self.0);
        }
    }

    fn dec(text: &str) -> Decimal {
        text.parse().expect("valid decimal")
    }

    fn quote(text: &str) -> QuoteAmount {
        QuoteAmount::new(dec(text)).expect("valid quote")
    }

    fn qty(text: &str) -> AssetQuantity {
        AssetQuantity::new(dec(text)).expect("valid qty")
    }

    fn weight(text: &str) -> Weight {
        Weight::new(dec(text)).expect("valid weight")
    }

    fn fnum(val: f64) -> FinitePolicyNumber {
        FinitePolicyNumber::new(val).expect("finite policy number")
    }

    fn sample_ts() -> UtcTimestamp {
        UtcTimestamp::parse_rfc3339("2026-12-07T10:00:00Z").expect("valid timestamp")
    }

    fn sample_policy_ref(policy_id: &str) -> PolicyRevisionRef {
        PolicyRevisionRef {
            policy_id: PolicyId::new(policy_id).expect("policy id"),
            revision_id: PolicyRevisionId::new("rev-1").expect("rev id"),
            definition_digest: ContentHash::of_bytes(policy_id.as_bytes()),
        }
    }

    fn make_session(
        session_id: &str,
        mode: AutomationSessionMode,
        state: AutomationSessionState,
    ) -> AutomationSessionView {
        let now = sample_ts();
        AutomationSessionView {
            session_id: AutomationSessionId::new(session_id).expect("session id"),
            account_identity: "acct-1".to_owned(),
            mode,
            state,
            sequence: 1,
            policy_ref: sample_policy_ref("pol-1"),
            market: MarketId::parse_upbit("KRW-BTC").expect("market"),
            decision_interval: CandleInterval::H1,
            risk: AutomationRiskPolicy {
                max_order_notional_krw: quote("100000"),
                max_daily_notional_krw: quote("500000"),
                max_asset_exposure_krw: quote("300000"),
                max_daily_loss_krw: quote("50000"),
                activation_loss_limit_krw: None,
                hard_stop_loss_bps: None,
                max_open_orders: 2,
                max_orders_per_interval: 1,
                max_balance_age_seconds: 60,
                max_feed_age_seconds: 120,
            },
            created_at_utc: now,
            updated_at_utc: now,
            last_finalized_candle_at: Some(now),
            last_balance_observed_at: Some(now),
            unresolved_order_count: 0,
            fill_count: 0,
            recovery_reason: None,
            account_risk: Some(AutomationAccountRiskProjection {
                balance: AutomationBalanceProjection {
                    source: AutomationDataSource::UpbitLiveRead,
                    observed_at_utc: Some(now),
                    received_at_utc: Some(now),
                    freshness: AutomationFreshness::Fresh,
                    quote_currency: "KRW".to_owned(),
                    quote_total: Some(quote("1000000")),
                    quote_free: Some(quote("1000000")),
                    quote_exchange_locked: Some(quote("0")),
                    quote_local_reserved: Some(quote("0")),
                    base_currency: "BTC".to_owned(),
                    base_total: Some(qty("0")),
                    base_free: Some(qty("0")),
                    base_exchange_locked: Some(qty("0")),
                    base_local_reserved: Some(qty("0")),
                },
                risk: AutomationRiskUsageProjection {
                    daily_notional_used_krw: Some(quote("100000")),
                    daily_notional_limit_krw: quote("500000"),
                    daily_loss_used_krw: Some(quote("5000")),
                    daily_loss_limit_krw: quote("50000"),
                    asset_exposure_krw: Some(quote("0")),
                    asset_exposure_limit_krw: quote("300000"),
                    open_order_count: 0,
                    open_order_limit: 2,
                    orders_in_interval: Some(0),
                    orders_per_interval_limit: 1,
                    emergency_latched: false,
                    live_grant_active: false,
                },
                effective_loss: AutomationEffectiveLossProjection {
                    basis: AutomationLossReferenceBasis::UtcDayBaseline,
                    limit_krw: Some(quote("50000")),
                    used_krw: Some(quote("5000")),
                    admission_blocked: false,
                    block_reasons: Vec::new(),
                },
                activation_reference: None,
                external_account_flow: None,
                feed: AutomationFeedProjection {
                    source: AutomationDataSource::UpbitPublicFeed,
                    observation_close_at_utc: Some(now),
                    received_at_utc: Some(now),
                    freshness: AutomationFreshness::Fresh,
                },
                capabilities: AutomationCapabilities {
                    can_pause: true,
                    can_resume: false,
                    can_stop: true,
                    can_cancel_order: false,
                    can_submit_orders: true,
                    live_effects_enabled: true,
                    explicit_approval_required: false,
                },
                mock_assumptions: None,
                legacy_mock_baseline: None,
                day_baseline: None,
                admission_block_reasons: Vec::new(),
            }),
            protection: None,
        }
    }

    fn make_dashboard(
        session: &AutomationSessionView,
        readiness: TradableReadinessBreakdown,
    ) -> AutomationOperationalDashboard {
        let now = sample_ts();
        AutomationOperationalDashboard {
            session: session.clone(),
            observed_at_utc: now,
            feed_observed_at_utc: now,
            market_readiness: None,
            market_regime: None,
            entry_readiness: Some(readiness),
            daily_debrief: None,
            latest_alexandria_receipt: None,
            review: None,
            review_limit_reached: false,
        }
    }

    fn make_realtime(
        market_state: RealtimeConnectionState,
        private_state: RealtimeConnectionState,
    ) -> RealtimeStatus {
        let mut market = RealtimeFeedStatus::unavailable();
        market.state = market_state;
        market.ready_for_decisions = market_state == RealtimeConnectionState::Ready;
        let mut private = RealtimeFeedStatus::unavailable();
        private.state = private_state;
        private.ready_for_decisions = private_state == RealtimeConnectionState::Ready;
        RealtimeStatus {
            observed_at_utc: sample_ts(),
            market,
            private,
        }
    }

    fn sample_rules_revision() -> PolicyRevision {
        PolicyRevision {
            snapshot: FrozenPolicyRevision {
                reference: sample_policy_ref("pol-rules"),
                revision_number: 1,
                parent_revision_id: None,
                family: StrategyKind::Other,
                origin: PolicyOrigin::User,
                definition: PolicyDefinition {
                    schema_version: "1.0".to_owned(),
                    name: "Momentum Breakout Rules".to_owned(),
                    description: String::new(),
                    program: PolicyProgram::Rules {
                        program: RulesProgram {
                            indicators: vec![
                                PolicyIndicator {
                                    id: "ema20".to_owned(),
                                    indicator: PolicyIndicatorKind::Ema { window: 20 },
                                    source_interval: None,
                                    source_market: None,
                                },
                                PolicyIndicator {
                                    id: "ema60_h4".to_owned(),
                                    indicator: PolicyIndicatorKind::Ema { window: 60 },
                                    source_interval: Some(CandleInterval::H4),
                                    source_market: None,
                                },
                                PolicyIndicator {
                                    id: "rsi14".to_owned(),
                                    indicator: PolicyIndicatorKind::Rsi { window: 14 },
                                    source_interval: None,
                                    source_market: None,
                                },
                            ],
                            states: vec![PolicyState {
                                id: "entries".to_owned(),
                                initial: 0.0,
                                scope: PolicyStateScope::Global,
                                next: NumericExpr::Constant { value: 0.0 },
                            }],
                            rules: vec![PolicyRule {
                                id: "entry_momentum".to_owned(),
                                condition: BoolExpr::And {
                                    conditions: vec![
                                        BoolExpr::Compare {
                                            comparison: CompareOp::Gt,
                                            left: NumericExpr::Indicator {
                                                id: "ema20".to_owned(),
                                            },
                                            right: NumericExpr::Indicator {
                                                id: "ema60_h4".to_owned(),
                                            },
                                        },
                                        BoolExpr::Compare {
                                            comparison: CompareOp::Lt,
                                            left: NumericExpr::Indicator {
                                                id: "rsi14".to_owned(),
                                            },
                                            right: NumericExpr::Constant { value: 68.0 },
                                        },
                                        BoolExpr::Not {
                                            condition: Box::new(BoolExpr::Compare {
                                                comparison: CompareOp::Lt,
                                                left: NumericExpr::State {
                                                    id: "entries".to_owned(),
                                                },
                                                right: NumericExpr::Constant { value: 3.0 },
                                            }),
                                        },
                                    ],
                                },
                                target: PolicyTarget::Weight {
                                    value: NumericExpr::Constant { value: 1.0 },
                                },
                            }],
                            fallback: PolicyTarget::Hold,
                            signal_expiry: PolicySignalExpiry::EndOfRange,
                            condition_roles: vec![
                                PolicyConditionRoleDeclaration {
                                    ast_path: "rule:entry_momentum:when:and:0".to_owned(),
                                    role: PolicyConditionRole::Entry,
                                },
                                PolicyConditionRoleDeclaration {
                                    ast_path: "rule:entry_momentum:when:and:2:not".to_owned(),
                                    role: PolicyConditionRole::EntryQuota,
                                },
                            ],
                        },
                    },
                },
            },
            request_id: RequestId::new("req-rules-1").expect("req id"),
            created_at: sample_ts(),
        }
    }

    #[test]
    fn rules_ast_expressions_and_short_circuit_labels() {
        let revision = sample_rules_revision();
        let scope = PolicyConditionScope::RuleCondition {
            rule_id: "entry_momentum".to_owned(),
        };
        let traces = vec![
            PolicyConditionTrace {
                scope: scope.clone(),
                ast_path: "rule:entry_momentum:when:and:0".to_owned(),
                role: PolicyConditionRole::Entry,
                outcome: PolicyConditionOutcome::True,
                engine_result: Some(true),
                evidence: Some(PolicyConditionEvidence::Comparison {
                    left: fnum(142_500_000.0),
                    comparison: CompareOp::Gt,
                    right: fnum(139_800_000.0),
                }),
            },
            PolicyConditionTrace {
                scope: scope.clone(),
                ast_path: "rule:entry_momentum:when:and:0:left".to_owned(),
                role: PolicyConditionRole::Entry,
                outcome: PolicyConditionOutcome::True,
                engine_result: Some(true),
                evidence: None,
            },
            PolicyConditionTrace {
                scope: scope.clone(),
                ast_path: "rule:entry_momentum:when:and:1".to_owned(),
                role: PolicyConditionRole::Filter,
                outcome: PolicyConditionOutcome::False,
                engine_result: Some(false),
                evidence: Some(PolicyConditionEvidence::Comparison {
                    left: fnum(71.2),
                    comparison: CompareOp::Lt,
                    right: fnum(68.0),
                }),
            },
            PolicyConditionTrace {
                scope,
                ast_path: "rule:entry_momentum:when:and:2:not:right".to_owned(),
                role: PolicyConditionRole::Unspecified,
                outcome: PolicyConditionOutcome::NotEvaluated(
                    PolicyConditionReason::AndShortCircuit,
                ),
                engine_result: None,
                evidence: None,
            },
        ];

        let rows = resolve_condition_rows(
            &traces,
            Some(&revision),
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].tier, 1);
        assert_eq!(rows[0].expression.as_deref(), Some("EMA(20) > EMA(60)[h4]"));
        assert_eq!(rows[0].evidence.text, "142,500,000 > 139,800,000");
        assert_eq!(rows[0].evidence.sr_text, "142,500,000, 139,800,000 초과");
        assert_eq!(rows[0].evidence.kind_label, "값 비교");
        assert_eq!(rows[0].outcome.tone, ConditionOutcomeToneDto::Ok);

        assert_eq!(rows[1].expression.as_deref(), Some("RSI(14) < 68"));
        assert_eq!(rows[1].evidence.text, "71.2 ≮ 68.0");
        assert_eq!(rows[1].evidence.sr_text, "71.2, 68.0 미만 아님");
        assert_eq!(rows[1].outcome.status, ConditionOutcomeStatusDto::False);

        assert_eq!(rows[2].ast_path, "rule:entry_momentum:when:and:2:not");
        assert_eq!(rows[2].role, PolicyConditionRole::EntryQuota);
        assert_eq!(rows[2].role_label, "진입 한도");
        assert_eq!(rows[2].display_name, "진입 한도 (누적 상태값 < 3)");
        assert!(rows[2].outcome.is_short_circuited);
        assert_eq!(
            rows[2].outcome.detail_label,
            "평가 안 함 (앞 조건에서 결정)"
        );
        assert_eq!(rows[2].evidence.text, "—");
    }

    #[test]
    fn korean_evidence_formatting_all_six_kinds_and_tier2_fallback() {
        let ok = normalize_outcome(&PolicyConditionOutcome::True);
        let fail = normalize_outcome(&PolicyConditionOutcome::False);

        let unmet_gt = format_evidence(
            Some(&PolicyConditionEvidence::Comparison {
                left: fnum(90.0),
                comparison: CompareOp::Gt,
                right: fnum(100.0),
            }),
            &fail,
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(unmet_gt.text, "90 ≯ 100");
        assert_eq!(unmet_gt.sr_text, "90, 100 초과 아님");

        let observed_clause = format_evidence(
            Some(&PolicyConditionEvidence::Comparison {
                left: fnum(71.2),
                comparison: CompareOp::Lt,
                right: fnum(68.0),
            }),
            &fail,
            InequalityNotationMode::ObservedClause,
        );
        assert_eq!(observed_clause.text, "관측 71.2 · 조건 < 68.0");

        let count_ev = format_evidence(
            Some(&PolicyConditionEvidence::CountComparison {
                left: 2,
                comparison: CompareOp::Gte,
                right: 2,
            }),
            &ok,
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(count_ev.text, "2 ≥ 2");
        assert_eq!(count_ev.kind_label, "횟수 비교");

        let weight_ev = format_evidence(
            Some(&PolicyConditionEvidence::WeightComparison {
                left: weight("1"),
                comparison: CompareOp::Eq,
                right: weight("0"),
            }),
            &fail,
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(weight_ev.text, "1 ≠ 0");

        let pos_ev = format_evidence(
            Some(&PolicyConditionEvidence::Position {
                expected: PositionState::Cash,
                actual: PositionState::Long,
            }),
            &fail,
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(pos_ev.text, "기대 현금 · 실제 보유");

        let band_ev = format_evidence(
            Some(&PolicyConditionEvidence::WeightBand {
                target: weight("0.5"),
                actual: weight("0.48"),
                difference: weight("0.02"),
                band: weight("0.05"),
            }),
            &ok,
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(band_ev.text, "목표 0.5 · 실제 0.48 (차이 0.02 / 허용 0.05)");

        let crossing_ev = format_evidence(
            Some(&PolicyConditionEvidence::Crossing {
                previous: Some(PolicyOperandPair {
                    left: fnum(99.5),
                    right: fnum(100.0),
                }),
                current: PolicyOperandPair {
                    left: fnum(101.2),
                    right: fnum(100.0),
                },
            }),
            &ok,
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(crossing_ev.text, "직전 99.5/100 · 현재 101.2/100");
    }

    #[test]
    fn tier2_fallback_uses_role_ordinals_without_leaking_ast_path() {
        let tier2_rows = resolve_condition_rows(
            &[
                PolicyConditionTrace {
                    scope: PolicyConditionScope::RuleCondition {
                        rule_id: "r1".to_owned(),
                    },
                    ast_path: "rule:r1:when:and:0".to_owned(),
                    role: PolicyConditionRole::Entry,
                    outcome: PolicyConditionOutcome::True,
                    engine_result: Some(true),
                    evidence: Some(PolicyConditionEvidence::Comparison {
                        left: fnum(10.0),
                        comparison: CompareOp::Gt,
                        right: fnum(5.0),
                    }),
                },
                PolicyConditionTrace {
                    scope: PolicyConditionScope::FallbackTarget,
                    ast_path: "fallback:if".to_owned(),
                    role: PolicyConditionRole::Unspecified,
                    outcome: PolicyConditionOutcome::True,
                    engine_result: Some(true),
                    evidence: None,
                },
            ],
            None,
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(tier2_rows[0].tier, 2);
        assert_eq!(tier2_rows[0].expression, None);
        assert_eq!(tier2_rows[0].display_name, "진입 1 · 값 비교");
        assert_eq!(tier2_rows[1].display_name, "조건 1");
    }

    #[test]
    fn builtin_s1_through_s5_formula_synthesis_and_tier2_degradation() {
        let s1 = StrategySpec::S1 {
            state: StateParameters {
                ema_length: 20,
                vol_length: 20,
                k: 1.5,
            },
        };
        let s1_entry = resolve_builtin_condition("builtin:entry:close_gt_upper_band", Some(&s1))
            .expect("S1 entry resolves");
        assert_eq!(s1_entry.tier, 1);
        assert_eq!(
            s1_entry.expression.as_deref(),
            Some("종가 > EMA(20) × (1 + 1.5 × 변동성(20))")
        );

        let s1_exit = resolve_builtin_condition("builtin:exit:close_lt_lower_band", Some(&s1))
            .expect("S1 exit resolves");
        assert_eq!(s1_exit.tier, 1);
        assert_eq!(
            s1_exit.expression.as_deref(),
            Some("종가 < EMA(20) × (1 − 1.5 × 변동성(20))")
        );

        let s3 = StrategySpec::S3 {
            trend_length: 50,
            rsi_length: 14,
            entry_threshold: 35.0,
            exit_threshold: 65.0,
            max_holding_bars: 12,
            signal_expiry_bars: 3,
        };
        let s3_rsi = resolve_builtin_condition("builtin:entry:rsi_lt_entry_threshold", Some(&s3))
            .expect("S3 RSI resolves");
        assert_eq!(s3_rsi.tier, 1);
        assert_eq!(s3_rsi.expression.as_deref(), Some("RSI(14) < 35"));

        let s3_hold = resolve_builtin_condition("builtin:exit:held_bars_gte_maximum", Some(&s3))
            .expect("S3 max hold resolves");
        assert_eq!(s3_hold.tier, 1);
        assert_eq!(s3_hold.expression.as_deref(), Some("보유 봉 수 ≥ 12"));

        // Mismatched strategy spec degrades cleanly to Tier 2 without inventing numbers.
        let degraded = resolve_builtin_condition("builtin:entry:rsi_lt_entry_threshold", Some(&s1))
            .expect("known path degrades to tier 2");
        assert_eq!(degraded.tier, 2);
        assert_eq!(degraded.expression, None);
        assert!(!degraded.display_name.chars().any(|ch| ch.is_ascii_digit()));

        // Unregistered builtin path returns None.
        assert!(
            resolve_builtin_condition("builtin:entry:unknown_future_guard", Some(&s1)).is_none()
        );

        // End-to-end Tier 1 Builtin trace resolution via PolicyRevision.
        let s3_revision = PolicyRevision {
            snapshot: FrozenPolicyRevision {
                reference: sample_policy_ref("pol-s3"),
                revision_number: 1,
                parent_revision_id: None,
                family: StrategyKind::S3,
                origin: PolicyOrigin::Builtin,
                definition: PolicyDefinition {
                    schema_version: "1.0".to_owned(),
                    name: "S3 Mean Reversion".to_owned(),
                    description: String::new(),
                    program: PolicyProgram::Builtin { strategy: s3 },
                },
            },
            request_id: RequestId::new("req-s3").expect("req id"),
            created_at: sample_ts(),
        };
        let rows = resolve_condition_rows(
            &[PolicyConditionTrace {
                scope: PolicyConditionScope::BuiltinStrategy {
                    strategy: StrategyKind::S3,
                },
                ast_path: "builtin:entry:rsi_lt_entry_threshold".to_owned(),
                role: PolicyConditionRole::Unspecified,
                outcome: PolicyConditionOutcome::True,
                engine_result: Some(true),
                evidence: Some(PolicyConditionEvidence::Comparison {
                    left: fnum(31.4),
                    comparison: CompareOp::Lt,
                    right: fnum(35.0),
                }),
            }],
            Some(&s3_revision),
            InequalityNotationMode::NegatedSymbol,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tier, 1);
        assert_eq!(rows[0].role, PolicyConditionRole::Entry);
        assert_eq!(rows[0].display_name, "RSI 눌림목 진입 (RSI(14) < 35)");
        assert_eq!(rows[0].evidence.text, "31.4 < 35.0");
    }

    #[test]
    fn anomaly_first_live_only_roster_excludes_mock_and_preserves_global_switch_invariant() {
        let mock_running = make_session(
            "sess-mock",
            AutomationSessionMode::Mock,
            AutomationSessionState::Running,
        );
        let stopped = make_session(
            "sess-stopped",
            AutomationSessionMode::Live,
            AutomationSessionState::Stopped,
        );
        let paused = make_session(
            "sess-paused",
            AutomationSessionMode::Live,
            AutomationSessionState::Paused,
        );
        // Running LIVE session blocked ONLY by global switches must remain rank 2 (`ok`), NOT `warn`!
        let mut running_global_off = make_session(
            "sess-running",
            AutomationSessionMode::Live,
            AutomationSessionState::Running,
        );
        if let Some(ar) = &mut running_global_off.account_risk {
            ar.admission_block_reasons = vec![
                "LIVE_TRADING_DISABLED".to_owned(),
                "ORDER_ADMISSION_BLOCKED".to_owned(),
                "EMERGENCY_STOP_LATCHED".to_owned(),
            ];
        }
        let mut warn_running = make_session(
            "sess-warn",
            AutomationSessionMode::Live,
            AutomationSessionState::Running,
        );
        warn_running.unresolved_order_count = 1;
        let recon = make_session(
            "sess-recon",
            AutomationSessionMode::Live,
            AutomationSessionState::NeedsReconciliation,
        );

        let mut policy_names = HashMap::new();
        policy_names.insert("pol-1".to_owned(), "Momentum Breakout Rules".to_owned());

        let roster = build_live_roster(
            &[
                mock_running,
                stopped,
                paused,
                running_global_off.clone(),
                warn_running,
                recon,
            ],
            &policy_names,
            super::LiveSendStateDto::Off,
        );

        let ids = roster
            .iter()
            .map(|row| row.session.session_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![
                "sess-recon",
                "sess-warn",
                "sess-running",
                "sess-paused",
                "sess-stopped"
            ]
        );
        assert_eq!(roster[0].sort_rank, 0);
        assert_eq!(roster[0].status_view.glyph, Some(LiveOpsGlyphDto::Error));
        assert_eq!(roster[0].status_view.state_label, "대조 필요 · 종료만 가능");
        assert!(roster[0].status_view.stop_only);
        assert_eq!(roster[0].status_view.mode_label, "LIVE · 전송 OFF");
        assert_eq!(roster[0].strategy_name, "Momentum Breakout Rules");

        assert_eq!(roster[1].sort_rank, 1);
        assert_eq!(roster[1].status_view.glyph, Some(LiveOpsGlyphDto::Warn));
        assert!(roster[1].status_view.has_row_warning);

        // Global switch OFF does NOT promote running LIVE session to warn.
        assert_eq!(roster[2].sort_rank, 2);
        assert_eq!(roster[2].status_view.glyph, Some(LiveOpsGlyphDto::Ok));
        assert!(!roster[2].status_view.has_row_warning);
        assert_eq!(roster[2].status_view.mode_glyph, None);

        assert_eq!(roster[3].sort_rank, 3);
        assert_eq!(roster[3].status_view.glyph, Some(LiveOpsGlyphDto::Off));

        assert_eq!(roster[4].sort_rank, 4);
        assert_eq!(roster[4].status_view.glyph, None);
        assert_eq!(roster[4].status_view.state_label, "종료됨");

        let live_on = session_status_view(&running_global_off, super::LiveSendStateDto::On);
        assert_eq!(live_on.mode_label, "LIVE · 전송 ON");
        assert_eq!(live_on.mode_glyph, Some(LiveOpsGlyphDto::Live));
    }

    #[test]
    fn six_cell_gate_model_ready_and_transmission_off() {
        let live_session = make_session(
            "sess-live",
            AutomationSessionMode::Live,
            AutomationSessionState::Running,
        );
        let ready_dash = make_dashboard(
            &live_session,
            TradableReadinessBreakdown {
                execution_state: AutomationSessionState::Running,
                data_ready: true,
                trading_control_active: true,
                transmission_permitted: true,
                order_capable: true,
                active_holding_risk_krw: Some(quote("120000")),
                can_enter_new_position: true,
                market_condition_satisfied: Some(true),
                recorded_decision_at_utc: Some(sample_ts()),
                entry_block_reasons: Vec::new(),
                cumulative_entries_used: Some(1),
                cumulative_entry_limit: Some(3),
            },
        );
        let ready_rt = make_realtime(
            RealtimeConnectionState::Ready,
            RealtimeConnectionState::Ready,
        );
        let ready_gate = build_gate_model(
            Some(&live_session),
            Some(&ready_dash),
            None,
            None,
            Some(&ready_rt),
        );
        assert_eq!(ready_gate.headline.glyph, LiveOpsGlyphDto::Ok);
        assert_eq!(ready_gate.headline.text_with_glyph, "● 신규 진입 가능");
        assert!(ready_gate.headline.can_enter);
        let cell_ids = ready_gate
            .cells
            .iter()
            .map(|cell| cell.id)
            .collect::<Vec<_>>();
        assert_eq!(
            cell_ids,
            vec![
                GateCellIdDto::ControlTransmission,
                GateCellIdDto::RealtimeMarket,
                GateCellIdDto::OrderReconciliation,
                GateCellIdDto::DailyLoss,
                GateCellIdDto::DailyNotionalOpenOrders,
                GateCellIdDto::EntryQuota,
            ]
        );
        assert_eq!(ready_gate.cells[0].glyph, Some(LiveOpsGlyphDto::Live));
        assert_eq!(ready_gate.cells[0].headline, "LIVE · 전송 ON");
        assert_eq!(ready_gate.cells[3].headline, "₩5,000 / ₩50,000");
        assert!(ready_gate.cells[3].masked_sensitive);
        assert_eq!(ready_gate.cells[5].headline, "1 / 3회");

        // Global transmission OFF -> ○ ('off'), never ▲ ('warn').
        let tx_off_dash = make_dashboard(
            &live_session,
            TradableReadinessBreakdown {
                execution_state: AutomationSessionState::Running,
                data_ready: true,
                trading_control_active: true,
                transmission_permitted: false,
                order_capable: false,
                active_holding_risk_krw: None,
                can_enter_new_position: false,
                market_condition_satisfied: Some(true),
                recorded_decision_at_utc: Some(sample_ts()),
                entry_block_reasons: vec![EntryBlockCategory::TransmissionBlocked],
                cumulative_entries_used: Some(3),
                cumulative_entry_limit: Some(3),
            },
        );
        let tx_off_gate = build_gate_model(
            Some(&live_session),
            Some(&tx_off_dash),
            None,
            None,
            Some(&ready_rt),
        );
        assert_eq!(tx_off_gate.headline.glyph, LiveOpsGlyphDto::Off);
        assert_eq!(
            tx_off_gate.headline.text_with_glyph,
            "○ 신규 진입 보류 · 사유 1건 — 실주문 전송 꺼짐"
        );
        assert_eq!(tx_off_gate.cells[0].glyph, Some(LiveOpsGlyphDto::Off));
        assert_eq!(tx_off_gate.cells[0].headline, "LIVE · 전송 OFF");
        assert_eq!(tx_off_gate.cells[5].glyph, Some(LiveOpsGlyphDto::Warn));
        assert_eq!(tx_off_gate.cells[5].detail, "누적 진입 한도 소진");
    }

    #[test]
    fn six_cell_gate_model_estop_and_idle_ws() {
        let live_session = make_session(
            "sess-live",
            AutomationSessionMode::Live,
            AutomationSessionState::Running,
        );
        let estop_dash = make_dashboard(
            &live_session,
            TradableReadinessBreakdown {
                execution_state: AutomationSessionState::Running,
                data_ready: true,
                trading_control_active: false,
                transmission_permitted: false,
                order_capable: false,
                active_holding_risk_krw: None,
                can_enter_new_position: false,
                market_condition_satisfied: None,
                recorded_decision_at_utc: None,
                entry_block_reasons: vec![EntryBlockCategory::AdmissionBlocked {
                    reason: "EMERGENCY_STOP_LATCHED".to_owned(),
                }],
                cumulative_entries_used: None,
                cumulative_entry_limit: None,
            },
        );
        let estop_tc = TradingControlStatus {
            exchange_read_mode: ExchangeReadMode::LiveRead,
            live_trading_enabled: false,
            state: TradingControlState::EmergencyStopActive,
            sequence: 2,
            observed_at_utc: "2026-12-07T10:00:00Z".to_owned(),
            order_admission_blocked: true,
            emergency_latched: true,
            denied_code: None,
            receipt: None,
        };
        let idle_rt = make_realtime(
            RealtimeConnectionState::Idle,
            RealtimeConnectionState::Ready,
        );
        let estop_gate = build_gate_model(
            Some(&live_session),
            Some(&estop_dash),
            Some(&estop_tc),
            None,
            Some(&idle_rt),
        );
        assert_eq!(estop_gate.headline.glyph, LiveOpsGlyphDto::Estop);
        assert_eq!(
            estop_gate.headline.text_with_glyph,
            "■ 신규 진입 차단 · 사유 1건 — 긴급 정지 걸림"
        );
        assert_eq!(estop_gate.headline.reason_count, 1);
        assert_eq!(estop_gate.cells[1].glyph, Some(LiveOpsGlyphDto::Off));
        assert_eq!(estop_gate.cells[1].headline, "시세 대기 · 구독 없음");
        assert!(
            estop_gate
                .raw_reasons
                .contains(&GateRawReasonDto::Code("EMERGENCY_STOP_LATCHED".to_owned()))
        );
    }

    async fn post_live_ops(app: axum::Router, body: &[u8]) -> (StatusCode, serde_json::Value) {
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let addr = tcp.local_addr().expect("local addr");
        let stop = tokio_util::sync::CancellationToken::new();
        let server_stop = stop.clone();
        let server = tokio::spawn(async move {
            axum::serve(tcp, app)
                .with_graceful_shutdown(server_stop.cancelled_owned())
                .await
        });

        let resp = reqwest::Client::new()
            .post(format!("http://{addr}/desktop/ui/live-ops-bundle"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_vec())
            .send()
            .await
            .expect("send request");
        let status = StatusCode::from_u16(resp.status().as_u16()).expect("valid status");
        let bytes = resp.bytes().await.expect("read body");
        let json: serde_json::Value = serde_json::from_slice(&bytes).expect("valid json");

        stop.cancel();
        server.await.expect("join server").expect("server ok");
        (status, json)
    }

    #[tokio::test]
    async fn live_ops_bundle_endpoint_filters_mock_resolves_strategy_name_and_validates_request() {
        let root = LiveOpsTempRoot::new("endpoint");
        let owner = DatabaseOwner::open(root.0.clone()).expect("open db");
        let now = UtcTimestamp::parse_rfc3339("2026-10-15T00:00:00Z").expect("valid time");

        let (_, _, mut definition) = crate::contracts::builtin_policy_definitions()
            .expect("builtin defs")
            .into_iter()
            .next()
            .expect("at least one builtin");
        definition.name = "LiveOps Test Strategy".to_owned();
        let revision = owner
            .handle()
            .call("seed_liveops_policy", move |store| {
                store.write_policy(
                    &PolicyWrite::Create {
                        request_id: RequestId::new("liveops-bundle-policy")?,
                        definition,
                    },
                    now,
                )
            })
            .await
            .expect("create policy");
        let reference = revision.snapshot.reference.clone();
        let snapshot = revision.snapshot.clone();

        owner
            .handle()
            .call("seed_live_and_mock_sessions", move |store| {
                let risk: AutomationRiskPolicy = serde_json::from_value(serde_json::json!({
                    "max_order_notional_krw": "100000",
                    "max_daily_notional_krw": "1000000",
                    "max_asset_exposure_krw": "500000",
                    "max_daily_loss_krw": "50000",
                    "max_open_orders": 2,
                    "max_orders_per_interval": 1,
                    "max_balance_age_seconds": 30,
                    "max_feed_age_seconds": 90
                }))?;
                store.automation_write(
                    &AutomationSessionWrite::Start {
                        request_id: RequestId::new("liveops-start-mock")?,
                        policy_ref: reference.clone(),
                        market: MarketId::parse_upbit("KRW-ETH")?,
                        decision_interval: CandleInterval::H1,
                        mode: AutomationSessionMode::Mock,
                        risk: risk.clone(),
                    },
                    Some(snapshot.clone()),
                    Some("mock:upbit-default".to_owned()),
                    now,
                )?;
                store.automation_write(
                    &AutomationSessionWrite::Start {
                        request_id: RequestId::new("liveops-start-live")?,
                        policy_ref: reference,
                        market: MarketId::parse_upbit("KRW-BTC")?,
                        decision_interval: CandleInterval::H1,
                        mode: AutomationSessionMode::Live,
                        risk,
                    },
                    Some(snapshot),
                    Some(format!(
                        "live:upbit:{}",
                        ContentHash::of_bytes(b"liveops-test-acct")
                    )),
                    now,
                )
            })
            .await
            .expect("seed sessions");

        let app = super::super::router(owner.handle(), None);

        // Unknown request field rejected fail-closed with 400.
        let (bad_status, _) = post_live_ops(app.clone(), br#"{"unknown_field": true}"#).await;
        assert_eq!(bad_status, StatusCode::BAD_REQUEST);

        // Future KST date rejected fail-closed with 400.
        let (future_status, _) = post_live_ops(app.clone(), br#"{"kst_date": "2099-01-01"}"#).await;
        assert_eq!(future_status, StatusCode::BAD_REQUEST);

        // Valid empty body returns LIVE-only roster, resolved strategy name, and 6-cell gate model.
        let (ok_status, body) = post_live_ops(app, b"{}").await;
        assert_eq!(ok_status, StatusCode::OK);
        let roster = body["roster"].as_array().expect("roster array");
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0]["session"]["mode"], "LIVE");
        assert_eq!(roster[0]["session"]["market"], "KRW-BTC");
        assert_eq!(roster[0]["strategy_name"], "LiveOps Test Strategy");
        assert_eq!(body["active_strategy_name"], "LiveOps Test Strategy");
        assert_eq!(
            body["gate_model"]["cells"].as_array().expect("cells").len(),
            6
        );

        owner.shutdown().expect("shutdown owner");
    }
}
