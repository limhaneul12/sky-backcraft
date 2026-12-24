//! Deterministic acceptance tests for Stage D Item `08` (Strategy Validation &
//! Live Adoption Approval Gate).
//!
//! Proves:
//! 1. Single-field mutation matrix: changing any single approved field is detected,
//!    refused before session creation, and logged with the exact mismatched field.
//! 2. Pre-result acceptance criteria causality (`criteria_frozen_at_utc <= evaluation_completed_at_utc`),
//!    validity interval invariants, local policy/dataset verification, and SQLite immutability.
//! 3. Duplicate valid `Start` request idempotency (exactly 1 session, `Replayed` receipt)
//!    and byte-exact request digest preservation for legacy `Start` (`approval_id: None`).
//! 4. `EnforceLiveApproval` refuses unapproved `LIVE` starts (`APPROVAL_REQUIRED_BY_POLICY`);
//!    legacy unbound sessions observe-first via `ApprovalCheck` and transition separately via
//!    `BindApproval` under `expected_sequence` CAS.
//! 5. `Resume`, `SetWindow`, and mid-run approval expiry: new `Bid` entries are blocked
//!    (`APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED`), reserved `Bid` entries cannot claim send after
//!    expiry, risk-reducing `Ask` exits remain permitted when healthy without auto-pause or
//!    auto-liquidation, AND `LiveOrderControl` send OFF / `TradingControl` emergency stop /
//!    reconciliation fences ALWAYS take strict priority.

use super::super::tests::{
    bind_test_allocation, completed_market_observation, insert_test_candle, own_test_coins,
};
use super::super::*;
use crate::storage::test_support::TempRoot;
use backcraft_contracts::{
    AssetQuantity, AutomationAdoptionApprovalInput, AutomationAdoptionAuditKind,
    AutomationAdoptionEnforcementMode, AutomationAdoptionWrite, AutomationAdoptionWriteOutcome,
    AutomationApprovalEvidenceStatus, AutomationApprovalId, AutomationCapitalAllocationId,
    AutomationCapitalWrite, AutomationCommandOutcome, AutomationIntentId,
    AutomationOrderIdentifier, AutomationOrderKind, AutomationOrderRequest,
    AutomationRequestReadbackState, AutomationRiskPolicy, AutomationSessionMode,
    AutomationSessionQuery, AutomationSessionState, AutomationSessionWrite, AutomationSide,
    AutomationStrategyRiskLimits, BoolExpr, CandleInterval, CompareOp, ContentHash, DatasetId,
    FrozenPolicyRevision, LabError, MarketId, NumericExpr, PaperSessionId, PolicyDefinition,
    PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyRule, PolicySignalExpiry,
    PolicyTarget, PolicyWrite, QuoteAmount, RequestId, RulesProgram, RunId, UtcTimestamp,
};
use backcraft_engine::automation::{AutomationOrderAdmission, VerifiedMarketRules};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use backcraft_upbit::upbit::control::{ControlDecisionContext, TradingControlAction};
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use backcraft_upbit::upbit::live_order_control::LiveOrderControlAction;
use rust_decimal::Decimal;

fn ts(rfc3339: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(rfc3339).expect("valid fixture timestamp")
}

fn krw(amount: i64) -> QuoteAmount {
    QuoteAmount::new(Decimal::from(amount)).expect("valid KRW quote amount")
}

fn live_account(seed: &str) -> String {
    format!("live:upbit:{}", ContentHash::of_bytes(seed.as_bytes()))
}

fn rules_policy_with_sma(name: &str, window: usize) -> PolicyDefinition {
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: name.into(),
        description: format!("deterministic SMA({window}) test policy"),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![PolicyIndicator {
                    id: "sma".into(),
                    indicator: PolicyIndicatorKind::Sma {
                        window,
                        series: backcraft_contracts::PolicySeries::Close,
                    },
                    source_interval: None,
                    source_market: None,
                }],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "enter".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "sma".into() },
                        right: NumericExpr::Constant { value: 0.0 },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 0.5 },
                    },
                }],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    }
}

fn create_policy(
    store: &mut Store,
    req_id: &str,
    name: &str,
    sma_window: usize,
    now: UtcTimestamp,
) -> Result<FrozenPolicyRevision, LabError> {
    let revision = store.write_policy(
        &PolicyWrite::Create {
            request_id: RequestId::new(req_id)?,
            definition: rules_policy_with_sma(name, sma_window),
        },
        now,
    )?;
    Ok(revision.snapshot)
}

fn base_live_risk() -> AutomationRiskPolicy {
    AutomationRiskPolicy {
        max_order_notional_krw: krw(100_000),
        max_daily_notional_krw: krw(500_000),
        max_asset_exposure_krw: krw(300_000),
        max_daily_loss_krw: krw(40_000),
        activation_loss_limit_krw: Some(krw(30_000)),
        hard_stop_loss_bps: Some(300),
        reentry_cooldown_bars: Some(4),
        max_open_orders: 3,
        max_orders_per_interval: 2,
        max_balance_age_seconds: 600,
        max_feed_age_seconds: 3_600,
        max_spread_bps: Some(30),
        max_estimated_slippage_bps: Some(30),
        max_orderbook_age_seconds: Some(5),
        block_warning_market_entries: false,
        trailing_stop_bps: None,
        breakeven_trigger_bps: None,
        breakeven_offset_bps: None,
    }
}

fn base_approval_input(
    approval_id: &str,
    account_identity: &str,
    policy: &FrozenPolicyRevision,
    warmup_bars: u32,
) -> AutomationAdoptionApprovalInput {
    AutomationAdoptionApprovalInput {
        approval_id: AutomationApprovalId::new(approval_id).expect("approval id"),
        account_identity: account_identity.to_owned(),
        mode: AutomationSessionMode::Live,
        policy_ref: policy.reference.clone(),
        dataset_id: DatasetId::new("dataset-btc-h1-study").expect("dataset id"),
        dataset_semantic_digest: ContentHash::of_bytes(b"btc-h1-semantic-digest"),
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        decision_interval: CandleInterval::H1,
        cost_assumptions_digest: ContentHash::of_bytes(b"upbit-krw-5bps-fee-2bps-slip"),
        fee_bps: 5,
        slippage_bps: 2,
        approved_capital_krw: krw(1_000_000),
        warmup_bars,
        approved_active_from: Some(ts("2026-12-13T00:00:00Z")),
        approved_active_until: Some(ts("2026-12-20T00:00:00Z")),
        hard_stop_loss_bps: Some(300),
        reentry_cooldown_bars: Some(4),
        approved_risk: base_live_risk(),
        acceptance_criteria_digest: ContentHash::of_bytes(b"pre-registered-criteria-v1"),
        criteria_frozen_at_utc: ts("2026-12-01T00:00:00Z"),
        evaluation_completed_at_utc: ts("2026-12-10T00:00:00Z"),
        in_sample_run_id: RunId::new("run-is-btc-001").expect("is run"),
        out_of_sample_run_id: Some(RunId::new("run-oos-btc-001").expect("oos run")),
        research_suite_id: Some("suite-wf-btc-001".into()),
        paper_session_id: Some(PaperSessionId::new("paper-session-btc-001").expect("paper")),
        valid_from_utc: ts("2026-12-13T00:00:00Z"),
        valid_until_utc: ts("2026-12-25T00:00:00Z"),
        review_note: Some("risk committee approved".into()),
    }
}

fn set_live_send_gate(
    store: &mut Store,
    boot_epoch: &str,
    request_id: &str,
    enable: bool,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let snap = store.live_order_control_snapshot()?;
    let action = if enable {
        LiveOrderControlAction::Enable
    } else {
        LiveOrderControlAction::Disable
    };
    let _begin = store.live_order_control_begin(
        action,
        request_id,
        snap.sequence,
        boot_epoch,
        None,
        false,
        snap.live_trading_enabled,
        &now.to_rfc3339(),
    )?;
    store.live_order_control_finish(request_id, true, None, &now.to_rfc3339())?;
    assert_eq!(
        store.live_order_control_snapshot()?.live_trading_enabled,
        enable
    );
    Ok(())
}

fn enable_live_trading_and_send_gate(
    store: &mut Store,
    boot_epoch: &str,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    store.apply_trading_control(
        TradingControlAction::Start,
        "test-trading-start",
        0,
        ControlDecisionContext {
            live_trading_enabled: true,
            approval_valid: true,
        },
        &now.to_rfc3339(),
    )?;
    store.initialize_live_order_control(boot_epoch, true, &now.to_rfc3339())?;
    set_live_send_gate(store, boot_epoch, "test-enable-live-send", true, now)?;
    Ok(())
}

fn live_rules(observed_at: UtcTimestamp) -> VerifiedMarketRules {
    VerifiedMarketRules {
        market: "KRW-BTC".into(),
        source_mode: AutomationSessionMode::Live,
        observed_at_utc: observed_at,
        state: "active".into(),
        bid_types: vec!["price".into(), "limit".into()],
        ask_types: vec!["market".into(), "limit".into()],
        bid_fee: Decimal::new(5, 4),
        ask_fee: Decimal::new(5, 4),
        bid_min_total: Decimal::from(5_000),
        ask_min_total: Decimal::from(5_000),
        max_total: Decimal::from(1_000_000_000),
        bid_price_unit: Some(Decimal::ONE),
        ask_price_unit: Some(Decimal::ONE),
    }
}

