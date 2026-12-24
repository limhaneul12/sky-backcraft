//! "Is the held position being managed right now, and if not, why", the recovery-reason copy and
//! the typed remedy every next step is rendered from. Server port of the desktop's
//! `lib/liveops/position/*` and `remedy.ts`, limited to what the status ladder reads.
//!
//! Governing rule: a false "managed" or a false "flat" is the dangerous failure. Anything
//! unknown, unrecognised or not fresh degrades to at-risk or unmanaged, never to calm.

use crate::contracts::{
    AutomationFreshness, AutomationSessionMode, AutomationSessionState, AutomationSessionView,
    UtcTimestamp,
};
use rust_decimal::Decimal;

/// What the operator may be told to do. The sentence is rendered from the kind and a
/// description of the condition, so a reworded description cannot turn into another step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RemedyKind {
    None,
    Refresh,
    WaitServer,
    ResumeSession,
    ResumeTradingControl,
    AcknowledgeFlow,
    ReleasePosition,
    ServerSetting,
    NewSession,
    ExchangeManual,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Remedy {
    pub(super) kind: RemedyKind,
    pub(super) description: Option<String>,
}

impl Remedy {
    pub(super) fn new(kind: RemedyKind, description: impl Into<String>) -> Self {
        Self {
            kind,
            description: Some(description.into()),
        }
    }

    pub(super) const fn bare(kind: RemedyKind) -> Self {
        Self {
            kind,
            description: None,
        }
    }

    /// The step alone, in one short phrase; a function of the kind only.
    pub(super) const fn short(&self) -> Option<&'static str> {
        match self.kind {
            RemedyKind::None => None,
            RemedyKind::Refresh => Some("새로 불러와야 합니다"),
            RemedyKind::WaitServer => Some("서버가 조건을 확인하면 풀립니다"),
            RemedyKind::ResumeSession => Some("세션을 직접 재개해야 합니다"),
            RemedyKind::ResumeTradingControl => {
                Some("\"거래 제어\" 블록에서 거래 제어를 시작하거나 재개해야 합니다")
            }
            RemedyKind::AcknowledgeFlow => Some("원화와 코인의 외부 변동은 인정할 수 있습니다"),
            RemedyKind::ReleasePosition => {
                Some("세션을 종료한 뒤 그 세션의 보유 기록을 해제해야 합니다")
            }
            RemedyKind::ServerSetting => Some("서버 시작 설정이 바뀌어야 합니다"),
            RemedyKind::NewSession => Some("재개할 수 없어 중지한 뒤 새 세션이 필요합니다"),
            RemedyKind::ExchangeManual => Some("보유 포지션은 업비트에서 직접 처리해야 합니다"),
        }
    }

    const fn kind_sentence(&self) -> Option<&'static str> {
        match self.kind {
            RemedyKind::None => None,
            RemedyKind::Refresh => Some("새로 불러오면 최신 상태가 반영됩니다"),
            RemedyKind::WaitServer => Some("이 앱에서 할 일은 없습니다"),
            RemedyKind::ResumeSession => Some("세션은 직접 재개해야 합니다"),
            RemedyKind::ResumeTradingControl => Some(
                "거래 제어가 실행 중이 아니면 실투자 화면의 \"거래 제어\" 블록에서 시작하거나 재개해야 합니다. 그 블록은 방금 읽은 상태가 허용할 때만 조작을 제공합니다",
            ),
            RemedyKind::AcknowledgeFlow => Some(
                "원화와 코인의 외부 변동은 인정할 수 있습니다. 풀린 뒤에도 세션은 직접 재개해야 합니다",
            ),
            RemedyKind::ReleasePosition => Some(
                "그 세션을 먼저 종료한 뒤, 그 세션의 보유 기록을 해제해야 합니다. 해제는 아무것도 팔지 않고, 되돌릴 수 없습니다",
            ),
            RemedyKind::ServerSetting => Some(
                "이 값은 서버 시작 설정(--live-order-control)이고 서버를 다시 시작해야 바뀝니다. 패키지 앱은 Upbit API 키가 연결되어 있을 때 이 설정으로 서버를 시작합니다",
            ),
            RemedyKind::NewSession => Some(
                "중지하십시오. 이 세션이 산 코인이 남아 있으면 먼저 업비트에서 팔거나 데스크톱에서 포지션 기록을 해제한 뒤 새 세션을 시작하십시오. 새 세션은 기존 포지션을 이어받지 않습니다. 시작은 그 계좌·마켓에 실행 중·일시정지·대조 필요 세션이 없고, 코인을 보유한 종료된 세션도 없을 때만 받아들여집니다",
            ),
            RemedyKind::ExchangeManual => {
                Some("보유 포지션은 업비트에서 직접 확인하고 처리해야 합니다")
            }
        }
    }

    /// The description, then the kind's fixed sentence; `None` when there is neither.
    pub(super) fn render(&self) -> Option<String> {
        let parts = [self.description.as_deref(), self.kind_sentence()]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        (!parts.is_empty()).then(|| parts.join(". "))
    }
}

/// What is true of the emergency latch, stated wherever a block says it is set.
pub(super) const EMERGENCY_CLEAR_FACT: &str = "긴급 정지는 \"긴급 정지\" 창에서 사유를 적어 해제할 수 있습니다. 해제해도 거래 제어는 일시정지, 실주문 전송은 꺼진 채로 남습니다";
pub(super) const SEND_OFF_LABEL: &str = "실주문 전송이 꺼져 있습니다";
pub(super) const SEND_OFF_STEP: &str = "전송을 켜면 해제됩니다";
/// The one thing that protects the position while management is lost.
pub(super) const PROTECT_NOW: &str =
    "먼저 업비트에서 보유 수량을 확인하고 직접 청산할지 판단하십시오";

