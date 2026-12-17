use super::*;
use backcraft_contracts::AutomationAssetValuationBasis;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_ROOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn preparation_is_deduplicated_without_advancing_candle_or_intent()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-preparation-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
    ));
    fs::create_dir(&root)?;
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let now = UtcTimestamp::parse_rfc3339("2025-01-02T02:01:00Z")?;
        let session = seed_running_automation_session(
            &mut store,
            "preparation-session",
            "KRW-BTC",
            "mock:upbit-default",
            &baseline_test_risk_policy()?,
            now,
        )?;
        let observation =
            completed_test_observation("2025-01-02T02:00:00Z", "2025-01-02T03:00:00Z")?;
        let preparation = backcraft_contracts::DecisionPreparation {
            status: backcraft_contracts::DecisionPreparationStatus::PrivateReadinessBlocked,
            market: MarketId::parse_upbit("KRW-BTC")?,
            interval: backcraft_contracts::CandleInterval::H1,
            observation_id: observation.id.clone(),
            decision_time: observation.candle.close_time_utc,
            completed_bars_seen: 7,
            required_bars: 10,
        };
        let snapshot = |store: &Store| -> Result<(String, Option<String>, i64), LabError> {
            store.connection.query_row(
                "SELECT checkpoint_json,last_finalized_candle_at_utc,sequence FROM automation_sessions WHERE session_id=?1",
                [session.as_str()], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
            ).map_err(sql_error)
        };
        let before = snapshot(&store)?;
        let received = UtcTimestamp::parse_rfc3339("2025-01-02T03:00:01Z")?;
        assert!(store.automation_record_preparation(&session, &preparation, received)?);
        assert!(!store.automation_record_preparation(&session, &preparation, received)?);
        assert_eq!(snapshot(&store)?, before);
        let counts: (i64, i64, i64) = store
            .connection
            .query_row(
                "SELECT (SELECT count(*) FROM automation_candles), \
             (SELECT count(*) FROM automation_intents), \
             (SELECT count(*) FROM automation_session_events WHERE kind='DECISION_DEFERRED')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .map_err(sql_error)?;
        assert_eq!(counts, (0, 0, 1));
        let mut changed = preparation.clone();
        changed.status = backcraft_contracts::DecisionPreparationStatus::AwaitingPolicySources;
        assert!(store.automation_record_preparation(&session, &changed, received)?);
        assert!(store.automation_record_preparation(&session, &preparation, received)?);
        assert!(!store.automation_record_preparation(&session, &preparation, received)?);
        assert_eq!(snapshot(&store)?, before);
        store.automation_record_decision(
            &session,
            &observation,
            "{}",
            &AutomationIntentId::from_seed("ready-after-preparation"),
            "HOLD",
            &serde_json::json!({"original_test_decision":true}),
            received,
        )?;
        assert!(!store.automation_record_preparation(&session, &preparation, received)?);
        assert_eq!(
            snapshot(&store)?.1,
            Some(observation.candle.close_time_utc.to_rfc3339())
        );
        store.close()?;
        Ok(())
    })();
    fs::remove_dir_all(&root)?;
    result?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one held-session fixture proves CAS, frozen-policy retention, existing reservation reconciliation, admission fence and restart"
)]
fn source_coverage_hold_is_durable_idempotent_and_fences_new_reservations() -> Result<(), LabError>
{
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-source-hold-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
    ));
    fs::create_dir(&root).expect("isolated source-hold store");
    let result = (|| {
        let mut store = Store::open(&root)?;
        let now = UtcTimestamp::parse_rfc3339("2025-01-02T02:01:00Z")?;
        let market = MarketId::parse_upbit("KRW-BTC")?;
        let id = seed_running_automation_session(
            &mut store,
            "source-hold-session",
            "KRW-BTC",
            "mock:upbit-default",
            &baseline_test_risk_policy()?,
            now,
        )?;
        assert!(matches!(
            store.automation_hold_source_gap(&id, 2, "SOURCE_COVERAGE_GAP", now),
            Err(LabError::Conflict(_))
        ));
        let policy_before: String = store
            .connection
            .query_row(
                "SELECT frozen_policy_json FROM automation_sessions WHERE session_id=?1",
                [id.as_str()],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let existing_order = seed_reserved_test_order(&mut store, &id, "before-source-gap", now)?;
        let reservation_snapshot =
            |store: &Store| -> Result<(String, String, String, String), LabError> {
                store.connection.query_row(
                "SELECT o.order_request_json,o.state,r.quote_reserved_krw,r.state \
                 FROM automation_orders o JOIN automation_risk_reservations r USING(client_identifier) \
                 WHERE o.client_identifier=?1", [existing_order.as_str()],
                |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
            ).map_err(sql_error)
            };
        let reserved_before = reservation_snapshot(&store)?;
        store.automation_hold_source_gap(&id, 1, "SOURCE_COVERAGE_GAP", now)?;
        store.automation_hold_source_gap(&id, 1, "SOURCE_COVERAGE_GAP", now)?;
        let (state, reason, policy_after): (String, String, String) = store.connection.query_row(
            "SELECT state,recovery_reason,frozen_policy_json FROM automation_sessions WHERE session_id=?1", [id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).map_err(sql_error)?;
        assert_eq!(state, "NEEDS_RECONCILIATION");
        assert_eq!(reason, "SOURCE_COVERAGE_GAP");
        assert_eq!(policy_before, policy_after);
        assert_eq!(reservation_snapshot(&store)?, reserved_before);
        let events: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_session_events WHERE session_id=?1",
                [id.as_str()],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(events, 1);
        let intent = AutomationIntentId::from_seed("source-hold-intent");
        let notional = QuoteAmount::new(Decimal::from(9000))?;
        let rules = VerifiedMarketRules {
            market: market.code(),
            source_mode: AutomationSessionMode::Mock,
            observed_at_utc: now,
            state: "active".into(),
            bid_types: vec!["price".into()],
            ask_types: vec!["market".into()],
            bid_fee: Decimal::new(5, 4),
            ask_fee: Decimal::new(5, 4),
            bid_min_total: Decimal::from(5000),
            ask_min_total: Decimal::from(5000),
            max_total: Decimal::from(1_000_000_000),
            bid_price_unit: None,
            ask_price_unit: None,
        };
        let denied = store.automation_admit_order(
            AutomationOrderAdmission {
                session_id: id.clone(),
                intent_id: intent.clone(),
                request: AutomationOrderRequest {
                    client_identifier: AutomationOrderIdentifier::from_intent(&intent),
                    market,
                    side: backcraft_contracts::AutomationSide::Bid,
                    order: AutomationOrderKind::MarketBuy { budget: notional },
                },
                decision_mark: backcraft_contracts::PriceKrw::new(Decimal::from(10000))?,
                decision_time: now,
                requested_notional: notional,
                quote_reserve: QuoteAmount::new(Decimal::new(90045, 1))?,
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
                fee_reserve: QuoteAmount::new(Decimal::new(45, 1))?,
                rules,
                evaluation_json: serde_json::json!({}),
            },
            now,
        );
        assert!(
            matches!(denied, Err(LabError::Conflict(reason)) if reason.contains("session is not running"))
        );
        let reservations: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_risk_reservations",
                [],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(reservations, 1);
        // The hold preserves pre-existing reservations for ordinary reconciliation.
        // This is an isolated mock venue; no provider request or real order occurs.
        store.automation_seed_mock_venue(now)?;
        let request: AutomationOrderRequest =
            serde_json::from_str(&reserved_before.0).map_err(json_error)?;
        let detail = store.automation_mock_submit_order(
            &request,
            backcraft_contracts::PriceKrw::new(Decimal::from(100))?,
            now,
        )?;
        let reconciled = store.automation_reconcile_order(&detail, now)?;
        assert_eq!(reconciled.client_identifier, existing_order);
        assert_eq!(
            store.automation_get_session(&id, now)?.state,
            AutomationSessionState::NeedsReconciliation
        );
        drop(store);
        let reopened = Store::open(&root)?;
        assert_eq!(
            reopened.automation_get_session(&id, now)?.state,
            AutomationSessionState::NeedsReconciliation
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn a_source_gap_during_restart_replay_keeps_the_restart_cause() -> Result<(), LabError> {
    const RESTART: &str = "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-recovery-cause-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
    ));
    fs::create_dir(&root).map_err(|error| LabError::Internal(error.to_string()))?;
    let result = (|| {
        let mut store = Store::open(&root)?;
        let now = UtcTimestamp::parse_rfc3339("2025-01-02T02:01:00Z")?;
        let id = seed_running_automation_session(
            &mut store,
            "recovery-cause-session",
            "KRW-BTC",
            "mock:upbit-default",
            &baseline_test_risk_policy()?,
            now,
        )?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION',recovery_reason=?1 \
                 WHERE session_id=?2",
                params![RESTART, id.as_str()],
            )
            .map_err(sql_error)?;
        store.automation_hold_source_gap(&id, 1, "SOURCE_COVERAGE_GAP: feed down", now)?;
        let view = store.automation_get_session(&id, now)?;
        assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
        // The gap leads, as it did when it replaced the restart cause, and the
        // restart readback the session still owes stays visible.
        assert_eq!(
            view.recovery_reason.as_deref(),
            Some(format!("SOURCE_COVERAGE_GAP: feed down: after {RESTART}").as_str())
        );
        // Restart completion releases only a session held for the restart
        // alone, exactly as before the gap was recorded beside it.
        assert!(matches!(
            store.automation_complete_restart_reconciliation_with_policy(
                &id,
                now,
                LiveExecutionPolicy::Disabled
            ),
            Err(LabError::Conflict(_))
        ));
        assert_eq!(
            store.automation_get_session(&id, now)?.recovery_reason,
            view.recovery_reason
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn a_recovery_cause_never_combines_onto_a_session_held_for_another_reason() -> Result<(), LabError>
{
    const ACCOUNT_FLOW: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";
    const RESTART: &str = "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-recovery-held-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
    ));
    fs::create_dir(&root).map_err(|error| LabError::Internal(error.to_string()))?;
    let result = (|| {
        let mut store = Store::open(&root)?;
        let now = UtcTimestamp::parse_rfc3339("2025-01-02T02:01:00Z")?;
        let id = seed_running_automation_session(
            &mut store,
            "recovery-held-session",
            "KRW-BTC",
            "mock:upbit-default",
            &baseline_test_risk_policy()?,
            now,
        )?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION',recovery_reason=?1 \
                 WHERE session_id=?2",
                params![ACCOUNT_FLOW, id.as_str()],
            )
            .map_err(sql_error)?;
        let events = |store: &Store| -> Result<i64, LabError> {
            store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_session_events WHERE session_id=?1",
                    [id.as_str()],
                    |row| row.get(0),
                )
                .map_err(sql_error)
        };
        let events_before = events(&store)?;
        // A direct call, as a future caller without its own state check makes.
        let transaction = store.connection.transaction().map_err(sql_error)?;
        set_automation_recovery(&transaction, &id, "MISSING_FINALIZED_CANDLE_GAP", now)?;
        transaction.commit().map_err(sql_error)?;
        let view = store.automation_get_session(&id, now)?;
        assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
        assert_eq!(view.recovery_reason.as_deref(), Some(ACCOUNT_FLOW));
        assert_eq!(events(&store)?, events_before);

        // The restart reason passed onto itself stays one reason, not
        // "X: after X".
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET recovery_reason=?1 WHERE session_id=?2",
                params![RESTART, id.as_str()],
            )
            .map_err(sql_error)?;
        let transaction = store.connection.transaction().map_err(sql_error)?;
        set_automation_recovery(&transaction, &id, RESTART, now)?;
        transaction.commit().map_err(sql_error)?;
        assert_eq!(
            store
                .automation_get_session(&id, now)?
                .recovery_reason
                .as_deref(),
            Some(RESTART)
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn daily_loss_boundary_blocks_at_and_above_the_cap() -> Result<(), LabError> {
    let limit = QuoteAmount::new(Decimal::from(100))?;
    assert!(daily_loss_is_below_limit(
        QuoteAmount::new(Decimal::from(99))?,
        limit
    ));
    assert!(!daily_loss_is_below_limit(limit, limit));
    assert!(!daily_loss_is_below_limit(
        QuoteAmount::new(Decimal::from(101))?,
        limit
    ));
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one account journey proves immutable reference, persisted flow fence and blocked resume/send against cached data"
)]
fn live_activation_reference_is_immutable_and_blocks_unreconciled_balance_changes()
-> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-live-activation-reference-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated activation-reference test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let account_identity = format!("live:upbit:{}", "d".repeat(64));
        let now = UtcTimestamp::parse_rfc3339("2026-10-15T12:00:00Z")?;
        let control = store.apply_trading_control(
            backcraft_upbit::upbit::control::TradingControlAction::Start,
            "live-activation-test-control-start",
            0,
            backcraft_upbit::upbit::control::ControlDecisionContext {
                live_trading_enabled: true,
                approval_valid: true,
            },
            &now.to_rfc3339(),
        )?;
        assert_eq!(
            control.snapshot.state,
            backcraft_upbit::upbit::control::TradingControlState::Running
        );
        let mut risk = baseline_test_risk_policy()?;
        risk.activation_loss_limit_krw = Some(QuoteAmount::new(Decimal::from(1_000))?);
        risk.hard_stop_loss_bps = Some(500);
        risk.max_orderbook_age_seconds = Some(5);
        risk.max_spread_bps = Some(30);
        risk.max_estimated_slippage_bps = Some(30);
        let session_id = seed_live_automation_session(
            &mut store,
            "live-activation-reference-session",
            &account_identity,
            &risk,
            now,
        )?;
        bind_test_allocation(&mut store, &account_identity, &session_id, now)?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,\
                 last_feed_received_at_utc=?1 WHERE session_id=?2",
                params![now.to_rfc3339(), session_id.as_str()],
            )
            .map_err(sql_error)?;
        let balances = vec![UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(100_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        store.automation_record_account_snapshot_with_policy(
            &account_identity,
            AutomationSessionMode::Live,
            now,
            now,
            &balances,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        let view = store.automation_get_session_with_policy(
            &session_id,
            now,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        let risk_projection = view.account_risk.as_ref().ok_or_else(|| {
            LabError::DataCorrupt("LIVE activation risk projection missing".into())
        })?;
        assert_eq!(
            risk_projection.effective_loss.basis,
            AutomationLossReferenceBasis::LiveActivationObserved
        );
        assert_eq!(
            risk_projection.effective_loss.limit_krw,
            Some(QuoteAmount::new(Decimal::from(1_000))?)
        );
        assert_eq!(
            risk_projection.effective_loss.used_krw,
            Some(QuoteAmount::new(Decimal::ZERO)?)
        );
        assert!(!risk_projection.effective_loss.admission_blocked);
        let reference = risk_projection
            .activation_reference
            .as_ref()
            .ok_or_else(|| LabError::DataCorrupt("LIVE activation reference missing".into()))?;
        assert_eq!(
            reference.source,
            AutomationActivationReferenceSource::CurrentLocalObserved
        );
        assert_eq!(
            reference.valuation_state,
            AutomationActivationValuationState::Verified
        );
        assert_eq!(reference.reference_observed_at_utc, now);
        assert_eq!(
            reference.reference_equity_krw,
            Some(QuoteAmount::new(Decimal::from(100_000))?)
        );
        let initial_digest = reference.balances_digest.clone();

        store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1 \
                 WHERE session_id=?2",
                params!["2026-10-15T11:00:00Z", session_id.as_str()],
            )
            .map_err(sql_error)?;
        let observation = completed_market_observation(
            "KRW-BTC",
            "2026-10-15T11:00:00Z",
            "2026-10-15T12:00:00Z",
            Decimal::from(10),
        )?;
        let intent_id = AutomationIntentId::from_seed("live-activation-flow-order");
        let evaluation = serde_json::json!({
            "decision_time_utc":now.to_rfc3339(),
            "constrained_target_weight":0.001
        });
        store.automation_record_decision(
            &session_id,
            &observation,
            r#"{"cursor":1}"#,
            &intent_id,
            "BUY",
            &evaluation,
            now,
        )?;
        let order_request = AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&intent_id),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy {
                budget: QuoteAmount::new(Decimal::from(5_000))?,
            },
        };
        let rules = VerifiedMarketRules {
            market: "KRW-BTC".into(),
            source_mode: AutomationSessionMode::Live,
            observed_at_utc: now,
            state: "active".into(),
            bid_types: vec!["price".into()],
            ask_types: vec!["market".into()],
            bid_fee: Decimal::new(5, 4),
            ask_fee: Decimal::new(5, 4),
            bid_min_total: Decimal::from(5_000),
            ask_min_total: Decimal::from(5_000),
            max_total: Decimal::from(1_000_000),
            bid_price_unit: None,
            ask_price_unit: None,
        };
        let order_identifier = order_request.client_identifier.clone();
        let reserved = store.automation_admit_order_with_policy(
            AutomationOrderAdmission {
                session_id: session_id.clone(),
                intent_id,
                request: order_request,
                decision_mark: backcraft_contracts::PriceKrw::new(Decimal::from(10))?,
                decision_time: observation.candle.close_time_utc,
                requested_notional: QuoteAmount::new(Decimal::from(5_000))?,
                quote_reserve: QuoteAmount::new(Decimal::new(50_025, 1))?,
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
                fee_reserve: QuoteAmount::new(Decimal::new(25, 1))?,
                rules: rules.clone(),
                evaluation_json: evaluation,
            },
            now,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        assert_eq!(reserved.state, AutomationOrderState::Reserved);

        let later = UtcTimestamp(now.0 + chrono::Duration::seconds(1));
        let unexplained_change = vec![UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(95_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        assert!(matches!(
            store.automation_record_account_snapshot_with_policy(
                &account_identity,
                AutomationSessionMode::Live,
                later,
                later,
                &unexplained_change,
                LiveExecutionPolicy::OperatorEnabled,
            ),
            Err(LabError::BlockedEvidence(_))
        ));
        let persisted_snapshot: (String, String) = store
            .connection
            .query_row(
                "SELECT observed_at_utc,balances_json FROM automation_account_snapshots \
                 WHERE account_identity=?1 ORDER BY snapshot_sequence DESC LIMIT 1",
                [&account_identity],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;
        assert_eq!(UtcTimestamp::parse_rfc3339(&persisted_snapshot.0)?, later);
        assert_eq!(
            serde_json::from_str::<Vec<UpbitAccountBalance>>(&persisted_snapshot.1)
                .map_err(json_error)?[0]
                .balance,
            Decimal::from(95_000)
        );
        let fenced = store.automation_get_session_with_policy(
            &session_id,
            later,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
        assert_eq!(
            fenced.recovery_reason.as_deref(),
            Some(ACCOUNT_FLOW_RECONCILIATION_REASON)
        );
        let effective_loss = &fenced
            .account_risk
            .as_ref()
            .ok_or_else(|| LabError::DataCorrupt("LIVE risk projection missing".into()))?
            .effective_loss;
        assert!(effective_loss.admission_blocked);
        assert!(
            effective_loss
                .block_reasons
                .iter()
                .any(|reason| reason == "LIVE_ACCOUNT_FLOW_UNRECONCILED")
        );
        assert!(matches!(
            store.automation_write_with_policy(
                &AutomationSessionWrite::Resume {
                    request_id: RequestId::new("resume-after-unreconciled-live-flow")?,
                    session_id: session_id.clone(),
                    expected_sequence: fenced.sequence,
                },
                None,
                None,
                later,
                LiveExecutionPolicy::OperatorEnabled,
            ),
            Err(LabError::Conflict(_))
        ));
        assert!(matches!(
            store.automation_claim_order_for_send_with_policy(
                &order_identifier,
                &rules,
                later,
                LiveExecutionPolicy::OperatorEnabled,
            ),
            Err(LabError::Conflict(_))
        ));
        assert_eq!(
            store
                .automation_order_readback(&order_identifier)?
                .ok_or_else(|| LabError::DataCorrupt("reserved order disappeared".into()))?
                .state,
            AutomationOrderState::Rejected
        );
        let unchanged = load_live_activation_reference(&store.connection, &account_identity)?
            .ok_or_else(|| LabError::DataCorrupt("activation anchor disappeared".into()))?;
        assert_eq!(unchanged.view.reference_observed_at_utc, now);
        assert_eq!(unchanged.view.balances_digest, initial_digest);
        assert_eq!(
            unchanged.view.reference_equity_krw,
            Some(QuoteAmount::new(Decimal::from(100_000))?)
        );
        let matched_at = UtcTimestamp(later.0 + chrono::Duration::seconds(1));
        store.automation_record_account_snapshot_with_policy(
            &account_identity,
            AutomationSessionMode::Live,
            matched_at,
            matched_at,
            &balances,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        let matched = store.automation_get_session_with_policy(
            &session_id,
            matched_at,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        assert_eq!(matched.state, AutomationSessionState::Paused);
        assert_eq!(matched.recovery_reason, None);
        let resume = AutomationSessionWrite::Resume {
            request_id: RequestId::new("resume-only-after-fresh-live-account")?,
            session_id: session_id.clone(),
            expected_sequence: matched.sequence,
        };
        store.automation_begin_request(&resume, Some(&account_identity), matched_at)?;
        let resumed = store.automation_write_with_policy(
            &resume,
            None,
            None,
            matched_at,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        assert_eq!(resumed.session.state, AutomationSessionState::Running);
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one held-coin fixture proves immutable reference and causal valuation despite later mark ingestion"
)]
fn activation_reference_values_existing_coin_at_its_own_time_after_late_mark_ingest()
-> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-activation-mark-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
    ));
    fs::create_dir(&root).expect("create isolated activation mark test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let identity = format!("live:upbit:{}", "e".repeat(64));
        let start = UtcTimestamp::parse_rfc3339("2026-10-15T10:00:00Z")?;
        let reference_at = UtcTimestamp::parse_rfc3339("2026-10-15T11:30:00Z")?;
        let received_at = UtcTimestamp::parse_rfc3339("2026-10-15T12:00:00Z")?;
        store.apply_trading_control(
            backcraft_upbit::upbit::control::TradingControlAction::Start,
            "activation-held-coin-control",
            0,
            backcraft_upbit::upbit::control::ControlDecisionContext {
                live_trading_enabled: true,
                approval_valid: true,
            },
            &start.to_rfc3339(),
        )?;
        let mut risk = baseline_test_risk_policy()?;
        risk.activation_loss_limit_krw = Some(QuoteAmount::new(Decimal::from(1_000))?);
        risk.max_feed_age_seconds = 3_600;
        let session = seed_live_automation_session(
            &mut store,
            "activation-held-coin",
            &identity,
            &risk,
            start,
        )?;
        let balances = vec![
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: Decimal::ONE,
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::from(1_000),
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: Decimal::from(99_000),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ];
        store.automation_record_account_snapshot_with_policy(
            &identity,
            AutomationSessionMode::Live,
            reference_at,
            reference_at,
            &balances,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        let pending = load_live_activation_reference(&store.connection, &identity)?
            .expect("first snapshot retains pending valuation");
        assert_eq!(
            pending.view.valuation_state,
            AutomationActivationValuationState::PendingMarks
        );
        for (open, close, price) in [
            ("2026-10-15T10:00:00Z", "2026-10-15T11:00:00Z", 1_000),
            ("2026-10-15T11:00:00Z", "2026-10-15T12:00:00Z", 2_000),
        ] {
            let observation =
                completed_market_observation("KRW-BTC", open, close, Decimal::from(price))?;
            store.automation_record_candle(&session, &observation, "{}", received_at)?;
        }
        store.automation_record_account_snapshot_with_policy(
            &identity,
            AutomationSessionMode::Live,
            received_at,
            received_at,
            &balances,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        let verified = load_live_activation_reference(&store.connection, &identity)?
            .expect("pending reference is preserved");
        assert_eq!(
            verified.view.valuation_state,
            AutomationActivationValuationState::Verified
        );
        assert_eq!(
            verified.view.snapshot_sequence,
            pending.view.snapshot_sequence
        );
        assert_eq!(verified.view.reference_observed_at_utc, reference_at);
        assert_eq!(verified.view.valuation_recorded_at_utc, received_at);
        assert_eq!(
            verified.view.reference_equity_krw,
            Some(QuoteAmount::new(Decimal::from(100_000))?)
        );
        let StoredLiveActivationValuation::Verified { assets, .. } = verified.valuation else {
            unreachable!("checked verified valuation")
        };
        let btc = assets
            .iter()
            .find(|asset| asset.currency == "BTC")
            .expect("BTC valuation");
        assert_eq!(btc.mark_price_krw.as_deref(), Some("1000"));
        assert_eq!(
            btc.mark_close_at_utc,
            Some(UtcTimestamp::parse_rfc3339("2026-10-15T11:00:00Z")?)
        );
        let current = store.automation_get_session_with_policy(
            &session,
            received_at,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        assert_eq!(
            current
                .account_risk
                .expect("account risk")
                .effective_loss
                .used_krw,
            Some(QuoteAmount::new(Decimal::ZERO)?)
        );
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET state='STOPPED' WHERE session_id=?1",
                [session.as_str()],
            )
            .map_err(sql_error)?;
        let next_day = UtcTimestamp(received_at.0 + chrono::Duration::days(1));
        seed_live_automation_session(
            &mut store,
            "activation-held-coin-next-session",
            &identity,
            &risk,
            next_day,
        )?;
        store.automation_record_account_snapshot_with_policy(
            &identity,
            AutomationSessionMode::Live,
            next_day,
            next_day,
            &balances,
            LiveExecutionPolicy::OperatorEnabled,
        )?;
        let retained = load_live_activation_reference(&store.connection, &identity)?
            .expect("new day and session preserve the same account reference");
        assert_eq!(retained.view, verified.view);
        store.close()?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn legacy_live_day_does_not_admit_or_occupy_the_baseline_contract_slot() -> Result<(), LabError> {
    with_legacy_live_baseline_fixture(
        "legacy-live-slot",
        |store, session_id, account_identity, day_start, now| {
            let before = store.automation_get_session(session_id, now)?;
            assert_eq!(
                before
                    .account_risk
                    .as_ref()
                    .and_then(|risk| risk.risk.daily_loss_used_krw),
                None
            );
            let status = store.automation_baseline_status(session_id, None, now)?;
            assert!(status.baseline.is_none());
            assert!(status.admission_blocked);
            assert!(
                status
                    .block_reasons
                    .iter()
                    .any(|reason| reason == "DAILY_START_BASELINE_MISSING")
            );

            let recorded = store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("legacy-live-baseline-import")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: account_identity.to_owned(),
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: day_start,
                        source: AutomationBaselineSource::ExchangeObservedDayStart,
                        assets: vec![krw_baseline_asset(Decimal::from(10_000))?],
                        operator_note: None,
                    },
                },
                None,
                None,
                now,
            )?;
            let baseline = recorded.baseline.as_ref().expect("baseline readback");
            assert_eq!(
                baseline.verification_state,
                AutomationBaselineVerificationState::BlockedInsufficientEvidence
            );
            assert!(
                baseline
                    .block_reasons
                    .iter()
                    .any(|reason| reason == "LIVE_PROVIDER_AS_OF_UNAVAILABLE")
            );
            assert_eq!(baseline.exchange_evidence, None);
            assert_eq!(
                recorded
                    .session
                    .account_risk
                    .as_ref()
                    .and_then(|risk| risk.risk.daily_loss_used_krw),
                None
            );
            let legacy_equity: String = store
                .connection
                .query_row(
                    "SELECT baseline_equity_krw FROM automation_account_days \
                 WHERE account_identity=?1 AND day_utc='2026-10-14'",
                    [account_identity],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            assert_eq!(legacy_equity, "10000");
            Ok(())
        },
    )
}

#[test]
fn live_local_midnight_snapshot_is_not_provider_asof_evidence() -> Result<(), LabError> {
    use backcraft_contracts::AutomationBaselineAssetInput;

    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-live-local-midnight-baseline-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let account_identity = format!("live:upbit:{}", "e".repeat(64));
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let risk = baseline_test_risk_policy()?;
        let session_id = seed_live_automation_session(
            &mut store,
            "live-local-midnight-baseline-session",
            &account_identity,
            &risk,
            now,
        )?;
        let balances = vec![UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(10_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        store.automation_record_account_snapshot(
            &account_identity,
            AutomationSessionMode::Live,
            now,
            now,
            &balances,
        )?;
        let recorded = store.automation_write(
            &AutomationSessionWrite::RecordBaseline {
                request_id: RequestId::new("live-local-midnight-baseline")?,
                session_id: session_id.clone(),
                expected_sequence: 1,
                baseline: AutomationAccountDayBaselineInput {
                    account_identity: account_identity.clone(),
                    day_utc: "2026-10-14".into(),
                    reference_time_utc: now,
                    source: AutomationBaselineSource::ExchangeObservedDayStart,
                    assets: vec![AutomationBaselineAssetInput {
                        currency: "KRW".into(),
                        free: AssetQuantity::new(Decimal::from(10_000))?,
                        locked: AssetQuantity::new(Decimal::ZERO)?,
                        valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                        mark_price_krw: None,
                    }],
                    operator_note: None,
                },
            },
            None,
            None,
            now,
        )?;
        let baseline = recorded.baseline.as_ref().expect("baseline readback");
        assert_eq!(
            baseline.verification_state,
            AutomationBaselineVerificationState::BlockedInsufficientEvidence
        );
        assert!(!baseline.sufficient_for_risk_admission);
        assert!(
            baseline
                .block_reasons
                .iter()
                .any(|reason| reason == "LIVE_PROVIDER_AS_OF_UNAVAILABLE")
        );
        assert_eq!(baseline.exchange_evidence, None);
        assert_eq!(
            recorded
                .session
                .account_risk
                .as_ref()
                .and_then(|projection| projection.risk.daily_loss_used_krw),
            None
        );
        let tampered_status = store
            .connection
            .execute(
                "UPDATE automation_account_day_baselines \
                 SET verification_state='VERIFIED',sufficient_for_risk_admission=1,\
                     total_equity_krw='10000' \
                 WHERE account_identity=?1 AND day_utc='2026-10-14'",
                [&account_identity],
            )
            .map_err(sql_error)?;
        assert_eq!(tampered_status, 1);
        assert!(matches!(
            store.automation_get_session(&session_id, now),
            Err(LabError::DataCorrupt(message))
                if message.contains("status, identity, or digest verification")
        ));
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn debrief_equity_reads_exact_opening_and_ignores_later_fills() -> Result<(), LabError> {
    let opening = UtcTimestamp::parse_rfc3339("2026-10-14T15:00:00Z")?;
    let cutoff = UtcTimestamp(opening.0 + chrono::Duration::minutes(1));
    with_legacy_mock_baseline_fixture(
        "debrief-equity-cutoff",
        opening,
        |store, session, balances, _| {
            store.automation_record_account_snapshot(
                "mock:upbit-default",
                AutomationSessionMode::Mock,
                cutoff,
                cutoff,
                balances,
            )?;
            let later = UtcTimestamp(cutoff.0 + chrono::Duration::minutes(1));
            seed_prior_day_fill_with_late_fee(store, session, later, later)?;
            let view = store.automation_get_session(session, cutoff)?;
            let (start, end) = store.automation_debrief_equity(&view, opening, None, cutoff)?;
            let start = start.expect("exact KST opening snapshot");
            let end = end.expect("latest snapshot before cutoff");
            assert_eq!(start.observed_at_utc, opening);
            assert_eq!(end.observed_at_utc, cutoff);
            assert_eq!(start.equity_krw, end.equity_krw);
            assert_eq!(
                start.equity_krw,
                Some(QuoteAmount::new(Decimal::from(10_000_000))?)
            );
            assert_eq!(end.unavailable_reason, None);

            // An isolated synthetic LIVE row has only a local clock, even at KST midnight.
            let mut synthetic_live = view;
            synthetic_live.mode = AutomationSessionMode::Live;
            synthetic_live.account_identity = format!("live:upbit:{}", "a".repeat(64));
            store.connection.execute(
            "INSERT INTO automation_account_snapshots(
                snapshot_sequence,account_identity,observed_at_utc,source_mode,balances_json,
                balances_digest,created_at_utc
             ) SELECT MAX(snapshot_sequence)+1,?1,?2,'LIVE',?3,?4,?2 FROM automation_account_snapshots",
            params![synthetic_live.account_identity, opening.to_rfc3339(),
                serde_json::to_string(balances).map_err(json_error)?, ContentHash::of_value(&balances)?.as_str()],
        ).map_err(sql_error)?;
            let (live_opening, _) =
                store.automation_debrief_equity(&synthetic_live, opening, None, cutoff)?;
            let live_opening = live_opening.expect("locally observed LIVE snapshot");
            assert_eq!(live_opening.equity_krw, None);
            assert_eq!(
                live_opening.unavailable_reason,
                Some(
                    backcraft_contracts::DebriefEquityUnavailableReason::NoExactBoundaryObservation
                )
            );
            Ok(())
        },
    )
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one ledger scenario read at each stage"
)]
fn protection_uses_opening_decision_mark_without_arming_user_inventory() -> Result<(), LabError> {
    let now = UtcTimestamp::parse_rfc3339("2026-10-14T01:00:00Z")?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    with_legacy_mock_baseline_fixture(
        "protection-reference",
        now,
        |store, session, balances, _| {
            let episode = account_market_episode(
                &store.connection,
                "mock:upbit-default",
                &market,
                Decimal::new(15, 1),
            )?;
            assert_eq!(episode.strategy_qty, Decimal::ZERO);
            assert_eq!(episode.user_held_qty, Decimal::new(15, 1));
            assert!(!episode.protection(Some(500), None)?.protection_active);

            let fill_at = UtcTimestamp(now.0 + chrono::Duration::hours(1));
            seed_prior_day_fill_with_late_fee(store, session, fill_at, fill_at)?;
            store
                .connection
                .execute(
                    "UPDATE automation_orders SET decision_mark_krw='120' WHERE session_id=?1",
                    [session.as_str()],
                )
                .map_err(sql_error)?;
            let episode = account_market_episode(
                &store.connection,
                "mock:upbit-default",
                &market,
                Decimal::new(25, 1),
            )?;
            let protection = episode.protection(Some(500), None)?;
            assert_eq!(episode.strategy_qty, Decimal::ONE);
            assert_eq!(episode.user_held_qty, Decimal::new(15, 1));
            assert_eq!(
                protection
                    .average_fill_price
                    .map(backcraft_contracts::PriceKrw::get),
                Some(Decimal::from(100))
            );
            assert_eq!(
                protection
                    .strategy_reference_price
                    .map(backcraft_contracts::PriceKrw::get),
                Some(Decimal::from(120))
            );
            assert_eq!(
                protection
                    .stop_loss_trigger_price
                    .map(backcraft_contracts::PriceKrw::get),
                Some(Decimal::from(114))
            );
            assert!(protection.protection_active);

            let (_, strategy_qty, user_qty) = store.automation_session_stop_facts(session)?;
            assert_eq!((strategy_qty, user_qty), (None, None));

            let mut balances = balances.to_vec();
            for balance in &mut balances {
                match balance.currency.as_str() {
                    "BTC" => balance.balance = Decimal::ONE,
                    "KRW" => balance.balance -= Decimal::from(101),
                    _ => {}
                }
            }
            let observed_at = UtcTimestamp(fill_at.0 + chrono::Duration::seconds(1));
            store.automation_record_account_snapshot(
                "mock:upbit-default",
                AutomationSessionMode::Mock,
                observed_at,
                observed_at,
                &balances,
            )?;
            let (_, strategy_qty, user_qty) = store.automation_session_stop_facts(session)?;
            assert_eq!(
                (strategy_qty, user_qty),
                (Some(Decimal::ONE), Some(Decimal::ZERO))
            );

            store
                .connection
                .execute(
                    "UPDATE automation_sessions SET risk_json=json_set(risk_json,'$.hard_stop_loss_bps',500) WHERE session_id=?1",
                    [session.as_str()],
                )
                .map_err(sql_error)?;
            let view = |store: &Store| store.automation_get_session(session, observed_at);
            let armed = view(store)?.protection.expect("running protection");
            assert!(armed.protection_active);
            store
                .connection
                .execute(
                    "UPDATE automation_sessions SET state='PAUSED' WHERE session_id=?1",
                    [session.as_str()],
                )
                .map_err(sql_error)?;
            let paused = view(store)?.protection.expect("paused protection");
            assert!(!paused.protection_active);
            assert_eq!(
                paused.stop_loss_trigger_price,
                armed.stop_loss_trigger_price
            );
            store
                .connection
                .execute(
                    "UPDATE automation_sessions SET state='RUNNING' WHERE session_id=?1",
                    [session.as_str()],
                )
                .map_err(sql_error)?;
            Ok(())
        },
    )
}

#[test]
fn mock_post_midnight_terminal_fill_and_fee_block_a_new_day_baseline() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-mock-post-midnight-baseline-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let day_start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:10:00Z")?;
        store.automation_seed_mock_venue(day_start)?;
        let risk = baseline_test_risk_policy()?;
        let session_id = seed_running_automation_session(
            &mut store,
            "mock-post-midnight-baseline-session",
            "KRW-BTC",
            "mock:upbit-default",
            &risk,
            day_start,
        )?;
        let midnight_mark = completed_market_observation(
            "KRW-BTC",
            "2026-10-13T23:00:00Z",
            "2026-10-14T00:00:00Z",
            Decimal::from(100),
        )?;
        insert_test_candle(&mut store, &session_id, &midnight_mark)?;
        let reconciled = fill_mock_test_order(&mut store, &session_id, "post-midnight", now)?;
        assert_eq!(reconciled.state, AutomationOrderState::Filled);
        assert!(reconciled.paid_fee_krw.get() > Decimal::ZERO);

        let balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            "mock:upbit-default",
            AutomationSessionMode::Mock,
            now,
            now,
            &balances,
        )?;
        let legacy_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_account_days \
                 WHERE account_identity='mock:upbit-default' AND day_utc='2026-10-14'",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let contract_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_account_day_baselines \
                 WHERE account_identity='mock:upbit-default' AND day_utc='2026-10-14'",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(legacy_count, 0);
        assert_eq!(contract_count, 0);

        let assets = mock_baseline_assets(&balances)?;
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("mock-post-midnight-baseline")?,
                    session_id,
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: "mock:upbit-default".into(),
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: day_start,
                        source: AutomationBaselineSource::DurableMockVenueSeed,
                        assets,
                        operator_note: None,
                    },
                },
                None,
                None,
                now,
            ),
            Err(LabError::Conflict(message)) if message.contains("same-day trade activity")
        ));
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn mock_fee_accrued_after_midnight_blocks_even_when_fill_precedes_day() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-mock-late-fee-baseline-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let seed_at = UtcTimestamp::parse_rfc3339("2026-10-13T00:00:00Z")?;
        let prior_day_fill_at = UtcTimestamp::parse_rfc3339("2026-10-13T23:30:00Z")?;
        let day_start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let fee_observed_at = UtcTimestamp::parse_rfc3339("2026-10-14T00:10:00Z")?;
        store.automation_seed_mock_venue(seed_at)?;
        let risk = baseline_test_risk_policy()?;
        let session_id = seed_running_automation_session(
            &mut store,
            "mock-late-fee-baseline-session",
            "KRW-BTC",
            "mock:upbit-default",
            &risk,
            prior_day_fill_at,
        )?;
        seed_prior_day_fill_with_late_fee(
            &mut store,
            &session_id,
            prior_day_fill_at,
            fee_observed_at,
        )?;

        let balances = store.automation_mock_venue_accounts()?;
        let assets = mock_baseline_assets(&balances)?;
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("mock-late-fee-baseline")?,
                    session_id,
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: "mock:upbit-default".into(),
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: day_start,
                        source: AutomationBaselineSource::DurableMockVenueSeed,
                        assets,
                        operator_note: None,
                    },
                },
                None,
                None,
                fee_observed_at,
            ),
            Err(LabError::Conflict(message)) if message.contains("same-day trade activity")
        ));
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn mock_first_day_seed_after_midnight_keeps_its_actual_reference_time() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-mock-post-midnight-genesis-baseline-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let day_start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let seed_at = UtcTimestamp::parse_rfc3339("2026-10-14T00:10:00Z")?;
        store.automation_seed_mock_venue(seed_at)?;
        let session_id = seed_running_automation_session(
            &mut store,
            "mock-post-midnight-genesis-session",
            "KRW-BTC",
            "mock:upbit-default",
            &baseline_test_risk_policy()?,
            seed_at,
        )?;
        let balances = store.automation_mock_venue_accounts()?;
        let recorded = store.automation_write(
            &AutomationSessionWrite::RecordBaseline {
                request_id: RequestId::new("mock-post-midnight-genesis-baseline")?,
                session_id,
                expected_sequence: 1,
                baseline: AutomationAccountDayBaselineInput {
                    account_identity: "mock:upbit-default".into(),
                    day_utc: "2026-10-14".into(),
                    reference_time_utc: day_start,
                    source: AutomationBaselineSource::DurableMockVenueSeed,
                    assets: mock_baseline_assets(&balances)?,
                    operator_note: None,
                },
            },
            None,
            None,
            seed_at,
        )?;
        let baseline = recorded
            .baseline
            .as_ref()
            .expect("MOCK seed baseline readback");
        assert!(baseline.sufficient_for_risk_admission);
        assert_eq!(
            baseline.source,
            AutomationBaselineSource::DurableMockVenueSeed
        );
        assert_eq!(baseline.reference_time_utc, seed_at);
        assert_eq!(baseline.recorded_at_utc, seed_at);
        assert_eq!(baseline.exchange_evidence, None);
        assert!(baseline.block_reasons.is_empty());
        let stored: (String, String) = store
            .connection
            .query_row(
                "SELECT reference_time_utc,created_at_utc \
                 FROM automation_account_day_baselines \
                 WHERE account_identity='mock:upbit-default' AND day_utc='2026-10-14'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;
        assert_eq!(stored.0, seed_at.to_rfc3339());
        assert_eq!(stored.1, seed_at.to_rfc3339());
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn local_mock_snapshot_cannot_verify_exchange_day_start_source() -> Result<(), LabError> {
    let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:10:00Z")?;
    with_legacy_mock_baseline_fixture(
        "mock-exchange-source",
        now,
        |store, session_id, balances, _| {
            let snapshot_mode: String = store
                .connection
                .query_row(
                    "SELECT source_mode FROM automation_account_snapshots \
             WHERE account_identity='mock:upbit-default' ORDER BY snapshot_sequence DESC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            assert_eq!(snapshot_mode, "MOCK");
            let recorded = store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("mock-exchange-day-start-source")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: "mock:upbit-default".into(),
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?,
                        source: AutomationBaselineSource::ExchangeObservedDayStart,
                        assets: mock_baseline_assets(balances)?,
                        operator_note: None,
                    },
                },
                None,
                None,
                now,
            )?;
            let baseline = recorded
                .baseline
                .as_ref()
                .expect("blocked baseline readback");
            assert!(!baseline.sufficient_for_risk_admission);
            assert_eq!(baseline.exchange_evidence, None);
            assert!(
                baseline
                    .block_reasons
                    .iter()
                    .any(|reason| reason == "EXCHANGE_DAY_START_REQUIRES_LIVE_PROVIDER_AS_OF")
            );
            Ok(())
        },
    )
}