fn session_count(store: &Store) -> i64 {
    store
        .connection
        .query_row("SELECT COUNT(*) FROM automation_sessions", [], |r| r.get(0))
        .expect("count automation_sessions")
}

type MutationCase = (
    &'static str,
    &'static str,
    AutomationSessionWrite,
    FrozenPolicyRevision,
    String,
    UtcTimestamp,
);
type RiskMutation = (&'static str, &'static str, fn(&mut AutomationRiskPolicy));

/// Evidence age comes from the run row the server stored, not from the
/// caller-declared `evaluation_completed_at_utc`.
#[test]
fn live_approval_refuses_stale_local_run_evidence_and_accepts_fresh() -> Result<(), LabError> {
    let root = TempRoot::new("stale-evidence");
    let mut store = Store::open(&root.0)?;
    let now = ts("2026-12-12T12:00:00Z");
    let account = live_account("stale-evidence-acct");
    let policy = create_policy(&mut store, "pol-stale", "alpha-sma20", 20, now)?;
    store
        .connection
        .execute(
            "INSERT INTO plans(id,request_id,config_digest,input_digest,original_request_json,resolved_plan_json) \
             VALUES ('plan-stale','plan-stale-req',?1,?1,'{}','{}')",
            [ContentHash::of_bytes(b"plan").as_str()],
        )
        .map_err(|error| LabError::Internal(error.to_string()))?;
    let now_ms = now.0.timestamp_millis();
    let day_ms = 24 * 3_600_000;
    for (run_id, age_days) in [("run-is-stale", 8), ("run-is-fresh", 1)] {
        store
            .connection
            .execute(
                "INSERT INTO portfolio_runs(id,request_id,plan_id,input_digest,spec_json,status,created_at_ms) \
                 VALUES (?1,?1,'plan-stale','digest','{}','completed',?2)",
                rusqlite::params![run_id, now_ms - age_days * day_ms],
            )
            .map_err(|error| LabError::Internal(error.to_string()))?;
    }
    let mut register = |approval_id: &str, run_id: &str| {
        let mut input = base_approval_input(approval_id, &account, &policy, 20);
        input.in_sample_run_id = RunId::new(run_id).expect("run id");
        input.out_of_sample_run_id = None;
        store.automation_adoption_write(
            &AutomationAdoptionWrite::RegisterApproval {
                request_id: RequestId::new(format!("req-{approval_id}")).expect("request id"),
                approval: Box::new(input),
                require_local_evidence: false,
            },
            now,
        )
    };
    let refused = register("appr-stale", "run-is-stale").expect_err("8-day-old run is stale");
    assert_eq!(
        refused.refusal().map(backcraft_contracts::Refusal::code),
        Some(backcraft_contracts::RefusalReasonCode::ApprovalEvidenceStale)
    );
    register("appr-fresh", "run-is-fresh")?;
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn pre_result_causality_local_verification_and_immutability() -> Result<(), LabError> {
    let root = TempRoot::new("causality");
    let mut store = Store::open(&root.0)?;
    let now = ts("2026-12-12T12:00:00Z");
    let account = live_account("causality-acct");
    let policy = create_policy(&mut store, "pol-causality", "alpha-sma20", 20, now)?;

    // 1. Post-result acceptance criteria (criteria_frozen_at_utc > evaluation_completed_at_utc) refused.
    let mut post_result = base_approval_input("appr-post-result", &account, &policy, 20);
    post_result.criteria_frozen_at_utc = ts("2026-12-10T00:00:01Z");
    let err = store
        .automation_adoption_write(
            &AutomationAdoptionWrite::RegisterApproval {
                request_id: RequestId::new("req-post-result")?,
                approval: Box::new(post_result),
                require_local_evidence: false,
            },
            now,
        )
        .expect_err("post-result criteria must be refused");
    assert!(err.to_string().contains("ACCEPTANCE_CRITERIA_POST_RESULT"));

    // 2. Local policy mismatch (wrong warmup_bars) refused even when require_local_evidence=false.
    let wrong_warmup = base_approval_input("appr-wrong-warmup", &account, &policy, 21);
    let err = store
        .automation_adoption_write(
            &AutomationAdoptionWrite::RegisterApproval {
                request_id: RequestId::new("req-wrong-warmup")?,
                approval: Box::new(wrong_warmup),
                require_local_evidence: false,
            },
            now,
        )
        .expect_err("mismatched local policy warmup must be refused");
    assert!(err.to_string().contains("APPROVAL_WARMUP_MISMATCH"));

    // 3. Local policy mismatch (wrong definition_digest) refused.
    let mut wrong_digest = base_approval_input("appr-wrong-digest", &account, &policy, 20);
    wrong_digest.policy_ref.definition_digest = ContentHash::of_bytes(b"tampered-def");
    let err = store
        .automation_adoption_write(
            &AutomationAdoptionWrite::RegisterApproval {
                request_id: RequestId::new("req-wrong-digest")?,
                approval: Box::new(wrong_digest),
                require_local_evidence: false,
            },
            now,
        )
        .expect_err("mismatched local policy digest must be refused");
    assert!(err.to_string().contains("APPROVAL_POLICY_DIGEST_MISMATCH"));

    // 4. require_local_evidence=true fails closed when referenced dataset is absent locally.
    let missing_evidence = base_approval_input("appr-require-local", &account, &policy, 20);
    let err = store
        .automation_adoption_write(
            &AutomationAdoptionWrite::RegisterApproval {
                request_id: RequestId::new("req-require-local")?,
                approval: Box::new(missing_evidence),
                require_local_evidence: true,
            },
            now,
        )
        .expect_err("missing local dataset must fail closed when require_local_evidence=true");
    assert!(err.to_string().contains("APPROVAL_LOCAL_DATASET_MISSING"));

    // 5. Valid registration persists all fields, verifies local policy, marks external refs honestly,
    //    replays idempotently, rejects duplicate approval_id, and enforces SQLite immutability.
    let valid_input = base_approval_input("appr-valid-1", &account, &policy, 20);
    let register = AutomationAdoptionWrite::RegisterApproval {
        request_id: RequestId::new("req-register-valid-1")?,
        approval: Box::new(valid_input.clone()),
        require_local_evidence: false,
    };
    let created = store.automation_adoption_write(&register, now)?;
    assert_eq!(
        created.receipt.outcome,
        AutomationAdoptionWriteOutcome::Applied
    );
    let stored = created.approval.expect("registered approval");
    assert!(stored.local_policy_verified);
    assert_eq!(
        stored.local_evidence.policy_revision,
        AutomationApprovalEvidenceStatus::VerifiedLocal
    );
    assert_eq!(
        stored.local_evidence.dataset,
        AutomationApprovalEvidenceStatus::ExternalReference
    );
    assert_eq!(stored.approval_digest, valid_input.canonical_digest()?);

    // Same request_id + same payload -> Replayed.
    let replayed = store.automation_adoption_write(&register, now)?;
    assert_eq!(
        replayed.receipt.outcome,
        AutomationAdoptionWriteOutcome::Replayed
    );
    assert_eq!(
        replayed.approval.expect("replayed").approval_digest,
        stored.approval_digest
    );

    // Different request_id + same approval_id -> Conflict (immutable).
    let dup_id_err = store
        .automation_adoption_write(
            &AutomationAdoptionWrite::RegisterApproval {
                request_id: RequestId::new("req-register-valid-dup-id")?,
                approval: Box::new(valid_input),
                require_local_evidence: false,
            },
            now,
        )
        .expect_err("duplicate approval_id must be refused");
    assert!(
        dup_id_err
            .to_string()
            .contains("APPROVAL_ID_ALREADY_EXISTS")
    );

    // Direct SQLite UPDATE/DELETE triggers protect approvals & audit rows.
    assert!(
        store
            .connection
            .execute(
                "UPDATE automation_strategy_approvals SET fee_bps=99 WHERE approval_id='appr-valid-1'",
                [],
            )
            .is_err()
    );
    assert!(
        store
            .connection
            .execute("DELETE FROM automation_adoption_audit_events", [])
            .is_err()
    );

    // Survives store close + reopen with full digest verification.
    drop(store);
    let reopened = Store::open(&root.0)?;
    let reloaded = reopened
        .automation_get_approval(&AutomationApprovalId::new("appr-valid-1")?)?
        .expect("approval survives restart");
    assert_eq!(reloaded.approval_digest, stored.approval_digest);
    assert_eq!(reloaded.warmup_bars, 20);
    assert_eq!(reloaded.fee_bps, 5);
    assert_eq!(reloaded.slippage_bps, 2);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)] // Single cohesive mutation matrix proving every approved field fails closed individually.
