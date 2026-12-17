#[path = "../desktop_liveops_live_send_tests.rs"]
mod live_send;
#[path = "../desktop_liveops_roster_scan_tests.rs"]
mod roster_scan;

use super::{
    ConditionOutcomeStatusDto, ConditionOutcomeToneDto, GateCellIdDto, GateRawReasonDto,
    InequalityNotationMode, LIVEOPS_DECISION_LIMIT, LiveOpsGlyphDto, build_gate_model,
    build_live_roster, format_evidence, normalize_outcome, project_session_decisions,
    resolve_builtin_condition, resolve_condition_rows, session_status_view,
};
use crate::contracts::{
    AssetQuantity, AutomationAccountRiskProjection, AutomationBalanceProjection,
    AutomationCapabilities, AutomationDataSource, AutomationEffectiveLossProjection,
    AutomationFeedProjection, AutomationFreshness, AutomationIntentId,
    AutomationLossReferenceBasis, AutomationOperationalDashboard, AutomationRiskPolicy,
    AutomationRiskUsageProjection, AutomationSessionId, AutomationSessionMode,
    AutomationSessionState, AutomationSessionView, AutomationSessionWrite, BoolExpr,
    CandleInterval, CompareOp, ContentHash, DecisionAnalysisDecisionDetail,
    DecisionAnalysisDecisionId, DecisionAnalysisDecisionRow, DecisionAnalysisFence,
    DecisionAnalysisMode, DecisionAnalysisPeriod, DecisionAnalysisPeriodPlacement,
    DecisionAnalysisPopulation, DecisionAnalysisQuery, DecisionAnalysisSelection,
    DecisionAnalysisSource, DecisionAnalysisSourceSnapshot, EntryBlockCategory, FinitePolicyNumber,
    FrozenPolicyRevision, MarketId, NumericExpr, PolicyConditionEvidence, PolicyConditionOutcome,
    PolicyConditionReason, PolicyConditionRole, PolicyConditionRoleDeclaration,
    PolicyConditionScope, PolicyConditionTrace, PolicyDefinition, PolicyId, PolicyIndicator,
    PolicyIndicatorKind, PolicyOperandPair, PolicyOrigin, PolicyProgram, PolicyRevision,
    PolicyRevisionId, PolicyRevisionRef, PolicyRule, PolicySignalExpiry, PolicyState,
    PolicyStateScope, PolicyTarget, PolicyWrite, PositionState, QuoteAmount,
    RealtimeConnectionState, RealtimeFeedStatus, RealtimeStatus, RecordedDecisionAction,
    RecordedDecisionExplanation, RecordedExecutionState, RequestId, RulesProgram,
    SavedFactCaptureStatus, StateParameters, StrategyKind, StrategySpec,
    TradableReadinessBreakdown, UtcTimestamp, Weight,
};
use axum::http::StatusCode;
use backcraft_reporting::reporting::decision_analysis::{
    DecisionAnalysisReadSnapshot, DecisionAnalysisSourceData,
};
use backcraft_storage::storage::Store;
use backcraft_storage::storage::owner::DatabaseOwner;
use backcraft_upbit::upbit::control::{
    ExchangeReadMode, TradingControlState, TradingControlStatus,
};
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

fn sample_risk_policy() -> AutomationRiskPolicy {
    AutomationRiskPolicy {
        max_order_notional_krw: quote("100000"),
        max_daily_notional_krw: quote("500000"),
        max_asset_exposure_krw: quote("300000"),
        max_daily_loss_krw: quote("50000"),
        activation_loss_limit_krw: None,
        hard_stop_loss_bps: Some(500),
        reentry_cooldown_bars: None,
        max_open_orders: 2,
        max_orders_per_interval: 1,
        max_balance_age_seconds: 60,
        max_feed_age_seconds: 120,
        max_spread_bps: Some(30),
        max_estimated_slippage_bps: Some(30),
        max_orderbook_age_seconds: Some(5),
        block_warning_market_entries: false,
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
        risk: sample_risk_policy(),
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
            capital_allocation: None,
        }),
        protection: None,
        releasable_quantity: None,
        active_from: None,
        active_until: None,
        approval_id: None,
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
        protection_availability: None,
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
            outcome: PolicyConditionOutcome::NotEvaluated(PolicyConditionReason::AndShortCircuit),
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
    assert!(resolve_builtin_condition("builtin:entry:unknown_future_guard", Some(&s1)).is_none());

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