/* ---------- recovery reasons ---------- */

const RECOVERY_REASON_KO: &[(&str, &str)] = &[
    (
        "MISSING_FINALIZED_CANDLE_GAP",
        "확정 봉이 중간에 비어 있고 거래 없는 분을 확인하지 못했습니다",
    ),
    (
        "FIRST_POST_START_CANDLE_MISSING",
        "시작 후 첫 확정 봉이 없고 거래 없는 분을 확인하지 못했습니다",
    ),
    (
        "CANDLE_BACKLOG_EXCEEDS_FEED_PAGE",
        "앱이 오래 멈춰 있어 밀린 봉이 한 번에 읽을 수 있는 양을 넘었습니다",
    ),
    (
        "SOURCE_COVERAGE_GAP",
        "정책이 보는 다른 봉·종목의 데이터가 한 번에 읽을 수 있는 양보다 많이 비었습니다",
    ),
    (
        "PROVIDER_ABSENCE_PROOF_CONTRADICTED",
        "거래소의 \"거래 없음\" 확인이 실제 봉과 모순됩니다",
    ),
    (
        "PROVIDER_ABSENCE_EVIDENCE_CORRUPT",
        "\"거래 없음\" 확인 증거가 손상되었습니다",
    ),
    (
        "PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT",
        "\"거래 없음\" 확인 증거가 허용 크기를 넘었습니다",
    ),
    (
        "PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED",
        "\"거래 없음\" 확인 증거의 시각이 미래입니다",
    ),
    (
        "PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT",
        "거래소의 \"거래 없음\" 확인이 제한 시간 안에 오지 않았습니다",
    ),
    (
        "AWAITING_PROVIDER_ABSENCE_CONFIRMATION",
        "거래소의 거래 없는 분 확인을 기다리는 중입니다",
    ),
    (
        "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK",
        "재시작 뒤 계좌·주문 대조가 끝나지 않았습니다",
    ),
    (
        "ORDER_READBACK_REQUIRED",
        "주문 상태를 읽지 못해 대조가 필요합니다",
    ),
    (
        "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION",
        "계좌 자금 흐름이 세션 기록과 달라 대조가 필요합니다",
    ),
    (
        "LIVE_TRADING_DISABLED",
        "이 서버에서 실주문 실행이 허용되어 있지 않아 세션이 멈췄습니다",
    ),
    (
        "LIVE_GRANT_INACTIVE",
        "거래 제어가 실행 중이 아니어서 시작되지 않았습니다",
    ),
];

/// Gap and evidence reasons the store will not resume.
const NOT_RESUMABLE_RECOVERY: &[&str] = &[
    "MISSING_FINALIZED_CANDLE_GAP",
    "FIRST_POST_START_CANDLE_MISSING",
    "CANDLE_BACKLOG_EXCEEDS_FEED_PAGE",
    "SOURCE_COVERAGE_GAP",
    "PROVIDER_ABSENCE_PROOF_CONTRADICTED",
    "PROVIDER_ABSENCE_EVIDENCE_CORRUPT",
    "PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT",
    "PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED",
    "PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT",
];

const RESTART_CONDITIONS: &str = "거래 제어가 실행 중이고 서버가 실주문 실행을 허용하며, 잔고·시세가 최신이고 미확정 주문과 자금 흐름 불일치가 없어야 합니다";

pub(super) fn recovery_head(code: &str) -> &str {
    code.split(':').next().unwrap_or(code)
}

pub(super) fn is_known_recovery_head(code: &str) -> bool {
    let head = recovery_head(code);
    RECOVERY_REASON_KO.iter().any(|(known, _)| *known == head)
}

/// One sentence for a `recovery_reason`; an unknown code is shown raw (the band's raw-code
/// guard then replaces the sentence).
pub(super) fn describe_recovery_reason(
    code: &str,
    order_control_available: Option<bool>,
) -> String {
    let head = recovery_head(code);
    if head == "LIVE_TRADING_DISABLED" && order_control_available == Some(true) {
        return format!("{SEND_OFF_LABEL}. 세션이 멈췄습니다");
    }
    RECOVERY_REASON_KO
        .iter()
        .find(|(known, _)| *known == head)
        .map_or_else(
            || format!("알 수 없는 복구 사유입니다 ({code})"),
            |(_, text)| (*text).to_owned(),
        )
}

