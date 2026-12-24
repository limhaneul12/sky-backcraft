//! The one server-side `LiveStatusProjection` builder. The `live_status` MCP tool and the
//! desktop live-ops bundle share one ladder, so the desktop band and an AI read the same
//! `state` and `next_action`.
//!
//! Port of the desktop's `liveStatusBand.ts` priority ladder and its sentences. States only the
//! client can know (server unreachable, expired authentication, a stale fetch, the shell's own
//! send read) stay client-side. The server never sees the desktop's balance mask, so the
//! desktop bundle's sentences carry no amounts (a sentence cannot be masked); only the
//! `live_status` tool, which the mask does not cover, adds them to `cause_ko` and `amounts`.

#[path = "live_status_builder/amounts.rs"]
mod amounts;
#[path = "live_status_builder/causes.rs"]
mod causes;
#[path = "live_status_builder/management.rs"]
mod management;
#[cfg(test)]
#[path = "live_status_builder/tests.rs"]
mod tests;

use super::gate_roster::{build_gate_model, build_live_roster, is_emergency_latched};
use super::{
    GateModelDto, GateRawReasonDto, LIVEOPS_LIVE_SESSION_LIMIT, LiveOpsGlyphDto, LiveRosterRowDto,
    LiveSendStateDto, LiveSendStatusDto, live_send_status, merge_session_with_dashboard,
    resolve_live_send, select_active_roster_row,
};
use crate::contracts::{
    AssetQuantity, AutomationAccountAssetDelta, AutomationExternalAccountFlowProjection,
    AutomationFreshness, AutomationSessionId, AutomationSessionMode, AutomationSessionState,
    AutomationSessionView, AutomationSessionWrite, LabError, LiveActionWho, LiveHoldingsFacts,
    LiveNextAction, LiveNextActionId, LiveStatusProjection, LiveStatusState, LiveStrategyWindow,
    RealtimeConnectionState, RealtimeFeedStatus, RealtimeStatus, RequestId, SignedAmount,
    UtcTimestamp,
};
use amounts::collect_amounts;
use backcraft_runtime::jobs::JobService;
use backcraft_upbit::upbit::control::{TradingControlState, TradingControlStatus};
use backcraft_upbit::upbit::live_order_control::LiveOrderControlResponse;
use causes::{
    AckOffer, CONDITION_KEY, Cause, cause_ladder, derive_ack_offer, flow_word, normalize,
};
use management::{
    Holding, ManagementInputs, ManagementStatus, PROTECT_NOW, PositionManagement, Reason,
    ReasonCode, RemedyKind, Severity, StopLoss, derive_position_management,
    describe_recovery_reason, is_known_recovery_head,
};
use rust_decimal::Decimal;
use std::collections::HashMap;

/// MCP tool and action an AI calls for each step it may take.
const TOOL_REFRESH: &str = "live_status";
const TOOL_RESUME: &str = "automation_session_write resume";
const TOOL_ACKNOWLEDGE: &str = "automation_session_write acknowledge_account_flow";

const GENERIC_CAUSE: &str =
    "이 앱이 설명하지 못하는 사유가 있습니다. 원본 코드는 \"자세히\"에서 볼 수 있습니다";
const HELD_UNKNOWN_TAIL: &str = "보유한 코인이 있다면 업비트에서 직접 확인하십시오";

/// Everything the projection is built from: the reads the desktop bundle already holds, or the
/// same reads `load_live_status` makes for the MCP tool.
pub(super) struct LiveStatusFacts<'a> {
    pub(super) now: UtcTimestamp,
    pub(super) roster: &'a [LiveRosterRowDto],
    pub(super) roster_truncated: bool,
    /// The selected session, merged with its dashboard.
    pub(super) session: Option<&'a AutomationSessionView>,
    pub(super) gate: &'a GateModelDto,
    pub(super) emergency_latched: bool,
    /// The bundle's one live-send answer (`resolve_live_send`).
    pub(super) live_send: LiveSendStateDto,
    pub(super) trading_control: Option<&'a TradingControlStatus>,
    pub(super) live_order_control: Option<&'a LiveOrderControlResponse>,
    pub(super) realtime: Option<&'a RealtimeStatus>,
}

/// Project the LIVE status of `session_id`; without one, the account view: every LIVE session
/// in the roster is projected and the worst is returned, so a calm session cannot hide another
/// that needs attention.
///
/// # Errors
/// A failed session read, or an explicit `session_id` that is not among the account's newest
/// LIVE sessions (the desktop would silently show another session; a tool caller must not).
pub(in crate::mcp) async fn load_live_status(
    jobs: &JobService,
    session_id: Option<&AutomationSessionId>,
    trading_control: Option<&TradingControlStatus>,
    live_order_control: Option<&LiveOrderControlResponse>,
) -> Result<LiveStatusProjection, LabError> {
    let (sessions, roster_truncated) = jobs
        .automation_live_sessions(LIVEOPS_LIVE_SESSION_LIMIT)
        .await?;
    let control_live_send = live_send_status(live_order_control, trading_control);
    // Strategy names do not affect the ranking.
    let roster = build_live_roster(&sessions, &HashMap::new());
    let realtime = jobs.realtime_status();
    let account = AccountReads {
        now: UtcTimestamp::now(),
        roster: &roster,
        roster_truncated,
        control_live_send,
        trading_control,
        live_order_control,
        realtime: &realtime,
    };
    if let Some(wanted) = session_id {
        let row = roster
            .iter()
            .find(|row| &row.session.session_id == wanted)
            .ok_or_else(|| {
                LabError::InvalidConfig(format!(
                    "session {wanted} is not among the {LIVEOPS_LIVE_SESSION_LIMIT} newest LIVE sessions"
                ))
            })?;
        return Ok(project_row(jobs, &account, Some(row), true).await);
    }
    let default_id = select_active_roster_row(&roster, None).map(|row| &row.session.session_id);
    let mut worst: Option<(AccountKey, usize)> = None;
    // The winner's projection, kept only when it was built with its dashboard.
    let mut kept: Option<LiveStatusProjection> = None;
    for (index, row) in roster.iter().enumerate() {
        // A stopped session's band does not read readiness; its dashboard is read only if it wins.
        let read_dashboard = row.session.state != AutomationSessionState::Stopped;
        let projection = project_row(jobs, &account, Some(row), read_dashboard).await;
        let key = account_key(&projection, Some(&row.session.session_id) == default_id);
        if worst.is_none_or(|(best, _)| key < best) {
            worst = Some((key, index));
            kept = read_dashboard.then_some(projection);
        }
    }
    Ok(match (kept, worst) {
        (Some(projection), _) => projection,
        (None, Some((_, index))) => project_row(jobs, &account, roster.get(index), true).await,
        (None, None) => project_row(jobs, &account, None, false).await,
    })
}

type AccountKey = (bool, u8, bool);