fn build_synthetic_decision_snapshot(
    session_id: &AutomationSessionId,
    order: &[usize],
) -> (DecisionAnalysisReadSnapshot, DecisionAnalysisQuery) {
    let market = MarketId::parse_upbit("KRW-BTC").expect("market");
    let policy_ref = sample_policy_ref("pol-proj");
    let start = UtcTimestamp::parse_rfc3339("2026-12-06T00:00:00Z").expect("start ts");
    let end = UtcTimestamp::parse_rfc3339("2026-12-08T00:00:00Z").expect("end ts");

    let decisions = order
        .iter()
        .map(|&idx| {
            let at =
                UtcTimestamp(start.0 + chrono::Duration::minutes(i64::try_from(idx).expect("idx")));
            let intent_id = AutomationIntentId::new(format!("intent-{idx:02}")).expect("intent");
            let digest = ContentHash::of_bytes(format!("fact-{idx}").as_bytes());
            let row = DecisionAnalysisDecisionRow {
                decision_id: DecisionAnalysisDecisionId::Automation { intent_id },
                market: market.clone(),
                decision_time: Some(at),
                period_placement: DecisionAnalysisPeriodPlacement::InPeriod,
                policy_ref: policy_ref.clone(),
                saved_fact_digest: digest,
                strategy_action: RecordedDecisionAction::Hold,
                constrained_action: RecordedDecisionAction::Hold,
                execution_state: RecordedExecutionState::NoOrder,
                reasons: Vec::new(),
            };
            let explanation = RecordedDecisionExplanation {
                schema_version: "1.0".to_owned(),
                policy_ref: Some(policy_ref.clone()),
                decision_time: Some(at),
                strategy_action: RecordedDecisionAction::Hold,
                constrained_action: RecordedDecisionAction::Hold,
                execution_state: RecordedExecutionState::NoOrder,
                actual_weight_at_decision: None,
                raw_target_weight: None,
                constrained_target_weight: None,
                matched_rule_id: None,
                condition_trace_capture: SavedFactCaptureStatus::Captured,
                condition_trace: vec![PolicyConditionTrace {
                    scope: PolicyConditionScope::RuleCondition {
                        rule_id: "r1".to_owned(),
                    },
                    ast_path: "rule:r1:when".to_owned(),
                    role: PolicyConditionRole::Entry,
                    outcome: PolicyConditionOutcome::False,
                    engine_result: Some(false),
                    evidence: None,
                }],
                reasons: Vec::new(),
                orders: Vec::new(),
                fills: Vec::new(),
            };
            DecisionAnalysisDecisionDetail {
                row,
                explanation,
                unified_rationale: None,
            }
        })
        .collect::<Vec<_>>();
    let population = DecisionAnalysisPopulation {
        source: DecisionAnalysisSource::Automation {
            session_id: session_id.clone(),
        },
        period: DecisionAnalysisPeriod { start, end },
        market: Some(market),
        policy_ref: None,
    };
    let query = DecisionAnalysisQuery::Overview {
        population: population.clone(),
    };
    let snapshot = DecisionAnalysisReadSnapshot {
        selected: DecisionAnalysisSourceData {
            source_snapshot: DecisionAnalysisSourceSnapshot {
                selection: DecisionAnalysisSelection {
                    population,
                    fence: DecisionAnalysisFence::Automation {
                        snapshot_digest: ContentHash::of_bytes(b"snap"),
                    },
                },
                mode: DecisionAnalysisMode::Live,
                policy_ref,
            },
            decisions,
            predecessor_candidates: Vec::new(),
            observations: Vec::new(),
        },
        compared: None,
    };
    (snapshot, query)
}

