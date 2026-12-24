//! The desktop's `liveStatusBand.test.tsx` table, ported row for row against the server ladder,
//! plus the server-only rows (feed retry, terminal feed, outflow, readiness unread) and the
//! facts beside the sentence. `who` follows the server's authorization, not the desktop table.

use super::super::{
    GateCellDto, GateCellIdDto, GateHeadlineDto, GateModelDto, GateRawReasonDto, LiveOpsGlyphDto,
};
use super::causes::{AckDirection, AckOffer, CodedReason, derive_ack_offer};
use super::management::{
    Holding, ManagementInputs, ManagementStatus, PositionManagement, ReasonCode, StopLoss,
    derive_position_management,
};
use super::{BandInput, account_key, contains_raw_code, derive_band, holdings};
use crate::contracts::{
    AutomationExternalAccountFlowProjection, AutomationSessionId, AutomationSessionState,
    AutomationSessionView, ContentHash, LiveActionWho, LiveNextActionId, LiveStatusState,
    RealtimeConnectionState, RealtimeFeedFailureCode, RealtimeFeedStatus, RealtimeRetryView,
    SignedAmount, UtcTimestamp,
};
use rust_decimal::Decimal;
use serde_json::{Value, json};

const NOW: &str = "2026-12-08T00:01:00Z";
const CANDLE: &str = "2026-12-08T00:00:00Z";

fn ts(text: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(text).expect("timestamp")
}

/// A RUNNING LIVE m1 session that holds 0.01 BTC, fresh and unblocked (the desktop's
/// `heldSession`), with top-level fields replaced by `patch`.
#[expect(
    clippy::too_many_lines,
    reason = "one fixture: the whole session view as the server sends it"
)]
fn session(patch: Value) -> AutomationSessionView {
    let mut base = json!({
        "session_id": "sess-live-1",
        "account_identity": "acct-upbit-1",
        "mode": "LIVE",
        "state": "RUNNING",
        "sequence": 5,
        "policy_ref": {
            "policy_id": "pol-1",
            "revision_id": "rev-1",
            "definition_digest": ContentHash::of_bytes(b"def"),
        },
        "market": "KRW-BTC",
        "decision_interval": "m1",
        "risk": {
            "max_order_notional_krw": "100000",
            "max_daily_notional_krw": "500000",
            "max_asset_exposure_krw": "300000",
            "max_daily_loss_krw": "50000",
            "hard_stop_loss_bps": 100,
            "max_orderbook_age_seconds": 5,
            "max_spread_bps": 30,
            "max_estimated_slippage_bps": 30,
            "max_open_orders": 2,
            "max_orders_per_interval": 1,
            "max_balance_age_seconds": 60,
            "max_feed_age_seconds": 120,
        },
        "created_at_utc": CANDLE,
        "updated_at_utc": CANDLE,
        "last_finalized_candle_at": CANDLE,
        "last_balance_observed_at": CANDLE,
        "unresolved_order_count": 0,
        "fill_count": 1,
        "recovery_reason": null,
        "protection": {
            "average_fill_price": "100000000",
            "strategy_reference_price": "100000000",
            "stop_loss_trigger_price": "99000000",
            "estimated_liquidation_price": null,
            "protection_active": true,
        },
        "account_risk": {
            "balance": {
                "source": "UPBIT_LIVE_READ",
                "observed_at_utc": CANDLE,
                "received_at_utc": CANDLE,
                "freshness": "FRESH",
                "quote_currency": "KRW",
                "quote_total": "1000000",
                "quote_free": "1000000",
                "quote_exchange_locked": "0",
                "quote_local_reserved": "0",
                "base_currency": "BTC",
                "base_total": "0.01",
                "base_free": "0.01",
                "base_exchange_locked": "0",
                "base_local_reserved": "0",
            },
            "risk": {
                "daily_notional_used_krw": "100000",
                "daily_notional_limit_krw": "500000",
                "daily_loss_used_krw": "0",
                "daily_loss_limit_krw": "50000",
                "asset_exposure_krw": "150000",
                "asset_exposure_limit_krw": "300000",
                "open_order_count": 0,
                "open_order_limit": 2,
                "orders_in_interval": 0,
                "orders_per_interval_limit": 1,
                "emergency_latched": false,
                "live_grant_active": true,
            },
            "effective_loss": {
                "basis": "UTC_DAY_BASELINE",
                "limit_krw": "50000",
                "used_krw": "0",
                "admission_blocked": false,
                "block_reasons": [],
            },
            "feed": {
                "source": "UPBIT_PUBLIC_FEED",
                "observation_close_at_utc": CANDLE,
                "received_at_utc": CANDLE,
                "freshness": "FRESH",
            },
            "capabilities": {
                "can_pause": true,
                "can_resume": false,
                "can_stop": true,
                "can_cancel_order": false,
                "can_submit_orders": true,
                "live_effects_enabled": true,
                "explicit_approval_required": true,
            },
            "mock_assumptions": null,
        },
    });
    let (Value::Object(target), Value::Object(fields)) = (&mut base, patch) else {
        panic!("object patch");
    };
    target.extend(fields);
    let mut value: AutomationSessionView = serde_json::from_value(base).expect("session fixture");
    if let Some(risk) = value.account_risk.as_mut() {
        risk.capital_allocation = Some(capital_allocation(true));
    }
    value
}

fn stopped_holder() -> AutomationSessionView {
    session(json!({
        "session_id": "sess-stopped",
        "state": "STOPPED",
        "market": "KRW-ETH",
        "releasable_quantity": "0.00500000",
    }))
}

fn management(patch: impl FnOnce(&mut PositionManagement)) -> PositionManagement {
    let mut value = PositionManagement {
        status: ManagementStatus::Managed,
        position: Holding::Held,
        reasons: Vec::new(),
        stop_loss: StopLoss::Armed,
        max_feed_age_seconds: 120,
        last_finalized_age_seconds: Some(60),
        last_finalized_candle_at: Some(ts(CANDLE)),
        recovery_reason: None,
        session_state: AutomationSessionState::Running,
        can_resume: Some(true),
        order_control_available: None,
        protective_stop: false,
    };
    patch(&mut value);
    value
}

fn gate(can_enter: bool, raw: &[&str], cells: &[(&str, LiveOpsGlyphDto)]) -> GateModelDto {
    let raw_reasons = raw
        .iter()
        .map(|code| GateRawReasonDto::Code((*code).to_owned()))
        .collect::<Vec<_>>();
    GateModelDto {
        headline: GateHeadlineDto {
            glyph: if can_enter {
                LiveOpsGlyphDto::Ok
            } else {
                LiveOpsGlyphDto::Warn
            },
            text: "서버 문장".to_owned(),
            reason_count: raw.len(),
            reasons: Vec::new(),
            raw_reasons: raw_reasons.clone(),
            can_enter,
        },
        cells: cells
            .iter()
            .map(|(title, glyph)| GateCellDto {
                id: GateCellIdDto::ControlTransmission,
                title: (*title).to_owned(),
                glyph: Some(*glyph),
                headline: String::new(),
                detail: String::new(),
                masked_sensitive: false,
                raw_value_krw: None,
                raw_limit_krw: None,
                ratio_pct: None,
            })
            .collect(),
        raw_reasons,
        buy_refusals: Vec::new(),
    }
}

fn feed(state: RealtimeConnectionState) -> RealtimeFeedStatus {
    let mut value = RealtimeFeedStatus::unavailable();
    value.state = state;
    value
}

fn shortfall_flow(currency: &str) -> AutomationExternalAccountFlowProjection {
    serde_json::from_value(json!({
        "acknowledged_flow_krw": "0",
        "acknowledged_deposits_krw": "0",
        "acknowledged_withdrawals_krw": "0",
        "acknowledgement_count": 0,
        "adjusted_reference_equity_krw": null,
        "unexplained": {
            "snapshot_sequence": 1,
            "observed_at_utc": "2026-12-08T00:00:30Z",
            "differing_currencies": [currency],
            "delta_krw": "0",
            "asset_deltas": [{ "currency": currency, "delta": "-0.005" }],
            "acknowledgeable": false,
            "blocked_reasons": ["NON_KRW_POSITION_SHORTFALL"],
        },
    }))
    .expect("account flow fixture")
}

fn blocked(code: &str, text: &str) -> AckOffer {
    AckOffer::Blocked(vec![CodedReason {
        code: code.to_owned(),
        text: text.to_owned(),
    }])
}