/// Sort key for the account view, smallest is worst: an alert first, then the state's rank,
/// then the row the desktop would show by default.
const fn account_key(projection: &LiveStatusProjection, is_default: bool) -> AccountKey {
    (!projection.alert, account_rank(projection), !is_default)
}

/// How bad a status is for the account view, worst first; alert is compared before this.
const fn account_rank(projection: &LiveStatusProjection) -> u8 {
    match projection.state {
        LiveStatusState::EmergencyStopped => 0,
        LiveStatusState::AccountFeedDown => 1,
        LiveStatusState::NeedsReconciliation => 2,
        LiveStatusState::Paused if projection.alert => 3,
        LiveStatusState::Faulted => 4,
        LiveStatusState::StoppedHoldingRecord => 5,
        LiveStatusState::NeedsAttention => 6,
        LiveStatusState::Unknown => 7,
        LiveStatusState::EntryBlocked => 8,
        LiveStatusState::Paused
        | LiveStatusState::WindowEndedGuardingStop
        | LiveStatusState::OutsideWindow => 9,
        LiveStatusState::Running => 10,
        // Last: a finished session must never hide a session that is still running.
        LiveStatusState::NoSession | LiveStatusState::Stopped => 11,
    }
}

/// The account-wide reads every session's projection shares.
struct AccountReads<'a> {
    now: UtcTimestamp,
    roster: &'a [LiveRosterRowDto],
    roster_truncated: bool,
    control_live_send: LiveSendStatusDto,
    trading_control: Option<&'a TradingControlStatus>,
    live_order_control: Option<&'a LiveOrderControlResponse>,
    realtime: &'a RealtimeStatus,
}

/// Project one roster row (or no session) with its own dashboard, as the desktop would show it.
async fn project_row(
    jobs: &JobService,
    account: &AccountReads<'_>,
    row: Option<&LiveRosterRowDto>,
    read_dashboard: bool,
) -> LiveStatusProjection {
    let dashboard = match row {
        Some(row) if read_dashboard => match jobs
            .automation_operational_dashboard_typed(row.session.session_id.clone(), None)
            .await
        {
            Ok(dashboard) => Some(dashboard),
            // Without readiness the gate is unknown and the status says so.
            Err(error) => {
                tracing::warn!(
                    target: "backcraft::mcp::live_status",
                    event = "live_status_dashboard_unavailable",
                    session_id = %row.session.session_id,
                    %error,
                );
                None
            }
        },
        _ => None,
    };
    let session = row.map(|row| merge_session_with_dashboard(&row.session, dashboard.as_ref()));
    let live_send = resolve_live_send(
        account.control_live_send.clone(),
        session.as_ref(),
        dashboard
            .as_ref()
            .and_then(|dash| dash.entry_readiness.as_ref()),
    )
    .state;
    let gate = build_gate_model(
        session.as_ref(),
        dashboard.as_ref(),
        account.trading_control,
        account.live_order_control,
        Some(account.realtime),
    );
    let emergency_latched = is_emergency_latched(
        session.as_ref(),
        dashboard.as_ref(),
        account.trading_control,
        account.live_order_control,
    );
    project_with_amounts(
        &LiveStatusFacts {
            now: account.now,
            roster: account.roster,
            roster_truncated: account.roster_truncated,
            session: session.as_ref(),
            gate: &gate,
            emergency_latched,
            live_send,
            trading_control: account.trading_control,
            live_order_control: account.live_order_control,
            realtime: Some(account.realtime),
        },
        true,
    )
    .0
}

/// With the policy off, trading control reports admission blocked whatever its stored state
/// is, so it cannot vouch for a pause then.
fn order_admission_blocked(
    trading_control: Option<&TradingControlStatus>,
    live_order_control: Option<&LiveOrderControlResponse>,
) -> Option<bool> {
    match trading_control {
        Some(control) if control.state != TradingControlState::DisabledByConfig => {
            Some(control.order_admission_blocked)
        }
        _ => live_order_control.map(|control| control.order_admission_blocked),
    }
}

/// The desktop bundle's projection: no amounts in any sentence or in `amounts`.
#[cfg(test)]
pub(super) fn project_live_status(facts: &LiveStatusFacts<'_>) -> LiveStatusProjection {
    project_with_amounts(facts, false).0
}

/// The desktop bundle's live-status projection alongside its authoritative Rust
/// `PositionManagementDto`, computed from the single `derive_position_management` pass.
pub(super) fn project_live_status_with_management(
    facts: &LiveStatusFacts<'_>,
) -> (LiveStatusProjection, Option<super::PositionManagementDto>) {
    project_with_amounts(facts, false)
}

pub(super) fn position_holding_dto(session: &AutomationSessionView) -> super::PositionHoldingDto {
    management::position_holding_dto(session)
}

pub(super) fn hard_stop_runs_dto(
    state: AutomationSessionState,
    recovery_reason: Option<&str>,
) -> super::HardStopRunsDto {
    management::hard_stop_runs_dto(state, recovery_reason)
}

/// `disclose_amounts` is the `live_status` tool lane: the cause then names its amounts.
fn project_with_amounts(
    facts: &LiveStatusFacts<'_>,
    disclose_amounts: bool,
) -> (LiveStatusProjection, Option<super::PositionManagementDto>) {
    let session = facts.session;
    let order_control_available = facts
        .live_order_control
        .map(|control| control.live_order_control_available);
    let management = session.map(|value| {
        derive_position_management(&ManagementInputs {
            session: value,
            now: facts.now,
            live_send_enabled: match facts.live_send {
                LiveSendStateDto::On => Some(true),
                LiveSendStateDto::Off => Some(false),
                LiveSendStateDto::Unknown => None,
            },
            order_admission_blocked: order_admission_blocked(
                facts.trading_control,
                facts.live_order_control,
            ),
            emergency_latched: facts.emergency_latched,
            order_control_available,
        })
    });
    let ack = session.map_or(AckOffer::None, |value| derive_ack_offer(value, facts.now));
    let account_flow = session
        .and_then(|value| value.account_risk.as_ref())
        .and_then(|risk| risk.external_account_flow.as_ref());
    let roster = facts
        .roster
        .iter()
        .map(|row| &row.session)
        .collect::<Vec<_>>();
    let stop_only = session.is_some_and(|value| {
        facts
            .roster
            .iter()
            .find(|row| row.session.session_id == value.session_id)
            .is_some_and(|row| row.status_view.stop_only)
    });
    let can_resume = session.is_some_and(|value| {
        value
            .account_risk
            .as_ref()
            .is_some_and(|risk| risk.capabilities.can_resume)
    });
    let resumable = can_resume && !stop_only;
    let private_feed = facts.realtime.map(|status| &status.private);
    let band = derive_band(&BandInput {
        session,
        roster: &roster,
        gate: facts.gate,
        management: management.as_ref(),
        ack: &ack,
        account_flow,
        send_unknown: facts.live_send == LiveSendStateDto::Unknown,
        emergency_latched: facts.emergency_latched,
        private_feed,
        resumable,
        order_control_available,
        now: facts.now,
    });
    let holdings = session.map(|value| holdings(value, &roster, facts.roster_truncated));
    let mut cause = band.cause;
    let mut amounts = Vec::new();
    if disclose_amounts && let Some(value) = session {
        let found = collect_amounts(value.account_risk.as_ref(), holdings.as_ref());
        for sentence in found.sentences {
            cause = format!("{cause} · {sentence}");
        }
        amounts = found.values;
    }
    let projection = LiveStatusProjection {
        as_of_utc: facts.now,
        session_id: session.map(|value| value.session_id.clone()),
        market: session.map(|value| value.market.clone()),
        state: band.state,
        headline_ko: band.headline,
        cause_ko: cause,
        alert: band.alert,
        strategy_window: session.and_then(|value| strategy_window(value, facts.now)),
        next_action: band.action,
        holdings,
        detail_codes: detail_codes(
            facts.gate,
            session,
            management.as_ref(),
            &ack,
            account_flow,
            private_feed,
        ),
        amounts,
    };
    let management_dto = management
        .as_ref()
        .map(management::PositionManagement::to_dto);
    (projection, management_dto)
}