pub(super) fn recovery_remedy(
    code: Option<&str>,
    state: Option<AutomationSessionState>,
    order_control_available: Option<bool>,
) -> Remedy {
    let Some(code) = code else {
        return Remedy::new(
            RemedyKind::None,
            "복구 사유가 기록되지 않았습니다. 세션 상태를 확인하십시오",
        );
    };
    let head = recovery_head(code);
    if NOT_RESUMABLE_RECOVERY.contains(&head) {
        return Remedy::new(RemedyKind::NewSession, "이 세션은 재개할 수 없습니다");
    }
    match head {
        "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK" => match state {
            // STOPPED is terminal: storage accepts a resume only from PAUSED.
            Some(AutomationSessionState::Stopped) => {
                Remedy::new(RemedyKind::NewSession, "이 세션은 재개할 수 없습니다")
            }
            Some(AutomationSessionState::Paused) => Remedy::new(
                RemedyKind::ResumeSession,
                format!(
                    "재시작 뒤 거래 제어는 실행 중으로 남지 않습니다. 복구 사유가 풀리려면 {RESTART_CONDITIONS}. 사유가 풀려도 일시정지였던 세션은 일시정지로 남습니다"
                ),
            ),
            _ => Remedy::new(
                RemedyKind::ResumeTradingControl,
                format!(
                    "재시작 뒤 거래 제어는 실행 중으로 남지 않습니다. 서버가 세션을 RUNNING으로 되돌리려면 {RESTART_CONDITIONS}"
                ),
            ),
        },
        "ORDER_READBACK_REQUIRED" => Remedy::new(
            RemedyKind::WaitServer,
            "주문 대조가 끝나면 서버가 풀어 줍니다. 계좌의 모든 주문이 종료되고, 거래 제어가 실행 중이며, 잔고·시세가 최신이어야 합니다",
        ),
        "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION" => Remedy::new(
            RemedyKind::AcknowledgeFlow,
            "계좌 잔고(원화 또는 코인)가 장부와 다릅니다",
        ),
        "LIVE_TRADING_DISABLED" => {
            if order_control_available == Some(true) {
                Remedy::new(
                    RemedyKind::None,
                    format!("이 세션은 재개할 수 없습니다. {SEND_OFF_STEP}"),
                )
            } else {
                Remedy::new(
                    RemedyKind::ServerSetting,
                    "이 세션은 재개할 수 없습니다. 서버가 실주문 실행을 허용하지 않아 멈췄습니다",
                )
            }
        }
        "LIVE_GRANT_INACTIVE" => Remedy::new(
            RemedyKind::NewSession,
            "이 세션은 재개할 수 없고 중지만 가능합니다. 새 세션을 시작하십시오. 새 LIVE 세션은 거래 제어가 실행 중이고 서버가 실주문 실행을 허용하며 긴급 정지가 없을 때만 시작됩니다",
        ),
        "AWAITING_PROVIDER_ABSENCE_CONFIRMATION" => Remedy::new(
            RemedyKind::WaitServer,
            "거래소의 거래 없는 분 확인을 기다리는 중이며, 허용 시간을 넘기면 세션이 복구 상태로 바뀝니다",
        ),
        _ => Remedy::new(
            RemedyKind::None,
            "이 앱이 해석하지 못하는 복구 사유입니다. 세션 상태와 서버 로그를 확인하십시오",
        ),
    }
}