fn ready_ack(delta: &str) -> AckOffer {
    let delta = SignedAmount::new(delta.parse::<Decimal>().expect("decimal")).expect("amount");
    AckOffer::Ready {
        direction: Some(if delta.get().is_sign_negative() {
            AckDirection::Withdrawal
        } else {
            AckDirection::Deposit
        }),
        delta,
        asset_deltas: Vec::new(),
    }
}

/// Owned inputs of one row; `derive_band` reads them by reference.
struct Case {
    session: Option<AutomationSessionView>,
    roster: Vec<AutomationSessionView>,
    gate: GateModelDto,
    management: Option<PositionManagement>,
    ack: AckOffer,
    account_flow: Option<AutomationExternalAccountFlowProjection>,
    send_unknown: bool,
    emergency: bool,
    feed: Option<RealtimeFeedStatus>,
    resumable: bool,
}

fn case(patch: impl FnOnce(&mut Case)) -> Case {
    let active = session(json!({}));
    let mut value = Case {
        session: Some(active.clone()),
        roster: vec![active],
        gate: gate(true, &[], &[]),
        management: Some(management(|_| {})),
        ack: AckOffer::None,
        account_flow: None,
        send_unknown: false,
        emergency: false,
        feed: Some(feed(RealtimeConnectionState::Ready)),
        resumable: true,
    };
    patch(&mut value);
    value
}