#[test]
fn mock_seed_baseline_rejects_a_wallet_that_no_longer_matches_genesis() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-mock-mutated-seed-baseline-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:10:00Z")?;
        let day_start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        store.automation_seed_mock_venue(day_start)?;
        let risk = baseline_test_risk_policy()?;
        let session_id = seed_running_automation_session(
            &mut store,
            "mock-mutated-seed-baseline-session",
            "KRW-BTC",
            "mock:upbit-default",
            &risk,
            day_start,
        )?;
        store
            .connection
            .execute(
                "UPDATE automation_mock_venue_accounts SET balance='9000000' \
                 WHERE currency='KRW'",
                [],
            )
            .map_err(sql_error)?;
        let balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            "mock:upbit-default",
            AutomationSessionMode::Mock,
            now,
            now,
            &balances,
        )?;
        let recorded = store.automation_write(
            &AutomationSessionWrite::RecordBaseline {
                request_id: RequestId::new("mock-mutated-seed-baseline")?,
                session_id,
                expected_sequence: 1,
                baseline: AutomationAccountDayBaselineInput {
                    account_identity: "mock:upbit-default".into(),
                    day_utc: "2026-10-14".into(),
                    reference_time_utc: day_start,
                    source: AutomationBaselineSource::DurableMockVenueSeed,
                    assets: mock_baseline_assets(&balances)?,
                    operator_note: None,
                },
            },
            None,
            None,
            now,
        )?;
        let baseline = recorded.baseline.as_ref().expect("baseline readback");
        assert!(!baseline.sufficient_for_risk_admission);
        assert!(
            baseline
                .block_reasons
                .iter()
                .any(|reason| reason == "DURABLE_MOCK_SEED_GENESIS_MISMATCH")
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn valid_mock_legacy_baseline_is_explicit_for_risk() -> Result<(), LabError> {
    let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
    with_legacy_mock_baseline_fixture("legacy-projection", now, |store, session_id, _, digest| {
        let status = store.automation_baseline_status(session_id, None, now)?;
        assert!(status.baseline.is_none());
        assert!(!status.admission_blocked);
        let legacy = status
            .legacy_mock_baseline
            .as_ref()
            .expect("explicit legacy MOCK aggregate projection");
        assert_eq!(legacy.account_identity, "mock:upbit-default");
        assert_eq!(legacy.day_utc, "2026-10-14");
        assert_eq!(
            legacy.baseline_equity_krw,
            QuoteAmount::new(Decimal::from(10_000_000))?
        );
        assert_eq!(&legacy.balances_digest, digest);
        assert_eq!(legacy.recorded_at_utc, now);

        let risk = store
            .automation_get_session(session_id, now)?
            .account_risk
            .expect("risk projection");
        assert_eq!(risk.legacy_mock_baseline, status.legacy_mock_baseline);
        assert_eq!(
            risk.risk.daily_loss_used_krw,
            Some(QuoteAmount::new(Decimal::ZERO)?)
        );
        assert!(risk.capabilities.can_submit_orders);
        Ok(())
    })
}

#[test]
fn legacy_mock_baseline_rejects_corrupt_digest_and_future_local_time() -> Result<(), LabError> {
    let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
    with_legacy_mock_baseline_fixture("legacy-corruption", now, |store, session_id, _, digest| {
        store
            .connection
            .execute(
                "UPDATE automation_account_days SET baseline_balances_digest='invalid' \
             WHERE account_identity='mock:upbit-default' AND day_utc='2026-10-14'",
                [],
            )
            .map_err(sql_error)?;
        assert!(matches!(
            store.automation_baseline_status(session_id, None, now),
            Err(LabError::DataCorrupt(message)) if message.contains("balance digest")
        ));
        store
            .connection
            .execute(
                "UPDATE automation_account_days SET baseline_balances_digest=?1,\
                 created_at_utc='2026-10-14T00:00:01Z' \
             WHERE account_identity='mock:upbit-default' AND day_utc='2026-10-14'",
                [digest.as_str()],
            )
            .map_err(sql_error)?;
        assert!(matches!(
            store.automation_baseline_status(session_id, None, now),
            Err(LabError::DataCorrupt(message)) if message.contains("local record time")
        ));
        Ok(())
    })
}

#[test]
fn typed_mock_baseline_does_not_overwrite_legacy_aggregate() -> Result<(), LabError> {
    let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
    with_legacy_mock_baseline_fixture(
        "legacy-typed-precedence",
        now,
        |store, session_id, balances, digest| {
            let typed = store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("mock-legacy-baseline-typed-upgrade")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: "mock:upbit-default".into(),
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: now,
                        source: AutomationBaselineSource::DurableMockVenueSeed,
                        assets: mock_baseline_assets(balances)?,
                        operator_note: None,
                    },
                },
                None,
                None,
                now,
            )?;
            assert!(
                typed
                    .baseline
                    .as_ref()
                    .is_some_and(|row| row.sufficient_for_risk_admission)
            );
            let old: (String, String) = store.connection.query_row(
            "SELECT baseline_equity_krw,baseline_balances_digest FROM automation_account_days \
             WHERE account_identity='mock:upbit-default' AND day_utc='2026-10-14'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).map_err(sql_error)?;
            assert_eq!(old.0, "10000000");
            assert_eq!(old.1, digest.as_str());
            assert!(
                typed
                    .session
                    .account_risk
                    .as_ref()
                    .is_some_and(|risk| risk.legacy_mock_baseline.is_none())
            );
            let status = store.automation_baseline_status(session_id, None, now)?;
            assert!(status.baseline.is_some());
            assert!(status.legacy_mock_baseline.is_none());
            assert!(!status.admission_blocked);
            Ok(())
        },
    )
}