/* ---------- the ladder ---------- */

struct BandInput<'a> {
    session: Option<&'a AutomationSessionView>,
    roster: &'a [&'a AutomationSessionView],
    gate: &'a GateModelDto,
    management: Option<&'a PositionManagement>,
    ack: &'a AckOffer,
    account_flow: Option<&'a AutomationExternalAccountFlowProjection>,
    send_unknown: bool,
    emergency_latched: bool,
    /// `None` when the realtime status was never read: unknown, not down.
    private_feed: Option<&'a RealtimeFeedStatus>,
    /// Server capability `can_resume` and not the roster's `stop_only`.
    resumable: bool,
    order_control_available: Option<bool>,
    now: UtcTimestamp,
}

struct Band {
    state: LiveStatusState,
    headline: String,
    cause: String,
    action: LiveNextAction,
    alert: bool,
}

impl Band {
    fn new(state: LiveStatusState, headline: impl Into<String>, cause: impl Into<String>) -> Self {
        Self {
            state,
            headline: headline.into(),
            cause: cause.into(),
            action: no_action(LiveActionWho::None),
            alert: false,
        }
    }

    fn act(mut self, action: LiveNextAction) -> Self {
        self.action = action;
        self
    }

    fn who(mut self, who: LiveActionWho) -> Self {
        self.action = no_action(who);
        self
    }

    const fn alert(mut self, alert: bool) -> Self {
        self.alert = alert;
        self
    }
}

const fn no_action(who: LiveActionWho) -> LiveNextAction {
    LiveNextAction {
        id: LiveNextActionId::None,
        label_ko: String::new(),
        enabled: false,
        disabled_reason_ko: None,
        who,
        tool_hint: None,
        target_session_id: None,
    }
}

/// Re-reading is open to anyone who can read: the AI calls `live_status` again.
fn refresh_action(label: &str) -> LiveNextAction {
    LiveNextAction {
        id: LiveNextActionId::Refresh,
        label_ko: label.to_owned(),
        enabled: true,
        disabled_reason_ko: None,
        who: LiveActionWho::AiOrOwner,
        tool_hint: Some(TOOL_REFRESH.to_owned()),
        target_session_id: None,
    }
}

/// Restarting the private account connection is a desktop-only operator route.
fn restart_feed_action() -> LiveNextAction {
    LiveNextAction {
        id: LiveNextActionId::RestartAccountFeed,
        label_ko: "계좌 연결 다시 시작 (데스크톱)".to_owned(),
        enabled: true,
        disabled_reason_ko: None,
        who: LiveActionWho::OwnerDesktop,
        tool_hint: None,
        target_session_id: None,
    }
}

/// Releasing a position claim is a desktop-only operator route, never an MCP tool.
fn release_action(target: &AutomationSessionView) -> LiveNextAction {
    LiveNextAction {
        id: LiveNextActionId::Release,
        label_ko: "보유 기록 해제…".to_owned(),
        enabled: true,
        disabled_reason_ko: None,
        who: LiveActionWho::OwnerDesktop,
        tool_hint: None,
        target_session_id: Some(target.session_id.clone()),
    }
}

fn disabled_ack(session: &AutomationSessionView, reason: String) -> LiveNextAction {
    LiveNextAction {
        id: LiveNextActionId::Ack,
        label_ko: "입출금 인정…".to_owned(),
        enabled: false,
        disabled_reason_ko: Some(reason),
        who: LiveActionWho::OwnerDesktop,
        tool_hint: None,
        target_session_id: Some(session.session_id.clone()),
    }
}

/// Who may acknowledge, by the write the MCP tool itself refuses off-desktop: an outflow (KRW or
/// coin) lowers the loss reference, so only the desktop may acknowledge one.
fn ack_action(
    session: &AutomationSessionView,
    label: String,
    delta: SignedAmount,
    asset_deltas: &[AutomationAccountAssetDelta],
) -> LiveNextAction {
    let ai_allowed = RequestId::new("live-status-preview").is_ok_and(|request_id| {
        !AutomationSessionWrite::AcknowledgeAccountFlow {
            request_id,
            session_id: session.session_id.clone(),
            expected_sequence: session.sequence,
            expected_delta_krw: delta,
            confirmation: String::new(),
            expected_asset_deltas: asset_deltas.to_vec(),
        }
        .acknowledges_an_outflow()
    });
    LiveNextAction {
        id: LiveNextActionId::Ack,
        label_ko: label,
        enabled: true,
        disabled_reason_ko: None,
        who: if ai_allowed {
            LiveActionWho::AiOrOwner
        } else {
            LiveActionWho::OwnerDesktop
        },
        tool_hint: ai_allowed.then(|| TOOL_ACKNOWLEDGE.to_owned()),
        target_session_id: Some(session.session_id.clone()),
    }
}

/// Local MCP trading control may resume a session (`automation_session_write` allow-list).
fn resume_action(session: &AutomationSessionView, enabled: bool, reason: String) -> LiveNextAction {
    LiveNextAction {
        id: LiveNextActionId::Resume,
        label_ko: "세션 재개…".to_owned(),
        enabled,
        disabled_reason_ko: (!enabled).then_some(reason),
        who: LiveActionWho::AiOrOwner,
        tool_hint: Some(TOOL_RESUME.to_owned()),
        target_session_id: Some(session.session_id.clone()),
    }
}