struct Expect {
    state: LiveStatusState,
    /// `(id, enabled, target session)` of the one next action, `None` for no step.
    action: Option<(LiveNextActionId, bool, Option<&'static str>)>,
    who: LiveActionWho,
    /// A phrase the headline and cause must contain together.
    says: Option<&'static str>,
}

const fn expect(
    state: LiveStatusState,
    action: Option<(LiveNextActionId, bool, Option<&'static str>)>,
    who: LiveActionWho,
    says: Option<&'static str>,
) -> Expect {
    Expect {
        state,
        action,
        who,
        says,
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one table: each entry is one row of the desktop's band test"
)]
fn rows() -> Vec<(&'static str, Case, Expect)> {
    use LiveActionWho::{Ai, AiOrOwner, None as Nobody, OwnerDesktop};
    use LiveNextActionId::{Ack, Refresh, Release, RestartAccountFeed, Resume};
    use LiveStatusState as S;
    let ended = json!({ "active_until": "2026-12-07T23:00:00Z" });
    vec![
        (
            "정상 운용",
            case(|_| {}),
            expect(S::Running, None, Nobody, Some("정상 운용")),
        ),
        (
            "시장 조건을 기다리는 중은 이상이 아니다",
            case(|c| c.gate = gate(false, &["MARKET_CONDITION_UNMET"], &[])),
            expect(S::Running, None, Nobody, Some("기다리는 중")),
        ),
        (
            "일시정지: 재개는 서버가 허용하지 않으면 사유와 함께 비활성",
            case(|c| {
                c.session = Some(session(json!({ "state": "PAUSED" })));
                c.management = Some(management(|m| {
                    m.session_state = AutomationSessionState::Paused;
                    m.can_resume = Some(false);
                }));
                c.resumable = false;
                c.gate = gate(
                    false,
                    &[],
                    &[
                        ("제어·전송", LiveOpsGlyphDto::Error),
                        ("일일 손실", LiveOpsGlyphDto::Ok),
                    ],
                );
            }),
            expect(
                S::Paused,
                Some((Resume, false, Some("sess-live-1"))),
                AiOrOwner,
                Some("손절이 작동하지 않습니다"),
            ),
        ),
        (
            "일시정지·보유: 서버가 강제 손절을 계속 보내면 작동한다고 말하고 업비트를 가리키지 않는다",
            case(|c| {
                c.session = Some(session(json!({ "state": "PAUSED" })));
                c.management = Some(management(|m| {
                    m.session_state = AutomationSessionState::Paused;
                    m.protective_stop = true;
                }));
            }),
            expect(
                S::Paused,
                Some((Resume, true, Some("sess-live-1"))),
                AiOrOwner,
                Some("일시정지 상태에서도 강제 손절은 작동합니다"),
            ),
        ),
        (
            "대조 필요(입출금)·보유: 강제 손절은 작동한다",
            case(|c| {
                c.session = Some(session(json!({ "state": "NEEDS_RECONCILIATION" })));
                c.management = Some(management(|m| {
                    m.session_state = AutomationSessionState::NeedsReconciliation;
                    m.recovery_reason =
                        Some("LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION".to_owned());
                    m.protective_stop = true;
                }));
                c.ack = ready_ack("10000");
            }),
            expect(
                S::NeedsReconciliation,
                Some((Ack, true, Some("sess-live-1"))),
                AiOrOwner,
                Some("대조 필요 상태에서도 강제 손절은 작동합니다"),
            ),
        ),
        (
            "대조 필요: 입금 인정은 로컬 MCP 거래 제어 AI도 할 수 있다",
            case(|c| {
                c.session = Some(session(json!({ "state": "NEEDS_RECONCILIATION" })));
                c.ack = ready_ack("10000");
            }),
            expect(
                S::NeedsReconciliation,
                Some((Ack, true, Some("sess-live-1"))),
                AiOrOwner,
                None,
            ),
        ),
        (
            "대조 필요: 출금 인정은 데스크톱에서만",
            case(|c| {
                c.session = Some(session(json!({ "state": "NEEDS_RECONCILIATION" })));
                c.ack = ready_ack("-10000");
            }),
            expect(
                S::NeedsReconciliation,
                Some((Ack, true, Some("sess-live-1"))),
                OwnerDesktop,
                None,
            ),
        ),
        (
            "대조 필요: 인정 불가는 코드가 아니라 문장으로 비활성",
            case(|c| {
                c.session = Some(session(json!({ "state": "NEEDS_RECONCILIATION" })));
                c.ack = blocked("SOME_BLOCK_CODE", "인정할 수 없는 변동입니다");
            }),
            expect(
                S::NeedsReconciliation,
                Some((Ack, false, Some("sess-live-1"))),
                OwnerDesktop,
                None,
            ),
        ),
        (
            "대조 필요: 부족분을 가진 세션(같은 코인)이면 그 세션의 보유 기록 해제로 이어진다",
            case(|c| {
                c.session = Some(session(json!({ "state": "NEEDS_RECONCILIATION" })));
                let mut holder = stopped_holder();
                holder.market = crate::contracts::MarketId::parse_upbit("KRW-BTC").expect("market");
                c.roster.push(holder);
                c.account_flow = Some(shortfall_flow("BTC"));
                c.ack = blocked("NON_KRW_POSITION_SHORTFALL", "코인이 장부보다 적습니다");
            }),
            expect(
                S::NeedsReconciliation,
                Some((Release, true, Some("sess-stopped"))),
                OwnerDesktop,
                None,
            ),
        ),
        (
            "대조 필요: 다른 코인을 가진 종료 세션은 부족분의 원인이 아니므로 해제를 권하지 않는다",
            case(|c| {
                c.session = Some(session(json!({ "state": "NEEDS_RECONCILIATION" })));
                c.roster.push(stopped_holder());
                c.account_flow = Some(shortfall_flow("BTC"));
                c.ack = blocked("NON_KRW_POSITION_SHORTFALL", "코인이 장부보다 적습니다");
            }),
            expect(
                S::NeedsReconciliation,
                Some((Ack, false, Some("sess-live-1"))),
                OwnerDesktop,
                None,
            ),
        ),
        (
            "계좌 실시간 연결 끊김",
            case(|c| c.feed = Some(feed(RealtimeConnectionState::Stale))),
            expect(
                S::AccountFeedDown,
                Some((Refresh, true, None)),
                AiOrOwner,
                Some("새 주문은 막힙니다"),
            ),
        ),
        (
            "계좌 연결: 자동 재연결 중이면 몇 번째 시도이고 언제인지 말한다",
            case(|c| {
                let mut value = feed(RealtimeConnectionState::Connecting);
                value.retry = Some(RealtimeRetryView {
                    attempt: 3,
                    backoff_ms: 8_000,
                    next_retry_at_utc: ts("2026-12-08T00:01:05Z"),
                });
                c.feed = Some(value);
            }),
            expect(
                S::AccountFeedDown,
                Some((Refresh, true, None)),
                AiOrOwner,
                Some("자동으로 다시 연결하는 중입니다 (3번째 시도, 약 5초 뒤)"),
            ),
        ),
        (
            "계좌 연결: 인증 실패로 멈춘 연결은 사람이 키·IP를 고쳐야 한다고 말한다",
            case(|c| {
                let mut value = feed(RealtimeConnectionState::Error);
                value.failure_code = Some(RealtimeFeedFailureCode::AuthenticationIp);
                c.feed = Some(value);
            }),
            expect(
                S::AccountFeedDown,
                None,
                OwnerDesktop,
                Some("API 키와 허용 IP"),
            ),
        ),
        (
            "계좌 연결: 인증이 아닌 오류로 멈추면 키·IP를 탓하지 않고 데스크톱 재시작을 권한다",
            case(|c| c.feed = Some(feed(RealtimeConnectionState::Error))),
            expect(
                S::AccountFeedDown,
                Some((RestartAccountFeed, true, None)),
                OwnerDesktop,
                Some("자동 재연결이 멈췄습니다"),
            ),
        ),
        (
            "계좌 연결: 멈춘 연결은 다시 읽어도 돌아오지 않으므로 데스크톱 재시작이 다음 단계다",
            case(|c| c.feed = Some(feed(RealtimeConnectionState::Stopped))),
            expect(
                S::AccountFeedDown,
                Some((RestartAccountFeed, true, None)),
                OwnerDesktop,
                Some("데스크톱에서 계좌 연결을 다시 시작"),
            ),
        ),
        (
            "연결 상태를 읽은 적이 없으면 끊겼다고 하지 않는다",
            case(|c| c.feed = None),
            expect(S::Running, None, Nobody, None),
        ),
        (
            "세션 없음: 시작 버튼 없이 AI가 시작한다고만 말한다",
            case(|c| {
                c.session = None;
                c.roster.clear();
                c.management = None;
            }),
            expect(S::NoSession, None, Ai, Some("AI 에이전트가 시작합니다")),
        ),
        (
            "진입 준비 상태를 읽지 못했으면 정상이라고 하지 않는다",
            case(|c| {
                c.gate = gate(false, &[], &[]);
                c.gate.headline.glyph = LiveOpsGlyphDto::Unknown;
            }),
            expect(
                S::Unknown,
                Some((Refresh, true, None)),
                AiOrOwner,
                Some("업비트에서 직접 확인하십시오"),
            ),
        ),
        (
            "전략 시간 종료: 강제 손절이 지키는 중",
            case(|c| c.session = Some(session(ended.clone()))),
            expect(
                S::WindowEndedGuardingStop,
                None,
                Nobody,
                Some("손절만 지키는 중"),
            ),
        ),
        (
            "전략 시간 종료인데 손절이 없으면 지킨다고 하지 않는다",
            case(|c| {
                c.session = Some(session(ended.clone()));
                c.management = Some(management(|m| m.stop_loss = StopLoss::None));
            }),
            expect(
                S::OutsideWindow,
                None,
                OwnerDesktop,
                Some("지킬 손절이 없습니다"),
            ),
        ),
        (
            "세션 종료·보유 기록 남음: 보고 있는 세션이 보유 중",
            case(|c| {
                c.session = Some(stopped_holder());
                c.roster = vec![stopped_holder()];
                c.management = Some(management(|m| {
                    m.session_state = AutomationSessionState::Stopped;
                }));
            }),
            expect(
                S::StoppedHoldingRecord,
                Some((Release, true, Some("sess-stopped"))),
                OwnerDesktop,
                Some("KRW-ETH 보유 기록"),
            ),
        ),
        (
            "세션 종료·보유 기록 남음: 보유한 세션이 선택된 세션이 아니어도 바로 해제할 수 있다",
            case(|c| c.roster.push(stopped_holder())),
            expect(
                S::StoppedHoldingRecord,
                Some((Release, true, Some("sess-stopped"))),
                OwnerDesktop,
                Some("종료된 KRW-ETH 세션"),
            ),
        ),
        (
            "손절 없는 보유분의 경고는 다른 세션의 보유 기록보다 먼저 말한다",
            case(|c| {
                c.session = Some(session(ended.clone()));
                c.management = Some(management(|m| m.stop_loss = StopLoss::None));
                c.roster.push(stopped_holder());
            }),
            expect(
                S::OutsideWindow,
                None,
                OwnerDesktop,
                Some("지킬 손절이 없습니다"),
            ),
        ),
        (
            "신규 진입 차단은 평상 상태이므로 해제할 보유 기록이 있으면 해제가 먼저다",
            case(|c| {
                c.gate = gate(false, &["TRANSMISSION_BLOCKED"], &[]);
                c.roster.push(stopped_holder());
            }),
            expect(
                S::StoppedHoldingRecord,
                Some((Release, true, Some("sess-stopped"))),
                OwnerDesktop,
                Some("종료된 KRW-ETH 세션"),
            ),
        ),
        (
            "전략 시간이 시작되기 전에는 새 주문을 낼 준비가 됐다고 하지 않는다",
            case(|c| {
                c.session = Some(session(json!({ "active_from": "2026-12-08T09:00:00Z" })));
                c.management = Some(management(|m| {
                    m.position = Holding::None;
                    m.status = ManagementStatus::Flat;
                }));
            }),
            expect(
                S::OutsideWindow,
                None,
                Nobody,
                Some("아직 시작되지 않았습니다"),
            ),
        ),
        (
            "\"거래 제어\" 블록을 가리키는 문장은 \"자세히\" 안에 있다고 말한다",
            case(|c| c.gate = gate(false, &["TRADING_CONTROL_PAUSED"], &[])),
            expect(
                S::EntryBlocked,
                None,
                AiOrOwner,
                Some("\"자세히\"의 \"거래 제어\" 블록"),
            ),
        ),
        (
            "모르는 사유 코드는 이름 대신 \"자세히\"를 가리킨다",
            case(|c| c.gate = gate(false, &["SOMETHING_NEW_CODE"], &[])),
            expect(S::EntryBlocked, None, Nobody, Some("자세히")),
        ),
        (
            "아는 사유는 한국어 이름으로 말한다",
            case(|c| c.gate = gate(false, &["LIVE_ACTIVATION_FEED_NOT_FRESH"], &[])),
            expect(S::EntryBlocked, None, Nobody, Some("확정 시세 지연")),
        ),
        (
            "전송 꺼짐은 데스크톱에서만 켤 수 있다",
            case(|c| c.gate = gate(false, &["TRANSMISSION_BLOCKED"], &[])),
            expect(
                S::EntryBlocked,
                None,
                OwnerDesktop,
                Some("실주문 전송이 꺼져 있습니다"),
            ),
        ),
        (
            "모르는 복구 사유 코드도 본문에 나오지 않는다",
            case(|c| {
                c.session = Some(session(json!({
                    "state": "NEEDS_RECONCILIATION",
                    "recovery_reason": "RECOVERY:SOMETHING_NEW",
                })));
                c.management = Some(management(|m| {
                    m.session_state = AutomationSessionState::NeedsReconciliation;
                    m.recovery_reason = Some("RECOVERY:SOMETHING_NEW".to_owned());
                    m.position = Holding::None;
                }));
            }),
            expect(S::NeedsReconciliation, None, Nobody, None),
        ),
        (
            "전송 상태를 모르면 정상이라고 하지 않는다",
            case(|c| c.send_unknown = true),
            expect(S::Unknown, Some((Refresh, true, None)), AiOrOwner, None),
        ),
        (
            "장애 세션은 재개할 수 없고 새 세션은 AI가 시작한다",
            case(|c| c.session = Some(session(json!({ "state": "FAULTED" })))),
            expect(S::Faulted, None, Ai, Some("중지만 가능합니다")),
        ),
        (
            "긴급 정지는 다른 모든 것보다 먼저 말한다",
            case(|c| {
                c.emergency = true;
                c.send_unknown = true;
                c.feed = Some(feed(RealtimeConnectionState::Stale));
            }),
            expect(
                S::EmergencyStopped,
                None,
                OwnerDesktop,
                Some("손절 주문도 나가지 않습니다"),
            ),
        ),
    ]
}

fn run(case: &Case) -> super::Band {
    let roster = case.roster.iter().collect::<Vec<_>>();
    derive_band(&BandInput {
        session: case.session.as_ref(),
        roster: &roster,
        gate: &case.gate,
        management: case.management.as_ref(),
        ack: &case.ack,
        account_flow: case.account_flow.as_ref(),
        send_unknown: case.send_unknown,
        emergency_latched: case.emergency,
        private_feed: case.feed.as_ref(),
        resumable: case.resumable,
        order_control_available: Some(true),
        now: ts(NOW),
    })
}

#[test]
fn band_table_matches_the_desktop_ladder_with_server_authority() {
    for (name, case, expected) in rows() {
        let band = run(&case);
        let action = &band.action;
        assert_eq!(band.state, expected.state, "{name}");
        assert_eq!(action.who, expected.who, "{name}");
        let got = (action.id != LiveNextActionId::None).then(|| {
            (
                action.id,
                action.enabled,
                action
                    .target_session_id
                    .as_ref()
                    .map(AutomationSessionId::as_str),
            )
        });
        assert_eq!(got, expected.action, "{name}");
        // A raw wire code never reaches the headline, the cause or a disabled reason.
        for text in [
            band.headline.as_str(),
            band.cause.as_str(),
            action.disabled_reason_ko.as_deref().unwrap_or_default(),
        ] {
            assert!(!contains_raw_code(text), "{name}: raw code in {text:?}");
        }
        if let Some(phrase) = expected.says {
            let both = format!("{} {}", band.headline, band.cause);
            assert!(both.contains(phrase), "{name}: {both:?} lacks {phrase:?}");
        }
        // Exactly one primary step: a named step has a label, a disabled one says why,
        // and "no step" is never offered as enabled.
        if action.id == LiveNextActionId::None {
            assert!(!action.enabled && action.tool_hint.is_none(), "{name}");
        } else {
            assert!(!action.label_ko.is_empty(), "{name}");
        }
        if !action.enabled && action.id != LiveNextActionId::None {
            assert!(action.disabled_reason_ko.is_some(), "{name}");
        }
        // An AI-reachable step names the tool it calls; a desktop-only step names none.
        if action.id != LiveNextActionId::None {
            assert_eq!(
                action.tool_hint.is_some(),
                matches!(action.who, LiveActionWho::Ai | LiveActionWho::AiOrOwner),
                "{name}"
            );
        }
        // "정상 운용" is only ever said with nothing to announce.
        if band.state == LiveStatusState::Running {
            assert!(!band.alert, "{name}");
        }
    }
}

#[test]
fn disabled_resume_names_the_short_readiness_cell_and_not_an_off_one() {
    let band = run(&case(|c| {
        c.session = Some(session(json!({ "state": "PAUSED" })));
        c.management = Some(management(|m| {
            m.session_state = AutomationSessionState::Paused;
            m.can_resume = Some(false);
        }));
        c.resumable = false;
        c.gate = gate(
            false,
            &[],
            &[
                ("제어·전송", LiveOpsGlyphDto::Error),
                ("실시간 시세", LiveOpsGlyphDto::Off),
            ],
        );
    }));
    let reason = band.action.disabled_reason_ko.expect("disabled reason");
    assert!(reason.contains("제어·전송"), "{reason}");
    assert!(!reason.contains("실시간 시세"), "{reason}");
}

#[test]
fn an_unrecognised_admission_code_is_never_calm_and_stays_in_detail_codes() {
    let mut held = session(json!({}));
    if let Some(risk) = held.account_risk.as_mut() {
        risk.admission_block_reasons = vec!["SOMETHING_NEW_BLOCK".to_owned()];
    }
    let derived = derive_position_management(&ManagementInputs {
        session: &held,
        now: ts(NOW),
        live_send_enabled: Some(true),
        order_admission_blocked: Some(false),
        emergency_latched: false,
        order_control_available: Some(true),
    });
    assert_eq!(derived.status, ManagementStatus::Unmanaged);
    assert_eq!(
        derived.reasons.first().map(|reason| reason.code),
        Some(ReasonCode::AdmissionUnrecognised)
    );

    let gate = gate(true, &[], &[]);
    let roster = super::super::gate_roster::build_live_roster(
        std::slice::from_ref(&held),
        &std::collections::HashMap::new(),
    );
    let projection = super::project_live_status(&super::LiveStatusFacts {
        now: ts(NOW),
        roster: &roster,
        roster_truncated: false,
        session: Some(&held),
        gate: &gate,
        emergency_latched: false,
        live_send: super::super::LiveSendStateDto::On,
        trading_control: None,
        live_order_control: None,
        realtime: None,
    });
    assert_eq!(projection.state, LiveStatusState::NeedsAttention);
    assert!(
        !contains_raw_code(&projection.cause_ko),
        "{}",
        projection.cause_ko
    );
    assert!(
        projection
            .detail_codes
            .iter()
            .any(|code| code.contains("SOMETHING_NEW_BLOCK")),
        "{:?}",
        projection.detail_codes
    );
}

#[test]
fn holdings_are_the_account_total_and_the_strategy_sum_and_unknown_is_null() {
    let mine = session(json!({ "releasable_quantity": "0.004" }));
    let other_same_market = session(json!({
        "session_id": "sess-other",
        "state": "STOPPED",
        "releasable_quantity": "0.001",
    }));
    let other_market = stopped_holder();
    let roster = vec![&mine, &other_same_market, &other_market];
    let facts = holdings(&mine, &roster, false);
    assert_eq!(facts.symbol, "BTC");
    assert_eq!(
        facts.account_total_quantity.map(|q| q.get().to_string()),
        Some("0.01".to_owned())
    );
    assert_eq!(
        facts.strategy_bought_quantity.map(|q| q.get().to_string()),
        Some("0.005".to_owned())
    );
    assert_eq!(facts.unavailable_reason, None);

    // The symbol is the session market's base asset, never a fixed BTC.
    assert_eq!(holdings(&other_market, &[], false).symbol, "ETH");
    // A cut roster may miss sessions on this market; a session without the field is unknown.
    let cut = holdings(&mine, &roster, true);
    assert_eq!(cut.strategy_bought_quantity, None);
    assert!(cut.unavailable_reason.is_some());
    let unknown = holdings(&session(json!({})), &[], false);
    assert_eq!(unknown.strategy_bought_quantity, None);
    // A balance that is not fresh is no account total, never zero.
    let mut late = mine.clone();
    if let Some(risk) = late.account_risk.as_mut() {
        risk.balance.freshness = crate::contracts::AutomationFreshness::Delayed;
    }
    assert_eq!(holdings(&late, &roster, false).account_total_quantity, None);
}

#[test]
fn an_acknowledgement_needs_a_balance_read_within_the_session_bound() {
    let flow = json!({
        "acknowledged_flow_krw": "0",
        "acknowledged_deposits_krw": "0",
        "acknowledged_withdrawals_krw": "0",
        "acknowledgement_count": 0,
        "adjusted_reference_equity_krw": null,
        "unexplained": {
            "snapshot_sequence": 1,
            "observed_at_utc": CANDLE,
            "differing_currencies": ["KRW"],
            "delta_krw": "10000",
            "acknowledgeable": true,
        },
    });
    let mut fresh = session(json!({}));
    if let Some(risk) = fresh.account_risk.as_mut() {
        risk.external_account_flow = Some(serde_json::from_value(flow).expect("flow"));
    }
    assert!(matches!(
        derive_ack_offer(&fresh, ts(NOW)),
        AckOffer::Ready {
            direction: Some(AckDirection::Deposit),
            ..
        }
    ));
    // 60 s bound, read 61 s old.
    assert_eq!(
        derive_ack_offer(&fresh, ts("2026-12-08T00:01:01Z")),
        AckOffer::Stale
    );
}

/// `project_live_status` for `session` among `sessions`, with trading control running, both
/// feeds ready and readiness open: everything outside the session is calm.
fn project(
    session: &AutomationSessionView,
    sessions: &[AutomationSessionView],
) -> crate::contracts::LiveStatusProjection {
    project_lane(session, sessions, &gate(true, &[], &[]), false)
}

/// As `project`, over `gate`; `disclose_amounts` is the `live_status` tool lane.
fn project_lane(
    session: &AutomationSessionView,
    sessions: &[AutomationSessionView],
    gate: &GateModelDto,
    disclose_amounts: bool,
) -> crate::contracts::LiveStatusProjection {
    use backcraft_upbit::upbit::control::{
        ExchangeReadMode, TradingControlState, TradingControlStatus,
    };
    let control = TradingControlStatus {
        exchange_read_mode: ExchangeReadMode::LiveRead,
        live_trading_enabled: true,
        state: TradingControlState::Running,
        sequence: 1,
        observed_at_utc: NOW.to_owned(),
        order_admission_blocked: false,
        emergency_latched: false,
        denied_code: None,
        receipt: None,
    };
    let mut realtime = crate::contracts::RealtimeStatus {
        observed_at_utc: ts(NOW),
        market: feed(RealtimeConnectionState::Ready),
        private: feed(RealtimeConnectionState::Ready),
    };
    realtime.private.ready_for_decisions = true;
    let roster =
        super::super::gate_roster::build_live_roster(sessions, &std::collections::HashMap::new());
    super::project_with_amounts(
        &super::LiveStatusFacts {
            now: ts(NOW),
            roster: &roster,
            roster_truncated: false,
            session: Some(session),
            gate,
            emergency_latched: false,
            live_send: super::super::LiveSendStateDto::On,
            trading_control: Some(&control),
            live_order_control: None,
            realtime: Some(&realtime),
        },
        disclose_amounts,
    )
    .0
}

#[test]
fn a_fresh_held_running_session_projects_running_with_both_holding_numbers() {
    let held = session(json!({ "releasable_quantity": "0.004" }));
    let projection = project(&held, std::slice::from_ref(&held));
    assert_eq!(projection.state, LiveStatusState::Running, "{projection:?}");
    assert!(!projection.alert);
    assert_eq!(projection.next_action.id, LiveNextActionId::None);
    let facts = projection.holdings.expect("holdings");
    assert_eq!(facts.symbol, "BTC");
    assert_eq!(
        facts.account_total_quantity.map(|q| q.get().to_string()),
        Some("0.01".to_owned())
    );
    assert_eq!(
        facts.strategy_bought_quantity.map(|q| q.get().to_string()),
        Some("0.004".to_owned())
    );
    assert!(
        projection.detail_codes.is_empty(),
        "{:?}",
        projection.detail_codes
    );
}

#[test]
fn raw_code_guard_matches_the_desktop_pattern() {
    for raw in [
        "LIVE_ACTIVATION_FEED_NOT_FRESH",
        "사유 RECOVERY:X_Y 입니다",
        "A_1",
    ] {
        assert!(contains_raw_code(raw), "{raw}");
    }
    for calm in [
        "KRW-BTC",
        "LIVE",
        "BTC, KRW",
        "_A",
        "a_b",
        "정상 운용 중입니다",
    ] {
        assert!(!contains_raw_code(calm), "{calm}");
    }
}

#[test]
fn an_unknown_holding_outside_running_alerts_and_points_at_upbit() {
    for state in [
        AutomationSessionState::Paused,
        AutomationSessionState::NeedsReconciliation,
        AutomationSessionState::Faulted,
    ] {
        let wire = serde_json::to_value(state).expect("state");
        let band = run(&case(|c| {
            c.session = Some(session(json!({ "state": wire })));
            c.management = Some(management(|m| {
                m.session_state = state;
                m.position = Holding::Unknown;
            }));
        }));
        assert!(band.alert, "{state:?}");
        assert!(
            band.cause.contains("업비트에서 직접 확인하십시오"),
            "{state:?}: {}",
            band.cause
        );
    }
    // Readiness unread over a known flat position: no Upbit tail.
    let band = run(&case(|c| {
        c.gate.headline.glyph = LiveOpsGlyphDto::Unknown;
        c.management = Some(management(|m| m.position = Holding::None));
    }));
    assert!(
        !band.cause.contains("업비트에서 직접 확인하십시오"),
        "{}",
        band.cause
    );
}

#[test]
fn a_paused_session_without_a_risk_read_does_not_offer_resume() {
    let mut paused = session(json!({ "state": "PAUSED" }));
    paused.account_risk = None;
    let projection = project(&paused, std::slice::from_ref(&paused));
    assert_eq!(projection.state, LiveStatusState::Paused);
    assert_eq!(projection.next_action.id, LiveNextActionId::Resume);
    assert!(!projection.next_action.enabled);
    assert_eq!(
        projection.next_action.disabled_reason_ko.as_deref(),
        Some("손실 한도를 아직 읽지 못했습니다")
    );
}

#[test]
fn the_account_view_shows_a_paused_holder_over_a_calm_flat_session() {
    let mut flat = session(json!({ "session_id": "sess-a" }));
    if let Some(risk) = flat.account_risk.as_mut() {
        risk.balance.base_total =
            Some(crate::contracts::AssetQuantity::new(Decimal::ZERO).expect("zero"));
        risk.balance.base_free = risk.balance.base_total;
    }
    let paused = session(json!({
        "session_id": "sess-b",
        "state": "PAUSED",
        "releasable_quantity": "0.01",
    }));
    let sessions = [flat.clone(), paused.clone()];
    let calm = project(&flat, &sessions);
    let held = project(&paused, &sessions);
    assert_eq!(calm.state, LiveStatusState::Running, "{calm:?}");
    assert_eq!(held.state, LiveStatusState::Paused);
    assert!(held.alert);
    // The flat session is the desktop's default row; the paused holder still wins.
    assert!(account_key(&held, false) < account_key(&calm, true));
}

#[test]
fn the_account_view_shows_a_running_session_over_a_finished_one() {
    let running = session(json!({ "session_id": "sess-a" }));
    let stopped = session(json!({ "session_id": "sess-b", "state": "STOPPED" }));
    let sessions = [running.clone(), stopped.clone()];
    let live = project(&running, &sessions);
    let done = project(&stopped, &sessions);
    assert_eq!(live.state, LiveStatusState::Running, "{live:?}");
    assert_eq!(done.state, LiveStatusState::Stopped, "{done:?}");
    // Even when the stopped session is the desktop's default row, the running one wins.
    assert!(account_key(&live, false) < account_key(&done, true));
}

/// A `NEEDS_RECONCILIATION` session whose account shows an unexplained 50,000 KRW deposit, after
/// the server auto-acknowledged a 10,000 KRW one.
fn deposit_session() -> AutomationSessionView {
    let mut value = session(json!({
        "state": "NEEDS_RECONCILIATION",
        "releasable_quantity": "0.004",
    }));
    if let Some(risk) = value.account_risk.as_mut() {
        risk.external_account_flow = Some(
            serde_json::from_value(json!({
                "acknowledged_flow_krw": "10000",
                "acknowledged_deposits_krw": "10000",
                "acknowledged_withdrawals_krw": "0",
                "acknowledgement_count": 1,
                "adjusted_reference_equity_krw": null,
                "unexplained": {
                    "snapshot_sequence": 2,
                    "observed_at_utc": "2026-12-08T00:00:30Z",
                    "differing_currencies": ["KRW"],
                    "delta_krw": "50000",
                    "acknowledgeable": true,
                },
                "last_auto_acknowledgement": {
                    "amount_krw": "10000",
                    "observed_at_utc": CANDLE,
                },
            }))
            .expect("flow"),
        );
    }
    value
}

/// A coin bought on the exchange by hand while a buy order is open: KRW down, BTC up.
fn hand_bought_session() -> AutomationSessionView {
    let mut value = session(json!({
        "state": "NEEDS_RECONCILIATION",
        "releasable_quantity": "0.004",
    }));
    if let Some(risk) = value.account_risk.as_mut() {
        risk.external_account_flow = Some(shortfall_flow("BTC"));
        if let Some(unexplained) = risk
            .external_account_flow
            .as_mut()
            .and_then(|flow| flow.unexplained.as_mut())
        {
            unexplained.delta_krw = Some(SignedAmount::new(Decimal::from(-30_000)).expect("delta"));
            unexplained.asset_deltas[0].delta =
                SignedAmount::new("0.0003".parse::<Decimal>().expect("decimal")).expect("delta");
            unexplained.blocked_reasons = vec!["OPEN_OR_RESERVED_ORDERS".to_owned()];
        }
        risk.risk.open_order_count = 1;
        risk.balance.quote_exchange_locked =
            Some(crate::contracts::QuoteAmount::new(Decimal::from(12_000)).expect("locked"));
    }
    value
}

/// The running held session with its daily loss limit used up, as the server reports it: the
/// guard blocks admission under `DAILY_LOSS_LIMIT_REACHED`.
fn loss_spent_session(used: Option<&str>) -> AutomationSessionView {
    let mut value = session(json!({ "releasable_quantity": "0.004" }));
    if let Some(risk) = value.account_risk.as_mut() {
        risk.effective_loss.used_krw = used.map(|text| {
            crate::contracts::QuoteAmount::new(text.parse::<Decimal>().expect("decimal"))
                .expect("amount")
        });
        risk.effective_loss.admission_blocked = true;
        risk.effective_loss.block_reasons = vec!["DAILY_LOSS_LIMIT_REACHED".to_owned()];
        risk.admission_block_reasons = vec!["DAILY_LOSS_LIMIT_REACHED".to_owned()];
    }
    value
}

/// A flat session whose capital allocation has expired, so it admits no new risk.
fn expired_allocation_session() -> AutomationSessionView {
    let mut value = flat_session();
    if let Some(risk) = value.account_risk.as_mut() {
        risk.admission_block_reasons = vec!["CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK".to_owned()];
        risk.capital_allocation = Some(capital_allocation(false));
    }
    value
}

/// A bound capital allocation of 500,000 KRW, 120,000 KRW still available for buys; `valid`
/// is whether it admits new risk now.
fn capital_allocation(valid: bool) -> Box<crate::contracts::AutomationCapitalAllocationProjection> {
    Box::new(serde_json::from_value(json!({
        "allocation": {
            "allocation_id": "alloc-1",
            "account_identity": "acct-upbit-1",
            "mode": "LIVE",
            "policy_ref": {
                "policy_id": "pol-1",
                "revision_id": "rev-1",
                "definition_digest": ContentHash::of_bytes(b"def"),
            },
            "approval_id": "appr-1",
            "approval_digest": ContentHash::of_bytes(b"approval"),
            "allocated_amount_krw": "500000",
            "strategy_held_funds_krw": "0",
            "risk_limits": {
                "max_order_notional_krw": "100000",
                "max_asset_exposure_krw": "300000",
                "max_loss_krw": "50000",
            },
            "valid_from_utc": "2026-12-01T00:00:00Z",
            "valid_until_utc": if valid { "2026-12-31T00:00:00Z" } else { "2026-12-07T00:00:00Z" },
            "version": 1,
            "state": "ACTIVE",
            "created_at_utc": "2026-12-01T00:00:00Z",
            "updated_at_utc": "2026-12-01T00:00:00Z",
            "last_request_id": "req-alloc-1",
        },
        "effective_limits": {
            "max_order_notional_krw": "100000",
            "max_daily_notional_krw": "500000",
            "max_asset_exposure_krw": "300000",
            "max_strategy_loss_krw": "50000",
            "max_account_daily_loss_krw": "50000",
        },
        "currently_valid_for_new_risk": valid,
        "total_active_allocated_krw": "500000",
        "strategy_base_qty": "0",
        "strategy_loss_limit_reached": false,
        "segregation": {
            "external_flows": {
                "acknowledged_net_krw": "0",
                "acknowledged_deposits_krw": "0",
                "acknowledged_withdrawals_krw": "0",
                "acknowledgement_count": 0,
                "has_unexplained_divergence": false,
            },
            "unresolved_orders": {
                "account_unresolved_count": 0,
                "account_unresolved_reserved_quote_krw": "0",
                "blocking_new_risk": false,
            },
            "held_funds": {
                "account_held_funds_krw": "0",
                "strategy_held_funds_krw": "0",
                "other_strategies_held_funds_krw": "0",
                "total_held_funds_krw": "0",
            },
            "strategy_cash": {
                "allocated_amount_krw": "500000",
                "settled_buy_funds_krw": "380000",
                "settled_sell_funds_krw": "0",
                "settled_paid_fees_krw": "0",
                "settled_net_quote_cashflow_krw": "-380000",
                "active_reserved_quote_krw": "0",
                "strategy_unreserved_krw": "120000",
                "effective_available_for_buy_krw": "120000",
            },
        },
    })).expect("capital allocation"))
}

fn flat_session() -> AutomationSessionView {
    let mut value = session(json!({ "releasable_quantity": "0" }));
    if let Some(risk) = value.account_risk.as_mut() {
        risk.balance.base_total =
            Some(crate::contracts::AssetQuantity::new(Decimal::ZERO).expect("zero"));
    }
    value
}

/// Row name, session, gate, phrases the tool cause names, amount kinds in order.
type AmountRow<'a> = (
    &'static str,
    AutomationSessionView,
    &'a GateModelDto,
    Vec<&'static str>,
    Vec<crate::contracts::LiveStatusAmountKind>,
);

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table: each entry is one amounts row, checked on both lanes"
)]
fn amounts_are_named_on_the_tool_lane_and_never_on_the_desktop_lane() {
    use crate::contracts::LiveStatusAmountKind as K;
    // As the readiness projection reports it: its budget code, then the account guard's own.
    let loss_gate = gate(
        false,
        &["LOSS_LIMIT_REACHED", "DAILY_LOSS_LIMIT_REACHED"],
        &[],
    );
    let capital_gate = gate(false, &["CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK"], &[]);
    let calm_gate = gate(true, &[], &[]);
    let rows: Vec<AmountRow<'_>> = vec![
        (
            "금액 있음: 장부와 다른 입금, 마지막 자동 인정, 두 보유 수량",
            deposit_session(),
            &calm_gate,
            vec![
                "장부와의 차이는 입금 +50,000원입니다",
                "서버가 마지막으로 자동 인정한 입금은 +10,000원입니다",
                "실제 보유 수량은 0.01 BTC이고 AI가 산 수량은 0.004 BTC입니다",
            ],
            vec![
                K::AccountFlowDifferenceKrw,
                K::LastAutoAcknowledgedDepositKrw,
                K::AccountHoldingQuantity,
                K::StrategyBoughtQuantity,
            ],
        ),
        (
            "금액 있음: 손으로 산 코인은 원화와 코인 차이로, 미체결 주문의 묶인 원화와 함께",
            hand_bought_session(),
            &calm_gate,
            vec![
                "장부와의 차이는 원화 -30,000원, BTC +0.0003입니다",
                "미체결 주문 1건에 묶인 원화는 12,000원입니다",
            ],
            vec![
                K::AccountFlowDifferenceKrw,
                K::AccountFlowDifferenceAsset,
                K::OpenOrderLockedKrw,
                K::AccountHoldingQuantity,
                K::StrategyBoughtQuantity,
            ],
        ),
        (
            "금액 있음: 손실 한도의 사용·한도·남은 한도",
            loss_spent_session(Some("50000")),
            &loss_gate,
            vec![
                "일일 손실 한도 도달 · 일일 손실은 한도 50,000원 중 50,000원을 썼고 남은 한도는 0원입니다",
            ],
            vec![
                K::LossUsedKrw,
                K::LossLimitKrw,
                K::LossRemainingKrw,
                K::AccountHoldingQuantity,
                K::StrategyBoughtQuantity,
            ],
        ),
        (
            "금액 있음: 유효하지 않은 자본 배정과 그중 매수에 쓸 수 있는 금액",
            expired_allocation_session(),
            &capital_gate,
            vec![
                "자본 배정 무효 · 이 전략에 배정된 자본은 500,000원이고 그중 매수에 쓸 수 있는 금액은 120,000원입니다",
                "자본 배정이 지금 유효하지 않아 새로 사지 않습니다",
            ],
            vec![K::CapitalAllocatedKrw, K::CapitalAvailableForBuyKrw],
        ),
        (
            "금액 없음: 사용한 손실을 읽지 못하면 0으로 말하지 않는다",
            loss_spent_session(None),
            &loss_gate,
            vec![],
            vec![K::AccountHoldingQuantity, K::StrategyBoughtQuantity],
        ),
        (
            "금액 없음: 보유도 차이도 없는 정상 운용",
            flat_session(),
            &calm_gate,
            vec![],
            vec![],
        ),
    ];
    for (name, value, gate, phrases, kinds) in rows {
        let sessions = std::slice::from_ref(&value);
        let tool = project_lane(&value, sessions, gate, true);
        let desktop = project_lane(&value, sessions, gate, false);
        for phrase in &phrases {
            assert!(
                tool.cause_ko.contains(phrase),
                "{name}: {} lacks {phrase}",
                tool.cause_ko
            );
        }
        assert_eq!(
            tool.amounts
                .iter()
                .map(|amount| amount.kind)
                .collect::<Vec<_>>(),
            kinds,
            "{name}"
        );
        assert!(
            !contains_raw_code(&tool.cause_ko),
            "{name}: {}",
            tool.cause_ko
        );
        // 숨김: the desktop lane is the same answer with no amount anywhere.
        assert!(desktop.amounts.is_empty(), "{name}");
        assert!(tool.cause_ko.starts_with(&desktop.cause_ko), "{name}");
        assert_eq!(
            (desktop.state, &desktop.headline_ko, &desktop.next_action),
            (tool.state, &tool.headline_ko, &tool.next_action),
            "{name}"
        );
        for text in [
            desktop.headline_ko.as_str(),
            desktop.cause_ko.as_str(),
            desktop.next_action.label_ko.as_str(),
            desktop
                .next_action
                .disabled_reason_ko
                .as_deref()
                .unwrap_or_default(),
        ] {
            assert!(
                !text.chars().any(|c| c.is_ascii_digit()),
                "{name}: amount in {text:?}"
            );
        }
        if kinds.is_empty() {
            assert_eq!(tool.cause_ko, desktop.cause_ko, "{name}");
        }
    }
    let deposit = project_lane(&deposit_session(), &[deposit_session()], &calm_gate, true);
    assert_eq!(
        deposit
            .amounts
            .first()
            .map(|amount| (amount.value.get().to_string(), amount.unit.as_str())),
        Some(("50000".to_owned(), "KRW"))
    );
}