#[test]
fn legacy_mock_baseline_survives_a_later_filled_order_and_fee() -> Result<(), LabError> {
    let baseline_at = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
    with_legacy_mock_baseline_fixture(
        "legacy-later-fill",
        baseline_at,
        |store, session_id, _, _| {
            let fill_at = UtcTimestamp(baseline_at.0 + chrono::Duration::seconds(1));
            let filled = fill_mock_test_order(store, session_id, "later-fill", fill_at)?;
            assert_eq!(filled.state, AutomationOrderState::Filled);
            assert!(filled.paid_fee_krw.get() > Decimal::ZERO);
            let balances = store.automation_mock_venue_accounts()?;
            store
                .connection
                .execute(
                    "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,\
                 last_feed_received_at_utc=?1 WHERE session_id=?2",
                    params![fill_at.to_rfc3339(), session_id.as_str()],
                )
                .map_err(sql_error)?;
            store.automation_record_account_snapshot(
                "mock:upbit-default",
                AutomationSessionMode::Mock,
                fill_at,
                fill_at,
                &balances,
            )?;
            let status = store.automation_baseline_status(session_id, None, fill_at)?;
            assert!(status.legacy_mock_baseline.is_some());
            assert!(status.baseline.is_none());
            let risk = store
                .automation_get_session(session_id, fill_at)?
                .account_risk
                .expect("risk projection");
            assert!(risk.legacy_mock_baseline.is_some());
            assert!(risk.balance.quote_total.is_some());
            assert!(risk.balance.base_total.is_some());
            let mark = latest_mark_price(&store.connection, session_id)?;
            assert!(mark.is_some());
            let direct_daily_loss = daily_loss_used(
                "mock:upbit-default",
                AutomationSessionMode::Mock,
                None,
                risk.legacy_mock_baseline.as_ref(),
                CurrentAccountRiskBalance {
                    now: fill_at,
                    quote_total: risk.balance.quote_total,
                    base_total: risk.balance.base_total,
                    mark,
                    balances: &balances,
                    base_currency: "BTC",
                },
            )?;
            assert!(
                direct_daily_loss.is_some(),
                "balances={balances:?}, risk={risk:?}"
            );
            assert_eq!(risk.risk.daily_loss_used_krw, direct_daily_loss);
            assert!(risk.risk.daily_loss_used_krw.is_some());
            Ok(())
        },
    )
}

#[test]
fn later_open_order_does_not_erase_legacy_mock_baseline_readback() -> Result<(), LabError> {
    let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
    with_legacy_mock_baseline_fixture("legacy-later-open-order", now, |store, session_id, _, _| {
        let later = UtcTimestamp(now.0 + chrono::Duration::seconds(1));
        let identifier = seed_reserved_test_order(store, session_id, "after-baseline", later)?;
        store
            .connection
            .execute(
                "UPDATE automation_orders SET state='OPEN' WHERE client_identifier=?1",
                [identifier.as_str()],
            )
            .map_err(sql_error)?;
        let status = store.automation_baseline_status(session_id, None, later)?;
        assert!(status.legacy_mock_baseline.is_some());
        assert!(status.baseline.is_none());
        Ok(())
    })
}

