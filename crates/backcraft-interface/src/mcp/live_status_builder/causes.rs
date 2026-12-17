//! The cause ladder over the gate's raw block codes and the external account-flow
//! acknowledgement offer. Server port of the desktop's `causes.ts`, `labels.ts`
//! (`knownBlockCodeLabel`) and `accountFlowAck.ts` (`deriveAckOffer`).

use super::super::GateRawReasonDto;
use super::management::{
    EMERGENCY_CLEAR_FACT, Remedy, RemedyKind, SEND_OFF_LABEL, SEND_OFF_STEP,
    describe_recovery_reason, recovery_head, recovery_remedy,
};
use crate::contracts::{
    AutomationAccountAssetDelta, AutomationSessionMode, AutomationSessionView, EntryBlockCategory,
    SignedAmount, UtcTimestamp,
};
use rust_decimal::Decimal;

/// A block code's operator name; `None` when this build has no name for it.
pub(super) fn known_block_code_label(code: &str) -> Option<&'static str> {
    if code.starts_with("FINALIZED_FEED_NOT_FRESH") || code == "LIVE_ACTIVATION_FEED_NOT_FRESH" {
        return Some("확정 시세 지연");
    }
    if code.starts_with("BALANCE_SNAPSHOT_NOT_FRESH") {
        return Some("잔고 스냅샷 지연");
    }
    if code.starts_with("RECOVERY:") {
        return Some("세션 복구 필요");
    }
    Some(match code {
        "EXECUTION_NOT_RUNNING" | "SESSION_NOT_RUNNING" => "세션 미실행",
        "TRADING_CONTROL_PAUSED" | "ORDER_ADMISSION_BLOCKED" => "거래 제어 일시정지",
        "EMERGENCY_STOP_LATCHED" => "긴급 정지 걸림",
        "TRANSMISSION_BLOCKED" => "실주문 전송 꺼짐",
        "LIVE_TRADING_DISABLED" => "이 서버에서 실주문 실행 불허 (서버 시작 설정)",
        "LIVE_GRANT_INACTIVE" => "실주문 권한 비활성",
        "MARKET_CONDITION_UNMET" => "시장 진입 조건 미충족",
        "ENTRY_EVIDENCE_UNAVAILABLE" => "진입 판단 근거 미확보",
        "NO_RECORDED_ENTRY_REQUEST" => "최근 매수 요청 없음",
        "RECONCILIATION_REQUIRED" => "주문·계좌 대조 필요",
        "UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED" => "미확정 주문 대조 필요",
        "DAILY_NOTIONAL_LIMIT_REACHED" => "일일 주문 한도 도달",
        "ASSET_EXPOSURE_LIMIT_REACHED" => "자산 노출 한도 도달",
        "LOSS_LIMIT_REACHED" | "DAILY_LOSS_LIMIT_REACHED" => "일일 손실 한도 도달",
        "LIVE_ACTIVATION_LOSS_LIMIT_REACHED" => "실투자 시작 이후 손실 한도 도달",
        "STRATEGY_LOSS_LIMIT_REACHED" => "전략 손실 한도 도달",
        "CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK" => "자본 배정 무효",
        "CAPITAL_ALLOCATION_REQUIRED" => "배정된 자본이 없어 새로 사지 않습니다",
        "LIVE_ENTRY_EXIT_GUARANTEE_MISSING" => {
            "강제 손절이나 진입 호가 조건이 설정되지 않아 새로 사지 않습니다"
        }
        "LOSS_REFERENCE_UNAVAILABLE" => "손실 기준선 미확보",
        "OPEN_ORDER_LIMIT_REACHED" => "미체결 건수 한도 도달",
        "INTERVAL_ORDER_LIMIT_REACHED" => "봉당 주문 횟수 한도 도달",
        "ASSET_EXPOSURE_UNKNOWN" => "자산 노출 산출 불가",
        "DATA_NOT_READY" => "시세 미준비",
        "PRIVATE_ACCOUNT_RECOVERY_REQUIRED" => "계좌 상태 복구 필요",
        "EFFECT_AUTHORIZATION_BLOCKED" => "실행 권한 차단",
        _ => return None,
    })
}