#[test]
fn project_session_decisions_selects_top_limit_and_keeps_full_totals() {
    let root = LiveOpsTempRoot::new("decision-proj");
    let store = Store::open(root.0.clone()).expect("open store");
    let session_id = AutomationSessionId::new("sess-proj").expect("session id");

    // Unsorted order across 25 decisions (> LIVEOPS_DECISION_LIMIT = 20).
    let scrambled = [
        3_usize, 24, 0, 17, 12, 22, 5, 19, 1, 20, 8, 23, 14, 7, 21, 10, 2, 16, 6, 18, 4, 15, 9, 11,
        13,
    ];
    let (snap_a, query_a) = build_synthetic_decision_snapshot(&session_id, &scrambled);
    let (totals_a, rows_a, selected_a) =
        project_session_decisions(&store, &session_id, snap_a, query_a, Some("intent-12"));
    assert_eq!(
        totals_a.as_ref().map(|t| t.decisions),
        Some(25),
        "full 48h population totals must still include all 25 decisions"
    );
    assert_eq!(rows_a.len(), LIVEOPS_DECISION_LIMIT);
    let keys_a = rows_a.iter().map(super::decision_key).collect::<Vec<_>>();
    let expected_top_20 = (5..=24)
        .rev()
        .map(|idx| format!("intent-{idx:02}"))
        .collect::<Vec<_>>();
    assert_eq!(keys_a, expected_top_20);
    let selected_bundle_a = selected_a.expect("selected intent-12 inside top 20");
    assert_eq!(super::decision_key(&selected_bundle_a.row), "intent-12");
    assert_eq!(selected_bundle_a.resolved_conditions.len(), 1);

    // Intent outside top 20 (intent-02) falls back to newest (intent-24).
    let (snap_b, query_b) = build_synthetic_decision_snapshot(&session_id, &scrambled);
    let (_, _, selected_b) =
        project_session_decisions(&store, &session_id, snap_b, query_b, Some("intent-02"));
    let selected_bundle_b = selected_b.expect("fallback to newest");
    assert_eq!(super::decision_key(&selected_bundle_b.row), "intent-24");

    store.close().expect("close store");
}

async fn seed_bundle_test_policy(
    owner: &DatabaseOwner,
    request_id: &str,
    name: &str,
    now: UtcTimestamp,
) -> (PolicyRevisionRef, FrozenPolicyRevision) {
    let (_, _, mut definition) = crate::contracts::builtin_policy_definitions()
        .expect("builtin defs")
        .into_iter()
        .next()
        .expect("at least one builtin");
    definition.name = name.to_owned();
    let req_id = RequestId::new(request_id).expect("req id");
    let revision = owner
        .handle()
        .call("seed_liveops_policy", move |store| {
            store.write_policy(
                &PolicyWrite::Create {
                    request_id: req_id,
                    definition,
                },
                now,
            )
        })
        .await
        .expect("create policy");
    (
        revision.snapshot.reference.clone(),
        revision.snapshot.clone(),
    )
}