/// Who can take the step a remedy names. A new session is started by the AI (the desktop never
/// starts one). A session resume and a trading-control resume are open to local MCP trading control
/// under the one gate every local control mutation shares (`access.rs` `require_trading_permission`:
/// local trading enabled and the `Control` role; `operator_approval.rs` asks the same). An
/// account difference of unknown direction, a release, a server setting or the exchange itself
/// is the owner's; the rest clears by itself.
const fn who_of(kind: RemedyKind) -> LiveActionWho {
    match kind {
        RemedyKind::NewSession => LiveActionWho::Ai,
        RemedyKind::ResumeSession | RemedyKind::ResumeTradingControl | RemedyKind::Refresh => {
            LiveActionWho::AiOrOwner
        }
        RemedyKind::WaitServer | RemedyKind::None => LiveActionWho::None,
        RemedyKind::AcknowledgeFlow
        | RemedyKind::ReleasePosition
        | RemedyKind::ServerSetting
        | RemedyKind::ExchangeManual => LiveActionWho::OwnerDesktop,
    }
}

/// A raw wire code (`LIVE_ACTIVATION_FEED_NOT_FRESH`, `RECOVERY:X_Y`): an uppercase run with an
/// underscore, the desktop's `[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+`.
pub(super) fn contains_raw_code(text: &str) -> bool {
    let bytes = text.as_bytes();
    let word = |byte: u8| byte.is_ascii_uppercase() || byte.is_ascii_digit();
    bytes.iter().enumerate().any(|(index, &byte)| {
        if byte != b'_' || !bytes.get(index + 1).is_some_and(|&next| word(next)) {
            return false;
        }
        bytes[..index]
            .iter()
            .rev()
            .take_while(|&&before| word(before))
            .any(u8::is_ascii_uppercase)
    })
}

fn plain(text: Option<&str>, fallback: &str) -> String {
    text.filter(|value| !value.is_empty() && !contains_raw_code(value))
        .unwrap_or(fallback)
        .to_owned()
}

/// `describe_recovery_reason` prints an unknown code as itself; the band names only known heads.
fn plain_recovery(management: Option<&PositionManagement>) -> Option<String> {
    let management = management?;
    let code = management.recovery_reason.as_deref()?;
    Some(if is_known_recovery_head(code) {
        plain(
            Some(describe_recovery_reason(code, management.order_control_available).as_str()),
            GENERIC_CAUSE,
        )
    } else {
        GENERIC_CAUSE.to_owned()
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outside {
    Ended,
    Pending,
}

/// Outside the strategy window the strategy neither enters nor exits; only the hard stop acts.
fn outside_window(session: &AutomationSessionView, now: UtcTimestamp) -> Option<Outside> {
    if session.active_until.is_some_and(|until| now > until) {
        return Some(Outside::Ended);
    }
    session
        .active_from
        .is_some_and(|from| now < from)
        .then_some(Outside::Pending)
}

fn strategy_window(
    session: &AutomationSessionView,
    now: UtcTimestamp,
) -> Option<LiveStrategyWindow> {
    (session.active_from.is_some() || session.active_until.is_some()).then(|| LiveStrategyWindow {
        active_from: session.active_from,
        active_until: session.active_until,
        ended: session.active_until.is_some_and(|until| now > until),
    })
}

fn releasable(session: &AutomationSessionView) -> bool {
    session.mode == AutomationSessionMode::Live
        && session.state == AutomationSessionState::Stopped
        && session
            .releasable_quantity
            .is_some_and(|quantity| quantity.get() > Decimal::ZERO)
}

fn base_asset(session: &AutomationSessionView) -> &str {
    session.market.base.code()
}

/// Sessions on this account that trade a coin the account differs in: where a shortfall is fixed.
fn shortfall_sessions<'a>(
    roster: &[&'a AutomationSessionView],
    active: Option<&AutomationSessionView>,
    account_flow: Option<&AutomationExternalAccountFlowProjection>,
) -> Vec<&'a AutomationSessionView> {
    let Some(active) = active else {
        return Vec::new();
    };
    let differing = account_flow
        .and_then(|flow| flow.unexplained.as_ref())
        .map(|unexplained| unexplained.asset_deltas.as_slice())
        .unwrap_or_default();
    roster
        .iter()
        .copied()
        .filter(|session| {
            session.account_identity == active.account_identity
                && session.mode == AutomationSessionMode::Live
                && differing
                    .iter()
                    .any(|asset| asset.currency == base_asset(session))
        })
        .collect()
}

struct ReleaseTarget<'a> {
    session: &'a AutomationSessionView,
    is_active: bool,
    others: usize,
}

/// The session whose recorded holding the release dialog can clear: the one that explains an
/// account shortfall first, then the one on screen, then any other STOPPED session on the same
/// account, so the step never depends on which row is selected.
fn pick_release_target<'a>(
    roster: &[&'a AutomationSessionView],
    active: Option<&'a AutomationSessionView>,
    account_flow: Option<&AutomationExternalAccountFlowProjection>,
) -> Option<ReleaseTarget<'a>> {
    let mut candidates: Vec<&AutomationSessionView> = Vec::new();
    let ordered = shortfall_sessions(roster, active, account_flow)
        .into_iter()
        .chain(active)
        .chain(roster.iter().copied().filter(|session| {
            active.is_none_or(|value| session.account_identity == value.account_identity)
        }));
    for session in ordered {
        if releasable(session)
            && !candidates
                .iter()
                .any(|seen| seen.session_id == session.session_id)
        {
            candidates.push(session);
        }
    }
    let first = *candidates.first()?;
    Some(ReleaseTarget {
        session: first,
        is_active: active.is_some_and(|value| value.session_id == first.session_id),
        others: candidates.len() - 1,
    })
}

/// The readiness cells that are not ok, by title only. `off` and `live` are states, not shortfalls.
fn short_cells(gate: &GateModelDto) -> Vec<&str> {
    gate.cells
        .iter()
        .filter(|cell| {
            matches!(
                cell.glyph,
                Some(
                    LiveOpsGlyphDto::Warn
                        | LiveOpsGlyphDto::Error
                        | LiveOpsGlyphDto::Unknown
                        | LiveOpsGlyphDto::Estop
                )
            )
        })
        .map(|cell| cell.title.as_str())
        .collect()
}

fn derive_band(input: &BandInput<'_>) -> Band {
    let mut band = ladder(input);
    // The "거래 제어" block sits under "자세히" once a session is on screen.
    if input.session.is_some() {
        band.cause =
            band.cause
                .replacen("\"거래 제어\" 블록", "\"자세히\"의 \"거래 제어\" 블록", 1);
    }
    band
}

/// A held or unknown holding: not reading calm, and pointing at Upbit.
fn exposed(management: Option<&PositionManagement>) -> bool {
    management.is_some_and(|value| matches!(value.position, Holding::Held | Holding::Unknown))
}

/// The Upbit tail, unless the server still sends the held position's hard stop.
fn needs_upbit_tail(management: Option<&PositionManagement>, exposed: bool) -> bool {
    exposed && !management.is_some_and(|value| value.protective_stop)
}