/// The code the backend actually sent, and a label a typed category carries by itself.
pub(super) fn normalize(reason: &GateRawReasonDto) -> (String, Option<String>) {
    let code = |text: &str| (text.to_owned(), None);
    match reason {
        GateRawReasonDto::Code(text) => code(text),
        GateRawReasonDto::Category(category) => match category {
            EntryBlockCategory::ExecutionNotRunning => code("EXECUTION_NOT_RUNNING"),
            EntryBlockCategory::TradingControlPaused => code("TRADING_CONTROL_PAUSED"),
            EntryBlockCategory::TransmissionBlocked => code("TRANSMISSION_BLOCKED"),
            EntryBlockCategory::PolicyEntryLimitExhausted { used, limit } => (
                "POLICY_ENTRY_LIMIT_EXHAUSTED".to_owned(),
                Some(format!("진입 한도 소진 ({used}/{limit})")),
            ),
            EntryBlockCategory::MarketConditionUnmet => code("MARKET_CONDITION_UNMET"),
            EntryBlockCategory::EntryEvidenceUnavailable => code("ENTRY_EVIDENCE_UNAVAILABLE"),
            EntryBlockCategory::NoRecordedEntryRequest => code("NO_RECORDED_ENTRY_REQUEST"),
            EntryBlockCategory::AdmissionBlocked { reason }
            | EntryBlockCategory::DataBlockedOrStale { detail: reason }
            | EntryBlockCategory::InsufficientRiskBudget { reason } => code(reason),
            EntryBlockCategory::ReconciliationRequired => code("RECONCILIATION_REQUIRED"),
        },
    }
}

/// One row of the ladder: codes that describe the same condition share one key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Cause {
    pub(super) key: String,
    pub(super) label: String,
    pub(super) remedy: Remedy,
    /// False when this build has no name for the code; the label is then the raw code.
    pub(super) known: bool,
}

struct RuleHit {
    key: String,
    /// Doubled TS rank, so the unknown-code rank 1.5 stays an integer.
    rank: u8,
    label: Option<String>,
    remedy: Remedy,
}

const UNKNOWN_DESCRIPTION: &str = "알 수 없는 차단 사유 · 서버 로그를 확인하십시오";

fn recovery_head_of(code: &str) -> Option<&str> {
    code.strip_prefix("RECOVERY:").map(recovery_head)
}