/// A STOPPED LIVE session (no coin) whose account shows an unexplained difference, with the
/// sessions an acknowledgement would settle: `[]` when no LIVE session on the account is active.
fn stopped_flow_session(
    delta_krw: &str,
    asset_deltas: &Value,
    affected: Option<Value>,
) -> AutomationSessionView {
    let mut value = session(json!({
        "session_id": "sess-stopped",
        "state": "STOPPED",
        "releasable_quantity": "0",
    }));
    let mut unexplained = json!({
        "snapshot_sequence": 3,
        "observed_at_utc": "2026-12-08T00:00:30Z",
        "differing_currencies": ["KRW"],
        "delta_krw": delta_krw,
        "asset_deltas": asset_deltas,
        "acknowledgeable": true,
    });
    if let (Some(list), Value::Object(fields)) = (affected, &mut unexplained) {
        fields.insert("affected_sessions".to_owned(), list);
    }
    if let Some(risk) = value.account_risk.as_mut() {
        risk.balance.base_total =
            Some(crate::contracts::AssetQuantity::new(Decimal::ZERO).expect("zero"));
        risk.external_account_flow = Some(
            serde_json::from_value(json!({
                "acknowledged_flow_krw": "0",
                "acknowledged_deposits_krw": "0",
                "acknowledged_withdrawals_krw": "0",
                "acknowledgement_count": 0,
                "adjusted_reference_equity_krw": null,
                "unexplained": unexplained,
            }))
            .expect("flow"),
        );
    }
    value
}