/// The store acknowledges through a `STOPPED` session only while no LIVE session on the account
/// is `RUNNING`, `PAUSED` or `NEEDS_RECONCILIATION` (`affected_sessions` empty); otherwise that
/// session's own row carries the step.
fn flow_acts_through_another(
    account_flow: Option<&AutomationExternalAccountFlowProjection>,
) -> bool {
    account_flow
        .and_then(|flow| flow.unexplained.as_ref())
        .and_then(|unexplained| unexplained.affected_sessions.as_ref())
        .is_some_and(|sessions| !sessions.is_empty())
}

fn with_exposed_tail(cause: String, exposed: bool) -> String {
    if exposed {
        format!("{cause} · {HELD_UNKNOWN_TAIL}")
    } else {
        cause
    }
}

fn unknown_band(input: &BandInput<'_>, cause: &str) -> Band {
    let cause = with_exposed_tail(cause.to_owned(), exposed(input.management));
    Band::new(
        LiveStatusState::Unknown,
        "상태를 확인하지 못했습니다",
        cause,
    )
    .act(refresh_action("새로고침"))
}

/// Priority, highest first, is a judgement and is deliberately fail-closed:
///  1. emergency stop: nothing is sent, not even a stop-loss;
///  2. no session at all;
///  3. a running, paused or held session whose private account feed is down;
///  4. an account difference or an unfinished reconciliation;
///  5. a paused session; 6. a faulted or awaiting-approval one;
///  7. a stopped session on the account that still has a holding recorded;
///  8. inside a RUNNING session: an unmanaged position, an unknown send switch or readiness,
///     a held position outside the window with no stop, a leftover holding record, entries
///     blocked, the window, and last normal operation.
#[expect(
    clippy::too_many_lines,
    reason = "the priority order is the contract; it reads top to bottom in one place"
)]
fn ladder(input: &BandInput<'_>) -> Band {
    let management = input.management;
    let held = management.is_some_and(|value| value.position == Holding::Held);
    let exposed = exposed(management);
    let release = pick_release_target(input.roster, input.session, input.account_flow);

    if input.emergency_latched {
        let tail = if held {
            format!(" · {PROTECT_NOW}")
        } else {
            String::new()
        };
        return Band::new(
            LiveStatusState::EmergencyStopped,
            "긴급 정지가 걸려 있습니다",
            format!(
                "새 주문은 물론 손절 주문도 나가지 않습니다. 상단 \"긴급 정지\" 창에서 사유를 적어 해제합니다{tail}"
            ),
        )
        .who(LiveActionWho::OwnerDesktop)
        .alert(exposed);
    }
    let Some(session) = input.session else {
        return release.map_or_else(
            || {
                Band::new(
                    LiveStatusState::NoSession,
                    "진행 중인 실투자 세션이 없습니다",
                    "전략은 AI 에이전트가 시작합니다. 이 화면에서는 세션을 만들거나 시작하지 않습니다. 계좌 전체의 주문 승인(거래 제어)은 세션이 없어도 아래 \"거래 제어\"에서 시작·재개·일시정지할 수 있습니다",
                )
                .who(LiveActionWho::Ai)
            },
            |target| stopped_holding(&target),
        );
    };

    let state = session.state;
    let operating = matches!(
        state,
        AutomationSessionState::Running
            | AutomationSessionState::Paused
            | AutomationSessionState::NeedsReconciliation
    );
    if operating
        && let Some(feed) = input
            .private_feed
            .filter(|feed| feed.state != RealtimeConnectionState::Ready)
    {
        return feed_down(input, feed, held, exposed);
    }

    let flow_elsewhere =
        state == AutomationSessionState::Stopped && flow_acts_through_another(input.account_flow);
    if state == AutomationSessionState::NeedsReconciliation
        || (*input.ack != AckOffer::None && !flow_elsewhere)
    {
        return reconciliation(input, session, release.as_ref(), exposed);
    }
    if state == AutomationSessionState::Paused {
        return paused(input, session, exposed);
    }
    if matches!(
        state,
        AutomationSessionState::Faulted | AutomationSessionState::BlockedApproval
    ) {
        let reason = if state == AutomationSessionState::Faulted {
            management.and_then(|value| value.reasons.first().map(|reason| value.sentence(reason)))
        } else {
            // A flat start that never happened still names why it did not start.
            management.map(|value| {
                value.sentence(&Reason {
                    code: ReasonCode::SessionBlockedApproval,
                    severity: Severity::Unmanaged,
                    detail: None,
                })
            })
        };
        let (kind, headline, step) = if state == AutomationSessionState::Faulted {
            (
                LiveStatusState::Faulted,
                "세션에 장애가 발생했습니다",
                "재개할 수 없고 중지만 가능합니다",
            )
        } else {
            (
                LiveStatusState::NeedsAttention,
                "세션이 시작되지 않았습니다",
                "이 세션은 재개할 수 없고 중지만 가능합니다. 새 세션을 시작하십시오",
            )
        };
        return Band::new(
            kind,
            headline,
            with_exposed_tail(
                format!(
                    "{} · {step}",
                    plain(reason.as_deref(), "이 세션은 새 주문을 내지 않습니다")
                ),
                exposed,
            ),
        )
        .who(LiveActionWho::Ai)
        .alert(exposed);
    }
    if state == AutomationSessionState::Stopped {
        return release.map_or_else(
            || {
                Band::new(
                    LiveStatusState::Stopped,
                    "세션이 종료되었습니다",
                    "이 세션은 새 주문을 내지 않습니다. 새 세션은 AI 에이전트가 시작합니다",
                )
                .who(LiveActionWho::Ai)
            },
            |target| stopped_holding(&target),
        );
    }

    // RUNNING from here on.
    if let Some(value) = management
        && matches!(
            value.status,
            ManagementStatus::Unmanaged | ManagementStatus::AtRisk
        )
    {
        let unmanaged = value.status == ManagementStatus::Unmanaged;
        let reason = value.reasons.first().map(|reason| value.sentence(reason));
        let tail = if held {
            format!(" · {PROTECT_NOW}")
        } else {
            String::new()
        };
        return Band::new(
            LiveStatusState::NeedsAttention,
            if unmanaged {
                "포지션이 관리되지 않고 있습니다"
            } else {
                "포지션 관리를 확신할 수 없습니다"
            },
            format!("{}{tail}", plain(reason.as_deref(), GENERIC_CAUSE)),
        )
        .who(LiveActionWho::OwnerDesktop)
        .alert(unmanaged);
    }
    if input.send_unknown {
        return unknown_band(
            input,
            "실주문 전송 스위치의 상태를 확인하지 못했습니다. 상단 칩의 값과 이 화면의 값이 같아질 때까지 기다리십시오",
        );
    }
    if input.gate.headline.glyph == LiveOpsGlyphDto::Unknown {
        return unknown_band(input, "신규 진입 준비 상태를 서버에서 아직 읽지 못했습니다");
    }
    // A coin that nothing protects is an alert and wins. A stopped session's leftover record
    // then outranks "entries blocked", the resting state that has no step of its own.
    let guarded = management.is_some_and(|value| {
        value.status == ManagementStatus::Managed && value.stop_loss == StopLoss::Armed
    });
    let outside = outside_window(session, input.now);
    if let Some(phase) = outside
        && held
        && !guarded
    {
        return outside_window_band(management, phase, held, guarded);
    }
    if let Some(target) = release {
        return stopped_holding(&target);
    }
    let buy_refusals = buy_refusals(session);
    if !input.gate.headline.can_enter || !buy_refusals.is_empty() {
        let mut raw = input.gate.headline.raw_reasons.clone();
        raw.extend(
            buy_refusals
                .iter()
                .map(|code| GateRawReasonDto::Code((*code).to_owned())),
        );
        let ladder = cause_ladder(&raw, input.order_control_available);
        let blocking = ladder
            .iter()
            .filter(|cause| cause.key != CONDITION_KEY)
            .collect::<Vec<_>>();
        if ladder.is_empty() || !blocking.is_empty() {
            return entry_blocked(blocking.first().copied(), held);
        }
    }
    if let Some(phase) = outside {
        return outside_window_band(management, phase, held, guarded);
    }
    let lead = if input.gate.headline.can_enter {
        "새 주문을 낼 준비가 모두 되어 있습니다"
    } else {
        "진입 조건이 맞지 않아 기다리는 중입니다"
    };
    let cause = if held {
        format!("{lead} · 보유 포지션을 세션이 확정 봉마다 지켜보고 있습니다")
    } else {
        lead.to_owned()
    };
    Band::new(LiveStatusState::Running, "정상 운용 중입니다", cause)
}