#[test]
fn live_snapshot_without_provider_asof_does_not_invent_a_daily_loss_baseline()
-> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-live-late-baseline-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let balances = vec![UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(10_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        let account_identity = format!("live:upbit:{}", "a".repeat(64));
        for raw_now in ["2026-10-14T12:00:00Z", "2026-10-15T00:00:00Z"] {
            let now = UtcTimestamp::parse_rfc3339(raw_now)?;
            store.automation_record_account_snapshot(
                &account_identity,
                AutomationSessionMode::Live,
                now,
                now,
                &balances,
            )?;
            let baseline_count: i64 = store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_account_days WHERE account_identity=?1",
                    [&account_identity],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            assert_eq!(baseline_count, 0);
            assert_eq!(
                daily_loss_used(
                    &account_identity,
                    AutomationSessionMode::Live,
                    None,
                    None,
                    CurrentAccountRiskBalance {
                        now,
                        quote_total: Some(QuoteAmount::new(Decimal::from(10_000))?),
                        base_total: Some(AssetQuantity::new(Decimal::ZERO)?),
                        mark: Some(Decimal::from(1_000)),
                        balances: &balances,
                        base_currency: "BTC",
                    },
                )?,
                None
            );
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn mock_day_baseline_waits_until_every_owned_order_is_terminal() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-open-order-baseline-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T01:00:00Z")?;
        store.automation_seed_mock_venue(now)?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(10_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(20_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(20_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(2_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 3_600,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let session_id = seed_running_automation_session(
            &mut store,
            "baseline-open-order-session",
            "KRW-BTC",
            "mock:upbit-default",
            &risk,
            now,
        )?;
        let identifier = seed_reserved_test_order(&mut store, &session_id, "baseline", now)?;
        for (index, state) in ["RESERVED", "OPEN", "PARTIALLY_FILLED"]
            .into_iter()
            .enumerate()
        {
            store
                .connection
                .execute(
                    "UPDATE automation_orders SET state=?1 WHERE client_identifier=?2",
                    params![state, identifier.as_str()],
                )
                .map_err(sql_error)?;
            let seconds = i64::try_from(index + 1).map_err(|error| {
                LabError::ResourceLimit(format!("test timestamp overflow: {error}"))
            })?;
            let observed = UtcTimestamp(now.0 + chrono::Duration::seconds(seconds));
            let balances = store.automation_mock_venue_accounts()?;
            store.automation_record_account_snapshot(
                "mock:upbit-default",
                AutomationSessionMode::Mock,
                observed,
                observed,
                &balances,
            )?;
            let baseline_count: i64 = store
                .connection
                .query_row(
                    "SELECT COUNT(*) FROM automation_account_days \
                     WHERE account_identity='mock:upbit-default' AND day_utc='2026-10-14'",
                    [],
                    |row| row.get(0),
                )
                .map_err(sql_error)?;
            assert_eq!(
                baseline_count, 0,
                "nonterminal order state {state} cannot seed a baseline"
            );
        }
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn mock_fill_and_fee_at_baseline_second_are_applied_after_snapshot_commit() -> Result<(), LabError>
{
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-same-second-baseline-fill-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T01:00:00Z")?;
        store.automation_seed_mock_venue(now)?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(10_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(20_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(20_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(2_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 3_600,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let session_id = seed_running_automation_session(
            &mut store,
            "same-second-baseline-session",
            "KRW-BTC",
            "mock:upbit-default",
            &risk,
            now,
        )?;
        let starting_balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            "mock:upbit-default",
            AutomationSessionMode::Mock,
            now,
            now,
            &starting_balances,
        )?;
        let identifier = seed_reserved_test_order(&mut store, &session_id, "same-second", now)?;
        let pending = store
            .automation_pending_orders(&session_id)?
            .into_iter()
            .find(|order| order.request.client_identifier == identifier)
            .ok_or_else(|| LabError::DataCorrupt("same-second test order is missing".into()))?;
        let detail =
            store.automation_mock_submit_order(&pending.request, pending.decision_mark, now)?;
        let reconciled = store.automation_reconcile_order(&detail, now)?;
        assert_eq!(reconciled.state, AutomationOrderState::Filled);
        assert_eq!(reconciled.paid_fee_krw.get(), Decimal::new(45, 1));

        let balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            "mock:upbit-default",
            AutomationSessionMode::Mock,
            now,
            now,
            &balances,
        )?;
        let (quote, base): (String, String) = store
            .connection
            .query_row(
                "SELECT \
                     (SELECT balance FROM automation_mock_venue_accounts WHERE currency='KRW'),\
                     (SELECT balance FROM automation_mock_venue_accounts WHERE currency='BTC')",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;
        assert_eq!(parse_decimal(&quote)?, Decimal::new(99_909_955, 1));
        assert_eq!(parse_decimal(&base)?, Decimal::from(90));
        validate_account_balance_ledger(&store.connection, "mock:upbit-default", now, &balances)?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn mock_day_rollover_values_held_assets_at_the_finalized_midnight_mark() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-mock-day-rollover-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let previous_day = UtcTimestamp::parse_rfc3339("2026-10-13T00:00:00Z")?;
        let next_day = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        store.automation_seed_mock_venue(previous_day)?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(10_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(20_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(20_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(2_000))?,
            max_feed_age_seconds: 3_600,
            ..baseline_test_risk_policy()?
        };
        let session_id = seed_running_automation_session(
            &mut store,
            "day-rollover-btc-session",
            "KRW-BTC",
            "mock:upbit-default",
            &risk,
            previous_day,
        )?;
        let mark = completed_market_observation(
            "KRW-BTC",
            "2026-10-13T23:00:00Z",
            "2026-10-14T00:00:00Z",
            Decimal::from(1_100),
        )?;
        store
            .connection
            .execute(
                "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                 VALUES (?1,?2,?3,?4,?5,'{}')",
                params![
                    session_id.as_str(),
                    mark.id.as_str(),
                    mark.candle.close_time_utc.to_rfc3339(),
                    mark.content_digest.as_str(),
                    serde_json::to_string(&mark).map_err(json_error)?,
                ],
            )
            .map_err(sql_error)?;
        store
            .connection
            .execute(
                "UPDATE automation_mock_venue_accounts SET balance='9000' WHERE currency='KRW'",
                [],
            )
            .map_err(sql_error)?;
        store
            .connection
            .execute(
                "UPDATE automation_mock_venue_accounts SET balance='1',avg_buy_price='1000' WHERE currency='BTC'",
                [],
            )
            .map_err(sql_error)?;
        let initial = store.automation_mock_venue_accounts()?;
        let initial_json = serde_json::to_string(&initial).map_err(json_error)?;
        let initial_digest = ContentHash::of_value(&initial)?.to_string();
        store
            .connection
            .execute(
                "INSERT INTO automation_account_days(account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,baseline_balances_json,created_at_utc) \
                 VALUES ('mock:upbit-default','2026-10-13','10100',?1,?2,?3)",
                params![initial_digest, initial_json, previous_day.to_rfc3339()],
            )
            .map_err(sql_error)?;

        let balances = store.automation_mock_venue_accounts()?;
        let observed = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:05Z")?;
        store.automation_record_account_snapshot(
            "mock:upbit-default",
            AutomationSessionMode::Mock,
            observed,
            observed,
            &balances,
        )?;
        let (equity, baseline_at): (String, String) = store
            .connection
            .query_row(
                "SELECT baseline_equity_krw,created_at_utc FROM automation_account_days \
                 WHERE account_identity='mock:upbit-default' AND day_utc='2026-10-14'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)?;
        assert_eq!(equity, "10100");
        assert_eq!(UtcTimestamp::parse_rfc3339(&baseline_at)?, next_day);
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn due_session_keyset_pages_reach_older_unchanged_rows_and_wrap() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-due-pages-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T02:00:00Z")?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(10_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(20_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(20_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(2_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 3_600,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let created_at = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let mut ids = Vec::new();
        for index in 0..7 {
            let raw_id = format!("automation-due-{index:02}");
            ids.push(raw_id.clone());
            seed_running_automation_session(
                &mut store,
                &raw_id,
                "KRW-BTC",
                "mock:upbit-default",
                &risk,
                created_at,
            )?;
        }
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET state='PAUSED', \
                     recovery_reason='PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' \
                 WHERE session_id=?1",
                [&ids[5]],
            )
            .map_err(sql_error)?;

        let first = store.automation_due_sessions(now, 4, None)?;
        assert_eq!(first.total_count, 7);
        assert_eq!(first.sessions.len(), 4);
        let second = store.automation_due_sessions(now, 4, first.next_cursor.as_ref())?;
        assert_eq!(second.total_count, 7);
        assert_eq!(second.sessions.len(), 3);
        let third = store.automation_due_sessions(now, 4, second.next_cursor.as_ref())?;
        assert_eq!(third.total_count, 7);
        assert!(third.sessions.is_empty());
        assert!(third.next_cursor.is_none());

        let mut reached = first
            .sessions
            .iter()
            .chain(second.sessions.iter())
            .map(|record| record.view.session_id.as_str().to_owned())
            .collect::<Vec<_>>();
        reached.sort();
        assert_eq!(reached, ids);
        assert!(
            second
                .sessions
                .iter()
                .any(|record| record.view.state == AutomationSessionState::Paused)
        );
        let wrapped = store.automation_due_sessions(now, 4, None)?;
        assert_eq!(
            wrapped
                .sessions
                .iter()
                .map(|record| record.view.session_id.as_str())
                .collect::<Vec<_>>(),
            first
                .sessions
                .iter()
                .map(|record| record.view.session_id.as_str())
                .collect::<Vec<_>>()
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn shared_account_balance_reconciliation_blocks_manual_cash_divergence() {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-account-ledger-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let store = Store::open(&root)?;
        let account_identity = "mock:upbit-default";
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let baseline = vec![UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::new(10_000_000, 0),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        let baseline_json = serde_json::to_string(&baseline).map_err(json_error)?;
        let baseline_digest = ContentHash::of_value(&baseline)?.to_string();
        store
            .connection
            .execute(
                "INSERT INTO automation_account_days(\
                     account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,\
                     baseline_balances_json,created_at_utc\
                 ) VALUES (?1,'2026-10-14','10000000',?2,?3,?4)",
                params![
                    account_identity,
                    baseline_digest,
                    baseline_json,
                    now.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        validate_account_balance_ledger(&store.connection, account_identity, now, &baseline)?;

        let manually_changed = vec![UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::new(10_000_001, 0),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        assert!(matches!(
            validate_account_balance_ledger(
                &store.connection,
                account_identity,
                now,
                &manually_changed
            ),
            Err(LabError::Conflict(_))
        ));
        Ok(())
    })();
    let cleanup = fs::remove_dir_all(&root);
    assert!(
        cleanup.is_ok(),
        "isolated automation test root should be removed"
    );
    assert!(
        result.is_ok(),
        "account reconciliation test failed: {result:?}"
    );
}

#[test]
#[allow(clippy::too_many_lines)] // One crash/reopen decision journey proves cursor, checkpoint, intent and lost-write readback atomically.
fn completed_candle_checkpoint_and_intent_commit_atomically_and_replay_idempotently() {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-decision-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let session_id = backcraft_contracts::AutomationSessionId::new("decision-session")?;
        let account_identity = "mock:upbit-default";
        let start = UtcTimestamp::parse_rfc3339("2026-10-14T00:30:00Z")?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::new(100_000, 0))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::new(1_000_000, 0))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::new(500_000, 0))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::new(100_000, 0))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 3,
            max_orders_per_interval: 2,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 60,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        store
            .connection
            .execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                 ) VALUES (?1,'decision-start',?2,'MOCK','RUNNING',1,'{}','{}','KRW-BTC','h1',?3,'{}',?4,?4)",
                params![session_id.as_str(), account_identity, serde_json::to_string(&risk).map_err(json_error)?,start.to_rfc3339()],
            )
            .map_err(sql_error)?;

        let observation =
            completed_test_observation("2026-10-14T00:00:00Z", "2026-10-14T01:00:00Z")?;
        let intent_id = AutomationIntentId::from_seed("decision-session:first-bar");
        let evaluation = serde_json::json!({
            "decision_time_utc":"2026-10-14T01:00:00Z",
            "constrained_target_weight":0.001
        });
        let checkpoint = r#"{"cursor":1}"#;
        assert!(store.automation_record_decision(
            &session_id,
            &observation,
            checkpoint,
            &intent_id,
            "BUY",
            &evaluation,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:01Z")?,
        )?);
        drop(store);
        let mut store = Store::open(&root)?;
        let persisted_checkpoint: String = store
            .connection
            .query_row(
                "SELECT checkpoint_json FROM automation_sessions WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(persisted_checkpoint, checkpoint);
        assert!(!store.automation_record_decision(
            &session_id,
            &observation,
            checkpoint,
            &intent_id,
            "BUY",
            &evaluation,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:02Z")?,
        )?);
        let pending = store.automation_pending_intents(&session_id)?;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].intent_id, intent_id);
        assert_eq!(pending[0].decision_mark.get(), Decimal::from(105));

        let next_observation =
            completed_test_observation("2026-10-14T01:00:00Z", "2026-10-14T02:00:00Z")?;
        assert!(matches!(
            store.automation_record_decision(
                &session_id,
                &next_observation,
                r#"{"cursor":2}"#,
                &AutomationIntentId::from_seed("decision-session:second-bar"),
                "HOLD",
                &serde_json::json!({"decision_time_utc":"2026-10-14T02:00:00Z"}),
                UtcTimestamp::parse_rfc3339("2026-10-14T02:00:01Z")?,
            ),
            Err(LabError::Conflict(_))
        ));
        let candle_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_candles WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let intent_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_intents WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(candle_count, 1);
        assert_eq!(intent_count, 1);

        let pause_write = AutomationSessionWrite::Pause {
            request_id: RequestId::new("pause-readback-recovery")?,
            session_id: session_id.clone(),
            expected_sequence: 1,
        };
        let missing =
            store.automation_readback_request(&RequestId::new("never-recorded-command")?)?;
        assert_eq!(
            missing.state,
            backcraft_contracts::AutomationRequestReadbackState::NotRecorded
        );
        assert!(missing.response.is_none());
        assert!(missing.reason.unwrap_or_default().contains("unconfirmed"));
        let begun = store.automation_begin_request(
            &pause_write,
            None,
            UtcTimestamp::parse_rfc3339("2026-10-14T02:00:03Z")?,
        )?;
        assert_eq!(
            begun.state,
            backcraft_contracts::AutomationRequestReadbackState::Pending
        );
        assert!(begun.response.is_none());
        assert_eq!(
            store
                .automation_pending_lifecycle_requests(10)?
                .into_iter()
                .filter(|pending| {
                    request_action(&pending.write).0 == request_action(&pause_write).0
                })
                .count(),
            1
        );
        let digest = request_digest(&pause_write, None)?;
        store.automation_reject_request(
            request_action(&pause_write).0,
            &digest,
            "TEST_CONFIRMED_NO_EFFECT_REJECTION",
        )?;
        let rejected = store.automation_readback_request(request_action(&pause_write).0)?;
        assert_eq!(
            rejected.state,
            backcraft_contracts::AutomationRequestReadbackState::Rejected
        );
        assert!(rejected.response.is_none());
        assert_eq!(
            store
                .automation_begin_request(
                    &pause_write,
                    None,
                    UtcTimestamp::parse_rfc3339("2026-10-14T02:00:04Z")?,
                )?
                .state,
            backcraft_contracts::AutomationRequestReadbackState::Rejected
        );
        Ok(())
    })();
    let cleanup = fs::remove_dir_all(&root);
    assert!(
        cleanup.is_ok(),
        "isolated automation test root should be removed"
    );
    assert!(
        result.is_ok(),
        "atomic decision persistence test failed: {result:?}"
    );
}

#[test]
#[allow(clippy::too_many_lines)] // One cross-market fixture proves shared cash and interval admission against one account.
fn account_quote_reservations_and_interval_budget_are_shared_across_markets() {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-shared-risk-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let account_identity = "mock:upbit-default";
        let snapshot_at = UtcTimestamp::parse_rfc3339("2026-10-14T01:00:02Z")?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(10_000_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(20_000_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(20_000_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(100_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 5,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 60,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        store.automation_seed_mock_venue(snapshot_at)?;
        let first_session = seed_running_automation_session(
            &mut store,
            "shared-btc-session",
            "KRW-BTC",
            account_identity,
            &risk,
            UtcTimestamp::parse_rfc3339("2026-10-14T00:30:00Z")?,
        )?;
        let second_session = seed_running_automation_session(
            &mut store,
            "shared-eth-session",
            "KRW-ETH",
            account_identity,
            &risk,
            UtcTimestamp::parse_rfc3339("2026-10-14T00:30:00Z")?,
        )?;
        let third_session = seed_running_automation_session(
            &mut store,
            "shared-xrp-session",
            "KRW-XRP",
            account_identity,
            &risk,
            UtcTimestamp::parse_rfc3339("2026-10-14T00:30:00Z")?,
        )?;
        let btc_observation = completed_market_observation(
            "KRW-BTC",
            "2026-10-14T00:00:00Z",
            "2026-10-14T01:00:00Z",
            Decimal::from(10_000),
        )?;
        let eth_observation = completed_market_observation(
            "KRW-ETH",
            "2026-10-14T00:00:00Z",
            "2026-10-14T01:00:00Z",
            Decimal::from(2_000),
        )?;
        let xrp_observation = completed_market_observation(
            "KRW-XRP",
            "2026-10-14T00:00:00Z",
            "2026-10-14T01:00:00Z",
            Decimal::from(100),
        )?;
        let btc_intent = AutomationIntentId::from_seed("shared-risk:btc");
        let eth_intent = AutomationIntentId::from_seed("shared-risk:eth");
        let xrp_intent = AutomationIntentId::from_seed("shared-risk:xrp");
        for (session_id, observation, intent_id) in [
            (&first_session, &btc_observation, &btc_intent),
            (&second_session, &eth_observation, &eth_intent),
            (&third_session, &xrp_observation, &xrp_intent),
        ] {
            store.automation_record_decision(
                session_id,
                observation,
                r#"{"cursor":1}"#,
                intent_id,
                "BUY",
                &serde_json::json!({
                    "decision_time_utc":"2026-10-14T01:00:00Z",
                    "constrained_target_weight":0.001
                }),
                snapshot_at,
            )?;
        }
        let balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            account_identity,
            AutomationSessionMode::Mock,
            snapshot_at,
            snapshot_at,
            &balances,
        )?;

        let rules = |market: &str| VerifiedMarketRules {
            market: market.into(),
            source_mode: AutomationSessionMode::Mock,
            observed_at_utc: snapshot_at,
            state: "active".into(),
            bid_types: vec!["price".into()],
            ask_types: vec!["market".into()],
            bid_fee: Decimal::new(5, 4),
            ask_fee: Decimal::new(5, 4),
            bid_min_total: Decimal::from(5_000),
            ask_min_total: Decimal::from(5_000),
            max_total: Decimal::from(1_000_000_000),
            bid_price_unit: None,
            ask_price_unit: None,
        };
        let first_notional = QuoteAmount::new(Decimal::from(6_000_000))?;
        let first_fee = QuoteAmount::new(Decimal::from(3_000))?;
        let first_request = AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&btc_intent),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy {
                budget: first_notional,
            },
        };
        store.automation_admit_order(
            AutomationOrderAdmission {
                session_id: first_session.clone(),
                intent_id: btc_intent.clone(),
                request: first_request,
                decision_mark: backcraft_contracts::PriceKrw::new(Decimal::from(10_000))?,
                decision_time: btc_observation.candle.close_time_utc,
                requested_notional: first_notional,
                quote_reserve: QuoteAmount::new(Decimal::from(6_003_000))?,
                asset_currency: "BTC".into(),
                asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
                fee_reserve: first_fee,
                rules: rules("KRW-BTC"),
                evaluation_json: serde_json::json!({
                    "decision_time_utc":"2026-10-14T01:00:00Z",
                    "constrained_target_weight":0.001
                }),
            },
            snapshot_at,
        )?;

        // The first reservation leaves <5,002,500 KRW free, even though each
        // session individually sees the same 10,000,000 KRW account snapshot.
        let second_notional = QuoteAmount::new(Decimal::from(5_000_000))?;
        let second_request = AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&eth_intent),
            market: MarketId::parse_upbit("KRW-ETH")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy {
                budget: second_notional,
            },
        };
        assert!(matches!(
            store.automation_admit_order(
                AutomationOrderAdmission {
                    session_id: second_session.clone(),
                    intent_id: eth_intent.clone(),
                    request: second_request,
                    decision_mark: backcraft_contracts::PriceKrw::new(Decimal::from(2_000))?,
                    decision_time: eth_observation.candle.close_time_utc,
                    requested_notional: second_notional,
                    quote_reserve: QuoteAmount::new(Decimal::from(5_002_500))?,
                    asset_currency: "ETH".into(),
                    asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
                    fee_reserve: QuoteAmount::new(Decimal::from(2_500))?,
                    rules: rules("KRW-ETH"),
                    evaluation_json: serde_json::json!({
                        "decision_time_utc":"2026-10-14T01:00:00Z",
                        "constrained_target_weight":0.001
                    }),
                },
                snapshot_at,
            ),
            Err(LabError::Conflict(message)) if message.contains("insufficient unreserved KRW")
        ));
        store.automation_reject_intent(&eth_intent, "TEST_SHARED_CASH_RESERVATION", snapshot_at)?;

        let xrp_notional = QuoteAmount::new(Decimal::from(5_000))?;
        let xrp_request = AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&xrp_intent),
            market: MarketId::parse_upbit("KRW-XRP")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy {
                budget: xrp_notional,
            },
        };
        assert!(matches!(
            store.automation_admit_order(
                AutomationOrderAdmission {
                    session_id: third_session,
                    intent_id: xrp_intent,
                    request: xrp_request,
                    decision_mark: backcraft_contracts::PriceKrw::new(Decimal::from(100))?,
                    decision_time: xrp_observation.candle.close_time_utc,
                    requested_notional: xrp_notional,
                    quote_reserve: QuoteAmount::new(Decimal::new(50_025, 1))?,
                    asset_currency: "XRP".into(),
                    asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
                    fee_reserve: QuoteAmount::new(Decimal::new(25, 1))?,
                    rules: rules("KRW-XRP"),
                    evaluation_json: serde_json::json!({
                        "decision_time_utc":"2026-10-14T01:00:00Z",
                        "constrained_target_weight":0.001
                    }),
                },
                snapshot_at,
            ),
            Err(LabError::Conflict(message)) if message.contains("interval limit")
        ));
        Ok(())
    })();
    let cleanup = fs::remove_dir_all(&root);
    assert!(
        cleanup.is_ok(),
        "isolated automation test root should be removed"
    );
    assert!(
        result.is_ok(),
        "shared account risk admission test failed: {result:?}"
    );
}

#[test]
#[allow(clippy::too_many_lines)] // One complete buy/partial-fill/sell/restart-risk journey proves unique ledger settlement.
fn partial_fills_replay_once_and_a_fill_wins_an_uncertain_cancel_race() {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-order-reconcile-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let account_identity = "mock:upbit-default";
        let session_id = backcraft_contracts::AutomationSessionId::new("order-session")?;
        let intent_id = AutomationIntentId::from_seed("order-session:limit-buy");
        let identifier = AutomationOrderIdentifier::from_intent(&intent_id);
        let mark = backcraft_contracts::PriceKrw::new(Decimal::from(105))?;
        let rules = VerifiedMarketRules {
            market: "KRW-BTC".into(),
            source_mode: AutomationSessionMode::Mock,
            observed_at_utc: UtcTimestamp::parse_rfc3339("2026-10-14T01:00:02Z")?,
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
        };
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(12_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(1_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 3,
            max_orders_per_interval: 3,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 60,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let policy_ref_json = serde_json::to_string(&PolicyRevisionRef {
            policy_id: backcraft_contracts::PolicyId::new("test-policy")?,
            revision_id: backcraft_contracts::PolicyRevisionId::new("test-revision")?,
            definition_digest: ContentHash::of_bytes(b"test-policy-definition"),
        })
        .map_err(json_error)?;
        let start = UtcTimestamp::parse_rfc3339("2026-10-14T00:30:00Z")?;
        store
            .connection
            .execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                 ) VALUES (?1,'order-start',?2,'MOCK','RUNNING',1,?3,'{}','KRW-BTC','h1',?4,'{}',?5,?5)",
                params![session_id.as_str(),account_identity,policy_ref_json,serde_json::to_string(&risk).map_err(json_error)?,start.to_rfc3339()],
            )
            .map_err(sql_error)?;
        let observation =
            completed_test_observation("2026-10-14T00:00:00Z", "2026-10-14T01:00:00Z")?;
        let evaluation = serde_json::json!({
            "decision_time_utc":"2026-10-14T01:00:00Z",
            "constrained_target_weight":0.001
        });
        store.automation_record_decision(
            &session_id,
            &observation,
            r#"{"cursor":1}"#,
            &intent_id,
            "BUY",
            &evaluation,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:01Z")?,
        )?;
        store.automation_seed_mock_venue(start)?;
        let initial_balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            account_identity,
            AutomationSessionMode::Mock,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:01Z")?,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:01Z")?,
            &initial_balances,
        )?;

        let request = AutomationOrderRequest {
            client_identifier: identifier.clone(),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::Limit {
                volume: AssetQuantity::new(Decimal::from(100))?,
                price: backcraft_contracts::PriceKrw::new(Decimal::from(90))?,
            },
        };
        let admission = AutomationOrderAdmission {
            session_id: session_id.clone(),
            intent_id: intent_id.clone(),
            request: request.clone(),
            decision_mark: mark,
            decision_time: observation.candle.close_time_utc,
            requested_notional: QuoteAmount::new(Decimal::from(9_000))?,
            quote_reserve: QuoteAmount::new(Decimal::new(90_045, 1))?,
            asset_currency: "BTC".into(),
            asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
            fee_reserve: QuoteAmount::new(Decimal::new(45, 1))?,
            rules: rules.clone(),
            evaluation_json: evaluation,
        };
        let admitted = store.automation_admit_order(
            admission,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:02Z")?,
        )?;
        assert_eq!(admitted.state, AutomationOrderState::Reserved);
        let dispatch = store.automation_claim_order_for_send(
            &identifier,
            &rules,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:02Z")?,
        )?;
        assert_eq!(dispatch.request.client_identifier, identifier);
        assert!(matches!(
            store.automation_reject_reserved_order(
                &identifier,
                "MUST_NOT_RELEASE_AFTER_SEND_CLAIM",
                UtcTimestamp::parse_rfc3339("2026-10-14T01:00:02Z")?,
            ),
            Err(LabError::Conflict(_))
        ));
        let open_detail = store.automation_mock_submit_order(
            &request,
            mark,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:02Z")?,
        )?;
        assert_eq!(open_detail.state, "wait");

        let mut partial_detail = open_detail;
        partial_detail.executed_volume = Some(Decimal::from(40));
        partial_detail.remaining_volume = Some(Decimal::from(60));
        partial_detail.paid_fee = Some(Decimal::new(18, 1));
        partial_detail.remaining_fee = Some(Decimal::new(27, 1));
        partial_detail.locked = Some(Decimal::new(54_027, 1));
        partial_detail.trades_count = Some(1);
        partial_detail.trades = vec![serde_json::json!({
            "market":"KRW-BTC","uuid":"trade-partial-1","price":"90",
            "volume":"40","funds":"3600","trend":"even",
            "created_at":"2026-10-14T01:00:03Z","side":"bid"
        })];
        replace_mock_order_and_balances(
            &mut store,
            &identifier,
            &partial_detail,
            MockVenueBalances {
                krw_free: Decimal::new(99_909_955, 1),
                krw_locked: Decimal::new(54_027, 1),
                btc_free: Decimal::from(40),
                btc_locked: Decimal::ZERO,
                btc_avg_buy_price: Decimal::from(90),
                observed_at: UtcTimestamp::parse_rfc3339("2026-10-14T01:00:03Z")?,
            },
        )?;
        let partial_detail = store
            .automation_mock_order_by_identifier(&identifier)?
            .expect("partial order is durably readable by identifier");
        let partial = store.automation_reconcile_order(
            &partial_detail,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:03Z")?,
        )?;
        assert_eq!(partial.state, AutomationOrderState::PartiallyFilled);
        assert_eq!(partial.trade_count, 1);
        assert_eq!(partial.paid_fee_krw.get(), Decimal::new(18, 1));
        let balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            account_identity,
            AutomationSessionMode::Mock,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:04Z")?,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:04Z")?,
            &balances,
        )?;

        let cancel_write = AutomationSessionWrite::CancelOrder {
            request_id: RequestId::new("cancel-race-request")?,
            session_id: session_id.clone(),
            expected_sequence: 1,
            client_identifier: identifier.clone(),
        };
        store.automation_begin_request(
            &cancel_write,
            None,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:05Z")?,
        )?;
        let cancel = store.automation_prepare_cancel(
            &cancel_write,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:05Z")?,
        )?;
        assert!(cancel.should_send);
        assert_eq!(
            cancel.response.receipt.outcome,
            AutomationCommandOutcome::Pending
        );
        let replayed_cancel = store.automation_prepare_cancel(
            &cancel_write,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:05Z")?,
        )?;
        assert!(!replayed_cancel.should_send);

        let mut filled_detail = partial_detail.clone();
        filled_detail.state = "done".into();
        filled_detail.executed_volume = Some(Decimal::from(100));
        filled_detail.remaining_volume = Some(Decimal::ZERO);
        filled_detail.paid_fee = Some(Decimal::new(45, 1));
        filled_detail.remaining_fee = Some(Decimal::ZERO);
        filled_detail.locked = Some(Decimal::ZERO);
        filled_detail.trades_count = Some(2);
        filled_detail.trades.push(serde_json::json!({
            "market":"KRW-BTC","uuid":"trade-partial-2","price":"90",
            "volume":"60","funds":"5400","trend":"even",
            "created_at":"2026-10-14T01:00:06Z","side":"bid"
        }));
        replace_mock_order_and_balances(
            &mut store,
            &identifier,
            &filled_detail,
            MockVenueBalances {
                krw_free: Decimal::new(99_909_955, 1),
                krw_locked: Decimal::ZERO,
                btc_free: Decimal::from(100),
                btc_locked: Decimal::ZERO,
                btc_avg_buy_price: Decimal::from(90),
                observed_at: UtcTimestamp::parse_rfc3339("2026-10-14T01:00:06Z")?,
            },
        )?;
        let filled_detail = store
            .automation_mock_order_by_identifier(&identifier)?
            .expect("filled order is durably readable by identifier");
        let request_id = RequestId::new("cancel-race-request")?;
        let cancelled = store.automation_finalize_cancel(
            &request_id,
            &filled_detail,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:06Z")?,
        )?;
        assert_eq!(cancelled.receipt.outcome, AutomationCommandOutcome::NoOp);
        assert_eq!(
            cancelled.order.as_ref().expect("order result").state,
            AutomationOrderState::Filled
        );
        assert_eq!(
            store.automation_readback_request(&request_id)?.state,
            backcraft_contracts::AutomationRequestReadbackState::Applied
        );

        let balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            account_identity,
            AutomationSessionMode::Mock,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:07Z")?,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:07Z")?,
            &balances,
        )?;
        let paused_after_cancel = store.automation_get_session(
            &session_id,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:08Z")?,
        )?;
        assert_eq!(paused_after_cancel.state, AutomationSessionState::Paused);
        store.automation_write(
            &AutomationSessionWrite::Resume {
                request_id: RequestId::new("resume-after-filled-cancel-race")?,
                session_id: session_id.clone(),
                expected_sequence: paused_after_cancel.sequence,
            },
            None,
            None,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:08Z")?,
        )?;
        let before_replay_events: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_session_events WHERE session_id=?1 AND kind='ORDER_RECONCILED'",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        store.automation_reconcile_order(
            &filled_detail,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:08Z")?,
        )?;
        let after_replay_events: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_session_events WHERE session_id=?1 AND kind='ORDER_RECONCILED'",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(after_replay_events, before_replay_events);

        let fill_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_fills WHERE client_identifier=?1",
                [identifier.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let fee_rows: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_fee_accruals WHERE client_identifier=?1",
                [identifier.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let cumulative_fee: String = store
            .connection
            .query_row(
                "SELECT cumulative_paid_fee_krw FROM automation_fee_accruals \
                 WHERE client_identifier=?1 ORDER BY sequence DESC LIMIT 1",
                [identifier.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let reservation_state: String = store
            .connection
            .query_row(
                "SELECT state FROM automation_risk_reservations WHERE client_identifier=?1",
                [identifier.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(fill_count, 2);
        assert_eq!(fee_rows, 2);
        assert_eq!(parse_decimal(&cumulative_fee)?, Decimal::new(45, 1));
        assert_eq!(reservation_state, "RELEASED");

        let mut conflicting_detail = filled_detail.clone();
        conflicting_detail.trades[0]["price"] = serde_json::json!("89");
        conflicting_detail.trades[0]["funds"] = serde_json::json!("3560");
        assert!(matches!(
            store.automation_reconcile_order(
                &conflicting_detail,
                UtcTimestamp::parse_rfc3339("2026-10-14T01:00:09Z")?
            ),
            Err(LabError::DataCorrupt(_))
        ));

        let stale_sell_observation =
            completed_test_observation("2026-10-14T01:00:00Z", "2026-10-14T02:00:00Z")?;
        let mut sell_rules = rules.clone();
        sell_rules.observed_at_utc = UtcTimestamp::parse_rfc3339("2026-10-14T02:00:01Z")?;
        let stale_sell = reserve_test_market_sell(
            &mut store,
            &session_id,
            &stale_sell_observation,
            &sell_rules,
            "fee-rule-change",
        )?;
        let stale_rules = VerifiedMarketRules {
            observed_at_utc: UtcTimestamp::parse_rfc3339("2026-10-14T01:57:59Z")?,
            ..sell_rules.clone()
        };
        assert!(matches!(
            store.automation_claim_order_for_send(
                &stale_sell,
                &stale_rules,
                UtcTimestamp::parse_rfc3339("2026-10-14T02:00:02Z")?,
            ),
            Err(LabError::UnverifiedMarketRules(_))
        ));
        store
            .connection
            .execute(
                "UPDATE automation_account_snapshots SET observed_at_utc='2026-10-14T01:59:00Z' \
                 WHERE snapshot_sequence=(SELECT MAX(snapshot_sequence) FROM automation_account_snapshots \
                     WHERE account_identity='mock:upbit-default')",
                [],
            )
            .map_err(sql_error)?;
        assert!(matches!(
            store.automation_claim_order_for_send(
                &stale_sell,
                &sell_rules,
                UtcTimestamp::parse_rfc3339("2026-10-14T02:00:02Z")?,
            ),
            Err(LabError::BlockedEvidence(_))
        ));
        let increased_fee_rules = VerifiedMarketRules {
            observed_at_utc: UtcTimestamp::parse_rfc3339("2026-10-14T02:00:02Z")?,
            ask_fee: Decimal::new(1, 3),
            ..sell_rules
        };
        assert!(matches!(
            store.automation_claim_order_for_send(
                &stale_sell,
                &increased_fee_rules,
                UtcTimestamp::parse_rfc3339("2026-10-14T02:00:02Z")?,
            ),
            Err(LabError::UnverifiedMarketRules(_))
        ));
        assert_eq!(
            store
                .automation_reject_reserved_order(
                    &stale_sell,
                    "CURRENT_FEE_EXCEEDS_RESERVED_FEE",
                    UtcTimestamp::parse_rfc3339("2026-10-14T02:00:02Z")?,
                )?
                .state,
            AutomationOrderState::Rejected
        );

        let sell_observation =
            completed_test_observation("2026-10-14T02:00:00Z", "2026-10-14T03:00:00Z")?;
        let mut current_sell_rules = rules.clone();
        current_sell_rules.observed_at_utc = UtcTimestamp::parse_rfc3339("2026-10-14T03:00:01Z")?;
        let sell_identifier = reserve_test_market_sell(
            &mut store,
            &session_id,
            &sell_observation,
            &current_sell_rules,
            "filled-sell",
        )?;
        let sell_dispatch = store.automation_claim_order_for_send(
            &sell_identifier,
            &current_sell_rules,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:02Z")?,
        )?;
        let sell_detail = store.automation_mock_submit_order(
            &sell_dispatch.request,
            sell_dispatch.decision_mark,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:02Z")?,
        )?;
        assert_eq!(sell_detail.state, "done");
        assert_eq!(sell_detail.reserved_fee, Some(Decimal::ZERO));
        assert_eq!(sell_detail.remaining_fee, Some(Decimal::ZERO));
        assert_eq!(sell_detail.paid_fee, Some(Decimal::new(315, 2)));
        let sell_view = store.automation_reconcile_order(
            &sell_detail,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:02Z")?,
        )?;
        assert_eq!(sell_view.state, AutomationOrderState::Filled);
        assert_eq!(sell_view.executed_volume.get(), Decimal::from(60));
        assert_eq!(sell_view.paid_fee_krw.get(), Decimal::new(315, 2));
        assert_eq!(sell_view.locked_base.unwrap().get(), Decimal::ZERO);
        let replayed_sell = store.automation_reconcile_order(
            &sell_detail,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:03Z")?,
        )?;
        assert_eq!(replayed_sell.trade_count, 1);
        let mut statement = store
            .connection
            .prepare(
                "SELECT delta_paid_fee_krw FROM automation_fee_accruals \
                 WHERE client_identifier=?1 ORDER BY sequence",
            )
            .map_err(sql_error)?;
        let sell_fee_deltas = statement
            .query_map([sell_identifier.as_str()], |row| row.get::<_, String>(0))
            .map_err(sql_error)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(sql_error)?;
        drop(statement);
        assert_eq!(sum_decimal_strings(&sell_fee_deltas)?, Decimal::new(315, 2));
        let sell_fill_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_fills WHERE client_identifier=?1",
                [sell_identifier.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(sell_fill_count, 1);
        let sell_ledger = store.automation_ledger(&session_id, None, 100)?;
        let sell_fill = sell_ledger
            .fills
            .iter()
            .find(|fill| fill.client_identifier == sell_identifier)
            .expect("the sold base quantity has one unique durable fill");
        assert_eq!(sell_fill.side, backcraft_contracts::AutomationSide::Ask);
        assert_eq!(sell_fill.price_krw.get(), Decimal::from(105));
        assert_eq!(sell_fill.volume.get(), Decimal::from(60));
        assert_eq!(sell_fill.funds_krw.get(), Decimal::from(6_300));
        let balances = store.automation_mock_venue_accounts()?;
        let quote_balance = balances
            .iter()
            .find(|balance| balance.currency == "KRW")
            .expect("mock quote balance");
        let base_balance = balances
            .iter()
            .find(|balance| balance.currency == "BTC")
            .expect("mock base balance");
        assert_eq!(quote_balance.balance, Decimal::new(999_729_235, 2));
        assert_eq!(base_balance.balance, Decimal::from(40));
        store.automation_record_account_snapshot(
            account_identity,
            AutomationSessionMode::Mock,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:03Z")?,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:03Z")?,
            &balances,
        )?;

        let session_view = store.automation_get_session(
            &session_id,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:04Z")?,
        )?;
        store.automation_write(
            &AutomationSessionWrite::Stop {
                request_id: RequestId::new("stop-first-position-session")?,
                session_id: session_id.clone(),
                expected_sequence: session_view.sequence,
            },
            None,
            None,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:04Z")?,
        )?;

        let exposure_session = seed_running_automation_session(
            &mut store,
            "exposure-after-fill-session",
            "KRW-BTC",
            account_identity,
            &risk,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:05Z")?,
        )?;
        let exposure_observation =
            completed_test_observation("2026-10-14T03:00:00Z", "2026-10-14T04:00:00Z")?;
        let exposure_intent = AutomationIntentId::from_seed("exposure-after-fill");
        let exposure_evaluation = serde_json::json!({
            "decision_time_utc":"2026-10-14T04:00:00Z",
            "constrained_target_weight":0.002
        });
        store.automation_record_decision(
            &exposure_session,
            &exposure_observation,
            r#"{"cursor":2}"#,
            &exposure_intent,
            "BUY",
            &exposure_evaluation,
            UtcTimestamp::parse_rfc3339("2026-10-14T04:00:01Z")?,
        )?;
        let balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            account_identity,
            AutomationSessionMode::Mock,
            UtcTimestamp::parse_rfc3339("2026-10-14T04:00:01Z")?,
            UtcTimestamp::parse_rfc3339("2026-10-14T04:00:01Z")?,
            &balances,
        )?;
        let exposure_request = AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&exposure_intent),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::Limit {
                volume: AssetQuantity::new(Decimal::from(100))?,
                price: backcraft_contracts::PriceKrw::new(Decimal::from(90))?,
            },
        };
        let exposure_rules = VerifiedMarketRules {
            observed_at_utc: UtcTimestamp::parse_rfc3339("2026-10-14T04:00:02Z")?,
            ..rules.clone()
        };
        assert!(matches!(
            store.automation_admit_order(
                AutomationOrderAdmission {
                    session_id: exposure_session.clone(),
                    intent_id: exposure_intent.clone(),
                    request: exposure_request,
                    decision_mark: backcraft_contracts::PriceKrw::new(Decimal::from(105))?,
                    decision_time: exposure_observation.candle.close_time_utc,
                    requested_notional: QuoteAmount::new(Decimal::from(9_000))?,
                    quote_reserve: QuoteAmount::new(Decimal::new(90_045, 1))?,
                    asset_currency: "BTC".into(),
                    asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
                    fee_reserve: QuoteAmount::new(Decimal::new(45, 1))?,
                    rules: exposure_rules,
                    evaluation_json: exposure_evaluation,
                },
                UtcTimestamp::parse_rfc3339("2026-10-14T04:00:02Z")?,
            ),
            Err(LabError::Conflict(message)) if message.contains("asset-exposure limit")
        ));
        store.automation_reject_intent(
            &exposure_intent,
            "TEST_SHARED_ASSET_EXPOSURE",
            UtcTimestamp::parse_rfc3339("2026-10-14T04:00:02Z")?,
        )?;
        let exposure_view = store.automation_get_session(
            &exposure_session,
            UtcTimestamp::parse_rfc3339("2026-10-14T04:00:03Z")?,
        )?;
        store.automation_write(
            &AutomationSessionWrite::Stop {
                request_id: RequestId::new("stop-exposure-session")?,
                session_id: exposure_session,
                expected_sequence: exposure_view.sequence,
            },
            None,
            None,
            UtcTimestamp::parse_rfc3339("2026-10-14T04:00:03Z")?,
        )?;

        let loss_session = seed_running_automation_session(
            &mut store,
            "loss-after-fill-session",
            "KRW-BTC",
            account_identity,
            &risk,
            UtcTimestamp::parse_rfc3339("2026-10-14T04:00:04Z")?,
        )?;
        let loss_observation = completed_market_observation(
            "KRW-BTC",
            "2026-10-14T04:00:00Z",
            "2026-10-14T05:00:00Z",
            Decimal::from(10),
        )?;
        let loss_intent = AutomationIntentId::from_seed("loss-after-fill");
        let loss_evaluation = serde_json::json!({
            "decision_time_utc":"2026-10-14T05:00:00Z",
            "constrained_target_weight":0.002
        });
        store.automation_record_decision(
            &loss_session,
            &loss_observation,
            r#"{"cursor":3}"#,
            &loss_intent,
            "BUY",
            &loss_evaluation,
            UtcTimestamp::parse_rfc3339("2026-10-14T05:00:01Z")?,
        )?;
        let balances = store.automation_mock_venue_accounts()?;
        store.automation_record_account_snapshot(
            account_identity,
            AutomationSessionMode::Mock,
            UtcTimestamp::parse_rfc3339("2026-10-14T05:00:01Z")?,
            UtcTimestamp::parse_rfc3339("2026-10-14T05:00:01Z")?,
            &balances,
        )?;
        let loss_request = AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&loss_intent),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy {
                budget: QuoteAmount::new(Decimal::from(5_000))?,
            },
        };
        let loss_rules = VerifiedMarketRules {
            observed_at_utc: UtcTimestamp::parse_rfc3339("2026-10-14T05:00:02Z")?,
            ..rules.clone()
        };
        assert!(matches!(
            store.automation_admit_order(
                AutomationOrderAdmission {
                    session_id: loss_session,
                    intent_id: loss_intent,
                    request: loss_request,
                    decision_mark: backcraft_contracts::PriceKrw::new(Decimal::from(10))?,
                    decision_time: loss_observation.candle.close_time_utc,
                    requested_notional: QuoteAmount::new(Decimal::from(5_000))?,
                    quote_reserve: QuoteAmount::new(Decimal::new(50_025, 1))?,
                    asset_currency: "BTC".into(),
                    asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
                    fee_reserve: QuoteAmount::new(Decimal::new(25, 1))?,
                    rules: loss_rules,
                    evaluation_json: loss_evaluation,
                },
                UtcTimestamp::parse_rfc3339("2026-10-14T05:00:02Z")?,
            ),
            Err(LabError::Conflict(message)) if message.contains("daily-loss limit")
        ));
        Ok(())
    })();
    let cleanup = fs::remove_dir_all(&root);
    assert!(
        cleanup.is_ok(),
        "isolated automation test root should be removed"
    );
    assert!(
        result.is_ok(),
        "order reconciliation test failed: {result:?}"
    );
}