fn single_field_mutation_matrix_refuses_every_change_before_session_creation()
-> Result<(), LabError> {
    let root = TempRoot::new("mutation-matrix");
    let mut store = Store::open(&root.0)?;
    let reg_time = ts("2026-12-12T12:00:00Z");
    let valid_start_time = ts("2026-12-14T00:00:00Z");
    let account = live_account("matrix-acct");
    enable_live_trading_and_send_gate(&mut store, "boot-matrix", reg_time)?;

    let policy_v1 = create_policy(&mut store, "pol-m-v1", "matrix-sma20", 20, reg_time)?;
    let policy_v2 = create_policy(&mut store, "pol-m-v2", "matrix-sma25", 25, reg_time)?;
    let approval_id = AutomationApprovalId::new("appr-matrix-v1")?;

    // Register primary approval bound to policy_v1 (warmup 20).
    store.automation_adoption_write(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-reg-matrix")?,
            approval: Box::new(base_approval_input(
                "appr-matrix-v1",
                &account,
                &policy_v1,
                20,
            )),
            require_local_evidence: false,
        },
        reg_time,
    )?;

    // Also register a second approval for a policy created in an external store (not yet in local
    // SQLite at registration time) with a tampered warmup_bars (21 instead of 20), proving that
    // Start catches isolated single-field `warmup_bars` tampering!
    let ext_root = TempRoot::new("ext-policy");
    let mut ext_store = Store::open(&ext_root.0)?;
    let ext_policy = create_policy(
        &mut ext_store,
        "pol-m-ext",
        "matrix-ext-sma20",
        20,
        reg_time,
    )?;
    let warmup_mismatch_id = AutomationApprovalId::new("appr-matrix-warmup-21")?;
    store.automation_adoption_write(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-reg-matrix-warmup")?,
            approval: Box::new(base_approval_input(
                "appr-matrix-warmup-21",
                &account,
                &ext_policy,
                21,
            )),
            require_local_evidence: false,
        },
        reg_time,
    )?;

    let base_start = |req_id: &str| AutomationSessionWrite::Start {
        request_id: RequestId::new(req_id).expect("req id"),
        policy_ref: policy_v1.reference.clone(),
        market: MarketId::parse_upbit("KRW-BTC").expect("market"),
        decision_interval: CandleInterval::H1,
        mode: AutomationSessionMode::Live,
        risk: base_live_risk(),
        active_from: Some(ts("2026-12-13T00:00:00Z")),
        active_until: Some(ts("2026-12-20T00:00:00Z")),
        approval_id: Some(approval_id.clone()),
    };

    let mut cases: Vec<MutationCase> = Vec::new();

    // 1. Account mismatch
    cases.push((
        "account_identity",
        "account_identity",
        base_start("mut-account"),
        policy_v1.clone(),
        live_account("other-acct"),
        valid_start_time,
    ));
    // 2. Mode mismatch (MOCK against LIVE approval)
    {
        let mut w = base_start("mut-mode");
        if let AutomationSessionWrite::Start { mode, risk, .. } = &mut w {
            *mode = AutomationSessionMode::Mock;
            risk.activation_loss_limit_krw = None;
        }
        cases.push((
            "mode",
            "mode",
            w,
            policy_v1.clone(),
            "mock:upbit-default".into(),
            valid_start_time,
        ));
    }
    // 3a. Policy revision mismatch (policy_v2 instead of policy_v1)
    {
        let mut w = base_start("mut-policy-and-warmup");
        if let AutomationSessionWrite::Start { policy_ref, .. } = &mut w {
            *policy_ref = policy_v2.reference.clone();
        }
        cases.push((
            "policy_revision",
            "policy_ref.revision_id",
            w,
            policy_v2.clone(),
            account.clone(),
            valid_start_time,
        ));
    }
    // 3b. Isolated single-field warmup_bars mismatch (policy_ref matches, warmup 20 != 21)
    {
        let mut w = base_start("mut-isolated-warmup");
        if let AutomationSessionWrite::Start {
            policy_ref,
            approval_id,
            ..
        } = &mut w
        {
            *policy_ref = ext_policy.reference.clone();
            *approval_id = Some(warmup_mismatch_id);
        }
        cases.push((
            "isolated_warmup_bars",
            "warmup_bars",
            w,
            ext_policy,
            account.clone(),
            valid_start_time,
        ));
    }
    // 4. Market mismatch (KRW-ETH instead of KRW-BTC)
    {
        let mut w = base_start("mut-market");
        if let AutomationSessionWrite::Start { market, .. } = &mut w {
            *market = MarketId::parse_upbit("KRW-ETH")?;
        }
        cases.push((
            "market",
            "market",
            w,
            policy_v1.clone(),
            account.clone(),
            valid_start_time,
        ));
    }
    // 5. Decision interval mismatch (M15 instead of H1)
    {
        let mut w = base_start("mut-interval");
        if let AutomationSessionWrite::Start {
            decision_interval, ..
        } = &mut w
        {
            *decision_interval = CandleInterval::M15;
        }
        cases.push((
            "decision_interval",
            "decision_interval",
            w,
            policy_v1.clone(),
            account.clone(),
            valid_start_time,
        ));
    }
    // 6. Approval not yet valid (`now < valid_from_utc`)
    cases.push((
        "not_yet_valid",
        "valid_from_utc",
        base_start("mut-not-yet-valid"),
        policy_v1.clone(),
        account.clone(),
        ts("2026-12-12T23:59:59Z"),
    ));
    // 7. Approval expired (`now >= valid_until_utc`)
    cases.push((
        "expired",
        "valid_until_utc",
        base_start("mut-expired"),
        policy_v1.clone(),
        account.clone(),
        ts("2026-12-25T00:00:00Z"),
    ));
    // 8. hard_stop_loss_bps mutated (300 -> 400)
    {
        let mut w = base_start("mut-hard-stop");
        if let AutomationSessionWrite::Start { risk, .. } = &mut w {
            risk.hard_stop_loss_bps = Some(400);
        }
        cases.push((
            "hard_stop_loss_bps",
            "hard_stop_loss_bps",
            w,
            policy_v1.clone(),
            account.clone(),
            valid_start_time,
        ));
    }
    // 9. reentry_cooldown_bars mutated (4 -> 5)
    {
        let mut w = base_start("mut-cooldown");
        if let AutomationSessionWrite::Start { risk, .. } = &mut w {
            risk.reentry_cooldown_bars = Some(5);
        }
        cases.push((
            "reentry_cooldown_bars",
            "reentry_cooldown_bars",
            w,
            policy_v1.clone(),
            account.clone(),
            valid_start_time,
        ));
    }
    // 10. active_from expanded earlier (and omitted)
    {
        let mut w = base_start("mut-active-from");
        if let AutomationSessionWrite::Start { active_from, .. } = &mut w {
            *active_from = Some(ts("2026-12-12T23:00:00Z"));
        }
        cases.push((
            "active_from",
            "active_from",
            w,
            policy_v1.clone(),
            account.clone(),
            valid_start_time,
        ));
    }
    // 11. active_until expanded later (and omitted -> unbounded)
    {
        let mut w = base_start("mut-active-until");
        if let AutomationSessionWrite::Start { active_until, .. } = &mut w {
            *active_until = Some(ts("2026-12-20T01:00:00Z"));
        }
        cases.push((
            "active_until",
            "active_until",
            w,
            policy_v1.clone(),
            account.clone(),
            valid_start_time,
        ));
    }
    {
        let mut w = base_start("mut-active-until-omitted");
        if let AutomationSessionWrite::Start { active_until, .. } = &mut w {
            *active_until = None;
        }
        cases.push((
            "active_until_omitted",
            "active_until",
            w,
            policy_v1.clone(),
            account.clone(),
            valid_start_time,
        ));
    }
    // 12..21. Every single risk limit expansion
    let risk_mutations: [RiskMutation; 10] = [
        ("risk_max_order", "risk.max_order_notional_krw", |r| {
            r.max_order_notional_krw = krw(100_001);
        }),
        ("risk_max_daily", "risk.max_daily_notional_krw", |r| {
            r.max_daily_notional_krw = krw(500_001);
        }),
        ("risk_max_exposure", "risk.max_asset_exposure_krw", |r| {
            r.max_asset_exposure_krw = krw(300_001);
        }),
        ("risk_max_daily_loss", "risk.max_daily_loss_krw", |r| {
            r.max_daily_loss_krw = krw(40_001);
        }),
        (
            "risk_activation_loss_up",
            "risk.activation_loss_limit_krw",
            |r| {
                r.activation_loss_limit_krw = Some(krw(30_001));
            },
        ),
        (
            "risk_activation_loss_removed",
            "risk.activation_loss_limit_krw",
            |r| {
                r.activation_loss_limit_krw = None;
            },
        ),
        ("risk_max_open_orders", "risk.max_open_orders", |r| {
            r.max_open_orders = 4;
        }),
        (
            "risk_max_orders_per_interval",
            "risk.max_orders_per_interval",
            |r| {
                r.max_orders_per_interval = 3;
            },
        ),
        (
            "risk_max_balance_age",
            "risk.max_balance_age_seconds",
            |r| {
                r.max_balance_age_seconds = 601;
            },
        ),
        ("risk_max_feed_age", "risk.max_feed_age_seconds", |r| {
            r.max_feed_age_seconds = 3_601;
        }),
    ];
    for (label, expected_field, mutate) in risk_mutations {
        let mut w = base_start(&format!("mut-{label}"));
        if let AutomationSessionWrite::Start { risk, .. } = &mut w {
            mutate(risk);
        }
        cases.push((
            label,
            expected_field,
            w,
            policy_v1.clone(),
            account.clone(),
            valid_start_time,
        ));
    }

    for (label, expected_field, write, frozen_policy, scope, now) in cases {
        let req_id = match &write {
            AutomationSessionWrite::Start { request_id, .. } => request_id.clone(),
            _ => unreachable!(),
        };
        let err = store
            .automation_write_with_policy(
                &write,
                Some(frozen_policy),
                Some(scope),
                now,
                LiveExecutionPolicy::OperatorEnabled,
            )
            .expect_err(&format!("mutation case '{label}' MUST be refused"));
        assert!(
            err.to_string().contains(expected_field),
            "case '{label}' error '{err}' did not name field '{expected_field}'"
        );
        assert_eq!(
            session_count(&store),
            0,
            "case '{label}' must not create any session"
        );
        let readback = store.automation_readback_request(&req_id)?;
        assert_eq!(
            readback.state,
            AutomationRequestReadbackState::Rejected,
            "case '{label}' must record REJECTED request readback"
        );
        let audit = store.automation_list_adoption_audit(None, None, 0, 1)?;
        assert_eq!(
            audit.items[0].event_kind,
            AutomationAdoptionAuditKind::StartRefused
        );
        assert!(
            audit.items[0]
                .mismatches
                .iter()
                .any(|m| m.field == expected_field),
            "case '{label}' audit did not persist mismatch field '{expected_field}': {:?}",
            audit.items[0].mismatches
        );
    }

    // Finally, a valid Start succeeds and duplicate Start with the same request_id is strictly idempotent.
    let valid_start = base_start("valid-start-1");
    let first = store.automation_write_with_policy(
        &valid_start,
        Some(policy_v1.clone()),
        Some(account.clone()),
        valid_start_time,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(first.receipt.outcome, AutomationCommandOutcome::Applied);
    assert_eq!(first.session.approval_id.as_ref(), Some(&approval_id));
    assert_eq!(session_count(&store), 1);

    let replay = store.automation_write_with_policy(
        &valid_start,
        Some(policy_v1),
        Some(account),
        valid_start_time,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(replay.receipt.outcome, AutomationCommandOutcome::Replayed);
    assert_eq!(replay.session.session_id, first.session.session_id);
    assert_eq!(session_count(&store), 1);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn enforce_live_policy_refuses_unapproved_start_and_legacy_session_observes_before_bind()
-> Result<(), LabError> {
    let root = TempRoot::new("observe-and-enforce");
    let mut store = Store::open(&root.0)?;
    let now = ts("2026-12-14T00:00:00Z");
    let account = live_account("legacy-transition-acct");
    enable_live_trading_and_send_gate(&mut store, "boot-observe", now)?;
    let policy = create_policy(&mut store, "pol-legacy", "legacy-sma20", 20, now)?;

    // Default enforcement policy on unconfigured account fails closed to ENFORCE_LIVE_APPROVAL.
    let default_policy = store.automation_adoption_policy(&account, AutomationSessionMode::Live)?;
    assert_eq!(
        default_policy.enforcement,
        AutomationAdoptionEnforcementMode::EnforceLiveApproval
    );
    assert_eq!(default_policy.sequence, 0);

    // Explicitly switch to OBSERVE_LEGACY to exercise the legacy unbound start -> BindApproval transition.
    store.automation_adoption_write(
        &AutomationAdoptionWrite::SetAdoptionPolicy {
            request_id: RequestId::new("req-observe-legacy-for-transition")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            enforcement: AutomationAdoptionEnforcementMode::ObserveLegacy,
            operator_note: Some("enable observe legacy for transition fixture".into()),
        },
        now,
    )?;

    // 1. Existing/legacy LIVE session starts without approval_id under OBSERVE_LEGACY.
    let legacy_start = AutomationSessionWrite::Start {
        request_id: RequestId::new("legacy-live-start")?,
        policy_ref: policy.reference.clone(),
        market: MarketId::parse_upbit("KRW-BTC")?,
        decision_interval: CandleInterval::H1,
        mode: AutomationSessionMode::Live,
        risk: base_live_risk(),
        active_from: Some(ts("2026-12-13T00:00:00Z")),
        active_until: Some(ts("2026-12-20T00:00:00Z")),
        approval_id: None,
    };
    let legacy = store.automation_write_with_policy(
        &legacy_start,
        Some(policy.clone()),
        Some(account.clone()),
        now,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(legacy.session.approval_id, None);
    let session_id = legacy.session.session_id.clone();

    // 2. Observe-first check without candidate reports legacy unbound session cleanly.
    let check_unbound = store.automation_approval_check(&session_id, None, now)?;
    assert!(check_unbound.legacy_unbound_session);
    assert!(check_unbound.comparison.is_none());

    // Register one mismatched approval (wrong market KRW-ETH) and one matching approval.
    let mut wrong_market = base_approval_input("appr-wrong-market", &account, &policy, 20);
    wrong_market.market = MarketId::parse_upbit("KRW-ETH")?;
    store.automation_adoption_write(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-reg-wrong-market")?,
            approval: Box::new(wrong_market),
            require_local_evidence: false,
        },
        now,
    )?;
    let matching_id = AutomationApprovalId::new("appr-matching-legacy")?;
    store.automation_adoption_write(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-reg-matching-legacy")?,
            approval: Box::new(base_approval_input(
                "appr-matching-legacy",
                &account,
                &policy,
                20,
            )),
            require_local_evidence: false,
        },
        now,
    )?;

    // 3. Observe-first check against mismatched candidate reports exact mismatch without mutating.
    let wrong_id = AutomationApprovalId::new("appr-wrong-market")?;
    let check_wrong = store.automation_approval_check(&session_id, Some(&wrong_id), now)?;
    assert!(check_wrong.legacy_unbound_session);
    let cmp_wrong = check_wrong.comparison.expect("comparison present");
    assert!(!cmp_wrong.matched);
    assert_eq!(cmp_wrong.mismatches.len(), 1);
    assert_eq!(cmp_wrong.mismatches[0].field, "market");

    // Attempting BindApproval with mismatched approval fails closed and leaves session unbound.
    let bind_wrong_err = store
        .automation_adoption_write_with_policy(
            &AutomationAdoptionWrite::BindApproval {
                request_id: RequestId::new("req-bind-wrong")?,
                session_id: session_id.clone(),
                expected_sequence: legacy.session.sequence,
                approval_id: wrong_id,
            },
            now,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("mismatched bind must be refused");
    assert!(bind_wrong_err.to_string().contains("market"));

    // 4. Observe-first check against matching approval reports matched=true while STILL unbound.
    let check_ok = store.automation_approval_check(&session_id, Some(&matching_id), now)?;
    assert!(check_ok.legacy_unbound_session);
    assert!(check_ok.comparison.expect("comparison").matched);

    // Separate BindApproval transition binds the session under sequence CAS.
    let bound = store.automation_adoption_write_with_policy(
        &AutomationAdoptionWrite::BindApproval {
            request_id: RequestId::new("req-bind-ok")?,
            session_id: session_id.clone(),
            expected_sequence: legacy.session.sequence,
            approval_id: matching_id.clone(),
        },
        now,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(
        bound.receipt.outcome,
        AutomationAdoptionWriteOutcome::Applied
    );
    let bound_session = bound.session.expect("updated session view");
    assert_eq!(bound_session.sequence, legacy.session.sequence + 1);
    assert_eq!(bound_session.approval_id.as_ref(), Some(&matching_id));

    // 5. Enable ENFORCE_LIVE_APPROVAL on account -> unapproved LIVE start is refused with
    //    APPROVAL_REQUIRED_BY_POLICY before creating any session!
    let policy_resp = store.automation_adoption_write(
        &AutomationAdoptionWrite::SetAdoptionPolicy {
            request_id: RequestId::new("req-enforce-live")?,
            account_identity: account.clone(),
            mode: AutomationSessionMode::Live,
            enforcement: AutomationAdoptionEnforcementMode::EnforceLiveApproval,
            operator_note: Some("enable mandatory adoption gate".into()),
        },
        now,
    )?;
    assert_eq!(
        policy_resp.policy.expect("policy").enforcement,
        AutomationAdoptionEnforcementMode::EnforceLiveApproval
    );

    let unapproved_start = AutomationSessionWrite::Start {
        request_id: RequestId::new("unapproved-live-eth-start")?,
        policy_ref: policy.reference.clone(),
        market: MarketId::parse_upbit("KRW-ETH")?,
        decision_interval: CandleInterval::H1,
        mode: AutomationSessionMode::Live,
        risk: base_live_risk(),
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    let refused = store
        .automation_write_with_policy(
            &unapproved_start,
            Some(policy),
            Some(account.clone()),
            now,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("unapproved LIVE start must be refused under ENFORCE_LIVE_APPROVAL");
    assert!(refused.to_string().contains("APPROVAL_REQUIRED_BY_POLICY"));
    assert_eq!(session_count(&store), 1, "no second session may be created");

    // Verify audit log recorded START_REFUSED with APPROVAL_REQUIRED_BY_POLICY.
    let audit_val = store.automation_query_with_policy(
        AutomationSessionQuery::AdoptionAudit {
            cursor: None,
            account_identity: Some(account),
            session_id: None,
            limit: 5,
        },
        now,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(audit_val["items"][0]["event_kind"], "START_REFUSED");
    assert_eq!(
        audit_val["items"][0]["reason_code"],
        "APPROVAL_REQUIRED_BY_POLICY"
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)] // End-to-end lifecycle proof of SetWindow, Resume, mid-run expiry, risk-reducing exit, and independent send/emergency/fence priority.
fn resume_set_window_mid_run_expiry_and_safety_gate_orthogonality() -> Result<(), LabError> {
    let root = TempRoot::new("expiry-and-gates");
    let mut store = Store::open(&root.0)?;
    let boot_epoch = "boot-expiry-gates";
    let start_at = ts("2026-12-14T00:00:00Z");
    let account = live_account("expiry-acct");
    enable_live_trading_and_send_gate(&mut store, boot_epoch, start_at)?;
    let policy = create_policy(&mut store, "pol-exp", "exp-sma20", 20, start_at)?;

    // Approval valid [2026-12-13T00:00:00Z, 2026-12-14T02:00:00Z), window [13T00, 14T01:45).
    let mut approval_input = base_approval_input("appr-exp-1", &account, &policy, 20);
    approval_input.approved_active_from = Some(ts("2026-12-13T00:00:00Z"));
    approval_input.approved_active_until = Some(ts("2026-12-14T01:45:00Z"));
    approval_input.valid_from_utc = ts("2026-12-13T00:00:00Z");
    approval_input.valid_until_utc = ts("2026-12-14T02:00:00Z");
    let approval_id = approval_input.approval_id.clone();

    store.automation_adoption_write(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-reg-exp")?,
            approval: Box::new(approval_input),
            require_local_evidence: false,
        },
        start_at,
    )?;

    let started = store.automation_write_with_policy(
        &AutomationSessionWrite::Start {
            request_id: RequestId::new("start-exp-1")?,
            policy_ref: policy.reference.clone(),
            market: MarketId::parse_upbit("KRW-BTC")?,
            decision_interval: CandleInterval::H1,
            mode: AutomationSessionMode::Live,
            risk: base_live_risk(),
            active_from: Some(ts("2026-12-13T00:00:00Z")),
            active_until: Some(ts("2026-12-14T01:30:00Z")),
            approval_id: Some(approval_id),
        },
        Some(policy),
        Some(account.clone()),
        start_at,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let session_id = started.session.session_id.clone();
    let mut seq = started.session.sequence;
    // A LIVE BUY needs a bound allocation and a LIVE SELL sells only the
    // session's own coins: it bought the 10 BTC the account holds earlier.
    bind_test_allocation(&mut store, &account, &session_id, start_at)?;
    own_test_coins(
        &mut store,
        &session_id,
        &account,
        UtcTimestamp(start_at.0 - chrono::Duration::days(2)),
    )?;

    // 1. SetWindow expanding past approved_active_until (01:45 -> 01:50) is REFUSED.
    let expand_err = store
        .automation_write_with_policy(
            &AutomationSessionWrite::SetWindow {
                request_id: RequestId::new("set-win-expand")?,
                session_id: session_id.clone(),
                expected_sequence: seq,
                active_from: Some(ts("2026-12-13T00:00:00Z")),
                active_until: Some(ts("2026-12-14T01:50:00Z")),
            },
            None,
            None,
            start_at,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("SetWindow expanding past approved window must be refused");
    assert!(expand_err.to_string().contains("active_until"));

    // SetWindow within approved bounds (01:30 -> 01:40 <= 01:45) succeeds.
    let tightened = store.automation_write_with_policy(
        &AutomationSessionWrite::SetWindow {
            request_id: RequestId::new("set-win-ok")?,
            session_id: session_id.clone(),
            expected_sequence: seq,
            active_from: Some(ts("2026-12-13T00:00:00Z")),
            active_until: Some(ts("2026-12-14T01:40:00Z")),
        },
        None,
        None,
        start_at,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    seq = tightened.session.sequence;
    assert_eq!(
        tightened.session.active_until,
        Some(ts("2026-12-14T01:40:00Z"))
    );

    // Seed healthy LIVE balance (10 BTC + 200,000 KRW) & finalized candle so activation reference
    // verifies cleanly at 1,000 KRW/BTC (total equity 210,000 KRW).
    let balances = vec![
        UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(200_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
        UpbitAccountBalance {
            currency: "BTC".into(),
            balance: Decimal::from(10),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::from(1_000),
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
    ];
    let candle_pre = completed_market_observation(
        "KRW-BTC",
        "2026-12-13T23:00:00Z",
        "2026-12-14T00:00:00Z",
        Decimal::from(1_000),
    )?;
    insert_test_candle(&mut store, &session_id, &candle_pre)?;
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        start_at,
        start_at,
        &balances,
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // Helper to refresh candle + snapshot at `t` and record a decision intent.
    let record_decision_at =
        |store: &mut Store,
         open_rfc: &str,
         close_rfc: &str,
         t: UtcTimestamp,
         intent_seed: &str,
         action: &str|
         -> Result<(AutomationIntentId, CandleObservation, serde_json::Value), LabError> {
            let obs =
                completed_market_observation("KRW-BTC", open_rfc, close_rfc, Decimal::from(1_000))?;
            let intent_id = AutomationIntentId::from_seed(intent_seed);
            let eval = serde_json::json!({
                "decision_time_utc": obs.candle.close_time_utc,
                "constrained_target_weight": if action == "SELL" { 0.0 } else { 0.5 },
            });
            store.automation_record_decision(
                &session_id,
                &obs,
                r#"{"cursor":1}"#,
                &intent_id,
                action,
                &eval,
                t,
            )?;
            store.automation_record_account_snapshot_with_policy(
                &account,
                AutomationSessionMode::Live,
                t,
                t,
                &balances,
                LiveExecutionPolicy::OperatorEnabled,
            )?;
            Ok((intent_id, obs, eval))
        };

    // 2. While approval is valid (2026-12-14T01:00:01Z), admitting a Bid entry succeeds.
    let pre_t = ts("2026-12-14T01:00:01Z");
    let (pre_bid_intent, pre_bid_obs, pre_bid_eval) = record_decision_at(
        &mut store,
        "2026-12-14T00:00:00Z",
        "2026-12-14T01:00:00Z",
        pre_t,
        "pre-expiry-bid",
        "BUY",
    )?;
    let pre_bid_id = AutomationOrderIdentifier::from_intent(&pre_bid_intent);
    let pre_bid = store.automation_admit_order_with_policy(
        AutomationOrderAdmission {
            session_id: session_id.clone(),
            intent_id: pre_bid_intent,
            request: AutomationOrderRequest {
                client_identifier: pre_bid_id.clone(),
                market: MarketId::parse_upbit("KRW-BTC")?,
                side: AutomationSide::Bid,
                order: AutomationOrderKind::MarketBuy {
                    budget: krw(10_000),
                },
            },
            decision_mark: pre_bid_obs.candle.close,
            decision_time: pre_bid_obs.candle.close_time_utc,
            requested_notional: krw(10_000),
            quote_reserve: krw(10_005),
            asset_currency: "BTC".into(),
            asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
            fee_reserve: krw(5),
            rules: live_rules(pre_t),
            evaluation_json: pre_bid_eval,
        },
        pre_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(pre_bid.state, AutomationOrderState::Reserved);

    // 3. Advance clock PAST approval expiry (`2026-12-14T02:00:01Z >= valid_until_utc`) on contiguous H1 bar.
    let post_t = ts("2026-12-14T02:00:01Z");
    let (post_bid_intent, post_bid_obs, post_bid_eval) = record_decision_at(
        &mut store,
        "2026-12-14T01:00:00Z",
        "2026-12-14T02:00:00Z",
        post_t,
        "post-expiry-bid",
        "BUY",
    )?;

    // 3b. New Bid entry admission after approval expiry MUST fail with
    //     APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED, leave session RUNNING (NO auto-pause / auto-liquidation),
    //     and persist an ORDER_EXPIRED_ENTRY_BLOCKED audit event!
    let post_bid_id = AutomationOrderIdentifier::from_intent(&post_bid_intent);
    let bid_err = store
        .automation_admit_order_with_policy(
            AutomationOrderAdmission {
                session_id: session_id.clone(),
                intent_id: post_bid_intent.clone(),
                request: AutomationOrderRequest {
                    client_identifier: post_bid_id.clone(),
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    side: AutomationSide::Bid,
                    order: AutomationOrderKind::MarketBuy {
                        budget: krw(10_000),
                    },
                },
                decision_mark: post_bid_obs.candle.close,
                decision_time: post_bid_obs.candle.close_time_utc,
                requested_notional: krw(10_000),
                quote_reserve: krw(10_005),
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
                fee_reserve: krw(5),
                rules: live_rules(post_t),
                evaluation_json: post_bid_eval,
            },
            post_t,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("new Bid entry after approval expiry must be blocked");
    assert!(
        bid_err
            .to_string()
            .contains("APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED"),
        "unexpected error: {bid_err}"
    );
    assert!(store.automation_order_readback(&post_bid_id)?.is_none());
    store.automation_reject_intent(
        &post_bid_intent,
        "APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED",
        post_t,
    )?;
    // Mandatory owner deferral guardrail: session MUST remain RUNNING (no auto-pause / auto-liquidation).
    let after_expired_bid = store.automation_get_session_with_policy(
        &session_id,
        post_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(after_expired_bid.state, AutomationSessionState::Running);
    let audit = store.automation_list_adoption_audit(Some(&account), Some(&session_id), 0, 1)?;
    assert_eq!(
        audit.items[0].event_kind,
        AutomationAdoptionAuditKind::OrderExpiredEntryBlocked
    );

    // 3c. Risk-reducing Ask exit order after expiry IS permitted when healthy & all safety gates ON!
    let post_ask_t = ts("2026-12-14T03:00:01Z");
    let (ask_intent, ask_obs, ask_eval) = record_decision_at(
        &mut store,
        "2026-12-14T02:00:00Z",
        "2026-12-14T03:00:00Z",
        post_ask_t,
        "post-expiry-exit-ask",
        "SELL",
    )?;
    let ask_id = AutomationOrderIdentifier::from_intent(&ask_intent);
    let ask_order = store.automation_admit_order_with_policy(
        AutomationOrderAdmission {
            session_id: session_id.clone(),
            intent_id: ask_intent,
            request: AutomationOrderRequest {
                client_identifier: ask_id.clone(),
                market: MarketId::parse_upbit("KRW-BTC")?,
                side: AutomationSide::Ask,
                order: AutomationOrderKind::MarketSell {
                    volume: AssetQuantity::new(Decimal::from(5))?,
                },
            },
            decision_mark: ask_obs.candle.close,
            decision_time: ask_obs.candle.close_time_utc,
            requested_notional: krw(5_000),
            quote_reserve: krw(0),
            asset_currency: "BTC".into(),
            asset_reserve: AssetQuantity::new(Decimal::from(5))?,
            fee_reserve: krw(3),
            rules: live_rules(post_ask_t),
            evaluation_json: ask_eval,
        },
        post_ask_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(ask_order.state, AutomationOrderState::Reserved);

    // 4. ORTHOGONALITY & STRICT SAFETY GATE PRIORITY:
    //    4a. Disable LiveOrderControl send gate -> even a risk-reducing Ask exit is BLOCKED!
    let disable_t = ts("2026-12-14T04:00:01Z");
    set_live_send_gate(
        &mut store,
        boot_epoch,
        "test-disable-live-send",
        false,
        disable_t,
    )?;
    let (ask_off_intent, ask_off_obs, ask_off_eval) = record_decision_at(
        &mut store,
        "2026-12-14T03:00:00Z",
        "2026-12-14T04:00:00Z",
        disable_t,
        "post-expiry-ask-send-off",
        "SELL",
    )?;
    let ask_off_id = AutomationOrderIdentifier::from_intent(&ask_off_intent);
    let send_off_err = store
        .automation_admit_order_with_policy(
            AutomationOrderAdmission {
                session_id: session_id.clone(),
                intent_id: ask_off_intent.clone(),
                request: AutomationOrderRequest {
                    client_identifier: ask_off_id,
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    side: AutomationSide::Ask,
                    order: AutomationOrderKind::MarketSell {
                        volume: AssetQuantity::new(Decimal::from(5))?,
                    },
                },
                decision_mark: ask_off_obs.candle.close,
                decision_time: ask_off_obs.candle.close_time_utc,
                requested_notional: krw(5_000),
                quote_reserve: krw(0),
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(Decimal::from(5))?,
                fee_reserve: krw(3),
                rules: live_rules(disable_t),
                evaluation_json: ask_off_eval,
            },
            disable_t,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("LiveOrderControl send OFF must block even risk-reducing Ask exits");
    assert!(
        !send_off_err
            .to_string()
            .contains("APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED"),
        "LiveOrderControl must fire before approval check: {send_off_err}"
    );
    store.automation_reject_intent(&ask_off_intent, "LIVE_ORDER_SENDING_DISABLED", disable_t)?;

    //    4b. Re-enable LiveOrderControl and latch TradingControl EmergencyStop ->
    //        even a risk-reducing Ask exit is BLOCKED!
    let emerg_t = ts("2026-12-14T05:00:01Z");
    set_live_send_gate(
        &mut store,
        boot_epoch,
        "test-reenable-live-send",
        true,
        emerg_t,
    )?;
    let tc_seq = store.trading_control_snapshot()?.sequence;
    store.apply_trading_control(
        TradingControlAction::EmergencyStop,
        "test-emergency-stop",
        tc_seq,
        ControlDecisionContext {
            live_trading_enabled: true,
            approval_valid: true,
        },
        &emerg_t.to_rfc3339(),
    )?;
    let (ask_em_intent, ask_em_obs, ask_em_eval) = record_decision_at(
        &mut store,
        "2026-12-14T04:00:00Z",
        "2026-12-14T05:00:00Z",
        emerg_t,
        "post-expiry-ask-emergency",
        "SELL",
    )?;
    let ask_em_id = AutomationOrderIdentifier::from_intent(&ask_em_intent);
    let emerg_err = store
        .automation_admit_order_with_policy(
            AutomationOrderAdmission {
                session_id: session_id.clone(),
                intent_id: ask_em_intent.clone(),
                request: AutomationOrderRequest {
                    client_identifier: ask_em_id,
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    side: AutomationSide::Ask,
                    order: AutomationOrderKind::MarketSell {
                        volume: AssetQuantity::new(Decimal::from(5))?,
                    },
                },
                decision_mark: ask_em_obs.candle.close,
                decision_time: ask_em_obs.candle.close_time_utc,
                requested_notional: krw(5_000),
                quote_reserve: krw(0),
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(Decimal::from(5))?,
                fee_reserve: krw(3),
                rules: live_rules(emerg_t),
                evaluation_json: ask_em_eval,
            },
            emerg_t,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("EmergencyStop must block even risk-reducing Ask exits");
    assert!(
        emerg_err.to_string().contains("emergency")
            || emerg_err.to_string().contains("order-admission"),
        "unexpected error under emergency stop: {emerg_err}"
    );
    store.automation_reject_intent(&ask_em_intent, "EMERGENCY_STOP_LATCHED", emerg_t)?;

    // 5. After approval expiry, SetWindow AND Resume (after Pause) MUST be refused and audited.
    let set_win_expired = store
        .automation_write_with_policy(
            &AutomationSessionWrite::SetWindow {
                request_id: RequestId::new("set-win-after-expiry")?,
                session_id: session_id.clone(),
                expected_sequence: seq,
                active_from: Some(ts("2026-12-13T00:00:00Z")),
                active_until: Some(ts("2026-12-14T06:00:00Z")),
            },
            None,
            None,
            emerg_t,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("SetWindow after approval expiry must be refused");
    assert!(set_win_expired.to_string().contains("valid_until_utc"));

    // Pause succeeds even after expiry; clear emergency stop so only expired approval blocks Resume.
    let paused = store.automation_write_with_policy(
        &AutomationSessionWrite::Pause {
            request_id: RequestId::new("pause-after-expiry")?,
            session_id: session_id.clone(),
            expected_sequence: seq,
        },
        None,
        None,
        emerg_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    seq = paused.session.sequence;
    assert_eq!(paused.session.state, AutomationSessionState::Paused);
    // Clear emergency latch to prove Resume fails specifically because of approval expiry!
    let tc_seq = store.trading_control_snapshot()?.sequence;
    store.clear_emergency_latch(
        "test-clear-emergency",
        tc_seq,
        "test clear emergency",
        "OPERATOR_APPROVAL",
        &emerg_t.to_rfc3339(),
    )?;
    let tc_seq = store.trading_control_snapshot()?.sequence;
    store.apply_trading_control(
        TradingControlAction::Resume,
        "test-tc-resume",
        tc_seq,
        ControlDecisionContext {
            live_trading_enabled: true,
            approval_valid: true,
        },
        &emerg_t.to_rfc3339(),
    )?;

    let resume_err = store
        .automation_write_with_policy(
            &AutomationSessionWrite::Resume {
                request_id: RequestId::new("resume-after-expiry")?,
                session_id: session_id.clone(),
                expected_sequence: seq,
            },
            None,
            None,
            emerg_t,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("Resume after approval expiry must be refused");
    assert!(resume_err.to_string().contains("valid_until_utc"));
    let still_paused = store.automation_get_session_with_policy(
        &session_id,
        emerg_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(still_paused.state, AutomationSessionState::Paused);
    let latest_audit =
        store.automation_list_adoption_audit(Some(&account), Some(&session_id), 0, 1)?;
    assert_eq!(
        latest_audit.items[0].event_kind,
        AutomationAdoptionAuditKind::ResumeRefused
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn reserved_bid_cannot_claim_send_when_approval_expires_mid_flight() -> Result<(), LabError> {
    let root = TempRoot::new("claim-send-expiry");
    let mut store = Store::open(&root.0)?;
    let boot_epoch = "boot-claim-expiry";
    let start_at = ts("2026-12-14T00:00:00Z");
    let account = live_account("claim-expiry-acct");
    enable_live_trading_and_send_gate(&mut store, boot_epoch, start_at)?;
    let policy = create_policy(&mut store, "pol-claim", "claim-sma20", 20, start_at)?;

    // No active window constraint so ONLY approval expiry (`2026-12-14T02:00:00Z`) governs claim_send!
    let mut approval_input = base_approval_input("appr-claim-exp", &account, &policy, 20);
    approval_input.approved_active_from = None;
    approval_input.approved_active_until = None;
    approval_input.valid_from_utc = ts("2026-12-13T00:00:00Z");
    approval_input.valid_until_utc = ts("2026-12-14T02:00:00Z");

    store.automation_adoption_write(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-reg-claim")?,
            approval: Box::new(approval_input),
            require_local_evidence: false,
        },
        start_at,
    )?;
    let started = store.automation_write_with_policy(
        &AutomationSessionWrite::Start {
            request_id: RequestId::new("start-claim")?,
            policy_ref: policy.reference.clone(),
            market: MarketId::parse_upbit("KRW-BTC")?,
            decision_interval: CandleInterval::H1,
            mode: AutomationSessionMode::Live,
            risk: base_live_risk(),
            active_from: None,
            active_until: None,
            approval_id: Some(AutomationApprovalId::new("appr-claim-exp")?),
        },
        Some(policy),
        Some(account.clone()),
        start_at,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let session_id = started.session.session_id;
    // A LIVE BUY needs a bound allocation and a LIVE SELL sells only the
    // session's own coins: it bought the 10 BTC the account holds earlier.
    bind_test_allocation(&mut store, &account, &session_id, start_at)?;
    own_test_coins(
        &mut store,
        &session_id,
        &account,
        UtcTimestamp(start_at.0 - chrono::Duration::days(2)),
    )?;

    let balances = vec![
        UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(200_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
        UpbitAccountBalance {
            currency: "BTC".into(),
            balance: Decimal::from(10),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::from(1_000),
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
    ];
    let obs0 = completed_market_observation(
        "KRW-BTC",
        "2026-12-13T23:00:00Z",
        "2026-12-14T00:00:00Z",
        Decimal::from(1_000),
    )?;
    insert_test_candle(&mut store, &session_id, &obs0)?;
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        start_at,
        start_at,
        &balances,
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    let admit_t = ts("2026-12-14T01:59:50Z");
    let obs1 = completed_market_observation(
        "KRW-BTC",
        "2026-12-14T00:00:00Z",
        "2026-12-14T01:00:00Z",
        Decimal::from(1_000),
    )?;
    let intent_id = AutomationIntentId::from_seed("claim-expiry-bid");
    let eval = serde_json::json!({"decision_time_utc": obs1.candle.close_time_utc});
    store.automation_record_decision(
        &session_id,
        &obs1,
        r#"{"cursor":1}"#,
        &intent_id,
        "BUY",
        &eval,
        admit_t,
    )?;
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        admit_t,
        admit_t,
        &balances,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let order_id = AutomationOrderIdentifier::from_intent(&intent_id);
    let admitted = store.automation_admit_order_with_policy(
        AutomationOrderAdmission {
            session_id: session_id.clone(),
            intent_id,
            request: AutomationOrderRequest {
                client_identifier: order_id.clone(),
                market: MarketId::parse_upbit("KRW-BTC")?,
                side: AutomationSide::Bid,
                order: AutomationOrderKind::MarketBuy {
                    budget: krw(10_000),
                },
            },
            decision_mark: obs1.candle.close,
            decision_time: obs1.candle.close_time_utc,
            requested_notional: krw(10_000),
            quote_reserve: krw(10_005),
            asset_currency: "BTC".into(),
            asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
            fee_reserve: krw(5),
            rules: live_rules(admit_t),
            evaluation_json: eval,
        },
        admit_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(admitted.state, AutomationOrderState::Reserved);

    // 10 seconds later, approval has expired -> claim_send MUST reject & release the Bid!
    let claim_t = ts("2026-12-14T02:00:00Z");
    let err = store
        .automation_claim_order_for_send_with_policy(
            &order_id,
            &live_rules(claim_t),
            claim_t,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("reserved Bid must be rejected when approval expires before send claim");
    assert!(
        err.to_string()
            .contains("APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED"),
        "unexpected error: {err}"
    );
    let readback = store
        .automation_order_readback(&order_id)?
        .expect("rejected order persisted");
    assert_eq!(readback.state, AutomationOrderState::Rejected);
    let audit = store.automation_list_adoption_audit(Some(&account), Some(&session_id), 0, 1)?;
    assert_eq!(
        audit.items[0].event_kind,
        AutomationAdoptionAuditKind::OrderExpiredEntryBlocked
    );
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn reconciliation_fence_blocks_risk_reducing_exit_after_approval_expiry() -> Result<(), LabError> {
    let root = TempRoot::new("fence-priority");
    let mut store = Store::open(&root.0)?;
    let boot_epoch = "boot-fence-priority";
    let start_at = ts("2026-12-14T00:00:00Z");
    let account = live_account("fence-priority-acct");
    enable_live_trading_and_send_gate(&mut store, boot_epoch, start_at)?;
    let policy = create_policy(&mut store, "pol-fence", "fence-sma20", 20, start_at)?;

    let mut fence_risk = base_live_risk();
    fence_risk.max_balance_age_seconds = 3_600;
    let mut approval_input = base_approval_input("appr-fence-1", &account, &policy, 20);
    approval_input.approved_risk = fence_risk.clone();
    approval_input.approved_active_from = None;
    approval_input.approved_active_until = None;
    approval_input.valid_from_utc = ts("2026-12-13T00:00:00Z");
    approval_input.valid_until_utc = ts("2026-12-14T02:00:00Z");
    store.automation_adoption_write(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-reg-fence")?,
            approval: Box::new(approval_input),
            require_local_evidence: false,
        },
        start_at,
    )?;
    let started = store.automation_write_with_policy(
        &AutomationSessionWrite::Start {
            request_id: RequestId::new("start-fence")?,
            policy_ref: policy.reference.clone(),
            market: MarketId::parse_upbit("KRW-BTC")?,
            decision_interval: CandleInterval::H1,
            mode: AutomationSessionMode::Live,
            risk: fence_risk,
            active_from: None,
            active_until: None,
            approval_id: Some(AutomationApprovalId::new("appr-fence-1")?),
        },
        Some(policy),
        Some(account.clone()),
        start_at,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let session_id = started.session.session_id;
    // A LIVE BUY needs a bound allocation and a LIVE SELL sells only the
    // session's own coins: it bought the 10 BTC the account holds earlier.
    bind_test_allocation(&mut store, &account, &session_id, start_at)?;
    own_test_coins(
        &mut store,
        &session_id,
        &account,
        UtcTimestamp(start_at.0 - chrono::Duration::days(2)),
    )?;
    let balances = vec![
        UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(200_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
        UpbitAccountBalance {
            currency: "BTC".into(),
            balance: Decimal::from(10),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::from(1_000),
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        },
    ];
    let obs0 = completed_market_observation(
        "KRW-BTC",
        "2026-12-13T23:00:00Z",
        "2026-12-14T00:00:00Z",
        Decimal::from(1_000),
    )?;
    insert_test_candle(&mut store, &session_id, &obs0)?;
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        start_at,
        start_at,
        &balances,
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // Admit and claim a Bid before expiry (01:05:00Z) so it enters SUBMITTED_UNKNOWN (reconciliation fence!).
    let admit_t = ts("2026-12-14T01:05:00Z");
    let obs1 = completed_market_observation(
        "KRW-BTC",
        "2026-12-14T00:00:00Z",
        "2026-12-14T01:00:00Z",
        Decimal::from(1_000),
    )?;
    let bid_intent = AutomationIntentId::from_seed("fence-bid");
    let eval1 = serde_json::json!({"decision_time_utc": obs1.candle.close_time_utc});
    store.automation_record_decision(
        &session_id,
        &obs1,
        r#"{"cursor":1}"#,
        &bid_intent,
        "BUY",
        &eval1,
        admit_t,
    )?;
    store.automation_record_account_snapshot_with_policy(
        &account,
        AutomationSessionMode::Live,
        admit_t,
        admit_t,
        &balances,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    let bid_id = AutomationOrderIdentifier::from_intent(&bid_intent);
    store.automation_admit_order_with_policy(
        AutomationOrderAdmission {
            session_id: session_id.clone(),
            intent_id: bid_intent,
            request: AutomationOrderRequest {
                client_identifier: bid_id.clone(),
                market: MarketId::parse_upbit("KRW-BTC")?,
                side: AutomationSide::Bid,
                order: AutomationOrderKind::MarketBuy {
                    budget: krw(10_000),
                },
            },
            decision_mark: obs1.candle.close,
            decision_time: obs1.candle.close_time_utc,
            requested_notional: krw(10_000),
            quote_reserve: krw(10_005),
            asset_currency: "BTC".into(),
            asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
            fee_reserve: krw(5),
            rules: live_rules(admit_t),
            evaluation_json: eval1,
        },
        admit_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    store.automation_claim_order_for_send_with_policy(
        &bid_id,
        &live_rules(admit_t),
        admit_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;

    // After approval expiry (02:00:01Z, while the 01:05:00Z balance snapshot is still fresh inside
    // max_balance_age_seconds=3600!), while SUBMITTED_UNKNOWN order is unresolved, a risk-reducing
    // Ask MUST STILL BE BLOCKED by the reconciliation fence (mandatory owner deferral guardrail!).
    let post_t = ts("2026-12-14T02:00:01Z");
    let obs2 = completed_market_observation(
        "KRW-BTC",
        "2026-12-14T01:00:00Z",
        "2026-12-14T02:00:00Z",
        Decimal::from(1_000),
    )?;
    let ask_intent = AutomationIntentId::from_seed("fence-ask");
    let eval2 = serde_json::json!({"decision_time_utc": obs2.candle.close_time_utc});
    store.automation_record_decision(
        &session_id,
        &obs2,
        r#"{"cursor":2}"#,
        &ask_intent,
        "SELL",
        &eval2,
        post_t,
    )?;

    let fence_ask_id = AutomationOrderIdentifier::from_intent(&ask_intent);
    let view_under_fence = store.automation_get_session_with_policy(
        &session_id,
        post_t,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    assert_eq!(view_under_fence.unresolved_order_count, 1);
    let fence_err = store
        .automation_admit_order_with_policy(
            AutomationOrderAdmission {
                session_id,
                intent_id: ask_intent,
                request: AutomationOrderRequest {
                    client_identifier: fence_ask_id,
                    market: MarketId::parse_upbit("KRW-BTC")?,
                    side: AutomationSide::Ask,
                    order: AutomationOrderKind::MarketSell {
                        volume: AssetQuantity::new(Decimal::from(5))?,
                    },
                },
                decision_mark: obs2.candle.close,
                decision_time: obs2.candle.close_time_utc,
                requested_notional: krw(5_000),
                quote_reserve: krw(0),
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(Decimal::from(5))?,
                fee_reserve: krw(3),
                rules: live_rules(post_t),
                evaluation_json: eval2,
            },
            post_t,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("reconciliation fence must block risk-reducing Ask exits");
    assert!(
        matches!(fence_err, LabError::BlockedEvidence(_))
            && !fence_err
                .to_string()
                .contains("APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED"),
        "expected reconciliation/safety fence block before approval gate, got: {fence_err}"
    );
    Ok(())
}

fn assert_allocation_binding_enforces_full_approval_risk(
    store: &mut Store,
    account: &str,
    policy: &FrozenPolicyRevision,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    store.automation_adoption_write(
        &AutomationAdoptionWrite::SetAdoptionPolicy {
            request_id: RequestId::new("req-opt-in-observe")?,
            account_identity: account.to_owned(),
            mode: AutomationSessionMode::Live,
            enforcement: AutomationAdoptionEnforcementMode::ObserveLegacy,
            operator_note: Some("explicit legacy test".into()),
        },
        now,
    )?;
    let approval_input = base_approval_input("appr-bind-alignment", account, policy, 20);
    store.automation_adoption_write(
        &AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-reg-bind-alignment")?,
            approval: Box::new(approval_input.clone()),
            require_local_evidence: false,
        },
        now,
    )?;
    let mut wider_risk = base_live_risk();
    wider_risk.max_daily_notional_krw = krw(900_000);
    wider_risk.activation_loss_limit_krw = Some(krw(80_000));
    let loose = store.automation_write_with_policy(
        &AutomationSessionWrite::Start {
            request_id: RequestId::new("observe-loose-start")?,
            policy_ref: policy.reference.clone(),
            market: MarketId::parse_upbit("KRW-BTC")?,
            decision_interval: CandleInterval::H1,
            mode: AutomationSessionMode::Live,
            risk: wider_risk,
            active_from: Some(ts("2026-12-13T00:00:00Z")),
            active_until: Some(ts("2026-12-20T00:00:00Z")),
            approval_id: None,
        },
        Some(policy.clone()),
        Some(account.to_owned()),
        now,
        LiveExecutionPolicy::OperatorEnabled,
    )?;
    store.automation_capital_write(
        &AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new("req-bind-cap")?,
            account_identity: account.to_owned(),
            mode: AutomationSessionMode::Live,
            expected_version: 0,
            max_account_capital_krw: krw(1_000_000),
            max_account_order_notional_krw: krw(100_000),
            max_account_daily_notional_krw: krw(500_000),
            max_account_asset_exposure_krw: krw(300_000),
            max_account_daily_loss_krw: krw(40_000),
            account_held_funds_krw: krw(0),
            operator_note: None,
        },
        now,
    )?;
    let alloc_err = store
        .automation_capital_write(
            &AutomationCapitalWrite::AllocateCapital {
                request_id: RequestId::new("req-bind-loose-alloc")?,
                allocation_id: AutomationCapitalAllocationId::new("alloc-bind-loose")?,
                account_identity: account.to_owned(),
                mode: AutomationSessionMode::Live,
                policy_ref: policy.reference.clone(),
                session_id: Some(loose.session.session_id),
                approval_id: approval_input.approval_id,
                allocated_amount_krw: krw(100_000),
                strategy_held_funds_krw: krw(0),
                risk_limits: AutomationStrategyRiskLimits {
                    max_order_notional_krw: krw(100_000),
                    max_asset_exposure_krw: krw(100_000),
                    max_loss_krw: krw(20_000),
                    hard_stop_loss_bps: Some(300),
                },
                valid_from_utc: ts("2026-12-13T00:00:00Z"),
                valid_until_utc: ts("2026-12-25T00:00:00Z"),
                note: None,
            },
            now,
        )
        .expect_err(
            "binding allocation to session with expanded daily notional/activation limits must be refused",
        );
    assert!(
        alloc_err
            .to_string()
            .contains("APPROVAL_RISK_LIMIT_EXPANDED")
            && alloc_err.to_string().contains("max_daily_notional_krw")
            && alloc_err.to_string().contains("activation_loss_limit_krw"),
        "expected APPROVAL_RISK_LIMIT_EXPANDED naming both risk fields, got {alloc_err:?}"
    );
    Ok(())
}

#[test]
fn unconfigured_db_refuses_unapproved_live_start_by_default() -> Result<(), LabError> {
    let root = TempRoot::new("default-enforce-live-approval");
    let mut store = Store::open(&root.0)?;
    let now = ts("2026-12-14T00:00:00Z");
    let account = live_account("unconfigured-enforce-acct");
    enable_live_trading_and_send_gate(&mut store, "boot-default-enforce", now)?;
    let policy = create_policy(&mut store, "pol-default-enforce", "enforce-sma20", 20, now)?;

    let policy_rows: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM automation_adoption_policies",
            [],
            |r| r.get(0),
        )
        .map_err(sql_error)?;
    assert_eq!(policy_rows, 0, "fresh DB must have no adoption policy rows");
    let default_policy = store.automation_adoption_policy(&account, AutomationSessionMode::Live)?;
    assert_eq!(
        default_policy.enforcement,
        AutomationAdoptionEnforcementMode::EnforceLiveApproval
    );

    let unapproved_start = AutomationSessionWrite::Start {
        request_id: RequestId::new("unconfigured-unapproved-live-start")?,
        policy_ref: policy.reference.clone(),
        market: MarketId::parse_upbit("KRW-BTC")?,
        decision_interval: CandleInterval::H1,
        mode: AutomationSessionMode::Live,
        risk: base_live_risk(),
        active_from: Some(ts("2026-12-13T00:00:00Z")),
        active_until: Some(ts("2026-12-20T00:00:00Z")),
        approval_id: None,
    };
    let refused = store
        .automation_write_with_policy(
            &unapproved_start,
            Some(policy.clone()),
            Some(account.clone()),
            now,
            LiveExecutionPolicy::OperatorEnabled,
        )
        .expect_err("unapproved LIVE start must be refused when no policy row exists");
    assert!(
        refused.to_string().contains("APPROVAL_REQUIRED_BY_POLICY"),
        "expected APPROVAL_REQUIRED_BY_POLICY, got {refused:?}"
    );
    assert_eq!(session_count(&store), 0);

    assert_allocation_binding_enforces_full_approval_risk(&mut store, &account, &policy, now)
}