/// The private account feed is down: new orders wait for it. While the owner retries by
/// itself the cause says when; a terminal failure (ERROR, no retry) or a stopped lane needs a
/// person, and only an authentication failure points at the key and IP.
fn feed_down(input: &BandInput<'_>, feed: &RealtimeFeedStatus, held: bool, exposed: bool) -> Band {
    let reconnecting = matches!(
        feed.state,
        RealtimeConnectionState::Connecting | RealtimeConnectionState::Recovering
    ) || feed.retry.is_some();
    let terminal = feed.state == RealtimeConnectionState::Error && feed.retry.is_none();
    // Every failure code names an authentication failure.
    let authentication = terminal && feed.failure_code.is_some();
    let lane_stopped = matches!(
        feed.state,
        RealtimeConnectionState::Stopped | RealtimeConnectionState::Idle
    ) && feed.retry.is_none();
    let retry = match &feed.retry {
        Some(retry) => {
            let wait_ms = (retry.next_retry_at_utc.0 - input.now.0).num_milliseconds();
            let when = if wait_ms <= 0 {
                "곧".to_owned()
            } else {
                format!("약 {}초 뒤", (wait_ms + 999) / 1000)
            };
            format!(
                " · 자동으로 다시 연결하는 중입니다 ({}번째 시도, {when})",
                retry.attempt
            )
        }
        None if authentication => " · 자동으로 다시 연결하지 않습니다. 업비트 API 키와 허용 IP를 확인해 고친 뒤 데스크톱에서 계좌 연결을 다시 시작해야 합니다".to_owned(),
        None if terminal => " · 자동 재연결이 멈췄습니다. 연결 상태를 확인한 뒤 데스크톱에서 계좌 연결을 다시 시작해야 합니다".to_owned(),
        None if lane_stopped => " · 계좌 연결이 멈춰 있어 다시 읽어도 돌아오지 않습니다. 데스크톱에서 계좌 연결을 다시 시작해야 합니다".to_owned(),
        None => String::new(),
    };
    let held_tail = if held {
        " · 보유한 코인의 손절 주문이 나가는지 확인되지 않습니다"
    } else {
        ""
    };
    let band = Band::new(
        LiveStatusState::AccountFeedDown,
        if reconnecting {
            "계좌 실시간 연결을 다시 잇는 중입니다"
        } else {
            "계좌 실시간 연결이 끊겼습니다"
        },
        format!(
            "연결이 돌아올 때까지 새 주문은 막힙니다. 아래 잔고는 마지막으로 읽은 값입니다{retry}{held_tail}"
        ),
    )
    .alert(exposed);
    // A re-read does not reconnect the feed: a stopped lane needs the desktop restart, and
    // after an authentication failure the key or IP must be fixed first.
    if authentication {
        band.who(LiveActionWho::OwnerDesktop)
    } else if terminal || lane_stopped {
        band.act(restart_feed_action())
    } else {
        band.act(refresh_action("새로고침"))
    }
}

fn stopped_holding(target: &ReleaseTarget<'_>) -> Band {
    let market = target.session.market.code();
    let (headline, which) = if target.is_active {
        (
            format!("세션이 종료되었고 {market} 보유 기록이 남아 있습니다"),
            "이",
        )
    } else {
        (
            format!("종료된 {market} 세션에 보유 기록이 남아 있습니다"),
            "다른",
        )
    };
    let others = if target.others > 0 {
        format!(" · 같은 계좌에 {}개 세션이 더 있습니다", target.others)
    } else {
        String::new()
    };
    Band::new(
        LiveStatusState::StoppedHoldingRecord,
        headline,
        format!(
            "중지된 {which} 세션이 아직 코인을 보유한 것으로 기록되어 있습니다. 종료된 세션의 코인은 강제 손절이 지키지 않고 새 세션도 이어받지 않습니다. 업비트에서 팔거나 데스크톱에서 포지션 기록을 해제해야 같은 마켓에서 새 세션을 시작할 수 있습니다. 해제는 아무것도 팔지 않습니다{others}"
        ),
    )
    .act(release_action(target.session))
}

fn paused(input: &BandInput<'_>, session: &AutomationSessionView, exposed: bool) -> Band {
    let management = input.management;
    let recovery = plain_recovery(management);
    let unevaluated = management.and_then(PositionManagement::unevaluated_held_copy);
    let resumable = input.resumable;
    let short = short_cells(input.gate);
    let reason = if let Some(text) = &recovery {
        format!("복구 사유가 있어 재개할 수 없습니다 · {text}")
    } else if session.account_risk.is_none() {
        "손실 한도를 아직 읽지 못했습니다".to_owned()
    } else if short.is_empty() {
        "서버가 지금은 재개할 수 있다고 알리지 않았습니다".to_owned()
    } else {
        format!(
            "준비되지 않은 항목 {}개 · {}",
            short.len(),
            short.join(", ")
        )
    };
    Band::new(
        LiveStatusState::Paused,
        "세션이 일시정지되어 있습니다",
        with_exposed_tail(
            plain(
                unevaluated.as_deref().or(recovery.as_deref()),
                "판단과 신규 주문이 멈춰 있습니다",
            ),
            needs_upbit_tail(management, exposed),
        ),
    )
    .act(resume_action(session, resumable, reason))
    .alert(exposed)
}