/// Lower rank is read first, root cause before consequence.
#[expect(
    clippy::too_many_lines,
    reason = "one table: each arm is one rule of the desktop's cause ladder"
)]
fn rule_of(code: &str, order_control_available: Option<bool>) -> Option<RuleHit> {
    let hit = |key: &str, rank: u8, label: Option<String>, remedy: Remedy| RuleHit {
        key: key.to_owned(),
        rank,
        label,
        remedy,
    };
    let head = recovery_head_of(code);
    Some(match code {
        "EMERGENCY_STOP_LATCHED" => hit(
            "emergency",
            0,
            Some("긴급 정지가 걸려 있습니다".to_owned()),
            Remedy::new(
                RemedyKind::ExchangeManual,
                format!(
                    "{EMERGENCY_CLEAR_FACT}. 걸려 있는 동안 이 서버는 청산·손절을 포함해 어떤 주문도 보내지 않습니다"
                ),
            ),
        ),
        "TRANSMISSION_BLOCKED" => hit(
            "send_off",
            2,
            Some("실주문 전송이 꺼져 있습니다".to_owned()),
            Remedy::new(
                RemedyKind::None,
                "상단 칩의 실주문 전송이 켜지기 전에는 주문이 나가지 않습니다",
            ),
        ),
        // With a send gate this is the gate being off; without one it is the start-up policy.
        "LIVE_TRADING_DISABLED" => {
            if order_control_available == Some(true) {
                hit(
                    "live_policy_off",
                    2,
                    Some(SEND_OFF_LABEL.to_owned()),
                    Remedy::new(RemedyKind::None, SEND_OFF_STEP),
                )
            } else {
                hit(
                    "live_policy_off",
                    2,
                    Some("이 서버에서는 실주문 실행이 허용되어 있지 않습니다".to_owned()),
                    Remedy::new(
                        RemedyKind::ServerSetting,
                        "상단의 실주문 전송 스위치로는 바뀌지 않습니다",
                    ),
                )
            }
        }
        "TRADING_CONTROL_PAUSED" | "ORDER_ADMISSION_BLOCKED" => hit(
            "paused",
            2,
            None,
            Remedy::new(
                RemedyKind::ResumeTradingControl,
                "재개는 서버가 실주문 실행을 허용하고 긴급 정지가 없을 때만 받아들여집니다",
            ),
        ),
        "LIVE_GRANT_INACTIVE" => hit(
            "grant",
            2,
            None,
            Remedy::new(
                RemedyKind::ResumeTradingControl,
                "거래 제어가 실행 중이어야 풀립니다. 시작·재개는 서버가 실주문 실행을 허용하고 긴급 정지가 없을 때만 받아들여집니다",
            ),
        ),
        "EFFECT_AUTHORIZATION_BLOCKED" => hit(
            "effect_authorization",
            2,
            None,
            Remedy::bare(RemedyKind::None),
        ),
        "LIVE_ACCOUNT_FLOW_UNRECONCILED" | "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION" => {
            account_flow_hit()
        }
        _ if matches!(
            head,
            Some("LIVE_ACCOUNT_FLOW_UNRECONCILED" | "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION")
        ) =>
        {
            account_flow_hit()
        }
        _ if matches!(
            head,
            Some("PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK" | "ORDER_READBACK_REQUIRED")
        ) =>
        {
            let head = head.unwrap_or(code);
            hit(
                &format!("recovery:readback:{head}"),
                6,
                Some(describe_recovery_reason(head, order_control_available)),
                recovery_remedy(Some(head), None, order_control_available),
            )
        }
        "RECONCILIATION_REQUIRED" | "UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED" => hit(
            "order_reconciliation",
            8,
            None,
            Remedy::new(
                RemedyKind::WaitServer,
                "미확정 주문의 대조가 끝나면 풀립니다. 결과는 실계좌 조회·대조 탭에서 볼 수 있습니다",
            ),
        ),
        "PRIVATE_ACCOUNT_RECOVERY_REQUIRED" => hit(
            "account_recovery",
            8,
            None,
            Remedy::new(RemedyKind::WaitServer, "계좌 연결이 복구되면 풀립니다"),
        ),
        _ if code.starts_with("BALANCE_SNAPSHOT_NOT_FRESH") => hit(
            "balance_stale",
            8,
            None,
            Remedy::new(RemedyKind::WaitServer, "잔고 관측이 갱신되면 풀립니다"),
        ),
        "LIVE_ACTIVATION_FEED_NOT_FRESH" | "DATA_NOT_READY" | "DATA_BLOCKED_OR_STALE" => data_hit(),
        _ if code.starts_with("FINALIZED_FEED_NOT_FRESH") => data_hit(),
        // One row per recovery reason: a gap that blocks resuming must not fold into "wait".
        _ if head.is_some() => {
            let head = head.unwrap_or(code);
            hit(
                &format!("recovery:{head}"),
                10,
                Some(describe_recovery_reason(head, order_control_available)),
                recovery_remedy(Some(head), None, order_control_available),
            )
        }
        "LOSS_REFERENCE_UNAVAILABLE" => hit("loss_basis", 12, None, Remedy::bare(RemedyKind::None)),
        // The readiness budget code and the account's own guard code name one condition.
        "LOSS_LIMIT_REACHED"
        | "DAILY_LOSS_LIMIT_REACHED"
        | "LIVE_ACTIVATION_LOSS_LIMIT_REACHED" => {
            hit("loss_limit", 12, None, Remedy::bare(RemedyKind::None))
        }
        "DAILY_NOTIONAL_LIMIT_REACHED"
        | "ASSET_EXPOSURE_LIMIT_REACHED"
        | "ASSET_EXPOSURE_UNKNOWN"
        | "OPEN_ORDER_LIMIT_REACHED"
        | "INTERVAL_ORDER_LIMIT_REACHED"
        | "STRATEGY_LOSS_LIMIT_REACHED"
        | "CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK"
        | "CAPITAL_ALLOCATION_REQUIRED"
        | "LIVE_ENTRY_EXIT_GUARANTEE_MISSING" => {
            hit(code, 12, None, Remedy::bare(RemedyKind::None))
        }
        "SESSION_NOT_RUNNING" | "EXECUTION_NOT_RUNNING" => {
            hit("not_running", 14, None, Remedy::bare(RemedyKind::None))
        }
        "MARKET_CONDITION_UNMET" | "ENTRY_EVIDENCE_UNAVAILABLE" | "NO_RECORDED_ENTRY_REQUEST" => {
            hit(CONDITION_KEY, 16, None, Remedy::bare(RemedyKind::None))
        }
        _ => return None,
    })
}