#[test]
fn a_stopped_session_offers_the_acknowledgement_only_when_no_session_on_the_account_is_active() {
    // Inflow: the AI may acknowledge it through the stopped session, which stays stopped.
    let inflow = stopped_flow_session("10000", &json!([]), Some(json!([])));
    let projection = project(&inflow, std::slice::from_ref(&inflow));
    assert_eq!(projection.state, LiveStatusState::NeedsReconciliation);
    assert!(
        projection.headline_ko.contains("새 세션을 시작하기 전에"),
        "{}",
        projection.headline_ko
    );
    assert!(
        projection
            .cause_ko
            .contains("종료된 채로 남아 재개할 필요가 없습니다"),
        "{}",
        projection.cause_ko
    );
    let action = &projection.next_action;
    assert_eq!(
        (action.id, action.enabled, action.who),
        (LiveNextActionId::Ack, true, LiveActionWho::AiOrOwner)
    );
    assert_eq!(action.tool_hint.as_deref(), Some(super::TOOL_ACKNOWLEDGE));
    assert_eq!(
        action
            .target_session_id
            .as_ref()
            .map(AutomationSessionId::as_str),
        Some("sess-stopped")
    );

    // A KRW outflow, or a coin that left even beside a KRW inflow, is the desktop's.
    for outflow in [
        stopped_flow_session("-10000", &json!([]), Some(json!([]))),
        stopped_flow_session(
            "10000",
            &json!([{ "currency": "ETH", "delta": "-0.1" }]),
            Some(json!([])),
        ),
    ] {
        let projection = project(&outflow, std::slice::from_ref(&outflow));
        let action = &projection.next_action;
        assert_eq!(
            (action.id, action.enabled, action.who),
            (LiveNextActionId::Ack, true, LiveActionWho::OwnerDesktop),
            "{projection:?}"
        );
        assert_eq!(action.tool_hint, None);
    }

    // With an active session on the account the store refuses the stopped one: that
    // session's own row carries the step.
    let elsewhere = stopped_flow_session(
        "10000",
        &json!([]),
        Some(json!([{ "session_id": "sess-live-1", "state": "RUNNING", "holds_position": false }])),
    );
    let calm = project(&elsewhere, std::slice::from_ref(&elsewhere));
    assert_eq!(calm.state, LiveStatusState::Stopped, "{calm:?}");
    assert_eq!(calm.next_action.id, LiveNextActionId::None);
    // The account view ranks the acknowledgeable stopped row above a calm stopped one.
    assert!(account_key(&projection_of(&inflow), false) < account_key(&calm, true));
}