#[derive(Clone, Copy)]
struct MockVenueBalances {
    krw_free: Decimal,
    krw_locked: Decimal,
    btc_free: Decimal,
    btc_locked: Decimal,
    btc_avg_buy_price: Decimal,
    observed_at: UtcTimestamp,
}

fn replace_mock_order_and_balances(
    store: &mut Store,
    identifier: &AutomationOrderIdentifier,
    detail: &UpbitOrderDetail,
    balances: MockVenueBalances,
) -> Result<(), LabError> {
    let transaction = store.connection.transaction().map_err(sql_error)?;
    transaction
        .execute(
            "UPDATE automation_mock_venue_orders SET detail_json=?1,updated_at_utc=?2 \
             WHERE client_identifier=?3",
            params![
                serde_json::to_string(detail).map_err(json_error)?,
                balances.observed_at.to_rfc3339(),
                identifier.as_str()
            ],
        )
        .map_err(sql_error)?;
    transaction
        .execute(
            "DELETE FROM automation_mock_venue_trades WHERE client_identifier=?1",
            [identifier.as_str()],
        )
        .map_err(sql_error)?;
    for trade in &detail.trades {
        let trade_uuid = trade
            .get("uuid")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| LabError::DataCorrupt("test mock trade has no UUID".into()))?;
        transaction
            .execute(
                "INSERT INTO automation_mock_venue_trades(trade_uuid,client_identifier,trade_json,created_at_utc) \
                 VALUES (?1,?2,?3,?4)",
                params![trade_uuid,identifier.as_str(),serde_json::to_string(trade).map_err(json_error)?,balances.observed_at.to_rfc3339()],
            )
            .map_err(sql_error)?;
    }
    let mut krw = read_mock_account(&transaction, "KRW")?;
    krw.balance = balances.krw_free;
    krw.locked = balances.krw_locked;
    write_mock_account(&transaction, "KRW", &krw, balances.observed_at)?;
    let mut btc = read_mock_account(&transaction, "BTC")?;
    btc.balance = balances.btc_free;
    btc.locked = balances.btc_locked;
    btc.avg_buy_price = balances.btc_avg_buy_price;
    btc.avg_buy_price_modified = false;
    write_mock_account(&transaction, "BTC", &btc, balances.observed_at)?;
    transaction.commit().map_err(sql_error)
}

pub(super) fn completed_test_observation(
    open_at: &str,
    close_at: &str,
) -> Result<CandleObservation, LabError> {
    completed_market_observation("KRW-BTC", open_at, close_at, Decimal::from(105))
}

fn reserve_test_market_sell(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    observation: &CandleObservation,
    rules: &VerifiedMarketRules,
    suffix: &str,
) -> Result<AutomationOrderIdentifier, LabError> {
    let now = UtcTimestamp(observation.candle.close_time_utc.0 + chrono::Duration::seconds(1));
    let intent_id = AutomationIntentId::from_seed(&format!("{}:{suffix}", session_id.as_str()));
    let evaluation = serde_json::json!({
        "decision_time_utc": observation.candle.close_time_utc,
        "constrained_target_weight": 0.0,
        "test_case": suffix,
    });
    store.automation_record_decision(
        session_id,
        observation,
        &format!("{{\"cursor\":\"{suffix}\"}}"),
        &intent_id,
        "SELL",
        &evaluation,
        now,
    )?;
    let balances = store.automation_mock_venue_accounts()?;
    store.automation_record_account_snapshot(
        "mock:upbit-default",
        AutomationSessionMode::Mock,
        now,
        now,
        &balances,
    )?;
    let volume = AssetQuantity::new(Decimal::from(60))?;
    let mark = observation.candle.close;
    let notional = mark
        .get()
        .checked_mul(volume.get())
        .ok_or_else(|| LabError::AccountingInvariant("test sell notional overflow".into()))?;
    let fee = notional
        .checked_mul(rules.ask_fee)
        .ok_or_else(|| LabError::AccountingInvariant("test sell fee overflow".into()))?;
    let identifier = AutomationOrderIdentifier::from_intent(&intent_id);
    let request = AutomationOrderRequest {
        client_identifier: identifier.clone(),
        market: MarketId::parse_upbit(&observation.candle.market)?,
        side: backcraft_contracts::AutomationSide::Ask,
        order: AutomationOrderKind::MarketSell { volume },
    };
    store.automation_admit_order(
        AutomationOrderAdmission {
            session_id: session_id.clone(),
            intent_id,
            request,
            decision_mark: mark,
            decision_time: observation.candle.close_time_utc,
            requested_notional: QuoteAmount::new(notional)?,
            quote_reserve: QuoteAmount::new(Decimal::ZERO)?,
            asset_currency: "BTC".into(),
            asset_reserve: volume,
            fee_reserve: QuoteAmount::new(fee)?,
            rules: rules.clone(),
            evaluation_json: evaluation,
        },
        now,
    )?;
    Ok(identifier)
}

pub(super) fn completed_market_observation(
    market: &str,
    open_at: &str,
    close_at: &str,
    close_price: Decimal,
) -> Result<CandleObservation, LabError> {
    let open_time_utc = UtcTimestamp::parse_rfc3339(open_at)?;
    let close_time_utc = UtcTimestamp::parse_rfc3339(close_at)?;
    let close = backcraft_contracts::PriceKrw::new(close_price)?;
    let candle = backcraft_contracts::CandleRecord {
        market: market.into(),
        interval: backcraft_contracts::CandleInterval::H1,
        open_time_utc,
        close_time_utc,
        open: close,
        high: backcraft_contracts::PriceKrw::new(if close_price > Decimal::ONE {
            close_price + Decimal::ONE
        } else {
            close_price * Decimal::new(11, 1)
        })?,
        low: backcraft_contracts::PriceKrw::new(if close_price > Decimal::ONE {
            close_price - Decimal::ONE
        } else {
            close_price * Decimal::new(9, 1)
        })?,
        close,
        volume: AssetQuantity::new(Decimal::ONE)?,
        quote_turnover: QuoteAmount::new(close_price)?,
        completed: true,
    };
    let content_digest = observation_digest(&candle)?;
    Ok(CandleObservation {
        id: ObservationId::from_seed(content_digest.as_str()),
        candle,
        content_digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    })
}