fn reconciliation(
    input: &BandInput<'_>,
    session: &AutomationSessionView,
    release: Option<&ReleaseTarget<'_>>,
    exposed: bool,
) -> Band {
    let management = input.management;
    let flow_case = *input.ack != AckOffer::None
        || management
            .and_then(|value| value.recovery_reason.as_deref())
            .is_some_and(|code| code.starts_with("LIVE_ACCOUNT_FLOW"));
    let unevaluated = management.and_then(PositionManagement::unevaluated_held_copy);
    let stopped = session.state == AutomationSessionState::Stopped;
    let base = if flow_case {
        let currencies = input
            .account_flow
            .and_then(|flow| flow.unexplained.as_ref())
            .map(|unexplained| unexplained.differing_currencies.join(", "))
            .filter(|joined| !joined.is_empty())
            .map(|joined| format!(" · 차이 나는 통화 {joined}"))
            .unwrap_or_default();
        if stopped {
            format!(
                "실행 중·일시정지·대조 필요인 LIVE 세션이 없는데 계좌 잔고(원화 또는 코인)가 장부와 다릅니다{currencies} · 인정하지 않고 새 세션을 시작하면 첫 계좌 확인에서 대조 필요 상태로 멈출 수 있습니다 · 인정은 종료된 이 세션으로 하며, 인정해도 이 세션은 종료된 채로 남아 재개할 필요가 없습니다"
            )
        } else {
            format!("계좌 잔고(원화 또는 코인)가 장부와 다릅니다{currencies}")
        }
    } else {
        plain_recovery(management)
            .unwrap_or_else(|| "주문과 계좌의 대조가 끝나지 않았습니다".to_owned())
    };
    let combined = unevaluated.map_or_else(|| base.clone(), |text| format!("{base} · {text}"));
    let band = Band::new(
        LiveStatusState::NeedsReconciliation,
        match (flow_case, stopped) {
            (true, true) => "새 세션을 시작하기 전에 계좌와 장부의 차이를 인정해야 합니다",
            (true, false) => "계좌와 장부가 달라 대조가 필요합니다",
            (false, _) => "주문·계좌 대조가 필요합니다",
        },
        with_exposed_tail(
            plain(
                Some(combined.as_str()),
                "계좌와 주문의 대조가 끝나지 않았습니다",
            ),
            needs_upbit_tail(management, exposed),
        ),
    )
    .alert(exposed);
    // Only a session that trades a differing coin can settle a shortfall; any other holder
    // would be released for the wrong reason.
    let shortfall = matches!(input.ack, AckOffer::Blocked(reasons) if reasons.iter().any(|reason| reason.code == "NON_KRW_POSITION_SHORTFALL"));
    if shortfall
        && let Some(target) = release
        && shortfall_sessions(input.roster, input.session, input.account_flow)
            .iter()
            .any(|holder| holder.session_id == target.session.session_id)
    {
        let cause = format!(
            "{} · 부족분을 가진 세션의 보유 기록을 해제해야 합니다",
            band.cause
        );
        return Band { cause, ..band }.act(release_action(target.session));
    }
    match input.ack {
        AckOffer::Ready {
            direction,
            delta,
            asset_deltas,
        } => {
            let label = format!("{} 인정…", flow_word(*direction, !asset_deltas.is_empty()));
            band.act(ack_action(session, label, *delta, asset_deltas))
        }
        AckOffer::Stale => band.act(refresh_action("새로 불러온 뒤 인정")),
        AckOffer::Blocked(reasons) => band.act(disabled_ack(
            session,
            plain(
                reasons.first().map(|reason| reason.text.as_str()),
                "지금은 인정할 수 없습니다",
            ),
        )),
        AckOffer::NoAmount => band.act(disabled_ack(
            session,
            "인정할 차이 금액을 확인하지 못했습니다".to_owned(),
        )),
        AckOffer::Unverifiable(reason) => band.act(disabled_ack(
            session,
            plain(Some(reason), "지금은 인정할 수 없습니다"),
        )),
        AckOffer::None => {
            let who = management
                .and_then(PositionManagement::unevaluated_held_remedy)
                .map_or(LiveActionWho::None, |step| who_of(step.kind));
            band.who(who)
        }
    }
}

/// BUY refusals storage applies at admission that the readiness projection does not report
/// yet: a LIVE session with no bound capital allocation (`CAPITAL_ALLOCATION_REQUIRED`), or
/// one whose frozen risk lacks the hard stop or an entry book guard
/// (`LIVE_ENTRY_EXIT_GUARANTEE_MISSING`, an exit-only session). Sells and the hard stop are
/// still admitted for both.
pub(super) fn buy_refusals(session: &AutomationSessionView) -> Vec<&'static str> {
    if session.mode != AutomationSessionMode::Live {
        return Vec::new();
    }
    let risk = &session.risk;
    let unguarded = risk.hard_stop_loss_bps.is_none()
        || risk.max_orderbook_age_seconds.is_none()
        || risk.max_spread_bps.is_none()
        || risk.max_estimated_slippage_bps.is_none();
    let unallocated = session
        .account_risk
        .as_ref()
        .is_some_and(|account| account.capital_allocation.is_none());
    [
        (unguarded, "LIVE_ENTRY_EXIT_GUARANTEE_MISSING"),
        (unallocated, "CAPITAL_ALLOCATION_REQUIRED"),
    ]
    .into_iter()
    .filter_map(|(refused, code)| refused.then_some(code))
    .collect()
}

/// Block codes that refuse new entries only: a held position's exits and hard stop are still
/// admitted (`validate_shared_order_risk` skips the capital checks, the open-order count, and the
/// per-interval order limit for a risk-reducing order).
const ENTRY_ONLY_KEYS: &[&str] = &[
    "LIVE_ENTRY_EXIT_GUARANTEE_MISSING",
    "CAPITAL_ALLOCATION_REQUIRED",
    "CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK",
    "STRATEGY_LOSS_LIMIT_REACHED",
    "OPEN_ORDER_LIMIT_REACHED",
    "INTERVAL_ORDER_LIMIT_REACHED",
];