fn projection_of(value: &AutomationSessionView) -> crate::contracts::LiveStatusProjection {
    project(value, std::slice::from_ref(value))
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one table: each entry is one session shape against the server's stop scope"
)]
fn the_hard_stop_is_said_to_work_only_where_the_server_still_sends_it() {
    const FLOW: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";
    // As the server reports it outside RUNNING: armed (a trigger price) but not "active".
    let shaped = |state: &str, reason: Option<&str>| {
        let mut value = session(json!({
            "state": state,
            "recovery_reason": reason,
            "releasable_quantity": "0.01",
        }));
        if let Some(protection) = value.protection.as_mut() {
            protection.protection_active = false;
        }
        if let Some(risk) = value.account_risk.as_mut() {
            risk.admission_block_reasons = vec!["SESSION_NOT_RUNNING".to_owned()];
            if let Some(code) = reason {
                risk.admission_block_reasons
                    .push(format!("RECOVERY:{code}"));
            }
            if reason == Some(FLOW) {
                // The fence's own loss reason, which the stop waives.
                risk.effective_loss.admission_blocked = true;
                risk.effective_loss.block_reasons =
                    vec!["LIVE_ACCOUNT_FLOW_UNRECONCILED".to_owned()];
            }
        }
        value
    };
    let with_loss = |mut value: AutomationSessionView, code: &str| {
        if let Some(risk) = value.account_risk.as_mut() {
            risk.effective_loss.admission_blocked = true;
            risk.effective_loss.block_reasons = vec![code.to_owned()];
        }
        value
    };
    let with_base_delta = |mut value: AutomationSessionView, delta: &str| {
        if let Some(risk) = value.account_risk.as_mut() {
            risk.external_account_flow = Some(
                serde_json::from_value(json!({
                    "acknowledged_flow_krw": "0",
                    "acknowledged_deposits_krw": "0",
                    "acknowledged_withdrawals_krw": "0",
                    "acknowledgement_count": 0,
                    "adjusted_reference_equity_krw": null,
                    "unexplained": {
                        "snapshot_sequence": 2,
                        "observed_at_utc": "2026-12-08T00:00:30Z",
                        "differing_currencies": ["BTC"],
                        "delta_krw": "0",
                        "asset_deltas": [{ "currency": "BTC", "delta": delta }],
                        "acknowledgeable": false,
                        "blocked_reasons": ["OPEN_OR_RESERVED_ORDERS"],
                    },
                }))
                .expect("flow"),
            );
        }
        value
    };
    let rows = vec![
        ("명시적 일시정지", shaped("PAUSED", None), true),
        (
            "입출금 대조 중 일시정지",
            shaped("PAUSED", Some(FLOW)),
            true,
        ),
        (
            "입출금 대조 필요",
            shaped("NEEDS_RECONCILIATION", Some(FLOW)),
            true,
        ),
        (
            "같은 코인이 장부보다 많으면 이 세션 몫만 팔므로 작동한다",
            with_base_delta(shaped("PAUSED", None), "0.002"),
            true,
        ),
        (
            "손절 기준가가 없으면 작동한다고 하지 않는다",
            {
                let mut value = shaped("PAUSED", None);
                if let Some(protection) = value.protection.as_mut() {
                    protection.stop_loss_trigger_price = None;
                }
                value
            },
            false,
        ),
        (
            "주문 대조 사유",
            shaped("PAUSED", Some("ORDER_READBACK_REQUIRED")),
            false,
        ),
        (
            "재시작 대조 사유",
            shaped(
                "PAUSED",
                Some("PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK"),
            ),
            false,
        ),
        (
            "같은 코인이 장부보다 적으면 손절도 거절된다",
            with_base_delta(shaped("PAUSED", Some(FLOW)), "-0.002"),
            false,
        ),
        (
            "오래된 현재 시세는 실행 중 청산처럼 손절에서도 면제된다",
            with_loss(
                shaped("PAUSED", None),
                "LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH",
            ),
            true,
        ),
        (
            "면제되지 않는 손실 사유는 손절도 막는다",
            with_loss(shaped("PAUSED", None), "LOSS_REFERENCE_UNAVAILABLE"),
            false,
        ),
    ];
    for (name, value, active) in rows {
        let projection = projection_of(&value);
        let cause = &projection.cause_ko;
        assert_eq!(
            cause.contains("강제 손절은 작동합니다"),
            active,
            "{name}: {cause}"
        );
        // A protected position does not send the owner to Upbit; an unprotected one does.
        assert_eq!(
            cause.contains("업비트에서 직접 확인하십시오"),
            !active,
            "{name}: {cause}"
        );
        assert!(projection.alert, "{name}");
    }

    // The live send switch refuses every order, the stop included.
    let paused = shaped("PAUSED", None);
    let off = derive_position_management(&ManagementInputs {
        session: &paused,
        now: ts(NOW),
        live_send_enabled: Some(false),
        order_admission_blocked: Some(false),
        emergency_latched: false,
        order_control_available: Some(true),
    });
    assert!(!off.protective_stop);
    // Outside the scope the stop is never claimed, whatever else is calm.
    for state in ["STOPPED", "FAULTED", "BLOCKED_APPROVAL"] {
        let value = shaped(state, None);
        let derived = derive_position_management(&ManagementInputs {
            session: &value,
            now: ts(NOW),
            live_send_enabled: Some(true),
            order_admission_blocked: Some(false),
            emergency_latched: false,
            order_control_available: Some(true),
        });
        assert!(!derived.protective_stop, "{state}");
    }
}