#[test]
fn missing_finalized_candle_gap_is_durable_and_does_not_advance_the_cursor() {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-candle-gap-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(500_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(50_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 3,
            max_orders_per_interval: 2,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 60,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let session_id = seed_running_automation_session(
            &mut store,
            "candle-gap-session",
            "KRW-BTC",
            "mock:upbit-default",
            &risk,
            UtcTimestamp::parse_rfc3339("2026-10-14T00:30:00Z")?,
        )?;
        let first = completed_test_observation("2026-10-14T00:00:00Z", "2026-10-14T01:00:00Z")?;
        assert!(store.automation_record_candle(
            &session_id,
            &first,
            r#"{"cursor":1}"#,
            UtcTimestamp::parse_rfc3339("2026-10-14T01:00:01Z")?,
        )?);
        let skipped = completed_test_observation("2026-10-14T02:00:00Z", "2026-10-14T03:00:00Z")?;
        assert!(!store.automation_record_candle(
            &session_id,
            &skipped,
            r#"{"cursor":3}"#,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:01Z")?,
        )?);
        let view = store.automation_get_session(
            &session_id,
            UtcTimestamp::parse_rfc3339("2026-10-14T03:00:01Z")?,
        )?;
        assert_eq!(view.state, AutomationSessionState::NeedsReconciliation);
        assert_eq!(
            view.recovery_reason.as_deref(),
            Some("MISSING_FINALIZED_CANDLE_GAP")
        );
        assert_eq!(
            view.last_finalized_candle_at,
            Some(UtcTimestamp::parse_rfc3339("2026-10-14T01:00:00Z")?)
        );
        let candle_count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_candles WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(candle_count, 1);
        assert!(matches!(
            store.automation_record_decision(
                &session_id,
                &skipped,
                r#"{"cursor":3}"#,
                &AutomationIntentId::from_seed("gap-session:order"),
                "BUY",
                &serde_json::json!({"decision_time_utc":"2026-10-14T03:00:00Z"}),
                UtcTimestamp::parse_rfc3339("2026-10-14T03:00:02Z")?,
            ),
            Err(LabError::Conflict(_))
        ));
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result.expect("a finalized-candle gap must block the durable decision cursor");
}

#[test]
fn stopped_live_account_identity_rejects_credential_rotation() {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-live-identity-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(500_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(50_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 3,
            max_orders_per_interval: 2,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 60,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let previous_identity = format!("live:upbit:{}", "a".repeat(64));
        let rotated_identity = format!("live:upbit:{}", "b".repeat(64));
        let session_id = seed_running_automation_session(
            &mut store,
            "stopped-live-identity",
            "KRW-BTC",
            &previous_identity,
            &risk,
            UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?,
        )?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET mode='LIVE',state='STOPPED' WHERE session_id=?1",
                [session_id.as_str()],
            )
            .map_err(sql_error)?;

        let transaction = store.connection.transaction().map_err(sql_error)?;
        ensure_live_account_identity_history(&transaction, &previous_identity)?;
        assert!(matches!(
            ensure_live_account_identity_history(&transaction, &rotated_identity),
            Err(LabError::BlockedEvidence(_))
        ));
        drop(transaction);
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result.expect("rotation of a stopped live account must remain fail-closed");
}

#[test]
#[allow(clippy::too_many_lines)] // One pause/resume/stop journey checks send-claim ordering and exact reservation release.
fn pause_and_stop_release_only_orders_whose_send_claim_never_committed() {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-reserved-lifecycle-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(500_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(50_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 3,
            max_orders_per_interval: 2,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 60,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T01:00:00Z")?;
        let session_id = seed_running_automation_session(
            &mut store,
            "reserved-lifecycle-session",
            "KRW-BTC",
            "mock:upbit-default",
            &risk,
            now,
        )?;
        let paused_identifier = seed_reserved_test_order(&mut store, &session_id, "pause", now)?;
        let paused = store.automation_write(
            &AutomationSessionWrite::Pause {
                request_id: RequestId::new("pause-reserved-order")?,
                session_id: session_id.clone(),
                expected_sequence: 1,
            },
            None,
            None,
            now,
        )?;
        assert_eq!(paused.session.state, AutomationSessionState::Paused);
        assert_eq!(paused.session.unresolved_order_count, 0);
        let paused_order = store
            .automation_order_readback(&paused_identifier)?
            .expect("paused pre-send order remains readable");
        assert_eq!(paused_order.state, AutomationOrderState::Rejected);
        assert_eq!(
            store
                .automation_reject_reserved_order(
                    &paused_identifier,
                    "SESSION_PAUSED_BEFORE_SEND",
                    now,
                )?
                .state,
            AutomationOrderState::Rejected
        );
        let reservation_state: String = store
            .connection
            .query_row(
                "SELECT state FROM automation_risk_reservations WHERE client_identifier=?1",
                [paused_identifier.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(reservation_state, "RELEASED");

        let fresh_rules = VerifiedMarketRules {
            market: "KRW-BTC".into(),
            source_mode: AutomationSessionMode::Mock,
            observed_at_utc: now,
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
        };
        assert!(
            store
                .automation_claim_order_for_send(&paused_identifier, &fresh_rules, now)
                .is_err()
        );

        let resumed = store.automation_write(
            &AutomationSessionWrite::Resume {
                request_id: RequestId::new("resume-after-pre-send-release")?,
                session_id: session_id.clone(),
                expected_sequence: 2,
            },
            None,
            None,
            now,
        )?;
        assert_eq!(resumed.session.state, AutomationSessionState::Running);
        let denied_at = UtcTimestamp::parse_rfc3339("2026-10-14T02:00:00Z")?;
        let denied_identifier =
            seed_reserved_test_order(&mut store, &session_id, "fresh-rule-denial", denied_at)?;
        assert_eq!(
            store
                .automation_reject_reserved_order(
                    &denied_identifier,
                    "CURRENT_RULES_REJECTED_BEFORE_SEND",
                    denied_at,
                )?
                .state,
            AutomationOrderState::Rejected
        );
        let stopped_at = UtcTimestamp::parse_rfc3339("2026-10-14T03:00:00Z")?;
        let stopped_identifier =
            seed_reserved_test_order(&mut store, &session_id, "stop", stopped_at)?;
        let stopped = store.automation_write(
            &AutomationSessionWrite::Stop {
                request_id: RequestId::new("stop-reserved-order")?,
                session_id: session_id.clone(),
                expected_sequence: 3,
            },
            None,
            None,
            stopped_at,
        )?;
        assert_eq!(stopped.session.state, AutomationSessionState::Stopped);
        assert_eq!(stopped.session.unresolved_order_count, 0);
        assert_eq!(
            store
                .automation_order_readback(&stopped_identifier)?
                .expect("stopped pre-send order remains readable")
                .state,
            AutomationOrderState::Rejected
        );
        assert!(
            store
                .automation_claim_order_for_send(&stopped_identifier, &fresh_rules, stopped_at)
                .is_err()
        );
        let stopped_reservation: String = store
            .connection
            .query_row(
                "SELECT state FROM automation_risk_reservations WHERE client_identifier=?1",
                [stopped_identifier.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        assert_eq!(stopped_reservation, "RELEASED");
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result.expect("Pause/Stop must release only unclaimed reservations atomically");
}

pub(super) fn seed_reserved_test_order(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    suffix: &str,
    now: UtcTimestamp,
) -> Result<AutomationOrderIdentifier, LabError> {
    let open_at = UtcTimestamp(now.0 - chrono::Duration::hours(1));
    let observation = completed_test_observation(&open_at.to_rfc3339(), &now.to_rfc3339())?;
    let observation_id = observation.id.clone();
    let digest = observation.content_digest.clone();
    store
        .connection
        .execute(
            "INSERT INTO automation_candles(\
                 session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json\
             ) VALUES (?1,?2,?3,?4,?5,'{}')",
            params![
                session_id.as_str(),
                observation_id.as_str(),
                now.to_rfc3339(),
                digest.as_str(),
                serde_json::to_string(&observation).map_err(json_error)?,
            ],
        )
        .map_err(sql_error)?;
    let intent_id = AutomationIntentId::from_seed(&format!("{}:{suffix}", session_id.as_str()));
    store
        .connection
        .execute(
            "INSERT INTO automation_intents(\
                 intent_id,session_id,observation_id,decision_time_utc,action,state,evaluation_json,created_at_utc\
             ) VALUES (?1,?2,?3,?4,'BUY','ORDER_RESERVED','{}',?4)",
            params![
                intent_id.as_str(),
                session_id.as_str(),
                observation_id.as_str(),
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    let identifier = AutomationOrderIdentifier::from_intent(&intent_id);
    let request = AutomationOrderRequest {
        client_identifier: identifier.clone(),
        market: MarketId::parse_upbit("KRW-BTC")?,
        side: backcraft_contracts::AutomationSide::Bid,
        order: AutomationOrderKind::MarketBuy {
            budget: QuoteAmount::new(Decimal::from(9_000))?,
        },
    };
    store
        .connection
        .execute(
            "INSERT INTO automation_orders(\
                 client_identifier,intent_id,session_id,account_identity,order_request_json,\
                 rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                 decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                 reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                 locked_amount,locked_currency,trades_count,created_at_utc,updated_at_utc\
             ) VALUES (?1,?2,?3,'mock:upbit-default',?4,'{}',?5,'KRW-BTC','BID','RESERVED',\
                       '9000','100','9004.5','BTC','0','4.5','4.5','0','0','0','0','KRW',0,?6,?6)",
            params![
                identifier.as_str(),
                intent_id.as_str(),
                session_id.as_str(),
                serde_json::to_string(&request).map_err(json_error)?,
                ContentHash::of_value(&request)?.as_str(),
                now.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "INSERT INTO automation_risk_reservations(\
                 client_identifier,account_identity,market,quote_reserved_krw,asset_reserved,\
                 asset_reserved_volume,order_notional_krw,order_day_utc,state,created_at_utc\
             ) VALUES (?1,'mock:upbit-default','KRW-BTC','9004.5','BTC','0','9000',\
                       '2026-10-14','ACTIVE',?2)",
            params![identifier.as_str(), now.to_rfc3339()],
        )
        .map_err(sql_error)?;
    Ok(identifier)
}

pub(super) fn seed_running_automation_session(
    store: &mut Store,
    raw_session_id: &str,
    raw_market: &str,
    account_identity: &str,
    risk: &AutomationRiskPolicy,
    created_at: UtcTimestamp,
) -> Result<backcraft_contracts::AutomationSessionId, LabError> {
    let session_id = backcraft_contracts::AutomationSessionId::new(raw_session_id)?;
    let market = MarketId::parse_upbit(raw_market)?;
    let frozen_policy = test_frozen_policy();
    let policy_ref = frozen_policy.reference.clone();
    store
        .connection
        .execute(
            "INSERT INTO automation_sessions(\
                 session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                 frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
             ) VALUES (?1,?2,?3,'MOCK','RUNNING',1,?4,?5,?6,'h1',?7,'{}',?8,?8)",
            params![
                session_id.as_str(),
                format!("start-{raw_session_id}"),
                account_identity,
                serde_json::to_string(&policy_ref).map_err(json_error)?,
                serde_json::to_string(&frozen_policy).map_err(json_error)?,
                market.code(),
                serde_json::to_string(risk).map_err(json_error)?,
                created_at.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    Ok(session_id)
}

pub(super) fn baseline_test_risk_policy() -> Result<AutomationRiskPolicy, LabError> {
    Ok(AutomationRiskPolicy {
        max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
        max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
        max_asset_exposure_krw: QuoteAmount::new(Decimal::from(500_000))?,
        max_daily_loss_krw: QuoteAmount::new(Decimal::from(50_000))?,
        activation_loss_limit_krw: None,
        hard_stop_loss_bps: None,
        reentry_cooldown_bars: None,
        max_open_orders: 2,
        max_orders_per_interval: 1,
        max_balance_age_seconds: 60,
        max_feed_age_seconds: 60,
        max_spread_bps: None,
        max_estimated_slippage_bps: None,
        max_orderbook_age_seconds: None,
        block_warning_market_entries: false,
    })
}

fn mock_baseline_assets(
    balances: &[UpbitAccountBalance],
) -> Result<Vec<backcraft_contracts::AutomationBaselineAssetInput>, LabError> {
    balances
        .iter()
        .map(|balance| {
            let total = balance
                .balance
                .checked_add(balance.locked)
                .ok_or_else(|| LabError::DataCorrupt("test baseline balance overflow".into()))?;
            let valuation_basis = if balance.currency == "KRW" {
                AutomationAssetValuationBasis::QuoteCurrencyParity
            } else if total == Decimal::ZERO {
                AutomationAssetValuationBasis::ZeroBalance
            } else {
                AutomationAssetValuationBasis::FinalizedCandleClose
            };
            Ok(backcraft_contracts::AutomationBaselineAssetInput {
                currency: balance.currency.clone(),
                free: AssetQuantity::new(balance.balance)?,
                locked: AssetQuantity::new(balance.locked)?,
                valuation_basis,
                mark_price_krw: None,
            })
        })
        .collect()
}

pub(super) fn seed_live_automation_session(
    store: &mut Store,
    raw_session_id: &str,
    account_identity: &str,
    risk: &AutomationRiskPolicy,
    created_at: UtcTimestamp,
) -> Result<backcraft_contracts::AutomationSessionId, LabError> {
    let session_id = backcraft_contracts::AutomationSessionId::new(raw_session_id)?;
    let frozen_policy = test_frozen_policy();
    store
        .connection
        .execute(
            "INSERT INTO automation_sessions(\
                 session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                 frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
             ) VALUES (?1,?2,?3,'LIVE','RUNNING',1,?4,?5,'KRW-BTC','h1',?6,'{}',?7,?7)",
            params![
                session_id.as_str(),
                format!("start-{raw_session_id}"),
                account_identity,
                serde_json::to_string(&frozen_policy.reference).map_err(json_error)?,
                serde_json::to_string(&frozen_policy).map_err(json_error)?,
                serde_json::to_string(risk).map_err(json_error)?,
                created_at.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    Ok(session_id)
}

/// Bind a LIVE session an ACTIVE capital allocation valid a day either side of
/// `at`, wide enough that only the rule under test refuses an order. Its
/// approval is not seeded, so foreign keys are off for the insert (as
/// `capital_allocation_tests::before_allocation_was_required`, which drops it again).
pub(super) fn bind_test_allocation(
    store: &mut Store,
    account_identity: &str,
    session: &backcraft_contracts::AutomationSessionId,
    at: UtcTimestamp,
) -> Result<(), LabError> {
    let day = chrono::Duration::days(1);
    let digest = ContentHash::of_bytes(b"test-allocation").to_string();
    store
        .connection
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .map_err(sql_error)?;
    let inserted = store.connection.execute(
        "INSERT INTO automation_strategy_capital_allocations(allocation_id,account_identity,\
             mode,policy_id,revision_id,definition_digest,session_id,approval_id,\
             approval_digest,allocated_amount_krw,strategy_held_funds_krw,\
             max_order_notional_krw,max_asset_exposure_krw,max_loss_krw,hard_stop_loss_bps,\
             valid_from_utc,valid_until_utc,version,state,created_at_utc,updated_at_utc,\
             last_request_id,note) \
         VALUES (?1,?2,'LIVE','test-policy','test-revision',?3,?4,'test-approval',?3,\
             '100000000','0','100000000','100000000','100000000',NULL,?5,?6,1,'ACTIVE',?5,?5,\
             'test-allocation-request',NULL)",
        params![
            format!("test-allocation-{}", session.as_str()),
            account_identity,
            digest,
            session.as_str(),
            UtcTimestamp(at.0 - day).to_rfc3339(),
            UtcTimestamp(at.0 + day).to_rfc3339(),
        ],
    );
    store
        .connection
        .execute_batch("PRAGMA foreign_keys=ON;")
        .map_err(sql_error)?;
    inserted.map_err(sql_error)?;
    Ok(())
}

/// Record that a LIVE session bought 10 BTC at 1,000 KRW at `at` (filled,
/// reservation released), so it owns them: a LIVE session sells only its own
/// coins. Put `at` before any day baseline the test records.
pub(super) fn own_test_coins(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    account_identity: &str,
    at: UtcTimestamp,
) -> Result<(), LabError> {
    let identifier = seed_reserved_test_order(store, session_id, "own-coins", at)?;
    let at = at.to_rfc3339();
    store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET account_identity='{account_identity}',state='FILLED',\
                 executed_volume='10',remaining_volume='0',paid_fee_krw='0',remaining_fee_krw='0',\
                 trades_count=1,updated_at_utc='{at}' WHERE client_identifier='{identifier}';
             UPDATE automation_risk_reservations SET account_identity='{account_identity}',\
                 state='RELEASED',released_at_utc='{at}' WHERE client_identifier='{identifier}';
             UPDATE automation_intents SET state='ORDER_RECONCILED' WHERE intent_id=\
                 (SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,\
                 price_krw,volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('own-coins-{session}','{identifier}','{session}','KRW-BTC','BID','1000',\
                       '10','10000','{at}','fixture','{at}');",
            identifier = identifier.as_str(),
            session = session_id.as_str(),
        ))
        .map_err(sql_error)
}

fn krw_baseline_asset(
    amount: Decimal,
) -> Result<backcraft_contracts::AutomationBaselineAssetInput, LabError> {
    Ok(backcraft_contracts::AutomationBaselineAssetInput {
        currency: "KRW".into(),
        free: AssetQuantity::new(amount)?,
        locked: AssetQuantity::new(Decimal::ZERO)?,
        valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
        mark_price_krw: None,
    })
}

pub(super) fn insert_legacy_test_account_day(
    store: &mut Store,
    account_identity: &str,
    day: &str,
    equity_krw: &str,
    balances: &[UpbitAccountBalance],
    recorded_at: UtcTimestamp,
) -> Result<ContentHash, LabError> {
    let balances_json = serde_json::to_string(balances).map_err(json_error)?;
    let digest = ContentHash::of_value(&balances)?;
    store
        .connection
        .execute(
            "INSERT INTO automation_account_days(\
                 account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,\
                 baseline_balances_json,created_at_utc\
             ) VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                account_identity,
                day,
                equity_krw,
                digest.as_str(),
                balances_json,
                recorded_at.to_rfc3339(),
            ],
        )
        .map_err(sql_error)?;
    Ok(digest)
}

pub(super) fn insert_test_candle(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    observation: &CandleObservation,
) -> Result<(), LabError> {
    store
        .connection
        .execute(
            "INSERT INTO automation_candles(\
                 session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json\
             ) VALUES (?1,?2,?3,?4,?5,'{}')",
            params![
                session_id.as_str(),
                observation.id.as_str(),
                observation.candle.close_time_utc.to_rfc3339(),
                observation.content_digest.as_str(),
                serde_json::to_string(observation).map_err(json_error)?,
            ],
        )
        .map_err(sql_error)?;
    Ok(())
}

fn seed_prior_day_fill_with_late_fee(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    fill_at: UtcTimestamp,
    fee_at: UtcTimestamp,
) -> Result<(), LabError> {
    let identifier = seed_reserved_test_order(store, session_id, "prior-day-fee", fill_at)?;
    let intent_id: String = store
        .connection
        .query_row(
            "SELECT intent_id FROM automation_orders WHERE client_identifier=?1",
            [identifier.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "UPDATE automation_orders SET state='FILLED',executed_volume='1',\
                 remaining_volume='0',paid_fee_krw='1',remaining_fee_krw='0',\
                 trades_count=1,updated_at_utc=?2 WHERE client_identifier=?1",
            params![identifier.as_str(), fill_at.to_rfc3339()],
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc=?2 \
             WHERE client_identifier=?1",
            params![identifier.as_str(), fill_at.to_rfc3339()],
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "UPDATE automation_intents SET state='ORDER_RECONCILED' WHERE intent_id=?1",
            [&intent_id],
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "INSERT INTO automation_fills(\
                 trade_uuid,client_identifier,session_id,market,side,price_krw,volume,\
                 funds_krw,trade_time_utc,source_digest,created_at_utc\
             ) VALUES ('prior-day-fee-trade',?1,?2,'KRW-BTC','BID','100','1','100',?3,'fixture',?3)",
            params![identifier.as_str(), session_id.as_str(), fill_at.to_rfc3339()],
        )
        .map_err(sql_error)?;
    store
        .connection
        .execute(
            "INSERT INTO automation_fee_accruals(\
                 client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
             ) VALUES (?1,1,'1','1',?2)",
            params![identifier.as_str(), fee_at.to_rfc3339()],
        )
        .map_err(sql_error)?;
    Ok(())
}

/// The venue reports one trade's time with microseconds on the first read and
/// cut to seconds on a later one. That is the same fill, not a conflict.
#[test]
fn a_reread_trade_with_a_coarser_timestamp_is_the_same_fill() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-trade-time-precision-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let day_start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let at = UtcTimestamp::parse_rfc3339("2026-10-14T00:10:00Z")?;
        let later = UtcTimestamp::parse_rfc3339("2026-10-14T00:10:05Z")?;
        store.automation_seed_mock_venue(day_start)?;
        let session_id = seed_running_automation_session(
            &mut store,
            "mock-trade-time-precision-session",
            "KRW-BTC",
            "mock:upbit-default",
            &baseline_test_risk_policy()?,
            day_start,
        )?;
        let identifier = seed_reserved_test_order(&mut store, &session_id, "precision", at)?;
        let pending = store
            .automation_pending_orders(&session_id)?
            .into_iter()
            .find(|order| order.request.client_identifier == identifier)
            .ok_or_else(|| LabError::DataCorrupt("test order is missing".into()))?;
        let mut detail =
            store.automation_mock_submit_order(&pending.request, pending.decision_mark, at)?;
        detail.trades[0]["created_at"] = "2026-10-14T00:10:00.943513+00:00".into();
        store.automation_reconcile_order(&detail, later)?;
        detail.trades[0]["created_at"] = "2026-10-14T00:10:00+00:00".into();
        // The order time may carry the fraction on a read whose trade time does not.
        detail.created_at = "2026-10-14T00:10:00.900000+00:00".into();
        assert_eq!(
            store
                .automation_reconcile_order(&detail, later)?
                .trade_count,
            1
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

fn fill_mock_test_order(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    suffix: &str,
    at: UtcTimestamp,
) -> Result<AutomationOrderView, LabError> {
    let identifier = seed_reserved_test_order(store, session_id, suffix, at)?;
    let pending = store
        .automation_pending_orders(session_id)?
        .into_iter()
        .find(|order| order.request.client_identifier == identifier)
        .ok_or_else(|| LabError::DataCorrupt(format!("test order {suffix} is missing")))?;
    let detail = store.automation_mock_submit_order(&pending.request, pending.decision_mark, at)?;
    store.automation_reconcile_order(&detail, at)
}

fn with_legacy_live_baseline_fixture<T>(
    name: &str,
    body: impl FnOnce(
        &mut Store,
        &backcraft_contracts::AutomationSessionId,
        &str,
        UtcTimestamp,
        UtcTimestamp,
    ) -> Result<T, LabError>,
) -> Result<T, LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-{name}-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<T, LabError> {
        let mut store = Store::open(&root)?;
        let identity = format!("live:upbit:{}", "d".repeat(64));
        let day_start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let now = UtcTimestamp::parse_rfc3339("2026-10-14T12:00:00Z")?;
        let session_id = seed_live_automation_session(
            &mut store,
            "live-legacy-baseline-session",
            &identity,
            &baseline_test_risk_policy()?,
            day_start,
        )?;
        let balances = vec![UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(10_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        insert_legacy_test_account_day(
            &mut store,
            &identity,
            "2026-10-14",
            "10000",
            &balances,
            day_start,
        )?;
        let mark = completed_market_observation(
            "KRW-BTC",
            "2026-10-14T11:00:00Z",
            "2026-10-14T12:00:00Z",
            Decimal::from(1_000),
        )?;
        insert_test_candle(&mut store, &session_id, &mark)?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,\
                     last_feed_received_at_utc=?1 WHERE session_id=?2",
                params![now.to_rfc3339(), session_id.as_str()],
            )
            .map_err(sql_error)?;
        store.automation_record_account_snapshot(
            &identity,
            AutomationSessionMode::Live,
            now,
            now,
            &balances,
        )?;
        body(&mut store, &session_id, &identity, day_start, now)
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

fn with_legacy_mock_baseline_fixture<T>(
    name: &str,
    now: UtcTimestamp,
    body: impl FnOnce(
        &mut Store,
        &backcraft_contracts::AutomationSessionId,
        &[UpbitAccountBalance],
        &ContentHash,
    ) -> Result<T, LabError>,
) -> Result<T, LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-{name}-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<T, LabError> {
        let mut store = Store::open(&root)?;
        store.automation_seed_mock_venue(now)?;
        let session_id = seed_running_automation_session(
            &mut store,
            "mock-legacy-baseline-fixture-session",
            "KRW-BTC",
            "mock:upbit-default",
            &baseline_test_risk_policy()?,
            now,
        )?;
        let balances = store.automation_mock_venue_accounts()?;
        let digest = insert_legacy_test_account_day(
            &mut store,
            "mock:upbit-default",
            &now.0.format("%Y-%m-%d").to_string(),
            "10000000",
            &balances,
            now,
        )?;
        let mark = completed_market_observation(
            "KRW-BTC",
            UtcTimestamp(now.0 - chrono::Duration::hours(1))
                .to_rfc3339()
                .as_str(),
            &now.to_rfc3339(),
            Decimal::from(1_000),
        )?;
        insert_test_candle(&mut store, &session_id, &mark)?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,\
                     last_feed_received_at_utc=?1 WHERE session_id=?2",
                params![now.to_rfc3339(), session_id.as_str()],
            )
            .map_err(sql_error)?;
        store.automation_record_account_snapshot(
            "mock:upbit-default",
            AutomationSessionMode::Mock,
            now,
            now,
            &balances,
        )?;
        body(&mut store, &session_id, &balances, &digest)
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

pub(super) fn test_frozen_policy() -> backcraft_contracts::FrozenPolicyRevision {
    let definition = backcraft_contracts::PolicyDefinition {
        schema_version: "1.0".into(),
        name: "automation_store_test_policy".into(),
        description: "synthetic store fixture".into(),
        program: backcraft_contracts::PolicyProgram::Builtin {
            strategy: backcraft_contracts::StrategySpec::S1 {
                state: backcraft_contracts::StateParameters {
                    ema_length: 2,
                    vol_length: 2,
                    k: 0.0,
                },
            },
        },
    };
    let definition_digest = ContentHash::of_value(&definition)
        .expect("synthetic policy definition serializes deterministically");
    backcraft_contracts::FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: backcraft_contracts::PolicyId::new("automation-store-test-policy")
                .expect("synthetic policy id is valid"),
            revision_id: backcraft_contracts::PolicyRevisionId::new(
                "automation-store-test-revision",
            )
            .expect("synthetic revision id is valid"),
            definition_digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: backcraft_contracts::StrategyKind::S1,
        origin: backcraft_contracts::PolicyOrigin::Builtin,
        definition,
    }
}

#[test]
#[allow(clippy::too_many_lines)] // Comprehensive baseline contract test covering missing, blocked, verified, duplicate, idempotent replay, and restart persistence.
fn live_day_baseline_contract_blocks_without_provider_asof_and_rejects_invalid_inputs()
-> Result<(), LabError> {
    use backcraft_contracts::{AutomationBaselineAssetInput, PriceKrw};

    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-live-day-baseline-contract-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let live_identity = format!("live:upbit:{}", "a".repeat(64));
        let other_identity = format!("live:upbit:{}", "b".repeat(64));
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(500_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(50_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 60,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let day1_start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let day1_now = UtcTimestamp::parse_rfc3339("2026-10-14T01:00:00Z")?;
        let session_id = backcraft_contracts::AutomationSessionId::new("live-baseline-session")?;
        let frozen_policy = test_frozen_policy();
        store
            .connection
            .execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                 ) VALUES (?1,'start-live-baseline',?2,'LIVE','RUNNING',1,?3,?4,'KRW-BTC','h1',?5,'{}',?6,?6)",
                params![
                    session_id.as_str(),
                    live_identity,
                    serde_json::to_string(&frozen_policy.reference).map_err(json_error)?,
                    serde_json::to_string(&frozen_policy).map_err(json_error)?,
                    serde_json::to_string(&risk).map_err(json_error)?,
                    day1_start.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;

        // 1. Before any baseline is recorded, status reports missing baseline and blocks admission.
        let initial_status = store.automation_baseline_status(&session_id, None, day1_now)?;
        assert!(initial_status.baseline.is_none());
        assert!(initial_status.admission_blocked);
        assert!(
            initial_status
                .block_reasons
                .iter()
                .any(|reason| reason == "DAILY_START_BASELINE_MISSING")
        );

        // Seed a snapshot on day 1 (observed at 01:00:00Z) with 10,000,000 KRW and 0.1 BTC.
        let day1_balances = vec![
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: Decimal::from(10_000_000),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: Decimal::new(1, 1),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::from(100_000_000),
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ];
        store.automation_record_account_snapshot(
            &live_identity,
            AutomationSessionMode::Live,
            day1_now,
            day1_now,
            &day1_balances,
        )?;

        let valid_assets = vec![
            AutomationBaselineAssetInput {
                currency: "KRW".into(),
                free: AssetQuantity::new(Decimal::from(10_000_000))?,
                locked: AssetQuantity::new(Decimal::ZERO)?,
                valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                mark_price_krw: None,
            },
            AutomationBaselineAssetInput {
                currency: "BTC".into(),
                free: AssetQuantity::new(Decimal::new(1, 1))?,
                locked: AssetQuantity::new(Decimal::ZERO)?,
                valuation_basis: AutomationAssetValuationBasis::OperatorAttestedPrice,
                mark_price_krw: Some(PriceKrw::new(Decimal::from(100_000_000))?),
            },
        ];

        // 2. Reject mismatched account_identity.
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("baseline-wrong-account")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: other_identity,
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: day1_start,
                        source: AutomationBaselineSource::OperatorAttested,
                        assets: valid_assets.clone(),
                        operator_note: None,
                    },
                },
                None,
                None,
                day1_now,
            ),
            Err(LabError::Conflict(msg)) if msg.contains("does not match the session's bound account")
        ));

        // 3. Reject DurableMockVenueSeed on LIVE session.
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("baseline-wrong-source")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: live_identity.clone(),
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: day1_start,
                        source: AutomationBaselineSource::DurableMockVenueSeed,
                        assets: valid_assets.clone(),
                        operator_note: None,
                    },
                },
                None,
                None,
                day1_now,
            ),
            Err(LabError::InvalidConfig(msg)) if msg.contains("DURABLE_MOCK_VENUE_SEED")
        ));

        // 4. Reject non-midnight reference_time_utc.
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("baseline-non-midnight")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: live_identity.clone(),
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: day1_now,
                        source: AutomationBaselineSource::OperatorAttested,
                        assets: valid_assets.clone(),
                        operator_note: None,
                    },
                },
                None,
                None,
                day1_now,
            ),
            Err(LabError::InvalidConfig(msg)) if msg.contains("must equal UTC midnight")
        ));

        // 5. Reject stale or future day_utc relative to current UTC day.
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("baseline-date-2026-10-13")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: live_identity.clone(),
                        day_utc: "2026-10-13".into(),
                        reference_time_utc: UtcTimestamp::parse_rfc3339("2026-10-13T00:00:00Z")?,
                        source: AutomationBaselineSource::OperatorAttested,
                        assets: valid_assets.clone(),
                        operator_note: None,
                    },
                },
                None,
                None,
                day1_now,
            ),
            Err(LabError::Conflict(msg)) if msg.contains("does not match current UTC day")
        ));
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("baseline-date-2026-10-15")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: live_identity.clone(),
                        day_utc: "2026-10-15".into(),
                        reference_time_utc: UtcTimestamp::parse_rfc3339("2026-10-15T00:00:00Z")?,
                        source: AutomationBaselineSource::OperatorAttested,
                        assets: valid_assets.clone(),
                        operator_note: None,
                    },
                },
                None,
                None,
                day1_now,
            ),
            Err(LabError::InvalidConfig(msg)) if msg.contains("in the future")
        ));

        // 6. Reject missing non-zero asset present in exchange snapshot (omitting BTC).
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("baseline-missing-btc")?,
                    session_id: session_id.clone(),
                    expected_sequence: 1,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: live_identity.clone(),
                        day_utc: "2026-10-14".into(),
                        reference_time_utc: day1_start,
                        source: AutomationBaselineSource::OperatorAttested,
                        assets: vec![valid_assets[0].clone()],
                        operator_note: None,
                    },
                },
                None,
                None,
                day1_now,
            ),
            Err(LabError::Conflict(msg)) if msg.contains("missing non-zero exchange asset BTC")
        ));

        // 7. OperatorAttested baseline is durably recorded in BLOCKED_INSUFFICIENT_EVIDENCE state (never admitted for risk).
        let op_input = AutomationAccountDayBaselineInput {
            account_identity: live_identity.clone(),
            day_utc: "2026-10-14".into(),
            reference_time_utc: day1_start,
            source: AutomationBaselineSource::OperatorAttested,
            assets: valid_assets.clone(),
            operator_note: Some("operator mid-day attestation".into()),
        };
        let op_req_id = RequestId::new("baseline-day1-operator")?;
        let recorded = store.automation_write(
            &AutomationSessionWrite::RecordBaseline {
                request_id: op_req_id.clone(),
                session_id: session_id.clone(),
                expected_sequence: 1,
                baseline: op_input.clone(),
            },
            None,
            None,
            day1_now,
        )?;
        assert_eq!(recorded.receipt.outcome, AutomationCommandOutcome::Applied);
        let day1_view = recorded
            .baseline
            .as_ref()
            .expect("baseline view returned on RecordBaseline");
        assert_eq!(
            day1_view.verification_state,
            AutomationBaselineVerificationState::BlockedInsufficientEvidence
        );
        assert!(!day1_view.sufficient_for_risk_admission);
        assert!(
            day1_view
                .block_reasons
                .iter()
                .any(|r| r == "OPERATOR_ATTESTED_BASELINE_REQUIRES_EXCHANGE_VERIFICATION")
        );
        assert!(
            day1_view
                .block_reasons
                .iter()
                .any(|r| r.starts_with("OPERATOR_ATTESTED_VALUATION_INSUFFICIENT:BTC"))
        );
        assert_eq!(
            recorded
                .session
                .account_risk
                .as_ref()
                .and_then(|p| p.risk.daily_loss_used_krw),
            None
        );

        // 8. Replaying the exact same request_id + payload returns Replayed; submitting a second baseline for the same day under a new request_id is rejected with Conflict.
        let replayed = store.automation_write(
            &AutomationSessionWrite::RecordBaseline {
                request_id: op_req_id,
                session_id: session_id.clone(),
                expected_sequence: 1,
                baseline: op_input.clone(),
            },
            None,
            None,
            day1_now,
        )?;
        assert_eq!(replayed.receipt.outcome, AutomationCommandOutcome::Replayed);
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("baseline-day1-duplicate")?,
                    session_id: session_id.clone(),
                    expected_sequence: recorded.session.sequence,
                    baseline: op_input,
                },
                None,
                None,
                day1_now,
            ),
            Err(LabError::Conflict(msg)) if msg.contains("already has a recorded baseline")
        ));

        // 9. Day 2 records a local midnight snapshot. Local timestamps do not prove a provider as-of balance.
        let day2_start = UtcTimestamp::parse_rfc3339("2026-10-15T00:00:00Z")?;
        let day2_now = UtcTimestamp::parse_rfc3339("2026-10-15T01:00:00Z")?;
        store.automation_record_account_snapshot(
            &live_identity,
            AutomationSessionMode::Live,
            day2_start,
            day2_start,
            &day1_balances,
        )?;
        let midnight_candle = completed_market_observation(
            "KRW-BTC",
            "2026-10-14T23:00:00Z",
            "2026-10-15T00:00:00Z",
            Decimal::from(100_000_000),
        )?;
        store
            .connection
            .execute(
                "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                 VALUES (?1,?2,?3,?4,?5,'{}')",
                params![
                    session_id.as_str(),
                    midnight_candle.id.as_str(),
                    midnight_candle.candle.close_time_utc.to_rfc3339(),
                    midnight_candle.content_digest.as_str(),
                    serde_json::to_string(&midnight_candle).map_err(json_error)?,
                ],
            )
            .map_err(sql_error)?;

        // Also record current candle at 01:00:00Z with close = 99,600,000 KRW (0.1 BTC loses 40,000 KRW) and fresh snapshot at 01:00:00Z.
        let hour1_candle = completed_market_observation(
            "KRW-BTC",
            "2026-10-15T00:00:00Z",
            "2026-10-15T01:00:00Z",
            Decimal::from(99_600_000),
        )?;
        store
            .connection
            .execute(
                "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                 VALUES (?1,?2,?3,?4,?5,'{}')",
                params![
                    session_id.as_str(),
                    hour1_candle.id.as_str(),
                    hour1_candle.candle.close_time_utc.to_rfc3339(),
                    hour1_candle.content_digest.as_str(),
                    serde_json::to_string(&hour1_candle).map_err(json_error)?,
                ],
            )
            .map_err(sql_error)?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,last_feed_received_at_utc=?1 WHERE session_id=?2",
                params![day2_now.to_rfc3339(), session_id.as_str()],
            )
            .map_err(sql_error)?;
        store.automation_record_account_snapshot(
            &live_identity,
            AutomationSessionMode::Live,
            day2_now,
            day2_now,
            &day1_balances,
        )?;

        let day2_candidate_input = AutomationAccountDayBaselineInput {
            account_identity: live_identity,
            day_utc: "2026-10-15".into(),
            reference_time_utc: day2_start,
            source: AutomationBaselineSource::ExchangeObservedDayStart,
            assets: vec![
                AutomationBaselineAssetInput {
                    currency: "KRW".into(),
                    free: AssetQuantity::new(Decimal::from(10_000_000))?,
                    locked: AssetQuantity::new(Decimal::ZERO)?,
                    valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                    mark_price_krw: None,
                },
                AutomationBaselineAssetInput {
                    currency: "BTC".into(),
                    free: AssetQuantity::new(Decimal::new(1, 1))?,
                    locked: AssetQuantity::new(Decimal::ZERO)?,
                    valuation_basis: AutomationAssetValuationBasis::FinalizedCandleClose,
                    mark_price_krw: None,
                },
            ],
            operator_note: Some("candidate exchange day-start baseline".into()),
        };
        let blocked_res = store.automation_write(
            &AutomationSessionWrite::RecordBaseline {
                request_id: RequestId::new("baseline-day2-without-provider-asof")?,
                session_id: session_id.clone(),
                expected_sequence: recorded.session.sequence,
                baseline: day2_candidate_input,
            },
            None,
            None,
            day2_now,
        )?;
        let day2_view = blocked_res
            .baseline
            .as_ref()
            .expect("blocked day 2 baseline view");
        assert_eq!(
            day2_view.verification_state,
            AutomationBaselineVerificationState::BlockedInsufficientEvidence
        );
        assert!(!day2_view.sufficient_for_risk_admission);
        assert_eq!(day2_view.total_equity_krw, None);
        assert_eq!(day2_view.exchange_evidence, None);
        assert!(
            day2_view
                .block_reasons
                .iter()
                .any(|reason| reason == "LIVE_PROVIDER_AS_OF_UNAVAILABLE")
        );
        assert_eq!(
            blocked_res
                .session
                .account_risk
                .as_ref()
                .and_then(|p| p.risk.daily_loss_used_krw),
            None
        );

        // 10. Reopen after a simulated process restart and verify the BLOCKED record remains durable.
        drop(store);
        let reopened = Store::open(&root)?;
        let reopened_status =
            reopened.automation_baseline_status(&session_id, Some("2026-10-15"), day2_now)?;
        assert!(
            reopened_status
                .baseline
                .as_ref()
                .is_some_and(|b| !b.sufficient_for_risk_admission)
        );
        assert_eq!(
            reopened_status
                .baseline
                .as_ref()
                .and_then(|b| b.total_equity_krw),
            None
        );
        assert!(reopened_status.admission_blocked);
        let reopened_view = reopened.automation_get_session(&session_id, day2_now)?;
        assert_eq!(
            reopened_view
                .account_risk
                .as_ref()
                .and_then(|p| p.risk.daily_loss_used_krw),
            None
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
#[allow(clippy::too_many_lines)] // Deterministic rollover test covers prior-day fill/fee accounting, external deposit rejection, and late snapshot blocking.
fn live_day_baseline_rollover_preserves_ledger_checks_but_blocks_without_provider_asof()
-> Result<(), LabError> {
    use backcraft_contracts::AutomationBaselineAssetInput;

    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-live-day-baseline-rollover-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).expect("create isolated automation test root");
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let live_identity = format!("live:upbit:{}", "c".repeat(64));
        let risk = AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(10_000_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(10_000_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(500_000))?,
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 60,
            max_feed_age_seconds: 60,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
        };
        let day1_start = UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?;
        let day1_fill_time = UtcTimestamp::parse_rfc3339("2026-10-14T12:00:00Z")?;
        let session_id = backcraft_contracts::AutomationSessionId::new("live-rollover-session")?;
        let frozen_policy = test_frozen_policy();
        store
            .connection
            .execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                 ) VALUES (?1,'start-live-rollover',?2,'LIVE','RUNNING',1,?3,?4,'KRW-BTC','h1',?5,'{}',?6,?6)",
                params![
                    session_id.as_str(),
                    live_identity,
                    serde_json::to_string(&frozen_policy.reference).map_err(json_error)?,
                    serde_json::to_string(&frozen_policy).map_err(json_error)?,
                    serde_json::to_string(&risk).map_err(json_error)?,
                    day1_start.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;

        // Day 1: local exact-midnight timestamps are recorded but cannot verify a LIVE baseline.
        let day1_balances = vec![UpbitAccountBalance {
            currency: "KRW".into(),
            balance: Decimal::from(10_000_000),
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        store.automation_record_account_snapshot(
            &live_identity,
            AutomationSessionMode::Live,
            day1_start,
            day1_start,
            &day1_balances,
        )?;
        let day1_res = store.automation_write(
            &AutomationSessionWrite::RecordBaseline {
                request_id: RequestId::new("rollover-day1-verified")?,
                session_id: session_id.clone(),
                expected_sequence: 1,
                baseline: AutomationAccountDayBaselineInput {
                    account_identity: live_identity.clone(),
                    day_utc: "2026-10-14".into(),
                    reference_time_utc: day1_start,
                    source: AutomationBaselineSource::ExchangeObservedDayStart,
                    assets: vec![AutomationBaselineAssetInput {
                        currency: "KRW".into(),
                        free: AssetQuantity::new(Decimal::from(10_000_000))?,
                        locked: AssetQuantity::new(Decimal::ZERO)?,
                        valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                        mark_price_krw: None,
                    }],
                    operator_note: None,
                },
            },
            None,
            None,
            day1_start,
        )?;
        let day1_baseline = day1_res.baseline.as_ref().expect("day 1 baseline readback");
        assert!(!day1_baseline.sufficient_for_risk_admission);
        assert!(
            day1_baseline
                .block_reasons
                .iter()
                .any(|reason| reason == "LIVE_PROVIDER_AS_OF_UNAVAILABLE")
        );
        let legacy_balances_json = serde_json::to_string(&day1_balances).map_err(json_error)?;
        let legacy_balances_digest = ContentHash::of_value(&day1_balances)?;
        store
            .connection
            .execute(
                "INSERT INTO automation_account_days(\
                     account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,\
                     baseline_balances_json,created_at_utc\
                 ) VALUES (?1,'2026-10-14','10000000',?2,?3,?4)",
                params![
                    live_identity,
                    legacy_balances_digest.as_str(),
                    legacy_balances_json,
                    day1_start.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;

        // Record a terminal FILLED buy order on day 1: bought 0.05 BTC for 5,000,000 KRW + 2,500 KRW fee.
        // Expected balances after fill: KRW = 4,997,500, BTC = 0.05.
        let obs = completed_market_observation(
            "KRW-BTC",
            "2026-10-14T11:00:00Z",
            "2026-10-14T12:00:00Z",
            Decimal::from(100_000_000),
        )?;
        store
            .connection
            .execute(
                "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                 VALUES (?1,?2,?3,?4,?5,'{}')",
                params![
                    session_id.as_str(),
                    obs.id.as_str(),
                    obs.candle.close_time_utc.to_rfc3339(),
                    obs.content_digest.as_str(),
                    serde_json::to_string(&obs).map_err(json_error)?,
                ],
            )
            .map_err(sql_error)?;
        let intent_id = AutomationIntentId::from_seed("rollover-buy-intent");
        store
            .connection
            .execute(
                "INSERT INTO automation_intents(intent_id,session_id,observation_id,decision_time_utc,action,state,evaluation_json,created_at_utc) \
                 VALUES (?1,?2,?3,?4,'BUY','ORDER_RECONCILED','{}',?4)",
                params![
                    intent_id.as_str(),
                    session_id.as_str(),
                    obs.id.as_str(),
                    day1_fill_time.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        let client_id = AutomationOrderIdentifier::from_intent(&intent_id);
        store
            .connection
            .execute(
                "INSERT INTO automation_orders(\
                     client_identifier,intent_id,session_id,account_identity,order_request_json,\
                     rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                     decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                     reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                     locked_amount,locked_currency,trades_count,created_at_utc,updated_at_utc\
                 ) VALUES (?1,?2,?3,?4,'{}','{}','digest','KRW-BTC','BID','FILLED',\
                           '5000000','100000000','5002500','BTC','0','2500','0','0.05','0','2500','0','KRW',1,?5,?5)",
                params![
                    client_id.as_str(),
                    intent_id.as_str(),
                    session_id.as_str(),
                    live_identity,
                    day1_fill_time.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        store
            .connection
            .execute(
                "INSERT INTO automation_fills(\
                     trade_uuid,client_identifier,session_id,market,side,\
                     price_krw,volume,funds_krw,trade_time_utc,source_digest,created_at_utc\
                 ) VALUES ('rollover-trade-1',?1,?2,'KRW-BTC','BID','100000000','0.05','5000000',?3,'digest',?3)",
                params![
                    client_id.as_str(),
                    session_id.as_str(),
                    day1_fill_time.to_rfc3339(),
                ],
            )
            .map_err(sql_error)?;
        store
            .connection
            .execute(
                "INSERT INTO automation_fee_accruals(\
                     client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
                 ) VALUES (?1,1,'2500','2500',?2)",
                params![client_id.as_str(), day1_fill_time.to_rfc3339()],
            )
            .map_err(sql_error)?;

        // Day 2: finalized midnight candle at 2026-10-15T00:00:00Z with close = 100,000,000 KRW.
        let day2_start = UtcTimestamp::parse_rfc3339("2026-10-15T00:00:00Z")?;
        let day2_late = UtcTimestamp::parse_rfc3339("2026-10-15T00:00:05Z")?;
        let midnight_candle = completed_market_observation(
            "KRW-BTC",
            "2026-10-14T23:00:00Z",
            "2026-10-15T00:00:00Z",
            Decimal::from(100_000_000),
        )?;
        store
            .connection
            .execute(
                "INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json) \
                 VALUES (?1,?2,?3,?4,?5,'{}')",
                params![
                    session_id.as_str(),
                    midnight_candle.id.as_str(),
                    midnight_candle.candle.close_time_utc.to_rfc3339(),
                    midnight_candle.content_digest.as_str(),
                    serde_json::to_string(&midnight_candle).map_err(json_error)?,
                ],
            )
            .map_err(sql_error)?;

        // First, simulate an external 100,000 KRW deposit in the snapshot (KRW = 5,097,500 instead of 4,997,500).
        // Both snapshot recording and baseline input reject external deposits without silent auto-correction.
        let diverged_balances = vec![
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: Decimal::from(5_097_500),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: Decimal::new(5, 2),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::from(100_000_000),
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ];
        assert!(matches!(
            store.automation_record_account_snapshot(
                &live_identity,
                AutomationSessionMode::Live,
                day2_late,
                day2_late,
                &diverged_balances,
            ),
            Err(LabError::Conflict(msg)) if msg.contains("manual or unreconciled account divergence for KRW")
        ));

        // Record the exact ledger-consistent snapshot at 00:00:05Z (KRW = 4,997,500, BTC = 0.05).
        // Submitting a baseline with diverged KRW (5,097,500) is also rejected with Conflict.
        let matching_balances = vec![
            UpbitAccountBalance {
                currency: "KRW".into(),
                balance: Decimal::from(4_997_500),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
            UpbitAccountBalance {
                currency: "BTC".into(),
                balance: Decimal::new(5, 2),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::from(100_000_000),
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            },
        ];
        store.automation_record_account_snapshot(
            &live_identity,
            AutomationSessionMode::Live,
            day2_late,
            day2_late,
            &matching_balances,
        )?;
        assert!(matches!(
            store.automation_write(
                &AutomationSessionWrite::RecordBaseline {
                    request_id: RequestId::new("rollover-diverged-deposit")?,
                    session_id: session_id.clone(),
                    expected_sequence: day1_res.session.sequence,
                    baseline: AutomationAccountDayBaselineInput {
                        account_identity: live_identity.clone(),
                        day_utc: "2026-10-15".into(),
                        reference_time_utc: day2_start,
                        source: AutomationBaselineSource::PriorDayVerifiedLedgerRollover,
                        assets: vec![
                            AutomationBaselineAssetInput {
                                currency: "KRW".into(),
                                free: AssetQuantity::new(Decimal::from(5_097_500))?,
                                locked: AssetQuantity::new(Decimal::ZERO)?,
                                valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                                mark_price_krw: None,
                            },
                            AutomationBaselineAssetInput {
                                currency: "BTC".into(),
                                free: AssetQuantity::new(Decimal::new(5, 2))?,
                                locked: AssetQuantity::new(Decimal::ZERO)?,
                                valuation_basis: AutomationAssetValuationBasis::FinalizedCandleClose,
                                mark_price_krw: None,
                            },
                        ],
                        operator_note: None,
                    },
                },
                None,
                None,
                day2_late,
            ),
            Err(LabError::Conflict(msg)) if msg.contains("diverge from exchange snapshot")
        ));
        let rollover_res = store.automation_write(
            &AutomationSessionWrite::RecordBaseline {
                request_id: RequestId::new("rollover-day2-verified")?,
                session_id: session_id.clone(),
                expected_sequence: day1_res.session.sequence,
                baseline: AutomationAccountDayBaselineInput {
                    account_identity: live_identity,
                    day_utc: "2026-10-15".into(),
                    reference_time_utc: day2_start,
                    source: AutomationBaselineSource::PriorDayVerifiedLedgerRollover,
                    assets: vec![
                        AutomationBaselineAssetInput {
                            currency: "KRW".into(),
                            free: AssetQuantity::new(Decimal::from(4_997_500))?,
                            locked: AssetQuantity::new(Decimal::ZERO)?,
                            valuation_basis: AutomationAssetValuationBasis::QuoteCurrencyParity,
                            mark_price_krw: None,
                        },
                        AutomationBaselineAssetInput {
                            currency: "BTC".into(),
                            free: AssetQuantity::new(Decimal::new(5, 2))?,
                            locked: AssetQuantity::new(Decimal::ZERO)?,
                            valuation_basis: AutomationAssetValuationBasis::FinalizedCandleClose,
                            mark_price_krw: None,
                        },
                    ],
                    operator_note: Some("verified rollover from day 1".into()),
                },
            },
            None,
            None,
            day2_late,
        )?;
        let rollover_view = rollover_res
            .baseline
            .as_ref()
            .expect("blocked rollover baseline view");
        assert_eq!(
            rollover_view.verification_state,
            AutomationBaselineVerificationState::BlockedInsufficientEvidence
        );
        assert!(!rollover_view.sufficient_for_risk_admission);
        assert_eq!(rollover_view.total_equity_krw, None);
        assert_eq!(rollover_view.exchange_evidence, None);
        assert!(
            rollover_view
                .block_reasons
                .iter()
                .any(|reason| reason == "LIVE_PROVIDER_AS_OF_UNAVAILABLE")
        );
        assert!(
            rollover_view
                .block_reasons
                .iter()
                .any(|reason| reason == "PRIOR_DAY_VERIFIED_BASELINE_MISSING")
        );
        assert_eq!(
            rollover_res
                .session
                .account_risk
                .as_ref()
                .and_then(|projection| projection.risk.daily_loss_used_krw),
            None
        );
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

fn start_mock_market_session(
    store: &mut Store,
    request_id: &str,
    market_code: &str,
    account_identity: &str,
    risk: &AutomationRiskPolicy,
    now: UtcTimestamp,
) -> Result<backcraft_contracts::AutomationSessionId, LabError> {
    let frozen_policy = test_frozen_policy();
    let start = AutomationSessionWrite::Start {
        request_id: RequestId::new(request_id)?,
        policy_ref: frozen_policy.reference.clone(),
        market: MarketId::parse_upbit(market_code)?,
        decision_interval: backcraft_contracts::CandleInterval::H1,
        mode: AutomationSessionMode::Mock,
        risk: risk.clone(),
        active_from: None,
        active_until: None,
        approval_id: None,
    };
    store.automation_begin_request(&start, Some(account_identity), now)?;
    let response = store.automation_write(
        &start,
        Some(frozen_policy),
        Some(account_identity.to_owned()),
        now,
    )?;
    Ok(response.session.session_id)
}

struct MockOrderLegSpec<'a> {
    mark: Decimal,
    candle_start_utc: &'a str,
    candle_close_utc: &'a str,
    cursor_json: &'a str,
    side_label: &'a str,
    target_weight: f64,
    side: backcraft_contracts::AutomationSide,
    order: AutomationOrderKind,
    requested_notional: QuoteAmount,
    quote_reserve: QuoteAmount,
    asset_reserve: AssetQuantity,
    fee_reserve: QuoteAmount,
    at: UtcTimestamp,
}

fn execute_mock_order_leg(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    market: &MarketId,
    spec: MockOrderLegSpec<'_>,
) -> Result<AssetQuantity, LabError> {
    let balances = store.automation_mock_venue_accounts()?;
    store.automation_record_account_snapshot(
        "mock:upbit-default",
        AutomationSessionMode::Mock,
        spec.at,
        spec.at,
        &balances,
    )?;
    let obs = completed_market_observation(
        market.code().as_str(),
        spec.candle_start_utc,
        spec.candle_close_utc,
        spec.mark,
    )?;
    let intent_id =
        AutomationIntentId::from_seed(&format!("roundtrip:{}:{}", market.code(), spec.side_label));
    let evaluation_json = serde_json::json!({
        "decision_time_utc": spec.candle_close_utc,
        "constrained_target_weight": spec.target_weight,
    });
    store.automation_record_decision(
        session_id,
        &obs,
        spec.cursor_json,
        &intent_id,
        spec.side_label,
        &evaluation_json,
        spec.at,
    )?;
    let fee_rate = Decimal::new(5, 4);
    let rules = VerifiedMarketRules {
        market: market.code(),
        source_mode: AutomationSessionMode::Mock,
        observed_at_utc: spec.at,
        state: "active".into(),
        bid_types: vec!["price".into(), "limit".into()],
        ask_types: vec!["market".into(), "limit".into()],
        bid_fee: fee_rate,
        ask_fee: fee_rate,
        bid_min_total: Decimal::from(5_000),
        ask_min_total: Decimal::from(5_000),
        max_total: Decimal::from(1_000_000_000),
        bid_price_unit: None,
        ask_price_unit: None,
    };
    let request = AutomationOrderRequest {
        client_identifier: AutomationOrderIdentifier::from_intent(&intent_id),
        market: market.clone(),
        side: spec.side,
        order: spec.order,
    };
    store.automation_admit_order(
        AutomationOrderAdmission {
            session_id: session_id.clone(),
            intent_id,
            request: request.clone(),
            decision_mark: backcraft_contracts::PriceKrw::new(spec.mark)?,
            decision_time: obs.candle.close_time_utc,
            requested_notional: spec.requested_notional,
            quote_reserve: spec.quote_reserve,
            asset_currency: market.base.code().to_owned(),
            asset_reserve: spec.asset_reserve,
            fee_reserve: spec.fee_reserve,
            rules: rules.clone(),
            evaluation_json,
        },
        spec.at,
    )?;
    let dispatch =
        store.automation_claim_order_for_send(&request.client_identifier, &rules, spec.at)?;
    let detail =
        store.automation_mock_submit_order(&dispatch.request, dispatch.decision_mark, spec.at)?;
    let view = store.automation_reconcile_order(&detail, spec.at)?;
    assert_eq!(view.state, AutomationOrderState::Filled);
    Ok(view.executed_volume)
}

fn execute_mock_market_buy(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    market: &MarketId,
    buy_mark: Decimal,
    budget_krw: Decimal,
    at: UtcTimestamp,
) -> Result<AssetQuantity, LabError> {
    let fee_rate = Decimal::new(5, 4);
    let buy_notional = QuoteAmount::new(budget_krw)?;
    let buy_fee = QuoteAmount::new(budget_krw * fee_rate)?;
    let held_qty = execute_mock_order_leg(
        store,
        session_id,
        market,
        MockOrderLegSpec {
            mark: buy_mark,
            candle_start_utc: "2026-10-14T00:00:00Z",
            candle_close_utc: "2026-10-14T01:00:00Z",
            cursor_json: r#"{"cursor":1}"#,
            side_label: "BUY",
            target_weight: 0.01,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy {
                budget: buy_notional,
            },
            requested_notional: buy_notional,
            quote_reserve: QuoteAmount::new(budget_krw + buy_fee.get())?,
            asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
            fee_reserve: buy_fee,
            at,
        },
    )?;
    assert!(held_qty.get() > Decimal::ZERO);
    Ok(held_qty)
}

fn execute_mock_market_sell(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    market: &MarketId,
    sell_mark: Decimal,
    held_qty: AssetQuantity,
    at: UtcTimestamp,
) -> Result<(), LabError> {
    let fee_rate = Decimal::new(5, 4);
    let sell_notional = QuoteAmount::new(held_qty.get() * sell_mark)?;
    let sell_fee = QuoteAmount::new(sell_notional.get() * fee_rate)?;
    execute_mock_order_leg(
        store,
        session_id,
        market,
        MockOrderLegSpec {
            mark: sell_mark,
            candle_start_utc: "2026-10-14T01:00:00Z",
            candle_close_utc: "2026-10-14T02:00:00Z",
            cursor_json: r#"{"cursor":2}"#,
            side_label: "SELL",
            target_weight: 0.0,
            side: backcraft_contracts::AutomationSide::Ask,
            order: AutomationOrderKind::MarketSell { volume: held_qty },
            requested_notional: sell_notional,
            quote_reserve: QuoteAmount::new(Decimal::ZERO)?,
            asset_reserve: held_qty,
            fee_reserve: sell_fee,
            at,
        },
    )?;
    Ok(())
}

fn assert_mock_currency_balance(
    balances: &[UpbitAccountBalance],
    currency: &str,
    expected: Decimal,
) -> Result<(), LabError> {
    let row = balances
        .iter()
        .find(|b| b.currency == currency)
        .ok_or_else(|| {
            LabError::DataCorrupt(format!("{currency} balance missing or not upserted"))
        })?;
    assert_eq!(row.balance, expected);
    Ok(())
}

fn altcoin_mock_risk_policy() -> Result<AutomationRiskPolicy, LabError> {
    Ok(AutomationRiskPolicy {
        max_order_notional_krw: QuoteAmount::new(Decimal::from(500_000))?,
        max_daily_notional_krw: QuoteAmount::new(Decimal::from(2_000_000))?,
        max_asset_exposure_krw: QuoteAmount::new(Decimal::from(500_000))?,
        max_daily_loss_krw: QuoteAmount::new(Decimal::from(200_000))?,
        max_orders_per_interval: 4,
        max_feed_age_seconds: 3_600,
        ..baseline_test_risk_policy()?
    })
}

fn record_mock_venue_seed_baseline(
    store: &mut Store,
    session_id: &backcraft_contracts::AutomationSessionId,
    now: UtcTimestamp,
) -> Result<(), LabError> {
    let initial_balances = store.automation_mock_venue_accounts()?;
    store.automation_write(
        &AutomationSessionWrite::RecordBaseline {
            request_id: RequestId::new("record-altcoin-mock-baseline")?,
            session_id: session_id.clone(),
            expected_sequence: 1,
            baseline: AutomationAccountDayBaselineInput {
                account_identity: "mock:upbit-default".into(),
                day_utc: "2026-10-14".into(),
                reference_time_utc: UtcTimestamp::parse_rfc3339("2026-10-14T00:00:00Z")?,
                source: AutomationBaselineSource::DurableMockVenueSeed,
                assets: mock_baseline_assets(&initial_balances)?,
                operator_note: None,
            },
        },
        None,
        None,
        now,
    )?;
    Ok(())
}

#[test]
fn mock_altcoin_automation_buy_and_sell_on_sol_and_pepe_settle_cleanly() -> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-altcoin-mock-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).map_err(|err| LabError::Internal(err.to_string()))?;
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let t0 = UtcTimestamp::parse_rfc3339("2026-10-14T00:30:00Z")?;
        store.automation_seed_mock_venue(t0)?;
        let risk = altcoin_mock_risk_policy()?;

        let sol_market = MarketId::parse_upbit("KRW-SOL")?;
        let pepe_market = MarketId::parse_upbit("KRW-PEPE")?;
        let sol_session = start_mock_market_session(
            &mut store,
            "start-sol-mock",
            "KRW-SOL",
            "mock:upbit-default",
            &risk,
            t0,
        )?;
        record_mock_venue_seed_baseline(&mut store, &sol_session, t0)?;
        let pepe_session = start_mock_market_session(
            &mut store,
            "start-pepe-mock",
            "KRW-PEPE",
            "mock:upbit-default",
            &risk,
            t0,
        )?;
        let t_sol_buy = UtcTimestamp::parse_rfc3339("2026-10-14T01:00:01Z")?;
        let t_pepe_buy = UtcTimestamp::parse_rfc3339("2026-10-14T01:00:02Z")?;
        let t_sol_sell = UtcTimestamp::parse_rfc3339("2026-10-14T02:00:01Z")?;
        let t_pepe_sell = UtcTimestamp::parse_rfc3339("2026-10-14T02:00:02Z")?;

        // Concurrent buys across KRW-SOL (0.5 SOL @ 200,000, fee 50) and sub-1 KRW PEPE (4,000,000 @ 0.025, fee 50).
        let sol_qty = execute_mock_market_buy(
            &mut store,
            &sol_session,
            &sol_market,
            Decimal::from(200_000),
            Decimal::from(100_000),
            t_sol_buy,
        )?;
        let sub_krw = Decimal::new(25, 3);
        let pepe_qty = execute_mock_market_buy(
            &mut store,
            &pepe_session,
            &pepe_market,
            sub_krw,
            Decimal::from(100_000),
            t_pepe_buy,
        )?;
        execute_mock_market_sell(
            &mut store,
            &sol_session,
            &sol_market,
            Decimal::from(220_000),
            sol_qty,
            t_sol_sell,
        )?;
        execute_mock_market_sell(
            &mut store,
            &pepe_session,
            &pepe_market,
            sub_krw,
            pepe_qty,
            t_pepe_sell,
        )?;

        let final_balances = store.automation_mock_venue_accounts()?;
        // 10,000,000 - 100,050 + 109,945 - 100,050 + 99,950 = 10,009,795 KRW
        assert_mock_currency_balance(&final_balances, "KRW", Decimal::from(10_009_795))?;
        assert_mock_currency_balance(&final_balances, "SOL", Decimal::ZERO)?;
        assert_mock_currency_balance(&final_balances, "PEPE", Decimal::ZERO)?;
        let t_check = UtcTimestamp::parse_rfc3339("2026-10-14T02:00:05Z")?;
        validate_account_balance_ledger(
            &store.connection,
            "mock:upbit-default",
            t_check,
            &final_balances,
        )?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}

#[test]
fn five_distinct_krw_sessions_run_concurrently_and_duplicate_or_cap_fails_closed()
-> Result<(), LabError> {
    let root = std::env::temp_dir().join(format!(
        "sky-backcraft-automation-multi-market-{}-{}",
        std::process::id(),
        TEST_ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&root).map_err(|err| LabError::Internal(err.to_string()))?;
    let result = (|| -> Result<(), LabError> {
        let mut store = Store::open(&root)?;
        let t0 = UtcTimestamp::parse_rfc3339("2026-10-14T02:30:00Z")?;
        store.automation_seed_mock_venue(t0)?;
        let risk = baseline_test_risk_policy()?;

        for (idx, market) in ["KRW-BTC", "KRW-ETH", "KRW-XRP", "KRW-SOL", "KRW-DOGE"]
            .into_iter()
            .enumerate()
        {
            let sid = start_mock_market_session(
                &mut store,
                &format!("multi-5-{idx}"),
                market,
                "mock:upbit-default",
                &risk,
                t0,
            )?;
            let view = store.automation_get_session(&sid, t0)?;
            assert_eq!(view.market.code(), market);
            assert_eq!(view.state, AutomationSessionState::Running);
        }

        // Duplicate active KRW-SOL on same account fails closed with Conflict.
        let dup_err = start_mock_market_session(
            &mut store,
            "multi-dup-sol",
            "KRW-SOL",
            "mock:upbit-default",
            &risk,
            t0,
        );
        assert!(matches!(dup_err, Err(LabError::Conflict(ref msg)) if msg.contains("KRW-SOL")));

        // Fill remaining capacity up to MAX_AUTOMATION_SESSIONS (20), then 21st rejects cleanly.
        let extra_markets = [
            "KRW-ADA",
            "KRW-AVAX",
            "KRW-DOT",
            "KRW-LINK",
            "KRW-MATIC",
            "KRW-NEAR",
            "KRW-ATOM",
            "KRW-SUI",
            "KRW-APT",
            "KRW-ARB",
            "KRW-OP",
            "KRW-PEPE",
            "KRW-SHIB",
            "KRW-TRX",
            "KRW-BCH",
        ];
        for (idx, market) in extra_markets.into_iter().enumerate() {
            start_mock_market_session(
                &mut store,
                &format!("multi-cap-{idx}"),
                market,
                "mock:upbit-default",
                &risk,
                t0,
            )?;
        }
        let cap_err = start_mock_market_session(
            &mut store,
            "multi-cap-21",
            "KRW-ETC",
            "mock:upbit-default",
            &risk,
            t0,
        );
        assert!(matches!(
            cap_err,
            Err(LabError::CapacityExceeded(ref msg)) if msg.contains("20")
        ));
        Ok(())
    })();
    let _ = fs::remove_dir_all(&root);
    result
}
