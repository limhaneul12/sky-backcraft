//! `LIVE`-only roster status/warning/ranking and 6-cell readiness gate
//! evaluators for `LiveOps`.

use super::condition_format::group_numeric_text;
use super::{
    GateCellDto, GateCellIdDto, GateHeadlineDto, GateModelDto, GateRawReasonDto, LiveOpsGlyphDto,
    LiveRosterRowDto, LiveRosterStatusViewDto, LiveSendStateDto, live_send_status,
    resolve_live_send,
};
use crate::contracts::{
    AutomationCapabilities, AutomationEffectiveLossProjection, AutomationFeedProjection,
    AutomationFreshness, AutomationLossReferenceBasis, AutomationOperationalDashboard,
    AutomationRiskUsageProjection, AutomationSessionMode, AutomationSessionState,
    AutomationSessionView, EntryBlockCategory, QuoteAmount, RealtimeConnectionState,
    RealtimeStatus, TradableReadinessBreakdown,
};
use backcraft_upbit::upbit::control::TradingControlStatus;
use backcraft_upbit::upbit::live_order_control::LiveOrderControlResponse;
use rust_decimal::{Decimal, RoundingStrategy, prelude::ToPrimitive};
use std::collections::HashMap;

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

pub(super) fn session_status_view(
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
pub(super) fn build_live_roster(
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

pub(super) fn is_emergency_latched(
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

pub(super) fn build_gate_model(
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
    entry_readiness: Option<&TradableReadinessBreakdown>,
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

pub(super) fn build_control_cell(
    session: Option<&AutomationSessionView>,
    entry_readiness: Option<&TradableReadinessBreakdown>,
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
    entry_readiness: Option<&TradableReadinessBreakdown>,
    feed: Option<&AutomationFeedProjection>,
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
    entry_readiness: Option<&TradableReadinessBreakdown>,
    capabilities: Option<&AutomationCapabilities>,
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
    effective_loss: Option<&AutomationEffectiveLossProjection>,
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
    risk: Option<&AutomationRiskUsageProjection>,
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

fn build_quota_cell(entry_readiness: Option<&TradableReadinessBreakdown>) -> GateCellDto {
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

const fn label_of_session_state(state: AutomationSessionState) -> &'static str {
    match state {
        AutomationSessionState::Running => "실행 중",
        AutomationSessionState::Paused => "일시정지",
        AutomationSessionState::Stopped => "종료됨",
        AutomationSessionState::NeedsReconciliation => "대조 필요",
        AutomationSessionState::BlockedApproval => "시작되지 않음",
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
        "RECONCILIATION_REQUIRED" => "주문·계좌 대조 필요",
        "UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED" => "미확정 주문 대조 필요",
        "DAILY_NOTIONAL_LIMIT_REACHED" => "일일 주문 한도 도달",
        "ASSET_EXPOSURE_LIMIT_REACHED" => "자산 노출 한도 도달",
        "LOSS_LIMIT_REACHED" => "일일 손실 한도 도달",
        "LOSS_REFERENCE_UNAVAILABLE" => "손실 기준선 미확보",
        "OPEN_ORDER_LIMIT_REACHED" => "미체결 건수 한도 도달",
        "INTERVAL_ORDER_LIMIT_REACHED" => "봉당 주문 횟수 한도 도달",
        "ASSET_EXPOSURE_UNKNOWN" => "자산 노출 산출 불가",
        "CAPITAL_ALLOCATION_REQUIRED" => "자본 배정 없음",
        "LIVE_ENTRY_EXIT_GUARANTEE_MISSING" => "청산 보장 설정 없음",
        "CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK" => "자본 배정 무효",
        "STRATEGY_LOSS_LIMIT_REACHED" => "전략 손실 한도 도달",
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
            EntryBlockCategory::ReconciliationRequired => "주문·계좌 대조 필요".to_owned(),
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