#[test]
fn capital_and_strategy_loss_blocks_stop_entries_but_not_a_held_position_s_exits() {
    for code in [
        "CAPITAL_ALLOCATION_REQUIRED",
        "CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK",
        "STRATEGY_LOSS_LIMIT_REACHED",
    ] {
        let mut held = session(json!({ "releasable_quantity": "0.004" }));
        if let Some(risk) = held.account_risk.as_mut() {
            risk.admission_block_reasons = vec![code.to_owned()];
            risk.capabilities.can_submit_orders = false;
        }
        let projection = project_lane(
            &held,
            std::slice::from_ref(&held),
            &gate(false, &[code], &[]),
            false,
        );
        assert_eq!(
            projection.state,
            LiveStatusState::EntryBlocked,
            "{code}: {projection:?}"
        );
        assert!(!projection.alert, "{code}");
        assert!(
            projection
                .cause_ko
                .contains("보유 포지션의 청산과 강제 손절은 계속 승인됩니다"),
            "{code}: {}",
            projection.cause_ko
        );
    }
}

/// Both the open-order count and the interval order limit refuse new buys only;
/// neither holds a risk-reducing exit.
#[test]
fn an_open_order_at_its_limit_leaves_a_held_position_managed() {
    let status = |open_orders: u32, in_interval: u32| {
        let mut held = session(json!({ "releasable_quantity": "0.004" }));
        let account = held.account_risk.as_mut().expect("account risk");
        account.risk.open_order_limit = 1;
        account.risk.open_order_count = open_orders;
        account.risk.orders_in_interval = Some(in_interval);
        let codes = ["OPEN_ORDER_LIMIT_REACHED"];
        let projection = project_lane(
            &held,
            std::slice::from_ref(&held),
            &gate(false, &codes, &[]),
            false,
        );
        let derived = derive_position_management(&ManagementInputs {
            session: &held,
            now: ts(NOW),
            live_send_enabled: Some(true),
            order_admission_blocked: Some(false),
            emergency_latched: false,
            order_control_available: Some(true),
        });
        (derived, projection)
    };
    let (managed, projection) = status(1, 0);
    assert_eq!(managed.status, ManagementStatus::Managed, "{managed:?}");
    assert_eq!(projection.state, LiveStatusState::EntryBlocked);
    assert!(!projection.alert, "{projection:?}");
    assert_eq!(
        projection.cause_ko,
        "미체결 건수 한도 도달 · 보유 포지션의 청산과 강제 손절은 계속 승인됩니다"
    );

    let (limited, _) = status(1, 1);
    assert_eq!(limited.status, ManagementStatus::Managed, "{limited:?}");
    assert!(limited.reasons.is_empty(), "{limited:?}");
}