/* ---------- position management ---------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ManagementStatus {
    Managed,
    Unmanaged,
    AtRisk,
    Flat,
}

/// Whether the account holds the session's base asset. `Unknown` is its own answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Holding {
    Held,
    None,
    Unknown,
}

/// `None` is a legitimate configuration; `Unknown` is never read as armed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopLoss {
    Armed,
    None,
    Inactive,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Severity {
    Unmanaged,
    AtRisk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReasonCode {
    SessionRecovery,
    SessionPaused,
    SessionStopped,
    SessionBlockedApproval,
    SessionFaulted,
    LivePolicyOff,
    SendSwitchOff,
    SendSwitchUnknown,
    AdmissionPaused,
    AdmissionUnknown,
    EmergencyLatched,
    LiveGrantInactive,
    ExitOrdersBlocked,
    UnresolvedOrder,
    BalanceNotFresh,
    FeedNotFresh,
    AdmissionUnrecognised,
    CandleStale,
    NoFinalizedCandle,
    PositionUnknown,
    StopLossNotArmed,
}

impl ReasonCode {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::SessionRecovery => "SESSION_RECOVERY",
            Self::SessionPaused => "SESSION_PAUSED",
            Self::SessionStopped => "SESSION_STOPPED",
            Self::SessionBlockedApproval => "SESSION_BLOCKED_APPROVAL",
            Self::SessionFaulted => "SESSION_FAULTED",
            Self::LivePolicyOff => "LIVE_POLICY_OFF",
            Self::SendSwitchOff => "SEND_SWITCH_OFF",
            Self::SendSwitchUnknown => "SEND_SWITCH_UNKNOWN",
            Self::AdmissionPaused => "ADMISSION_PAUSED",
            Self::AdmissionUnknown => "ADMISSION_UNKNOWN",
            Self::EmergencyLatched => "EMERGENCY_LATCHED",
            Self::LiveGrantInactive => "LIVE_GRANT_INACTIVE",
            Self::ExitOrdersBlocked => "EXIT_ORDERS_BLOCKED",
            Self::UnresolvedOrder => "UNRESOLVED_ORDER",
            Self::BalanceNotFresh => "BALANCE_NOT_FRESH",
            Self::FeedNotFresh => "FEED_NOT_FRESH",
            Self::AdmissionUnrecognised => "ADMISSION_UNRECOGNISED",
            Self::CandleStale => "CANDLE_STALE",
            Self::NoFinalizedCandle => "NO_FINALIZED_CANDLE",
            Self::PositionUnknown => "POSITION_UNKNOWN",
            Self::StopLossNotArmed => "STOP_LOSS_NOT_ARMED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reason {
    pub(super) code: ReasonCode,
    pub(super) severity: Severity,
    /// Raw wire value or freshness level the sentence shows as given.
    pub(super) detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PositionManagement {
    pub(super) status: ManagementStatus,
    pub(super) position: Holding,
    /// Most severe first. Empty for `Managed` and `Flat`.
    pub(super) reasons: Vec<Reason>,
    pub(super) stop_loss: StopLoss,
    pub(super) max_feed_age_seconds: i64,
    pub(super) last_finalized_age_seconds: Option<i64>,
    pub(super) last_finalized_candle_at: Option<UtcTimestamp>,
    pub(super) recovery_reason: Option<String>,
    pub(super) session_state: AutomationSessionState,
    /// `capabilities.can_resume`; `None` when the projection is absent.
    pub(super) can_resume: Option<bool>,
    pub(super) order_control_available: Option<bool>,
    /// A held position outside RUNNING whose hard stop the server still sends
    /// (`protective_exit.rs`): see [`protective_stop_active`].
    pub(super) protective_stop: bool,
}

impl PositionManagement {
    pub(super) fn to_dto(&self) -> super::super::PositionManagementDto {
        super::super::PositionManagementDto {
            status: match self.status {
                ManagementStatus::Managed => super::super::PositionManagementStatusDto::Managed,
                ManagementStatus::Unmanaged => super::super::PositionManagementStatusDto::Unmanaged,
                ManagementStatus::AtRisk => super::super::PositionManagementStatusDto::AtRisk,
                ManagementStatus::Flat => super::super::PositionManagementStatusDto::Flat,
            },
            position: holding_to_dto(self.position),
            reasons: self
                .reasons
                .iter()
                .map(|reason| super::super::PositionManagementReasonDto {
                    code: reason.code.as_str().to_owned(),
                    severity: match reason.severity {
                        Severity::Unmanaged => super::super::PositionReasonSeverityDto::Unmanaged,
                        Severity::AtRisk => super::super::PositionReasonSeverityDto::AtRisk,
                    },
                    detail: reason.detail.clone(),
                })
                .collect(),
            stop_loss: match self.stop_loss {
                StopLoss::Armed => super::super::StopLossStateDto::Armed,
                StopLoss::None => super::super::StopLossStateDto::None,
                StopLoss::Inactive => super::super::StopLossStateDto::Inactive,
                StopLoss::Unknown => super::super::StopLossStateDto::Unknown,
            },
            protective_stop: self.protective_stop,
            max_feed_age_seconds: self.max_feed_age_seconds,
            last_finalized_age_seconds: self.last_finalized_age_seconds,
            last_finalized_candle_at: self.last_finalized_candle_at,
            recovery_reason: self.recovery_reason.clone(),
            session_state: self.session_state,
            can_resume: self.can_resume,
            order_control_available: self.order_control_available,
        }
    }
}

const fn holding_to_dto(holding: Holding) -> super::super::PositionHoldingDto {
    match holding {
        Holding::Held => super::super::PositionHoldingDto::Held,
        Holding::None => super::super::PositionHoldingDto::None,
        Holding::Unknown => super::super::PositionHoldingDto::Unknown,
    }
}

pub(super) fn position_holding_dto(
    session: &AutomationSessionView,
) -> super::super::PositionHoldingDto {
    holding_to_dto(position_holding(session))
}

pub(super) fn hard_stop_runs_dto(
    state: AutomationSessionState,
    recovery_reason: Option<&str>,
) -> super::super::HardStopRunsDto {
    let head = recovery_reason.map(recovery_head);
    if matches!(
        head,
        Some("ORDER_READBACK_REQUIRED" | "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK")
    ) {
        return super::super::HardStopRunsDto::DoesNotRun;
    }
    if head == Some("LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION") {
        return if matches!(
            state,
            AutomationSessionState::Running
                | AutomationSessionState::Paused
                | AutomationSessionState::NeedsReconciliation
        ) {
            super::super::HardStopRunsDto::Runs
        } else {
            super::super::HardStopRunsDto::Unknown
        };
    }
    if matches!(
        state,
        AutomationSessionState::Running | AutomationSessionState::Paused
    ) && head.is_none()
    {
        super::super::HardStopRunsDto::Runs
    } else {
        super::super::HardStopRunsDto::Unknown
    }
}

/// The shared control reads; `None` means the control did not say, never off.
pub(super) struct ManagementInputs<'a> {
    pub(super) session: &'a AutomationSessionView,
    pub(super) now: UtcTimestamp,
    pub(super) live_send_enabled: Option<bool>,
    pub(super) order_admission_blocked: Option<bool>,
    pub(super) emergency_latched: bool,
    pub(super) order_control_available: Option<bool>,
}

const LOSS_VALUE_REASONS: &[&str] = &[
    "DAILY_LOSS_LIMIT_REACHED",
    "DAILY_LOSS_UNKNOWN",
    "DAILY_START_BASELINE_MISSING",
    "DAILY_START_BASELINE_BLOCKED",
    "LIVE_ACTIVATION_LOSS_LIMIT_REACHED",
    "LIVE_ACTIVATION_REFERENCE_MISSING",
    "LIVE_ACTIVATION_REFERENCE_MARKS_PENDING",
    "LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH",
    "LIVE_ACTIVATION_CURRENT_MARK_UNSUPPORTED",
];

/// Loss-reference reasons that only describe the loss value: exits stay admitted for them
/// while the balance is fresh (the backend's waiver in `exit_risk.rs`).
fn is_loss_value_code(code: &str) -> bool {
    LOSS_VALUE_REASONS.contains(&code) || code.starts_with("BASELINE:")
}

const ACCOUNT_FLOW_FENCE: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";

/// The protective stop's own loss waiver (`protective_exit::loss_block_waived`): a RUNNING
/// exit's loss-value waiver, stale current mark included, and the flow divergence.
fn protective_loss_waived(codes: &[String]) -> bool {
    !codes.is_empty()
        && codes
            .iter()
            .all(|code| code == "LIVE_ACCOUNT_FLOW_UNRECONCILED" || is_loss_value_code(code))
}

/// Whether the server still sends this session's hard stop although the session is not
/// RUNNING (`protective_exit.rs`): a LIVE session `PAUSED` with no recovery reason, or `PAUSED`
/// or `NEEDS_RECONCILIATION` under the account-flow fence, holding coin with an armed stop, and
/// nothing else that refuses the stop's sell (any other reason here, a loss block the stop does
/// not waive, a base-coin shortfall). Fail closed: anything unrecognised reads as no stop.
fn protective_stop_active(
    session: &AutomationSessionView,
    recovery_reason: Option<&str>,
    reasons: &[Reason],
    loss_codes: &[String],
    loss_blocked_without_reason: bool,
    position: Holding,
    stop_loss: StopLoss,
) -> bool {
    let in_scope = session.mode == AutomationSessionMode::Live
        && matches!(
            (session.state, recovery_reason),
            (
                AutomationSessionState::Paused | AutomationSessionState::NeedsReconciliation,
                Some(ACCOUNT_FLOW_FENCE)
            ) | (AutomationSessionState::Paused, None)
        );
    let loss_ok = if loss_codes.is_empty() {
        !loss_blocked_without_reason
    } else {
        protective_loss_waived(loss_codes)
    };
    // It sells exactly the session's own coins and refuses when the venue holds fewer.
    let base = session.market.base.code();
    let shortfall = session
        .account_risk
        .as_ref()
        .and_then(|risk| risk.external_account_flow.as_ref())
        .and_then(|flow| flow.unexplained.as_ref())
        .is_some_and(|unexplained| {
            unexplained
                .asset_deltas
                .iter()
                .any(|asset| asset.currency == base && asset.delta.get() < Decimal::ZERO)
                || unexplained
                    .blocked_reasons
                    .iter()
                    .any(|code| code == "NON_KRW_POSITION_SHORTFALL")
        });
    in_scope
        && position == Holding::Held
        && stop_loss == StopLoss::Armed
        && loss_ok
        && !shortfall
        && reasons.iter().all(|reason| {
            matches!(
                reason.code,
                ReasonCode::SessionPaused | ReasonCode::SessionRecovery
            ) || (reason.code == ReasonCode::ExitOrdersBlocked && loss_ok)
        })
}

/// A freshness level below FRESH. `Unrecognised` is a level this build cannot name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Delayed,
    Stale,
    Unavailable,
    Unrecognised,
}

impl Level {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Delayed => "DELAYED",
            Self::Stale => "STALE",
            Self::Unavailable => "UNAVAILABLE",
            Self::Unrecognised => "UNRECOGNISED",
        }
    }

    const fn from_freshness(freshness: AutomationFreshness) -> Option<Self> {
        match freshness {
            AutomationFreshness::Fresh => None,
            AutomationFreshness::Delayed => Some(Self::Delayed),
            AutomationFreshness::Stale => Some(Self::Stale),
            AutomationFreshness::Unavailable => Some(Self::Unavailable),
        }
    }

    /// The backend writes the Rust `Debug` name after the colon: `Delayed`, `Stale`...
    fn from_code_suffix(code: &str) -> Option<Self> {
        let suffix = code.split_once(':').map_or(code, |(_, rest)| rest);
        match suffix.to_ascii_uppercase().as_str() {
            "FRESH" => None,
            "DELAYED" => Some(Self::Delayed),
            "STALE" => Some(Self::Stale),
            "UNAVAILABLE" => Some(Self::Unavailable),
            _ => Some(Self::Unrecognised),
        }
    }

    /// DELAYED normally recovers on the next read; everything else is a standing refusal.
    const fn severity(self) -> Severity {
        match self {
            Self::Delayed => Severity::AtRisk,
            Self::Stale | Self::Unavailable | Self::Unrecognised => Severity::Unmanaged,
        }
    }

    fn worst(levels: &[Self]) -> Option<Self> {
        [
            Self::Unrecognised,
            Self::Unavailable,
            Self::Stale,
            Self::Delayed,
        ]
        .into_iter()
        .find(|level| levels.contains(level))
    }
}

/// Collects reasons once per code+detail, keeping the first.
#[derive(Default)]
struct ReasonSet(Vec<Reason>);

impl ReasonSet {
    fn add(&mut self, code: ReasonCode, severity: Severity, detail: Option<String>) {
        if self
            .0
            .iter()
            .any(|reason| reason.code == code && reason.detail == detail)
        {
            return;
        }
        self.0.push(Reason {
            code,
            severity,
            detail,
        });
    }
}

/// Whether the account holds the asset, from the balance projection only. Flat needs a zero
/// balance the backend calls FRESH; a zero from a late balance may predate a fill.
pub(super) fn position_holding(session: &AutomationSessionView) -> Holding {
    let Some(risk) = &session.account_risk else {
        return Holding::Unknown;
    };
    if let Some(total) = risk.balance.base_total {
        if total.get() > Decimal::ZERO {
            return Holding::Held;
        }
        return if risk.balance.freshness == AutomationFreshness::Fresh {
            Holding::None
        } else {
            Holding::Unknown
        };
    }
    // Balance total missing: a positive exposure still proves a holding.
    if risk
        .risk
        .asset_exposure_krw
        .is_some_and(|exposure| exposure.get() > Decimal::ZERO)
    {
        Holding::Held
    } else {
        Holding::Unknown
    }
}

fn stop_loss_state(session: &AutomationSessionView) -> StopLoss {
    let Some(protection) = &session.protection else {
        return StopLoss::Unknown;
    };
    // The server reports `protection_active` only while RUNNING; outside it a trigger price
    // shows the stop is armed, and `protective_stop` says whether it is still sent.
    if protection.protection_active
        || (session.state != AutomationSessionState::Running
            && protection.stop_loss_trigger_price.is_some())
    {
        return StopLoss::Armed;
    }
    if session.risk.hard_stop_loss_bps.is_some_and(|bps| bps > 0) {
        StopLoss::Inactive
    } else {
        StopLoss::None
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one faithful port of derivePositionManagement; its reason order is the band's input"
)]
pub(super) fn derive_position_management(input: &ManagementInputs<'_>) -> PositionManagement {
    let session = input.session;
    let position = position_holding(session);
    let live = session.mode == AutomationSessionMode::Live;
    let running = session.state == AutomationSessionState::Running;
    let risk = session.account_risk.as_ref();
    let tolerance = if session.risk.max_feed_age_seconds > 0 {
        i64::from(session.risk.max_feed_age_seconds)
    } else {
        2 * session.decision_interval.duration().num_seconds()
    };
    let age_seconds = session
        .last_finalized_candle_at
        .map(|candle| (input.now.0 - candle.0).num_seconds().max(0));

    let mut reasons = ReasonSet::default();
    let admission_codes = risk
        .map(|value| value.admission_block_reasons.as_slice())
        .unwrap_or_default();

    // Session state: anything but exactly RUNNING is a reason.
    match session.state {
        AutomationSessionState::Running => {}
        AutomationSessionState::NeedsReconciliation => {
            reasons.add(ReasonCode::SessionRecovery, Severity::Unmanaged, None);
        }
        AutomationSessionState::Paused => {
            reasons.add(ReasonCode::SessionPaused, Severity::Unmanaged, None);
        }
        AutomationSessionState::Stopped => {
            reasons.add(ReasonCode::SessionStopped, Severity::Unmanaged, None);
        }
        AutomationSessionState::BlockedApproval => {
            reasons.add(
                ReasonCode::SessionBlockedApproval,
                Severity::Unmanaged,
                None,
            );
        }
        AutomationSessionState::Faulted => {
            reasons.add(ReasonCode::SessionFaulted, Severity::Unmanaged, None);
        }
    }
    // A recovery reason on a RUNNING, paused or stopped session is still recovery.
    let recovery_reason = session.recovery_reason.clone().or_else(|| {
        admission_codes
            .iter()
            .find_map(|code| code.strip_prefix("RECOVERY:").map(str::to_owned))
    });
    // A start that never happened names its reason in its own sentence, not as a recovery.
    if recovery_reason.is_some() && session.state != AutomationSessionState::BlockedApproval {
        reasons.add(ReasonCode::SessionRecovery, Severity::Unmanaged, None);
    }

    if input.emergency_latched || risk.is_some_and(|value| value.risk.emergency_latched) {
        reasons.add(ReasonCode::EmergencyLatched, Severity::Unmanaged, None);
    }
    // The process-level execution policy is not the runtime send switch: with the policy off
    // the switch cannot be turned on, so only the policy is named.
    let policy_off = live
        && (admission_codes
            .iter()
            .any(|code| code == "LIVE_TRADING_DISABLED")
            || risk.is_some_and(|value| !value.capabilities.live_effects_enabled));
    if live {
        if policy_off {
            reasons.add(ReasonCode::LivePolicyOff, Severity::Unmanaged, None);
        } else if input.live_send_enabled == Some(false) {
            reasons.add(ReasonCode::SendSwitchOff, Severity::Unmanaged, None);
        } else if input.live_send_enabled.is_none() {
            // A switch with no current read cannot make a held position "managed".
            reasons.add(ReasonCode::SendSwitchUnknown, Severity::AtRisk, None);
        }
        if input.order_admission_blocked == Some(true) {
            reasons.add(ReasonCode::AdmissionPaused, Severity::Unmanaged, None);
        } else if !policy_off && input.order_admission_blocked.is_none() {
            reasons.add(ReasonCode::AdmissionUnknown, Severity::AtRisk, None);
        }
        if risk.is_some_and(|value| !value.risk.live_grant_active) {
            reasons.add(ReasonCode::LiveGrantInactive, Severity::Unmanaged, None);
        }
    }

    let mut balance_levels = Vec::new();
    let mut feed_levels = Vec::new();
    let mut loss_codes: Vec<String> = Vec::new();
    if let Some(value) = risk {
        balance_levels.extend(Level::from_freshness(value.balance.freshness));
        feed_levels.extend(Level::from_freshness(value.feed.freshness));
        if value.effective_loss.admission_blocked {
            loss_codes.extend(value.effective_loss.block_reasons.iter().cloned());
        }
    }
    let loss_blocked_without_reason =
        risk.is_some_and(|value| value.effective_loss.admission_blocked) && loss_codes.is_empty();
    for code in admission_codes {
        if code.starts_with("RECOVERY:") {
            continue;
        }
        match code.as_str() {
            "SESSION_NOT_RUNNING" => {
                // Already reported from the state; if the state says RUNNING the two disagree.
                if running {
                    reasons.add(
                        ReasonCode::AdmissionUnrecognised,
                        Severity::Unmanaged,
                        Some(code.clone()),
                    );
                }
            }
            "EMERGENCY_STOP_LATCHED" => {
                reasons.add(ReasonCode::EmergencyLatched, Severity::Unmanaged, None);
            }
            "ORDER_ADMISSION_BLOCKED" => {
                reasons.add(ReasonCode::AdmissionPaused, Severity::Unmanaged, None);
            }
            "LIVE_TRADING_DISABLED" => {
                reasons.add(ReasonCode::LivePolicyOff, Severity::Unmanaged, None);
            }
            "LIVE_GRANT_INACTIVE" => {
                reasons.add(ReasonCode::LiveGrantInactive, Severity::Unmanaged, None);
            }
            "UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED" => {
                reasons.add(ReasonCode::UnresolvedOrder, Severity::Unmanaged, None);
            }
            // These only block new risk: the exposure cap, open-order count, and per-interval
            // order limit are waived for exits, and capital checks run only for an order that is
            // not risk-reducing (`validate_shared_order_risk`) and the pre-send claim check only
            // for a buy, so none refuses an exit or the hard stop.
            "ASSET_EXPOSURE_UNKNOWN"
            | "CAPITAL_ALLOCATION_REQUIRED"
            | "LIVE_ENTRY_EXIT_GUARANTEE_MISSING"
            | "CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK"
            | "OPEN_ORDER_LIMIT_REACHED"
            | "INTERVAL_ORDER_LIMIT_REACHED"
            | "STRATEGY_LOSS_LIMIT_REACHED" => {}
            _ if code.starts_with("BALANCE_SNAPSHOT_NOT_FRESH") => {
                balance_levels.extend(Level::from_code_suffix(code));
            }
            _ if code.starts_with("FINALIZED_FEED_NOT_FRESH") => {
                feed_levels.extend(Level::from_code_suffix(code));
            }
            _ if is_loss_value_code(code) || loss_codes.contains(code) => {
                if !loss_codes.contains(code) {
                    loss_codes.push(code.clone());
                }
            }
            // A code this build does not know can never read as calm.
            _ => reasons.add(
                ReasonCode::AdmissionUnrecognised,
                Severity::Unmanaged,
                Some(code.clone()),
            ),
        }
    }

    let balance_worst = Level::worst(&balance_levels);
    if let Some(level) = balance_worst {
        reasons.add(
            ReasonCode::BalanceNotFresh,
            level.severity(),
            Some(level.as_str().to_owned()),
        );
    }
    if let Some(level) = Level::worst(&feed_levels) {
        reasons.add(
            ReasonCode::FeedNotFresh,
            level.severity(),
            Some(level.as_str().to_owned()),
        );
    }

    // Loss block: exits stay admitted only for loss-value reasons AND a fresh balance.
    let non_waivable = loss_codes
        .iter()
        .filter(|code| !is_loss_value_code(code))
        .cloned()
        .collect::<Vec<_>>();
    if (!loss_codes.is_empty() || loss_blocked_without_reason)
        && (!non_waivable.is_empty() || loss_blocked_without_reason || balance_worst.is_some())
    {
        let shown = if non_waivable.is_empty() {
            &loss_codes
        } else {
            &non_waivable
        };
        let detail = shown.join(", ");
        reasons.add(
            ReasonCode::ExitOrdersBlocked,
            Severity::Unmanaged,
            (!detail.is_empty()).then_some(detail),
        );
    }

    if running {
        match age_seconds {
            None => reasons.add(ReasonCode::NoFinalizedCandle, Severity::AtRisk, None),
            Some(age) if age > tolerance => {
                reasons.add(ReasonCode::CandleStale, Severity::AtRisk, None);
            }
            Some(_) => {}
        }
    }

    let stop_loss = stop_loss_state(session);
    if stop_loss == StopLoss::Inactive {
        reasons.add(ReasonCode::StopLossNotArmed, Severity::AtRisk, None);
    }
    let protective_stop = protective_stop_active(
        session,
        recovery_reason.as_deref(),
        &reasons.0,
        &loss_codes,
        loss_blocked_without_reason,
        position,
        stop_loss,
    );

    let mut sorted = reasons.0;
    sorted.sort_by_key(|reason| reason.severity == Severity::AtRisk);
    let (status, final_reasons) = match position {
        Holding::None => (ManagementStatus::Flat, Vec::new()),
        Holding::Unknown => {
            let detail = match (balance_worst, risk) {
                (Some(level), _) => format!("balance-{}", level.as_str()),
                (None, Some(_)) => "balance-total-missing".to_owned(),
                (None, None) => "no-account-risk".to_owned(),
            };
            sorted.push(Reason {
                code: ReasonCode::PositionUnknown,
                severity: Severity::AtRisk,
                detail: Some(detail),
            });
            (ManagementStatus::AtRisk, sorted)
        }
        Holding::Held if sorted.iter().any(|r| r.severity == Severity::Unmanaged) => {
            (ManagementStatus::Unmanaged, sorted)
        }
        Holding::Held if !sorted.is_empty() => (ManagementStatus::AtRisk, sorted),
        Holding::Held => (ManagementStatus::Managed, Vec::new()),
    };

    PositionManagement {
        status,
        position,
        reasons: final_reasons,
        stop_loss,
        max_feed_age_seconds: tolerance,
        last_finalized_age_seconds: age_seconds,
        last_finalized_candle_at: session.last_finalized_candle_at,
        recovery_reason,
        session_state: session.state,
        can_resume: risk.map(|value| value.capabilities.can_resume),
        order_control_available: input.order_control_available,
        protective_stop,
    }
}

fn format_span(seconds: i64) -> String {
    if seconds < 60 {
        return format!("{seconds}초");
    }
    if seconds < 3600 {
        return format!("{}분", (seconds + 30) / 60);
    }
    let tenths = (seconds * 10 + 1800) / 3600;
    if tenths % 10 == 0 {
        format!("{}시간", tenths / 10)
    } else {
        format!("{}.{}시간", tenths / 10, tenths % 10)
    }
}

fn freshness_ko(detail: Option<&str>) -> String {
    match detail {
        Some("DELAYED") => "지연".to_owned(),
        Some("STALE") => "오래됨".to_owned(),
        Some("UNAVAILABLE") => "없음".to_owned(),
        other => format!("알 수 없음({})", other.unwrap_or("—")),
    }
}

impl PositionManagement {
    /// What is happening, in plain Korean; it may name a raw code, which the band guards.
    pub(super) fn sentence(&self, reason: &Reason) -> String {
        let detail = reason.detail.as_deref();
        let recovery = self
            .recovery_reason
            .as_deref()
            .map(|code| describe_recovery_reason(code, self.order_control_available));
        match reason.code {
            ReasonCode::SessionRecovery => recovery.map_or_else(
                || "세션이 복구 상태입니다 (사유 미기록)".to_owned(),
                |text| format!("세션이 복구 상태입니다: {text}"),
            ),
            ReasonCode::SessionPaused => recovery.map_or_else(
                || "세션이 일시정지 상태입니다".to_owned(),
                |text| format!("세션이 일시정지 상태입니다 (복구 사유 있음): {text}"),
            ),
            ReasonCode::SessionStopped => recovery.map_or_else(
                || "세션이 종료되었습니다".to_owned(),
                |text| format!("세션이 종료되었습니다: {text}"),
            ),
            // Nobody waits for an approval: a LIVE start refused while trading control was not
            // running left a session that can only be stopped.
            ReasonCode::SessionBlockedApproval => recovery.map_or_else(
                || "세션이 시작되지 않았습니다".to_owned(),
                |text| format!("세션이 시작되지 않았습니다: {text}"),
            ),
            ReasonCode::SessionFaulted => "세션에 장애가 발생했습니다".to_owned(),
            ReasonCode::LivePolicyOff => {
                if self.order_control_available == Some(true) {
                    SEND_OFF_LABEL.to_owned()
                } else {
                    "이 서버 프로세스에서는 실주문 실행이 허용되어 있지 않습니다".to_owned()
                }
            }
            ReasonCode::SendSwitchOff => "전송 스위치가 꺼져 있습니다".to_owned(),
            ReasonCode::SendSwitchUnknown => {
                "전송 스위치 상태를 확인하지 못했습니다 (읽지 못했거나 두 읽기가 서로 다릅니다)"
                    .to_owned()
            }
            ReasonCode::AdmissionUnknown => {
                "계좌 전체의 주문 승인 상태를 확인하지 못했습니다".to_owned()
            }
            ReasonCode::AdmissionPaused => "계좌 전체의 주문 승인이 정지되어 있습니다".to_owned(),
            ReasonCode::EmergencyLatched => "긴급 정지가 걸려 있습니다".to_owned(),
            ReasonCode::LiveGrantInactive => "실주문 권한이 활성 상태가 아닙니다".to_owned(),
            ReasonCode::ExitOrdersBlocked => detail.map_or_else(
                || "청산 주문도 승인되지 않습니다 (차단 사유 미기록)".to_owned(),
                |codes| format!("청산 주문도 승인되지 않습니다 ({codes})"),
            ),
            ReasonCode::UnresolvedOrder => {
                "계좌에 확정되지 않은 주문이 있어, 확정될 때까지 새 매수는 승인되지 않고 청산 주문은 나가지 않습니다".to_owned()
            }
            ReasonCode::BalanceNotFresh => format!(
                "잔고 확인이 최신이 아닙니다 ({}). 최신이 아니면 청산 주문이 승인되지 않습니다",
                freshness_ko(detail)
            ),
            ReasonCode::FeedNotFresh => format!(
                "확정 시세가 최신이 아닙니다 ({}). 최신이 아니면 청산 주문이 승인되지 않습니다",
                freshness_ko(detail)
            ),
            ReasonCode::AdmissionUnrecognised => format!(
                "알 수 없는 주문 승인 차단 사유입니다 ({})",
                detail.unwrap_or("—")
            ),
            ReasonCode::CandleStale => format!(
                "마지막 확정 봉이 허용 {}보다 오래되었습니다. 거래소의 거래 없는 분 확인을 기다리는 중일 수도 있습니다",
                format_span(self.max_feed_age_seconds)
            ),
            ReasonCode::NoFinalizedCandle => {
                "확정 봉 기록이 없어 손절 평가를 확인할 수 없습니다".to_owned()
            }
            ReasonCode::PositionUnknown => match detail
                .and_then(|text| text.strip_prefix("balance-"))
                .filter(|level| *level != "total-missing")
            {
                Some(level) => format!(
                    "보유 수량을 확인하지 못했습니다: 잔고 확인이 최신이 아닙니다 ({})",
                    freshness_ko(Some(level))
                ),
                None => "보유 수량을 확인하지 못했습니다".to_owned(),
            },
            ReasonCode::StopLossNotArmed => {
                "강제 손절이 설정되어 있지만 작동하지 않습니다 (기준가 없음)".to_owned()
            }
        }
    }

    /// The step for a held position whose session is paused or needs reconciliation.
    pub(super) fn unevaluated_held_remedy(&self) -> Option<Remedy> {
        match self.session_state {
            AutomationSessionState::Paused => Some(if let Some(code) = &self.recovery_reason {
                recovery_remedy(
                    Some(code),
                    Some(AutomationSessionState::Paused),
                    self.order_control_available,
                )
            } else if self.can_resume == Some(true) {
                Remedy::bare(RemedyKind::ResumeSession)
            } else {
                Remedy::new(
                    RemedyKind::ExchangeManual,
                    "서버가 지금은 재개할 수 있다고 알리지 않았습니다",
                )
            }),
            AutomationSessionState::NeedsReconciliation => {
                Some(self.recovery_reason.as_deref().map_or_else(
                    || {
                        Remedy::new(
                            RemedyKind::None,
                            "복구 사유가 기록되지 않았습니다. 세션 상태를 확인하십시오",
                        )
                    },
                    |code| {
                        recovery_remedy(
                            Some(code),
                            Some(AutomationSessionState::NeedsReconciliation),
                            self.order_control_available,
                        )
                    },
                ))
            }
            _ => None,
        }
    }

    /// A held position while the session is paused or needs reconciliation: the strategy does
    /// not act, and the hard stop is said to work only where the server still sends it.
    pub(super) fn unevaluated_held_copy(&self) -> Option<String> {
        let word = match self.session_state {
            AutomationSessionState::Paused => "일시정지",
            AutomationSessionState::NeedsReconciliation => "대조 필요",
            _ => return None,
        };
        if self.position != Holding::Held {
            return None;
        }
        let action = self
            .unevaluated_held_remedy()
            .and_then(|step| step.short())
            .map(|text| format!(" · {text}"))
            .unwrap_or_default();
        Some(if self.protective_stop {
            format!(
                "포지션 보유 중 · {word} 상태에서도 강제 손절은 작동합니다. 손절 가격에 닿으면 이 세션이 산 수량만 시장가로 팝니다{action}"
            )
        } else {
            format!("포지션 보유 중 · {word} 상태에서는 손절이 작동하지 않습니다{action}")
        })
    }
}