fn entry_blocked(cause: Option<&Cause>, held: bool) -> Band {
    let headline = "새 주문이 막혀 있습니다";
    let named = cause
        .filter(|value| value.known)
        .map(|value| plain(Some(value.label.as_str()), ""))
        .unwrap_or_default();
    let Some(cause) = cause.filter(|_| !named.is_empty()) else {
        return Band::new(LiveStatusState::EntryBlocked, headline, GENERIC_CAUSE);
    };
    let step = cause.remedy.short().map(str::to_owned).or_else(|| {
        (cause.remedy.kind == RemedyKind::None)
            .then(|| cause.remedy.description.clone())
            .flatten()
    });
    let mut text = match step.filter(|value| !contains_raw_code(value)) {
        Some(value) => format!("{named} · {value}"),
        None => named,
    };
    if held && ENTRY_ONLY_KEYS.contains(&cause.key.as_str()) {
        text.push_str(" · 보유 포지션의 청산과 강제 손절은 계속 승인됩니다");
    }
    // Enabling the send gate (`live_order_control` action="enable") is Desktop-only;
    // MCP control may inspect status/receipts or disable sending, never turn it ON.
    let send_gate_off = cause.key == "send_off"
        || (cause.key == "live_policy_off" && cause.remedy.kind != RemedyKind::ServerSetting);
    let who = if send_gate_off {
        LiveActionWho::OwnerDesktop
    } else {
        who_of(cause.remedy.kind)
    };
    Band::new(LiveStatusState::EntryBlocked, headline, text).who(who)
}

fn outside_window_band(
    management: Option<&PositionManagement>,
    phase: Outside,
    held: bool,
    guarded: bool,
) -> Band {
    let ended = phase == Outside::Ended;
    if held && !guarded {
        return Band::new(
            LiveStatusState::OutsideWindow,
            format!(
                "{} 보유한 코인을 지킬 손절이 없습니다",
                if ended {
                    "전략 시간이 끝났지만"
                } else {
                    "전략 시간 전이지만"
                }
            ),
            format!("전략은 더 사거나 팔지 않습니다 · {PROTECT_NOW}"),
        )
        .who(LiveActionWho::OwnerDesktop)
        .alert(true);
    }
    let headline = match (held, ended) {
        (true, true) => "전략 시간이 끝나 손절만 지키는 중입니다",
        (true, false) => "전략 시간 전이라 손절만 지키는 중입니다",
        (false, true) => "전략 시간이 끝났습니다",
        (false, false) => "전략 시간이 아직 시작되지 않았습니다",
    };
    let cause = if held {
        "전략은 더 사거나 팔지 않고, 설정된 강제 손절만 작동합니다".to_owned()
    } else if management.is_some_and(|value| value.position == Holding::None) {
        "새로 사지 않습니다. 보유한 코인도 없습니다".to_owned()
    } else {
        "새로 사지 않습니다. 보유 여부는 확인하지 못했습니다".to_owned()
    };
    let state = if ended && held {
        LiveStatusState::WindowEndedGuardingStop
    } else {
        LiveStatusState::OutsideWindow
    };
    Band::new(state, headline, cause)
}

/* ---------- facts beside the sentence ---------- */

/// What the account really holds of the market's base asset, and what the strategy bought:
/// the sum of `releasable_quantity` over the account's LIVE sessions on this market. Each is
/// `None` with a reason when it is not known; nothing is derived from the two.
fn holdings(
    session: &AutomationSessionView,
    roster: &[&AutomationSessionView],
    roster_truncated: bool,
) -> LiveHoldingsFacts {
    let symbol = base_asset(session).to_owned();
    let mut reasons = Vec::new();
    let account_total_quantity = match session.account_risk.as_ref().map(|risk| &risk.balance) {
        None => {
            reasons.push("계좌 잔고를 읽지 못했습니다");
            None
        }
        Some(balance) if balance.freshness != AutomationFreshness::Fresh => {
            reasons.push("계좌 잔고가 최신이 아닙니다");
            None
        }
        Some(balance) if balance.base_currency != symbol || balance.base_total.is_none() => {
            reasons.push("계좌 잔고에 이 코인의 수량이 없습니다");
            None
        }
        Some(balance) => balance.base_total,
    };
    let strategy_bought_quantity = if roster_truncated {
        reasons.push("세션 목록이 잘려 다른 세션의 수량이 빠졌을 수 있습니다");
        None
    } else {
        let mut seen = vec![session];
        seen.extend(roster.iter().copied().filter(|other| {
            other.session_id != session.session_id
                && other.account_identity == session.account_identity
                && other.market == session.market
        }));
        let quantities = seen
            .iter()
            .filter(|value| value.mode == AutomationSessionMode::Live)
            .map(|value| value.releasable_quantity.map(AssetQuantity::get))
            .collect::<Option<Vec<_>>>();
        let sum = quantities
            .and_then(|values| {
                values
                    .into_iter()
                    .try_fold(Decimal::ZERO, Decimal::checked_add)
            })
            .and_then(|sum| AssetQuantity::new(sum).ok());
        if sum.is_none() {
            reasons.push("전략이 산 수량을 알 수 없는 세션이 있습니다");
        }
        sum
    };
    LiveHoldingsFacts {
        symbol,
        account_total_quantity,
        strategy_bought_quantity,
        unavailable_reason: (!reasons.is_empty()).then(|| reasons.join(" · ")),
    }
}

/// Raw codes for the "details" disclosure: every code a sentence above was built from, so a
/// sentence that fell back to the generic cause still has its code here.
fn detail_codes(
    gate: &GateModelDto,
    session: Option<&AutomationSessionView>,
    management: Option<&PositionManagement>,
    ack: &AckOffer,
    account_flow: Option<&AutomationExternalAccountFlowProjection>,
    private_feed: Option<&RealtimeFeedStatus>,
) -> Vec<String> {
    let mut codes = Vec::new();
    let mut push = |code: String| {
        if !code.is_empty() && !codes.contains(&code) {
            codes.push(code);
        }
    };
    if let Some(reason) = session.and_then(|value| value.recovery_reason.clone()) {
        push(format!("RECOVERY:{reason}"));
    }
    for code in session.map(buy_refusals).unwrap_or_default() {
        push(code.to_owned());
    }
    for reason in &gate.headline.raw_reasons {
        push(normalize(reason).0);
    }
    for reason in management
        .map(|value| value.reasons.as_slice())
        .unwrap_or_default()
    {
        push(match &reason.detail {
            Some(detail) => format!("{}:{detail}", reason.code.as_str()),
            None => reason.code.as_str().to_owned(),
        });
    }
    if let AckOffer::Blocked(reasons) = ack {
        for reason in reasons {
            push(reason.code.clone());
        }
    }
    for code in account_flow
        .and_then(|flow| flow.unexplained.as_ref())
        .map(|unexplained| unexplained.blocked_reasons.as_slice())
        .unwrap_or_default()
    {
        push(code.clone());
    }
    if let Some(code) = private_feed
        .and_then(|feed| feed.failure_code)
        .and_then(|code| serde_json::to_value(code).ok())
        .and_then(|value| value.as_str().map(str::to_owned))
    {
        push(format!("PRIVATE_FEED:{code}"));
    }
    codes
}