#[test]
fn a_start_refused_under_an_inactive_grant_reads_as_not_started_not_as_an_approval_wait() {
    let mut refused = session(json!({
        "state": "BLOCKED_APPROVAL",
        "recovery_reason": "LIVE_GRANT_INACTIVE",
        "releasable_quantity": "0",
    }));
    if let Some(risk) = refused.account_risk.as_mut() {
        risk.balance.base_total =
            Some(crate::contracts::AssetQuantity::new(Decimal::ZERO).expect("zero"));
    }
    let projection = projection_of(&refused);
    assert_eq!(projection.headline_ko, "세션이 시작되지 않았습니다");
    assert!(
        projection.cause_ko.starts_with(
            "세션이 시작되지 않았습니다: 거래 제어가 실행 중이 아니어서 시작되지 않았습니다 · 이 세션은 재개할 수 없고 중지만 가능합니다. 새 세션을 시작하십시오"
        ),
        "{}",
        projection.cause_ko
    );
    for text in [&projection.headline_ko, &projection.cause_ko] {
        assert!(!text.contains("승인 대기"), "{text}");
    }
}

#[test]
fn a_live_session_with_no_bound_allocation_reads_entry_blocked_and_keeps_its_exits() {
    let mut held = session(json!({ "releasable_quantity": "0.004" }));
    if let Some(risk) = held.account_risk.as_mut() {
        risk.capital_allocation = None;
    }
    // Readiness does not know the rule yet: the band still must not say "ready".
    let projection = projection_of(&held);
    assert_eq!(
        projection.state,
        LiveStatusState::EntryBlocked,
        "{projection:?}"
    );
    assert_eq!(
        projection.cause_ko,
        "배정된 자본이 없어 새로 사지 않습니다 · 보유 포지션의 청산과 강제 손절은 계속 승인됩니다"
    );
    assert!(
        projection
            .detail_codes
            .contains(&"CAPITAL_ALLOCATION_REQUIRED".to_owned())
    );
}

#[test]
fn a_live_session_without_its_exit_guarantee_is_exit_only() {
    let mut held = session(json!({ "releasable_quantity": "0.004" }));
    held.risk.max_spread_bps = None;
    let projection = projection_of(&held);
    assert_eq!(
        projection.state,
        LiveStatusState::EntryBlocked,
        "{projection:?}"
    );
    assert_eq!(
        projection.cause_ko,
        "강제 손절이나 진입 호가 조건이 설정되지 않아 새로 사지 않습니다 · 보유 포지션의 청산과 강제 손절은 계속 승인됩니다"
    );
    assert!(
        projection
            .detail_codes
            .contains(&"LIVE_ENTRY_EXIT_GUARANTEE_MISSING".to_owned())
    );
}

#[test]
fn a_stopped_session_s_coins_are_unprotected_and_never_taken_over() {
    // The step for a session that cannot resume no longer promises a hand-over.
    let step = super::management::Remedy::bare(super::management::RemedyKind::NewSession)
        .render()
        .expect("sentence");
    assert!(
        step.contains("새 세션은 기존 포지션을 이어받지 않습니다"),
        "{step}"
    );
    assert!(!step.contains("이어받습니다"), "{step}");

    let holder = stopped_holder();
    let band = run(&case(|c| {
        c.session = Some(holder.clone());
        c.roster = vec![holder];
        c.management = Some(management(|m| {
            m.session_state = AutomationSessionState::Stopped;
        }));
    }));
    assert_eq!(band.state, LiveStatusState::StoppedHoldingRecord);
    for phrase in [
        "강제 손절이 지키지 않고 새 세션도 이어받지 않습니다",
        "업비트에서 팔거나 데스크톱에서 포지션 기록을 해제해야",
    ] {
        assert!(band.cause.contains(phrase), "{}", band.cause);
    }
}