async fn seed_bundle_test_session(
    owner: &DatabaseOwner,
    request_id: &str,
    policy: (PolicyRevisionRef, FrozenPolicyRevision),
    market: &str,
    mode: AutomationSessionMode,
    account: String,
    now: UtcTimestamp,
) {
    let req_id = RequestId::new(request_id).expect("req id");
    let market_id = MarketId::parse_upbit(market).expect("market");
    let risk = sample_risk_policy();
    owner
        .handle()
        .call("seed_liveops_session", move |store| {
            store.automation_write(
                &AutomationSessionWrite::Start {
                    request_id: req_id,
                    policy_ref: policy.0,
                    market: market_id,
                    decision_interval: CandleInterval::H1,
                    mode,
                    risk,
                    active_from: None,
                    active_until: None,
                    approval_id: None,
                },
                Some(policy.1),
                Some(account),
                now,
            )
        })
        .await
        .expect("seed session");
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

    let policy = seed_bundle_test_policy(
        &owner,
        "liveops-bundle-policy",
        "LiveOps Test Strategy",
        now,
    )
    .await;
    seed_bundle_test_session(
        &owner,
        "liveops-start-mock",
        policy.clone(),
        "KRW-ETH",
        AutomationSessionMode::Mock,
        "mock:upbit-default".to_owned(),
        now,
    )
    .await;
    seed_bundle_test_session(
        &owner,
        "liveops-start-live",
        policy,
        "KRW-BTC",
        AutomationSessionMode::Live,
        format!("live:upbit:{}", ContentHash::of_bytes(b"liveops-test-acct")),
        now,
    )
    .await;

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

#[tokio::test]
async fn live_ops_bundle_with_runtime_executes_typed_dashboard_baseline_and_details() {
    let root = LiveOpsTempRoot::new("runtime-bundle");
    let owner = DatabaseOwner::open(root.0.clone()).expect("open db");
    let now = UtcTimestamp::parse_rfc3339("2026-10-15T00:00:00Z").expect("valid time");
    let policy = seed_bundle_test_policy(
        &owner,
        "liveops-runtime-policy",
        "Runtime Typed Bundle Policy",
        now,
    )
    .await;

    let upbit = backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:9")
        .expect("synthetic upbit");
    let runtime =
        backcraft_runtime::jobs::JobRuntime::start(owner.handle(), upbit, root.0.clone(), None)
            .await
            .expect("start runtime");
    let (exchange, controllers) = backcraft_upbit::upbit::UpbitExchangeService::new_mock();
    let controls = backcraft_runtime::control_services::ExchangeControlServices::new(
        owner.handle().with_priority_default(),
        &exchange,
        &controllers,
    );
    let approval = std::sync::Arc::new(
        backcraft_runtime::control_services::OperatorApprovalIssuer::claim()
            .expect("approval issuer"),
    );

    let app = super::super::router_with_runtime(
        owner.handle(),
        None,
        runtime.service(),
        exchange,
        controls,
        approval,
    );

    // Empty session state returns 200 OK cleanly while skipping policy overview scan.
    let (empty_status, empty_body) = post_live_ops(app.clone(), b"{}").await;
    assert_eq!(empty_status, StatusCode::OK, "{empty_body}");
    assert_eq!(empty_body["roster"].as_array().expect("roster").len(), 0);
    assert!(empty_body["active_session"].is_null());
    assert!(empty_body["dashboard"].is_null());
    assert!(empty_body["baseline"].is_null());

    // Seed one LIVE session and verify concurrent typed dashboard + baseline + details path.
    seed_bundle_test_session(
        &owner,
        "liveops-runtime-start-live",
        policy,
        "KRW-BTC",
        AutomationSessionMode::Live,
        format!(
            "live:upbit:{}",
            ContentHash::of_bytes(b"liveops-runtime-acct")
        ),
        now,
    )
    .await;

    let (live_status, live_body) = post_live_ops(app, b"{}").await;
    assert_eq!(live_status, StatusCode::OK, "{live_body}");
    assert_eq!(live_body["roster"].as_array().expect("roster").len(), 1);
    assert_eq!(
        live_body["active_strategy_name"],
        "Runtime Typed Bundle Policy"
    );
    assert!(live_body["dashboard"].is_object(), "{live_body}");
    assert!(live_body["baseline"].is_object(), "{live_body}");
    assert_eq!(
        live_body["gate_model"]["cells"]
            .as_array()
            .expect("cells")
            .len(),
        6
    );

    runtime.shutdown().await.expect("shutdown runtime");
    owner.shutdown().expect("shutdown owner");
}