/// Waiting for the market is how a healthy strategy spends most bars: not a fault.
pub(super) const CONDITION_KEY: &str = "condition";

fn account_flow_hit() -> RuleHit {
    RuleHit {
        key: "account_flow".to_owned(),
        rank: 4,
        label: Some("계좌 잔고가 장부와 다릅니다".to_owned()),
        remedy: Remedy::new(
            RemedyKind::AcknowledgeFlow,
            "계좌 잔고(원화 또는 코인)가 장부와 다릅니다. 거래소에서 직접 사고판 경우도 계좌 전체의 차이로 모든 LIVE 세션을 멈춥니다",
        ),
    }
}

fn data_hit() -> RuleHit {
    RuleHit {
        key: "data".to_owned(),
        rank: 10,
        label: None,
        remedy: Remedy::new(
            RemedyKind::WaitServer,
            "시세 연결과 확정 봉이 갱신되면 풀립니다",
        ),
    }
}

/// The raw codes in reading order; empty when there is nothing to rank (the caller then
/// invents no cause).
pub(super) fn cause_ladder(
    raw_reasons: &[GateRawReasonDto],
    order_control_available: Option<bool>,
) -> Vec<Cause> {
    let mut rows: Vec<(u8, Cause)> = Vec::new();
    for reason in raw_reasons {
        let (code, typed_label) = normalize(reason);
        let rule = rule_of(&code, order_control_available);
        let key = rule
            .as_ref()
            .map_or_else(|| format!("unknown:{code}"), |hit| hit.key.clone());
        if rows.iter().any(|(_, cause)| cause.key == key) {
            continue;
        }
        let (rule_rank, rule_label, rule_remedy) = match rule {
            Some(hit) => (Some(hit.rank), hit.label, Some(hit.remedy)),
            None => (None, None, None),
        };
        let named = rule_label
            .or(typed_label)
            .or_else(|| known_block_code_label(&code).map(str::to_owned));
        let remedy = rule_remedy.unwrap_or_else(|| {
            if named.is_none() {
                Remedy::new(RemedyKind::None, UNKNOWN_DESCRIPTION)
            } else {
                Remedy::bare(RemedyKind::None)
            }
        });
        // Unnamed codes are read early; a code with a typed label but no rule goes last.
        let rank = rule_rank.unwrap_or(if named.is_none() { 3 } else { 18 });
        rows.push((
            rank,
            Cause {
                key,
                known: named.is_some(),
                label: named.unwrap_or(code),
                remedy,
            },
        ));
    }
    rows.sort_by_key(|(rank, _)| *rank);
    rows.into_iter().map(|(_, cause)| cause).collect()
}

/* ---------- external account-flow acknowledgement ---------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AckDirection {
    Deposit,
    Withdrawal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CodedReason {
    pub(super) code: String,
    pub(super) text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum AckOffer {
    /// No unexplained difference at all.
    None,
    /// The projection says it cannot be acknowledged.
    Blocked(Vec<CodedReason>),
    /// Acknowledgeable on paper, but the balance read is older than the session allows.
    Stale,
    /// `acknowledgeable` with no usable amount.
    NoAmount,
    /// Freshness cannot be judged: fail closed.
    Unverifiable(&'static str),
    Ready {
        /// The sign of the KRW difference; `None` when only coins differ.
        direction: Option<AckDirection>,
        delta: SignedAmount,
        asset_deltas: Vec<AutomationAccountAssetDelta>,
    },
}

/// Why the projection refuses, in operator Korean. Codes the safety packets add fall to the
/// generic sentence and stay visible raw in `detail_codes` until they get a row here.
fn blocked_reason_remedy(code: &str) -> Option<Remedy> {
    Some(match code {
        "NON_KRW_CURRENCY_DIFFERS" => Remedy::new(
            RemedyKind::Refresh,
            "원화 외 자산(코인)의 수량 차이가 있는데 요청에 담기지 않았습니다. 이 앱과 서버 버전이 맞지 않을 수 있습니다",
        ),
        "NON_KRW_POSITION_SHORTFALL" => Remedy::new(
            RemedyKind::ReleasePosition,
            "거래소에 있는 코인이 세션들이 장부에 가진 포지션보다 적습니다 (앱 밖에서 일부를 팔았거나 옮긴 경우)",
        ),
        "ASSET_MARK_UNAVAILABLE" => Remedy::new(
            RemedyKind::Refresh,
            "이 코인의 확정 시세가 아직 없어 원화로 평가할 수 없습니다. 다음 확정 봉이 들어온 뒤 다시 읽으면 인정할 수 있습니다",
        ),
        "NO_KRW_DIFFERENCE" => Remedy::new(RemedyKind::None, "인정할 차이가 없습니다"),
        "OPEN_OR_RESERVED_ORDERS" => Remedy::new(
            RemedyKind::WaitServer,
            "미체결·예약된 주문이 있습니다. 주문이 모두 끝난 뒤 인정할 수 있습니다",
        ),
        "EMERGENCY_LATCHED" => Remedy::new(
            RemedyKind::ExchangeManual,
            format!("긴급 정지가 걸려 있어 인정할 수 없습니다. {EMERGENCY_CLEAR_FACT}"),
        ),
        "ACTIVATION_REFERENCE_NOT_VERIFIED" => Remedy::new(
            RemedyKind::WaitServer,
            "활성화 기준 평가액이 아직 검증되지 않았습니다. 서버가 실주문 실행을 허용하는 상태에서 LIVE 계좌를 읽으면 기준이 기록되고, 시세 평가가 끝나면 검증됩니다",
        ),
        _ => return None,
    })
}

fn describe_blocked_reasons(codes: &[String]) -> Vec<CodedReason> {
    codes
        .iter()
        .map(|code| {
            let step = blocked_reason_remedy(code).unwrap_or_else(|| {
                Remedy::new(
                    RemedyKind::None,
                    "이 앱이 알지 못하는 사유입니다 · 서버 로그를 확인하십시오",
                )
            });
            CodedReason {
                code: code.clone(),
                text: step.render().unwrap_or_default(),
            }
        })
        .collect()
}

/// The server reads the projection it just built, so only the balance read's own age can make
/// it stale (the desktop's fetch age is client-only).
pub(super) fn derive_ack_offer(session: &AutomationSessionView, now: UtcTimestamp) -> AckOffer {
    if session.mode != AutomationSessionMode::Live {
        return AckOffer::None;
    }
    let Some(unexplained) = session
        .account_risk
        .as_ref()
        .and_then(|risk| risk.external_account_flow.as_ref())
        .and_then(|flow| flow.unexplained.as_ref())
    else {
        return AckOffer::None;
    };
    if !unexplained.acknowledgeable {
        return AckOffer::Blocked(describe_blocked_reasons(&unexplained.blocked_reasons));
    }
    let Some(delta) = unexplained.delta_krw else {
        return AckOffer::NoAmount;
    };
    let direction = match delta.get() {
        value if value > Decimal::ZERO => Some(AckDirection::Deposit),
        value if value < Decimal::ZERO => Some(AckDirection::Withdrawal),
        _ => None,
    };
    let assets_usable = unexplained
        .asset_deltas
        .iter()
        .all(|asset| !asset.currency.is_empty() && !asset.delta.get().is_zero());
    if !assets_usable || (direction.is_none() && unexplained.asset_deltas.is_empty()) {
        return AckOffer::NoAmount;
    }
    let bound_seconds = session.risk.max_balance_age_seconds;
    if bound_seconds == 0 {
        return AckOffer::Unverifiable(
            "이 세션의 잔고 읽기 허용 시간을 확인하지 못해 읽은 값이 최신인지 판단할 수 없습니다",
        );
    }
    let read_age_ms = (now.0 - unexplained.observed_at_utc.0)
        .num_milliseconds()
        .max(0);
    if read_age_ms > i64::from(bound_seconds) * 1000 {
        return AckOffer::Stale;
    }
    AckOffer::Ready {
        direction,
        delta,
        asset_deltas: unexplained.asset_deltas.clone(),
    }
}

/// Coins in the difference make "입금/출금" wrong: a coin bought by hand is cash out and coin in.
pub(super) const fn flow_word(direction: Option<AckDirection>, with_coins: bool) -> &'static str {
    if with_coins {
        return "외부 변동(원화·코인)";
    }
    match direction {
        None => "외부 변동",
        Some(AckDirection::Deposit) => "입금",
        Some(AckDirection::Withdrawal) => "출금",
    }
}
