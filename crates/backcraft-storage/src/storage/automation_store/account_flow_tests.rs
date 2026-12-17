use super::capital_allocation_tests::before_allocation_was_required;
use super::tests::{
    baseline_test_risk_policy, completed_market_observation, insert_test_candle,
    seed_live_automation_session,
};
use super::*;
use backcraft_contracts::{
    ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION, AutomationAccountAssetDelta,
    AutomationAccountFlowAffectedSession, AutomationAccountFlowSessionPreview,
    AutomationAutoAcknowledgedDeposit, AutomationExternalAccountFlowProjection,
    AutomationPositionReleaseRequest, AutomationRequestReadbackState, AutomationSessionId,
    AutomationUnexplainedAccountFlow, RefusalReasonCode, SignedAmount,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static ROOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const POLICY: LiveExecutionPolicy = LiveExecutionPolicy::OperatorEnabled;

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One LIVE account whose activation reference was captured at `start`.
struct Fixture {
    store: Store,
    account: String,
    session: AutomationSessionId,
    start: UtcTimestamp,
    root: TempRoot,
}

fn krw(amount: i64) -> UpbitAccountBalance {
    coin("KRW", amount)
}

fn coin(currency: &str, amount: i64) -> UpbitAccountBalance {
    UpbitAccountBalance {
        currency: currency.into(),
        balance: Decimal::from(amount),
        locked: Decimal::ZERO,
        avg_buy_price: Decimal::ZERO,
        avg_buy_price_modified: false,
        unit_currency: "KRW".into(),
    }
}

/// `balance` with 1 of it locked, as a pending withdrawal or an order placed
/// outside the app locks it. A lock bars the server's automatic
/// acknowledgement, so a deposit read with one fences and waits for the
/// operator, as every deposit did before.
fn locked(balance: UpbitAccountBalance) -> UpbitAccountBalance {
    UpbitAccountBalance {
        balance: balance.balance - Decimal::ONE,
        locked: balance.locked + Decimal::ONE,
        ..balance
    }
}

fn amount(text: &str) -> Result<SignedAmount, LabError> {
    SignedAmount::new(
        Decimal::from_str_exact(text)
            .map_err(|error| LabError::ContractParse(error.to_string()))?,
    )
}

impl Fixture {
    /// `btc_mark` seeds a finalized KRW-BTC mark at `start` before the reference
    /// read; without it a held coin leaves the reference `PENDING_MARKS`.
    fn new(
        name: &str,
        reference_balances: &[UpbitAccountBalance],
        btc_mark: Option<i64>,
    ) -> Result<Self, LabError> {
        let mut fixture = Self::without_reference(name, btc_mark)?;
        fixture.record(0, reference_balances)?;
        Ok(fixture)
    }

    /// A RUNNING LIVE session whose account has never been read.
    fn without_reference(name: &str, btc_mark: Option<i64>) -> Result<Self, LabError> {
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-account-flow-{name}-{}-{}",
            std::process::id(),
            ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).map_err(|error| LabError::Internal(error.to_string()))?;
        let root = TempRoot(root);
        let mut store = Store::open(&root.0)?;
        let account = format!("live:upbit:{}", "a".repeat(64));
        let start = UtcTimestamp::parse_rfc3339("2026-10-15T12:00:00Z")?;
        store.apply_trading_control(
            backcraft_upbit::upbit::control::TradingControlAction::Start,
            "account-flow-control-start",
            0,
            backcraft_upbit::upbit::control::ControlDecisionContext {
                live_trading_enabled: true,
                approval_valid: true,
            },
            &start.to_rfc3339(),
        )?;
        let mut risk = baseline_test_risk_policy()?;
        risk.activation_loss_limit_krw = Some(QuoteAmount::new(Decimal::from(50_000))?);
        // A LIVE entry needs a hard stop and the entry book guard.
        risk.hard_stop_loss_bps = Some(500);
        risk.max_orderbook_age_seconds = Some(5);
        risk.max_spread_bps = Some(30);
        risk.max_estimated_slippage_bps = Some(30);
        let session = seed_live_automation_session(
            &mut store,
            "account-flow-session",
            &account,
            &risk,
            start,
        )?;
        store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,\
                 last_feed_received_at_utc=?1 WHERE session_id=?2",
                params![start.to_rfc3339(), session.as_str()],
            )
            .map_err(sql_error)?;
        if let Some(mark) = btc_mark {
            let observation = completed_market_observation(
                "KRW-BTC",
                "2026-10-15T11:00:00Z",
                "2026-10-15T12:00:00Z",
                Decimal::from(mark),
            )?;
            insert_test_candle(&mut store, &session, &observation)?;
        }
        Ok(Self {
            store,
            account,
            session,
            start,
            root,
        })
    }

    fn at(&self, seconds: i64) -> UtcTimestamp {
        UtcTimestamp(self.start.0 + chrono::Duration::seconds(seconds))
    }

    fn record(&mut self, seconds: i64, balances: &[UpbitAccountBalance]) -> Result<(), LabError> {
        let at = self.at(seconds);
        let account = self.account.clone();
        self.store.automation_record_account_snapshot_with_policy(
            &account,
            AutomationSessionMode::Live,
            at,
            at,
            balances,
            POLICY,
        )
    }

    /// A read requested and answered at `seconds`, under the comparability
    /// rule.
    fn read(
        &mut self,
        seconds: i64,
        balances: &[UpbitAccountBalance],
    ) -> Result<AccountReadOutcome, LabError> {
        self.read_requested(seconds, seconds, balances, false)
    }

    /// As [`Self::read`], taken after the in-flight own orders were read back.
    fn read_after_readback(
        &mut self,
        seconds: i64,
        balances: &[UpbitAccountBalance],
    ) -> Result<AccountReadOutcome, LabError> {
        self.read_requested(seconds, seconds, balances, true)
    }

    /// A read requested at `requested` and answered at `seconds`.
    fn read_requested(
        &mut self,
        requested: i64,
        seconds: i64,
        balances: &[UpbitAccountBalance],
        own_orders_read_back: bool,
    ) -> Result<AccountReadOutcome, LabError> {
        let at = self.at(seconds);
        let account = self.account.clone();
        self.store.automation_record_account_read_with_policy(
            &AccountReadRequest {
                account_identity: &account,
                mode: AutomationSessionMode::Live,
                requested_at: self.at(requested),
                observed_at: at,
                received_at: at,
                balances,
                own_orders_read_back,
            },
            POLICY,
        )
    }

    /// Admit an entry and mark it sent with no final venue state yet.
    fn order_in_flight(&mut self, seconds: i64, seed: &str) -> Result<(), LabError> {
        self.order_in_state(seconds, seed, "OPEN")
    }

    /// Admit an entry and move it to `state`.
    fn order_in_state(&mut self, seconds: i64, seed: &str, state: &str) -> Result<(), LabError> {
        let order = self.admit_entry(seconds, seed)?;
        self.store
            .connection
            .execute(
                "UPDATE automation_orders SET state=?1 WHERE client_identifier=?2",
                params![state, order.client_identifier.as_str()],
            )
            .map_err(sql_error)?;
        Ok(())
    }

    fn view(&self, seconds: i64) -> Result<AutomationSessionView, LabError> {
        self.store
            .automation_get_session_with_policy(&self.session, self.at(seconds), POLICY)
    }

    fn risk(
        &self,
        seconds: i64,
    ) -> Result<backcraft_contracts::AutomationAccountRiskProjection, LabError> {
        self.view(seconds)?
            .account_risk
            .ok_or_else(|| LabError::DataCorrupt("LIVE risk projection missing".into()))
    }

    fn flow(&self, seconds: i64) -> Result<AutomationExternalAccountFlowProjection, LabError> {
        self.risk(seconds)?
            .external_account_flow
            .ok_or_else(|| LabError::DataCorrupt("external account flow projection missing".into()))
    }

    fn write(
        &self,
        request_id: &str,
        expected_sequence: u64,
        delta: &str,
        confirmation: &str,
    ) -> Result<AutomationSessionWrite, LabError> {
        Ok(AutomationSessionWrite::AcknowledgeAccountFlow {
            request_id: RequestId::new(request_id)?,
            session_id: self.session.clone(),
            expected_sequence,
            expected_delta_krw: amount(delta)?,
            confirmation: confirmation.into(),
            expected_asset_deltas: Vec::new(),
        })
    }

    fn acknowledge_write(
        &mut self,
        write: &AutomationSessionWrite,
        seconds: i64,
        balances: &[UpbitAccountBalance],
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let at = self.at(seconds);
        self.store
            .automation_acknowledge_account_flow_with_policy(write, at, balances, POLICY)
    }

    fn acknowledge(
        &mut self,
        request_id: &str,
        seconds: i64,
        delta: &str,
        balances: &[UpbitAccountBalance],
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let sequence = self.view(seconds)?.sequence;
        let write = self.write(
            request_id,
            sequence,
            delta,
            ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
        )?;
        self.acknowledge_write(&write, seconds, balances)
    }

    /// As [`Self::acknowledge`], naming non-KRW differences as `(currency, delta)`.
    fn acknowledge_assets(
        &mut self,
        request_id: &str,
        seconds: i64,
        delta: &str,
        assets: &[(&str, &str)],
        balances: &[UpbitAccountBalance],
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let write = self.asset_write(request_id, seconds, delta, assets)?;
        self.acknowledge_write(&write, seconds, balances)
    }

    fn asset_write(
        &self,
        request_id: &str,
        seconds: i64,
        delta: &str,
        assets: &[(&str, &str)],
    ) -> Result<AutomationSessionWrite, LabError> {
        let sequence = self.view(seconds)?.sequence;
        Ok(AutomationSessionWrite::AcknowledgeAccountFlow {
            request_id: RequestId::new(request_id)?,
            session_id: self.session.clone(),
            expected_sequence: sequence,
            expected_delta_krw: amount(delta)?,
            confirmation: ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION.into(),
            expected_asset_deltas: assets
                .iter()
                .map(|(currency, delta)| {
                    Ok(AutomationAccountAssetDelta {
                        currency: (*currency).into(),
                        delta: amount(delta)?,
                    })
                })
                .collect::<Result<_, LabError>>()?,
        })
    }

    fn count(&self, sql: &str) -> Result<i64, LabError> {
        self.store
            .connection
            .query_row(sql, [], |row| row.get(0))
            .map_err(sql_error)
    }

    fn request_state(&self, request_id: &str) -> Result<AutomationRequestReadbackState, LabError> {
        Ok(self
            .store
            .automation_readback_request(&RequestId::new(request_id)?)?
            .state)
    }

    /// Record a BUY decision on the completed 11:00-12:00 candle and admit it,
    /// as the unallocated session could before a LIVE BUY needed an allocation.
    fn admit_entry(&mut self, seconds: i64, seed: &str) -> Result<AutomationOrderView, LabError> {
        let now = self.at(seconds);
        self.store
            .connection
            .execute(
                "UPDATE automation_sessions SET last_finalized_candle_at_utc=?1,\
                 last_feed_received_at_utc=?2 WHERE session_id=?3",
                params![
                    "2026-10-15T11:00:00Z",
                    now.to_rfc3339(),
                    self.session.as_str()
                ],
            )
            .map_err(sql_error)?;
        let observation = completed_market_observation(
            "KRW-BTC",
            "2026-10-15T11:00:00Z",
            "2026-10-15T12:00:00Z",
            Decimal::from(10),
        )?;
        let intent_id = AutomationIntentId::from_seed(seed);
        let evaluation = serde_json::json!({
            "decision_time_utc": observation.candle.close_time_utc.to_rfc3339(),
            "constrained_target_weight": 0.001
        });
        self.store.automation_record_decision(
            &self.session,
            &observation,
            r#"{"cursor":1}"#,
            &intent_id,
            "BUY",
            &evaluation,
            now,
        )?;
        let request = AutomationOrderRequest {
            client_identifier: AutomationOrderIdentifier::from_intent(&intent_id),
            market: MarketId::parse_upbit("KRW-BTC")?,
            side: backcraft_contracts::AutomationSide::Bid,
            order: AutomationOrderKind::MarketBuy {
                budget: QuoteAmount::new(Decimal::from(5_000))?,
            },
        };
        let admission = AutomationOrderAdmission {
            session_id: self.session.clone(),
            intent_id,
            request,
            decision_mark: backcraft_contracts::PriceKrw::new(Decimal::from(10))?,
            decision_time: observation.candle.close_time_utc,
            requested_notional: QuoteAmount::new(Decimal::from(5_000))?,
            quote_reserve: QuoteAmount::new(Decimal::new(50_025, 1))?,
            asset_currency: "BTC".into(),
            asset_reserve: AssetQuantity::new(Decimal::ZERO)?,
            fee_reserve: QuoteAmount::new(Decimal::new(25, 1))?,
            rules: VerifiedMarketRules {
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
            },
            evaluation_json: evaluation,
        };
        let (account, session) = (self.account.clone(), self.session.clone());
        before_allocation_was_required(&mut self.store, &account, &session, now, |store| {
            store.automation_admit_order_with_policy(admission, now, POLICY)
        })
    }
}

/// A classified refusal read as the plain error of its category, so a test
/// can assert the category and message the refusal displays as.
fn plain<T>(result: Result<T, LabError>) -> Result<T, LabError> {
    result.map_err(|error| match error.refusal() {
        Some(refusal) => refusal.as_category_error(),
        None => error,
    })
}

fn conflict_mentions(result: Result<AutomationSessionCommandResponse, LabError>, needles: &[&str]) {
    match plain(result) {
        Err(LabError::Conflict(reason)) => {
            for needle in needles {
                assert!(
                    reason.contains(needle),
                    "{reason} does not mention {needle}"
                );
            }
        }
        other => panic!("expected a conflict mentioning {needles:?}, got {other:?}"),
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one account journey proves fence, refusal, acknowledgement, replay, settlement to PAUSED, resume and entry admission"
)]
fn acknowledged_deposit_reconciles_to_paused_and_admits_entry_only_after_explicit_resume()
-> Result<(), LabError> {
    let mut fixture = Fixture::new("deposit", &[krw(100_000)], None)?;
    let deposited = [krw(150_000)];
    assert!(matches!(
        fixture.record(10, &deposited),
        Err(LabError::BlockedEvidence(reason)) if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")
    ));
    let fenced = fixture.view(10)?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    let flow = fixture.flow(10)?;
    assert_eq!(flow.acknowledged_flow_krw, amount("0")?);
    assert_eq!(flow.adjusted_reference_equity_krw, Some(amount("100000")?));
    let unexplained = flow
        .unexplained
        .ok_or_else(|| LabError::DataCorrupt("deposit must be unexplained".into()))?;
    assert_eq!(unexplained.differing_currencies, vec!["KRW".to_owned()]);
    assert_eq!(unexplained.delta_krw, Some(amount("50000")?));
    assert!(
        unexplained.acknowledgeable,
        "{:?}",
        unexplained.blocked_reasons
    );

    // A wrong amount or confirmation is refused durably and changes nothing.
    let snapshots_before = fixture.count("SELECT COUNT(*) FROM automation_account_snapshots")?;
    conflict_mentions(
        fixture.acknowledge("ack-wrong-delta", 20, "40000", &deposited),
        &["40000", "50000"],
    );
    assert_eq!(
        fixture.request_state("ack-wrong-delta")?,
        AutomationRequestReadbackState::Rejected
    );
    let unconfirmed = fixture.write("ack-unconfirmed", fenced.sequence, "50000", "yes")?;
    assert!(matches!(
        plain(fixture.acknowledge_write(&unconfirmed, 20, &deposited)),
        Err(LabError::InvalidConfig(reason)) if reason.contains(ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION)
    ));
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_account_snapshots")?,
        snapshots_before
    );
    assert_eq!(
        fixture.view(20)?.state,
        AutomationSessionState::NeedsReconciliation
    );

    let write = fixture.write(
        "ack-deposit",
        fenced.sequence,
        "50000",
        ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
    )?;
    let applied = fixture.acknowledge_write(&write, 20, &deposited)?;
    assert_eq!(applied.receipt.outcome, AutomationCommandOutcome::Applied);
    assert_eq!(
        applied.receipt.action,
        AutomationAction::AcknowledgeAccountFlow
    );
    assert_eq!(applied.session.state, AutomationSessionState::Paused);
    assert_eq!(applied.session.recovery_reason, None);
    assert_eq!(applied.receipt.sequence, applied.session.sequence);
    let acknowledgement = applied
        .account_flow_acknowledgement
        .clone()
        .ok_or_else(|| LabError::DataCorrupt("acknowledgement receipt missing".into()))?;
    assert_eq!(acknowledgement.amount_krw, amount("50000")?);
    assert_eq!(acknowledgement.currency, "KRW");
    assert_eq!(acknowledgement.acknowledged_at_utc, fixture.at(20));

    // Exact replay returns the original receipt; a changed payload conflicts.
    let replayed = fixture.acknowledge_write(&write, 25, &deposited)?;
    assert_eq!(replayed.receipt.outcome, AutomationCommandOutcome::Replayed);
    assert_eq!(replayed.account_flow_acknowledgement, Some(acknowledgement));
    let changed = fixture.write(
        "ack-deposit",
        fenced.sequence,
        "50001",
        ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
    )?;
    conflict_mentions(
        fixture.acknowledge_write(&changed, 25, &deposited),
        &["ack-deposit"],
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_account_flow_acknowledgements")?,
        1
    );
    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM automation_session_events WHERE kind='BASELINE_RECORDED' \
             AND json_extract(detail_json,'$.reason')='EXTERNAL_ACCOUNT_FLOW_ACKNOWLEDGED'"
        )?,
        1
    );
    let reference = load_live_activation_reference(&fixture.store.connection, &fixture.account)?
        .ok_or_else(|| LabError::DataCorrupt("activation reference disappeared".into()))?;
    assert_eq!(reference.view.reference_observed_at_utc, fixture.start);
    assert_eq!(
        reference.view.reference_equity_krw,
        Some(QuoteAmount::new(Decimal::from(100_000))?)
    );
    let flow = fixture.flow(20)?;
    assert_eq!(flow.acknowledged_flow_krw, amount("50000")?);
    assert_eq!(flow.acknowledgement_count, 1);
    assert_eq!(flow.adjusted_reference_equity_krw, Some(amount("150000")?));
    assert_eq!(flow.unexplained, None);
    assert_eq!(
        fixture.risk(20)?.effective_loss.used_krw,
        Some(QuoteAmount::new(Decimal::ZERO)?)
    );

    // Nothing resumed on its own; entry is admitted only after explicit resume.
    let resume = AutomationSessionWrite::Resume {
        request_id: RequestId::new("resume-after-acknowledged-deposit")?,
        session_id: fixture.session.clone(),
        expected_sequence: applied.session.sequence,
    };
    let resume_at = fixture.at(30);
    fixture
        .store
        .automation_begin_request(&resume, None, resume_at)?;
    let resumed = fixture
        .store
        .automation_write_with_policy(&resume, None, None, resume_at, POLICY)?;
    assert_eq!(resumed.session.state, AutomationSessionState::Running);
    let entry = fixture.admit_entry(30, "entry-after-acknowledged-deposit")?;
    assert_eq!(entry.state, AutomationOrderState::Reserved);

    // The acknowledgement table is append-only.
    assert!(
        fixture
            .store
            .connection
            .execute(
                "UPDATE automation_account_flow_acknowledgements SET amount_krw='1'",
                [],
            )
            .is_err()
    );
    assert!(
        fixture
            .store
            .connection
            .execute("DELETE FROM automation_account_flow_acknowledgements", [])
            .is_err()
    );
    Ok(())
}

#[test]
fn acknowledged_deposit_moves_the_activation_loss_reference() -> Result<(), LabError> {
    // Reference: 100,000 KRW + 10 BTC at 10,000 = 200,000 KRW.
    let mut fixture = Fixture::new("loss", &[coin("BTC", 10), krw(100_000)], Some(10_000))?;
    let deposited = [coin("BTC", 10), krw(150_000)];
    assert!(fixture.record(10, &deposited).is_err());
    fixture.acknowledge("ack-loss-deposit", 20, "50000", &deposited)?;
    assert_eq!(
        fixture.flow(20)?.adjusted_reference_equity_krw,
        Some(amount("250000")?)
    );

    // BTC halves an hour later: equity 150,000 + 50,000 = 200,000 equals the
    // unadjusted reference, yet it is 50,000 (the limit) below the adjusted one.
    let observation = completed_market_observation(
        "KRW-BTC",
        "2026-10-15T12:00:00Z",
        "2026-10-15T13:00:00Z",
        Decimal::from(5_000),
    )?;
    let session = fixture.session.clone();
    insert_test_candle(&mut fixture.store, &session, &observation)?;
    fixture.record(3_600, &deposited)?;
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET last_feed_received_at_utc=?1 WHERE session_id=?2",
            params![fixture.at(3_600).to_rfc3339(), session.as_str()],
        )
        .map_err(sql_error)?;
    let risk = fixture.risk(3_600)?;
    assert_eq!(
        risk.activation_reference
            .as_ref()
            .and_then(|reference| reference.reference_equity_krw),
        Some(QuoteAmount::new(Decimal::from(200_000))?)
    );
    assert_eq!(
        risk.effective_loss.used_krw,
        Some(QuoteAmount::new(Decimal::from(50_000))?)
    );
    assert!(risk.effective_loss.admission_blocked);
    assert!(
        risk.effective_loss
            .block_reasons
            .iter()
            .any(|reason| reason == "LIVE_ACTIVATION_LOSS_LIMIT_REACHED")
    );
    Ok(())
}

#[test]
fn acknowledged_withdrawal_leaves_flat_equity_without_loss() -> Result<(), LabError> {
    let mut fixture = Fixture::new("withdrawal", &[krw(100_000)], None)?;
    let withdrawn = [krw(70_000)];
    assert!(fixture.record(10, &withdrawn).is_err());
    assert_eq!(
        fixture
            .flow(10)?
            .unexplained
            .and_then(|unexplained| unexplained.delta_krw),
        Some(amount("-30000")?)
    );
    fixture.acknowledge("ack-withdrawal", 20, "-30000", &withdrawn)?;
    fixture.record(30, &withdrawn)?;
    let risk = fixture.risk(30)?;
    assert_eq!(
        risk.effective_loss.used_krw,
        Some(QuoteAmount::new(Decimal::ZERO)?)
    );
    assert!(!risk.effective_loss.admission_blocked);
    let flow = risk
        .external_account_flow
        .ok_or_else(|| LabError::DataCorrupt("flow projection missing".into()))?;
    assert_eq!(flow.acknowledged_flow_krw, amount("-30000")?);
    assert_eq!(flow.adjusted_reference_equity_krw, Some(amount("70000")?));
    Ok(())
}

/// The owner sold one BTC of their own (no session holds BTC): refused until
/// the request names the coin difference, then the coin and its cash are
/// acknowledged together and the loss reference moves by their mark value.
#[test]
fn an_own_coin_sale_is_acknowledged_only_when_named_and_moves_the_reference_at_mark()
-> Result<(), LabError> {
    let mut fixture = Fixture::new("non-krw", &[coin("BTC", 10), krw(100_000)], Some(10_000))?;
    conflict_mentions(
        fixture.acknowledge("ack-nothing", 10, "1", &[coin("BTC", 10), krw(100_000)]),
        &["NO_KRW_DIFFERENCE"],
    );
    let coin_moved = [coin("BTC", 9), krw(150_000)];
    assert!(fixture.record(20, &coin_moved).is_err());
    let unexplained = fixture
        .flow(20)?
        .unexplained
        .ok_or_else(|| LabError::DataCorrupt("divergence must be unexplained".into()))?;
    assert!(
        unexplained.acknowledgeable,
        "{:?}",
        unexplained.blocked_reasons
    );
    assert_eq!(
        unexplained.asset_deltas,
        vec![AutomationAccountAssetDelta {
            currency: "BTC".into(),
            delta: amount("-1")?,
        }]
    );
    conflict_mentions(
        fixture.acknowledge("ack-coin-moved", 22, "50000", &coin_moved),
        &["NON_KRW_CURRENCY_DIFFERS", "BTC"],
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_account_flow_acknowledgements")?,
        0
    );
    assert_eq!(
        fixture.view(22)?.state,
        AutomationSessionState::NeedsReconciliation
    );

    let applied =
        fixture.acknowledge_assets("ack-coin-named", 25, "50000", &[("BTC", "-1")], &coin_moved)?;
    assert_eq!(applied.session.state, AutomationSessionState::Paused);
    let flows = applied
        .account_flow_acknowledgement
        .map(|acknowledgement| acknowledgement.asset_flows)
        .unwrap_or_default();
    assert_eq!(flows.len(), 1);
    assert_eq!(flows[0].value_krw, amount("-10000")?);
    fixture.record(30, &coin_moved)?;
    let risk = fixture.risk(30)?;
    let flow = risk
        .external_account_flow
        .ok_or_else(|| LabError::DataCorrupt("flow projection missing".into()))?;
    // 200,000 + 50,000 cash - 10,000 coin at mark: equity 240,000, no loss.
    assert_eq!(flow.adjusted_reference_equity_krw, Some(amount("240000")?));
    assert_eq!(flow.acknowledgement_count, 1);
    assert_eq!(
        risk.effective_loss.used_krw,
        Some(QuoteAmount::new(Decimal::ZERO)?)
    );
    Ok(())
}

/// A coin bought outside the app (KRW out, BTC in, no session position in
/// BTC) is explained by one preview and one acknowledgement; a stale preview
/// is refused, and the loss reference is not loosened by the coin's value.
#[test]
fn a_coin_bought_outside_the_app_is_acknowledged_with_its_cost_in_one_request()
-> Result<(), LabError> {
    let mut fixture = Fixture::new("coin-purchase", &[krw(100_000)], Some(10))?;
    let bought = [coin("BTC", 3_000), krw(69_985)];
    assert!(fixture.record(10, &bought).is_err());
    let fenced = fixture.view(10)?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    let unexplained = fixture
        .flow(10)?
        .unexplained
        .ok_or_else(|| LabError::DataCorrupt("purchase must be unexplained".into()))?;
    assert!(
        unexplained.acknowledgeable,
        "{:?}",
        unexplained.blocked_reasons
    );
    assert_eq!(unexplained.delta_krw, Some(amount("-30015")?));
    assert_eq!(
        unexplained.asset_deltas,
        vec![AutomationAccountAssetDelta {
            currency: "BTC".into(),
            delta: amount("3000")?,
        }]
    );

    // A preview from before another 1 BTC arrived no longer names the read.
    assert_eq!(
        refusal_code(fixture.acknowledge_assets(
            "ack-stale-preview",
            20,
            "-30015",
            &[("BTC", "3000")],
            &[coin("BTC", 3_001), krw(69_985)],
        )),
        Some(RefusalReasonCode::AccountFlowDeltaMismatch)
    );

    let write = fixture.asset_write("ack-coin-purchase", 20, "-30015", &[("BTC", "3000")])?;
    let applied = fixture.acknowledge_write(&write, 20, &bought)?;
    assert_eq!(applied.session.state, AutomationSessionState::Paused);
    let acknowledgement = applied
        .account_flow_acknowledgement
        .clone()
        .ok_or_else(|| LabError::DataCorrupt("acknowledgement receipt missing".into()))?;
    assert_eq!(acknowledgement.amount_krw, amount("-30015")?);
    assert_eq!(acknowledgement.asset_flows.len(), 1);
    assert_eq!(acknowledgement.asset_flows[0].quantity, amount("3000")?);
    assert_eq!(acknowledgement.asset_flows[0].value_krw, amount("30000")?);
    let replayed = fixture.acknowledge_write(&write, 25, &bought)?;
    assert_eq!(replayed.receipt.outcome, AutomationCommandOutcome::Replayed);
    assert_eq!(replayed.account_flow_acknowledgement, Some(acknowledgement));

    // The user's own BTC baseline adopted the coin: the next read reconciles.
    fixture.record(30, &bought)?;
    assert_eq!(fixture.view(30)?.state, AutomationSessionState::Paused);
    let risk = fixture.risk(30)?;
    let flow = risk
        .external_account_flow
        .ok_or_else(|| LabError::DataCorrupt("flow projection missing".into()))?;
    assert_eq!(flow.unexplained, None);
    // Only the 15 KRW fee left the account: 69,985 + 3,000 x 10 = 99,985.
    assert_eq!(flow.adjusted_reference_equity_krw, Some(amount("99985")?));
    assert_eq!(
        risk.effective_loss.used_krw,
        Some(QuoteAmount::new(Decimal::ZERO)?)
    );
    Ok(())
}

/// The owner sold coins a session holds before a macro event. The difference
/// cannot become the user's own while the session claims them, so it is
/// refused with the shortfall and the session, also after the session stops.
/// The operator releases the stopped session's claim; then the coin sale and
/// its cash are acknowledged, the other session on the same market reads a
/// correct position again, and nothing was recorded as sold by the app.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one journey from the hand sale through stop, release and acknowledgement"
)]
fn a_hand_sale_of_a_session_position_is_recovered_by_stop_release_and_acknowledgement()
-> Result<(), LabError> {
    // The entry's decision candle is the KRW-BTC mark.
    let mut fixture = Fixture::new("coin-shortfall", &[krw(100_000)], None)?;
    let order = fixture.admit_entry(5, "shortfall-entry")?;
    let identifier = order.client_identifier.as_str().to_owned();
    let recorded = fixture.at(9).to_rfc3339();
    fixture
        .store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET state='FILLED',executed_volume='500',remaining_volume='0',\
                 paid_fee_krw='0',remaining_fee_krw='0',trades_count=1,updated_at_utc='{recorded}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{recorded}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_intents SET state='ORDER_RECONCILED' \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('shortfall-fill','{identifier}','{session}','KRW-BTC','BID','10','500','5000',\
                       '{recorded}','fixture','{recorded}');",
            session = fixture.session.as_str(),
        ))
        .map_err(sql_error)?;
    fixture.read(10, &[coin("BTC", 500), krw(95_000)])?;

    // 200 of the session's 500 BTC sold by hand.
    let sold = [coin("BTC", 300), krw(97_000)];
    assert!(fixture.record(20, &sold).is_err());
    let unexplained = fixture
        .flow(20)?
        .unexplained
        .ok_or_else(|| LabError::DataCorrupt("sale must be unexplained".into()))?;
    assert!(!unexplained.acknowledgeable);
    assert_eq!(
        unexplained.blocked_reasons,
        vec!["NON_KRW_POSITION_SHORTFALL".to_owned()]
    );
    let refused =
        fixture.acknowledge_assets("ack-shortfall", 30, "2000", &[("BTC", "-200")], &sold);
    let message = refused.as_ref().err().map(ToString::to_string);
    assert_eq!(
        refusal_code(refused),
        Some(RefusalReasonCode::NonKrwPositionShortfall)
    );
    let message = message.unwrap_or_default();
    assert!(
        message.contains(fixture.session.as_str()) && message.contains("200"),
        "{message}"
    );

    // A second session on the same market cannot read a position: the
    // account's fills claim more than the exchange holds.
    let other = fixture.seed_session(
        "coin-shortfall-other",
        "NEEDS_RECONCILIATION",
        Some("LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION"),
    )?;
    let (_, strategy, user_held) = fixture.store.automation_session_stop_facts(&other)?;
    assert_eq!((strategy, user_held), (None, None));

    // Stopped (allowed from NEEDS_RECONCILIATION), the fills still claim 500.
    let held = fixture.view(32)?;
    assert_eq!(held.state, AutomationSessionState::NeedsReconciliation);
    // The view names what a release must state, though the venue holds less.
    assert_eq!(
        held.releasable_quantity.map(AssetQuantity::get),
        Some(Decimal::from(500))
    );
    let stopped = fixture.store.automation_write_with_policy(
        &AutomationSessionWrite::Stop {
            request_id: RequestId::new("shortfall-stop")?,
            session_id: fixture.session.clone(),
            expected_sequence: held.sequence,
        },
        None,
        None,
        fixture.at(32),
        POLICY,
    )?;
    assert_eq!(stopped.session.state, AutomationSessionState::Stopped);
    let acknowledge = |request_id: &str, sequence| -> Result<AutomationSessionWrite, LabError> {
        Ok(AutomationSessionWrite::AcknowledgeAccountFlow {
            request_id: RequestId::new(request_id)?,
            session_id: other.clone(),
            expected_sequence: sequence,
            expected_delta_krw: amount("2000")?,
            confirmation: ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION.into(),
            expected_asset_deltas: vec![AutomationAccountAssetDelta {
                currency: "BTC".into(),
                delta: amount("-200")?,
            }],
        })
    };
    let write = acknowledge("ack-shortfall-after-stop", fixture.sequence_of(&other)?)?;
    assert_eq!(
        refusal_code(fixture.acknowledge_write(&write, 34, &sold)),
        Some(RefusalReasonCode::NonKrwPositionShortfall)
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_account_asset_flow_acknowledgements")?,
        0
    );

    // The operator releases the stopped session's whole remaining claim.
    let release = |request_id: &str, quantity: &str| -> Result<_, LabError> {
        Ok(AutomationPositionReleaseRequest {
            request_id: RequestId::new(request_id)?,
            session_id: fixture.session.clone(),
            expected_quantity: AssetQuantity::new(
                Decimal::from_str_exact(quantity)
                    .map_err(|error| LabError::InvalidConfig(error.to_string()))?,
            )?,
            reason: "sold by hand before the CPI release".into(),
        })
    };
    let stale = release("release-stale", "400")?;
    assert_eq!(
        fixture
            .store
            .automation_release_session_position(&stale, "OPERATOR_APPROVAL", fixture.at(35))
            .err()
            .and_then(|error| error.actionable_hint().reason_code),
        Some(RefusalReasonCode::PositionReleaseQuantityMismatch)
    );
    let request = release("release-claim", "500")?;
    let released = fixture.store.automation_release_session_position(
        &request,
        "OPERATOR_APPROVAL",
        fixture.at(35),
    )?;
    assert!(!released.replayed);
    let replayed = fixture.store.automation_release_session_position(
        &request,
        "OPERATOR_APPROVAL",
        fixture.at(36),
    )?;
    assert!(replayed.replayed);
    assert_eq!(replayed.released_at_utc, released.released_at_utc);
    let reviewed = crate::storage::automation_review::load_position_releases(
        &fixture.store.connection,
        &fixture.session.clone(),
    )?;
    assert_eq!(reviewed.len(), 1);
    assert_eq!(reviewed[0].quantity.get(), Decimal::from(500));

    // Now the coins left on the exchange and the sale's cash are the user's.
    let write = acknowledge("ack-after-release", fixture.sequence_of(&other)?)?;
    let applied = fixture.acknowledge_write(&write, 40, &sold)?;
    assert_eq!(applied.session.state, AutomationSessionState::Paused);
    assert_eq!(fixture.state_of(&fixture.session.clone())?.0, "STOPPED");
    fixture.record(45, &sold)?;
    let (_, strategy, user_held) = fixture.store.automation_session_stop_facts(&other)?;
    assert_eq!(
        (strategy, user_held),
        (Some(Decimal::ZERO), Some(Decimal::from(300)))
    );
    // No fill or sale was recorded for the released coins.
    assert_eq!(fixture.count("SELECT COUNT(*) FROM automation_fills")?, 1);
    Ok(())
}

/// Session A stops holding 500 BTC; session B on the same market inherits
/// and sells those coins. A's own fills still net 500, but the account's
/// books attribute none to sessions any more, so releasing A is refused
/// instead of recording a release the market-wide fold cannot hold.
#[test]
fn a_release_of_coins_another_session_already_sold_is_refused() -> Result<(), LabError> {
    let mut fixture = Fixture::new("release-inherited", &[krw(100_000)], None)?;
    let order = fixture.admit_entry(5, "inherited-entry")?;
    let identifier = order.client_identifier.as_str().to_owned();
    let recorded = fixture.at(9).to_rfc3339();
    let other = fixture.seed_session("release-inherited-other", "RUNNING", None)?;
    let sold_at = fixture.at(20).to_rfc3339();
    fixture
        .store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET state='FILLED',executed_volume='500',remaining_volume='0',\
                 paid_fee_krw='0',remaining_fee_krw='0',trades_count=1,updated_at_utc='{recorded}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{recorded}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_intents SET state='ORDER_RECONCILED' \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('inherited-buy','{identifier}','{session}','KRW-BTC','BID','10','500','5000',\
                       '{recorded}','fixture','{recorded}');
             CREATE TEMP TABLE sell_intent AS SELECT * FROM automation_intents \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             CREATE TEMP TABLE sell_candle AS SELECT * FROM automation_candles \
               WHERE (session_id,observation_id)=(SELECT session_id,observation_id FROM sell_intent);
             UPDATE sell_candle SET session_id='{other}';
             INSERT INTO automation_candles SELECT * FROM sell_candle;
             UPDATE sell_intent SET intent_id='inherited-sell-intent',session_id='{other}',action='SELL';
             INSERT INTO automation_intents SELECT * FROM sell_intent;
             CREATE TEMP TABLE sell_order AS SELECT * FROM automation_orders \
               WHERE client_identifier='{identifier}';
             UPDATE sell_order SET client_identifier='inherited-sell',intent_id='inherited-sell-intent',\
               session_id='{other}',side='ASK',venue_order_uuid=NULL;
             INSERT INTO automation_orders SELECT * FROM sell_order;
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('inherited-sell-fill','inherited-sell','{other}','KRW-BTC','ASK','10','500',\
                       '5000','{sold_at}','fixture','{sold_at}');
             UPDATE automation_sessions SET state='STOPPED' WHERE session_id='{session}';",
            session = fixture.session.as_str(),
            other = other.as_str(),
        ))
        .map_err(sql_error)?;
    let request = AutomationPositionReleaseRequest {
        request_id: RequestId::new("release-inherited")?,
        session_id: fixture.session.clone(),
        expected_quantity: AssetQuantity::new(Decimal::from(500))?,
        reason: "coins already sold by another session".into(),
    };
    let refused = fixture.store.automation_release_session_position(
        &request,
        "OPERATOR_APPROVAL",
        fixture.at(30),
    );
    assert_eq!(
        refused
            .err()
            .and_then(|error| error.actionable_hint().reason_code),
        Some(RefusalReasonCode::ReleaseExceedsAccountPosition)
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_position_releases")?,
        0
    );
    Ok(())
}

/// The venue's trade time is ahead of the local clock: the fill is recorded
/// before the release, but its trade time is after the release time. The
/// release was bounded against that fill, so the fold applies it after the
/// fill instead of failing as corrupt.
#[test]
fn a_release_applies_after_a_fill_recorded_before_it_whatever_its_trade_time()
-> Result<(), LabError> {
    let mut fixture = Fixture::new("release-clock", &[krw(100_000)], None)?;
    let order = fixture.admit_entry(5, "clock-entry")?;
    let identifier = order.client_identifier.as_str().to_owned();
    let recorded = fixture.at(9).to_rfc3339();
    let venue_time = fixture.at(60).to_rfc3339();
    fixture
        .store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET state='FILLED',executed_volume='500',remaining_volume='0',\
                 paid_fee_krw='0',remaining_fee_krw='0',trades_count=1,updated_at_utc='{recorded}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{recorded}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_intents SET state='ORDER_RECONCILED' \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('clock-fill','{identifier}','{session}','KRW-BTC','BID','10','500','5000',\
                       '{venue_time}','fixture','{recorded}');
             UPDATE automation_sessions SET state='STOPPED' WHERE session_id='{session}';",
            session = fixture.session.as_str(),
        ))
        .map_err(sql_error)?;
    let request = AutomationPositionReleaseRequest {
        request_id: RequestId::new("release-clock")?,
        session_id: fixture.session.clone(),
        expected_quantity: AssetQuantity::new(Decimal::from(500))?,
        reason: "sold by hand".into(),
    };
    fixture.store.automation_release_session_position(
        &request,
        "OPERATOR_APPROVAL",
        fixture.at(30),
    )?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    assert_eq!(
        account_market_strategy_quantity(&fixture.store.connection, &fixture.account, &market)?,
        Decimal::ZERO
    );
    Ok(())
}

fn same_second_round_trip() -> Result<Fixture, LabError> {
    let mut fixture = Fixture::new("same-second", &[krw(100_000)], None)?;
    let order = fixture.admit_entry(5, "same-second-entry")?;
    let identifier = order.client_identifier.as_str().to_owned();
    let second = fixture.at(9).to_rfc3339();
    fixture
        .store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET state='FILLED',executed_volume='500',remaining_volume='0',\
                 paid_fee_krw='0',remaining_fee_krw='0',trades_count=1,updated_at_utc='{second}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{second}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_intents SET state='ORDER_RECONCILED' \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('ffff-buy','{identifier}','{session}','KRW-BTC','BID','10','500','5000',\
                       '{second}','fixture','{second}');
             CREATE TEMP TABLE sell_intent AS SELECT * FROM automation_intents \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             CREATE TEMP TABLE sell_candle AS SELECT * FROM automation_candles \
               WHERE (session_id,observation_id)=(SELECT session_id,observation_id FROM sell_intent);
             UPDATE sell_candle SET observation_id='same-second-sell',close_time_utc='{second}';
             INSERT INTO automation_candles SELECT * FROM sell_candle;
             UPDATE sell_intent SET intent_id='same-second-sell-intent',observation_id='same-second-sell',\
               action='SELL';
             INSERT INTO automation_intents SELECT * FROM sell_intent;
             CREATE TEMP TABLE sell_order AS SELECT * FROM automation_orders \
               WHERE client_identifier='{identifier}';
             UPDATE sell_order SET client_identifier='same-second-sell',\
               intent_id='same-second-sell-intent',side='ASK',locked_currency='BTC',venue_order_uuid=NULL;
             INSERT INTO automation_orders SELECT * FROM sell_order;
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('0000-sell','same-second-sell','{session}','KRW-BTC','ASK','10','500',\
                       '5000','{second}','fixture','{second}');",
            session = fixture.session.as_str(),
        ))
        .map_err(sql_error)?;
    Ok(fixture)
}

/// Venue trade times and local record times are whole seconds, so a buy and
/// the sale of it can tie on both. The trade UUIDs then sort the sale first;
/// the fold must follow the order the fills were recorded in instead.
#[test]
fn a_sale_in_the_same_second_as_its_buy_folds_after_it() -> Result<(), LabError> {
    let fixture = same_second_round_trip()?;
    let market = MarketId::parse_upbit("KRW-BTC")?;
    let check = |store: &Store| -> Result<(), LabError> {
        let episode =
            account_market_episode(&store.connection, &fixture.account, &market, Decimal::ZERO)?;
        assert_eq!(episode.strategy_qty, Decimal::ZERO);
        assert_eq!(episode.cumulative_realized_pnl_krw, Decimal::ZERO);
        assert_eq!(episode.cumulative_fees_krw, Decimal::ZERO);
        let first = store.automation_ledger(&fixture.session, None, 1)?;
        let second = store.automation_ledger(&fixture.session, first.next_sequence, 1)?;
        assert_eq!(first.fills[0].trade_uuid, "ffff-buy");
        assert_eq!(second.fills[0].trade_uuid, "0000-sell");
        Ok(())
    };
    check(&fixture.store)?;
    fixture
        .store
        .connection
        .execute_batch("VACUUM")
        .map_err(sql_error)?;
    fixture.store.close()?;
    let reopened = Store::open(&fixture.root.0)?;
    check(&reopened)?;
    reopened.close()?;
    Ok(())
}

#[test]
fn late_partial_fill_keeps_only_its_funds_weighted_fee_after_the_first_lot_closed()
-> Result<(), LabError> {
    let fixture = same_second_round_trip()?;
    // One order bought two lots of 500 for 5,000 and 10,000. The first
    // was sold between the two receipts. A quantity split gives 0.5 per
    // lot, whereas the second actually carries 1 minus the first third.
    fixture.store.connection.execute_batch(&format!(
        "UPDATE automation_orders SET executed_volume='1000',paid_fee_krw='1',trades_count=2 \
         WHERE side='BID';
         INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
             volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
         SELECT '0001-late-buy',client_identifier,session_id,market,side,'20','500','10000',\
             trade_time_utc,source_digest,'{}' FROM automation_fills WHERE trade_uuid='ffff-buy';",
        fixture.at(12).to_rfc3339(),
    )).map_err(sql_error)?;
    let episode = account_market_episode(
        &fixture.store.connection,
        &fixture.account,
        &MarketId::parse_upbit("KRW-BTC")?,
        Decimal::from(500),
    )?;
    assert_eq!(episode.strategy_qty, Decimal::from(500));
    assert_eq!(episode.price_basis_krw, Decimal::from(10_000));
    assert_eq!(episode.cumulative_fees_krw, Decimal::ONE);
    assert_eq!(
        episode.allocated_entry_fee_krw,
        Decimal::ONE - Decimal::ONE / Decimal::from(3)
    );
    Ok(())
}

#[test]
fn acknowledgement_refuses_reserved_orders_and_the_emergency_latch() -> Result<(), LabError> {
    let mut fixture = Fixture::new("orders", &[krw(100_000)], None)?;
    let order = fixture.admit_entry(5, "reserved-before-acknowledgement")?;
    assert_eq!(order.state, AutomationOrderState::Reserved);
    conflict_mentions(
        fixture.acknowledge("ack-with-order", 10, "50000", &[krw(150_000)]),
        &["OPEN_OR_RESERVED_ORDERS"],
    );

    let mut latched = Fixture::new("latch", &[krw(100_000)], None)?;
    let control_sequence = u64::try_from(
        latched.count("SELECT sequence FROM trading_control_state WHERE singleton=1")?,
    )
    .map_err(|_| LabError::DataCorrupt("control sequence".into()))?;
    latched.store.apply_trading_control(
        backcraft_upbit::upbit::control::TradingControlAction::EmergencyStop,
        "account-flow-emergency",
        control_sequence,
        backcraft_upbit::upbit::control::ControlDecisionContext {
            live_trading_enabled: true,
            approval_valid: true,
        },
        &latched.at(5).to_rfc3339(),
    )?;
    let refused = latched.acknowledge("ack-latched", 10, "50000", &[krw(150_000)]);
    assert_eq!(
        refused
            .as_ref()
            .err()
            .and_then(|error| error.actionable_hint().reason_code),
        Some(RefusalReasonCode::EmergencyLatched)
    );
    assert!(matches!(
        plain(refused),
        Err(LabError::BlockedEvidence(reason)) if reason.starts_with("EMERGENCY_LATCHED")
    ));
    assert_eq!(
        latched.request_state("ack-latched")?,
        AutomationRequestReadbackState::Rejected
    );
    Ok(())
}

/// The emergency latch is not cleared while an own order is unresolved: the
/// clear is refused and the latch, the control sequence and sending stay.
#[test]
fn an_emergency_clear_is_refused_while_an_own_order_is_unresolved() -> Result<(), LabError> {
    let mut fixture = Fixture::new("clear-unresolved", &[krw(100_000)], None)?;
    fixture.order_in_flight(5, "open-before-clear")?;
    let latched = fixture.store.apply_trading_control(
        backcraft_upbit::upbit::control::TradingControlAction::EmergencyStop,
        "clear-unresolved-emergency",
        fixture.store.trading_control_snapshot()?.sequence,
        backcraft_upbit::upbit::control::ControlDecisionContext {
            live_trading_enabled: true,
            approval_valid: true,
        },
        &fixture.at(6).to_rfc3339(),
    )?;
    let refused = fixture.store.clear_emergency_latch(
        "clear-unresolved",
        latched.snapshot.sequence,
        "venue checked by hand",
        "OPERATOR_APPROVAL",
        &fixture.at(7).to_rfc3339(),
    );
    assert_eq!(
        refused
            .as_ref()
            .err()
            .and_then(|error| error.actionable_hint().reason_code),
        Some(RefusalReasonCode::OpenOrReservedOrders)
    );
    let after = fixture.store.trading_control_snapshot()?;
    assert!(after.emergency_latched);
    assert_eq!(after.sequence, latched.snapshot.sequence);
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM trading_control_emergency_clears")?,
        0
    );

    // A MOCK order moves no money and may rest forever: it does not block.
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET mode='MOCK' WHERE session_id=?1",
            [fixture.session.as_str()],
        )
        .map_err(sql_error)?;
    let cleared = fixture.store.clear_emergency_latch(
        "clear-past-mock",
        latched.snapshot.sequence,
        "venue checked by hand",
        "OPERATOR_APPROVAL",
        &fixture.at(8).to_rfc3339(),
    )?;
    assert!(!cleared.snapshot.emergency_latched);
    Ok(())
}

#[test]
fn acknowledgement_requires_a_verified_live_reference_and_a_live_session() -> Result<(), LabError> {
    // A held coin without a mark leaves the reference `PENDING_MARKS`.
    let mut pending = Fixture::new("pending", &[coin("BTC", 10), krw(100_000)], None)?;
    assert!(matches!(
        plain(pending.acknowledge("ack-pending", 10, "50000", &[coin("BTC", 10), krw(150_000)])),
        Err(LabError::BlockedEvidence(reason)) if reason.starts_with("LIVE_ACTIVATION_REFERENCE_MARKS_PENDING")
    ));

    let mut missing = Fixture::without_reference("missing", None)?;
    assert!(matches!(
        plain(missing.acknowledge("ack-missing", 10, "50000", &[krw(150_000)])),
        Err(LabError::BlockedEvidence(reason)) if reason.starts_with("LIVE_ACTIVATION_REFERENCE_MISSING")
    ));

    let mut mock = Fixture::without_reference("mock", None)?;
    mock.store
        .connection
        .execute(
            "UPDATE automation_sessions SET mode='MOCK',account_identity='mock:upbit-default',\
             risk_json=json_set(risk_json,'$.activation_loss_limit_krw',NULL) WHERE session_id=?1",
            [mock.session.as_str()],
        )
        .map_err(sql_error)?;
    let write = mock.write(
        "ack-mock",
        1,
        "50000",
        ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
    )?;
    let refused = mock.acknowledge_write(&write, 10, &[krw(150_000)]);
    assert_eq!(
        refused
            .as_ref()
            .err()
            .and_then(|error| error.actionable_hint().reason_code),
        Some(RefusalReasonCode::NotLiveSession)
    );
    let refused = plain(refused);
    assert!(
        matches!(&refused, Err(LabError::InvalidConfig(reason)) if reason.contains("only to LIVE sessions")),
        "{refused:?}"
    );
    Ok(())
}

#[test]
fn review_applies_an_acknowledgement_only_from_its_own_read_onward() -> Result<(), LabError> {
    let mut fixture = Fixture::new("review", &[krw(100_000)], None)?;
    let deposited = [krw(150_000)];
    assert!(fixture.record(10, &deposited).is_err());
    let applied = fixture.acknowledge("ack-review", 20, "50000", &deposited)?;
    let acknowledged_sequence = applied
        .account_flow_acknowledgement
        .ok_or_else(|| LabError::DataCorrupt("acknowledgement missing".into()))?
        .snapshot_sequence;
    fixture.record(30, &deposited)?;
    let rows: Vec<(i64, String)> = {
        let mut statement = fixture
            .store
            .connection
            .prepare(
                "SELECT snapshot_sequence,observed_at_utc FROM automation_account_snapshots \
                 ORDER BY snapshot_sequence",
            )
            .map_err(sql_error)?;
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(sql_error)?
            .collect::<Result<_, _>>()
            .map_err(sql_error)?
    };
    assert_eq!(rows.len(), 4);
    for (raw_sequence, raw_at) in rows.into_iter().skip(1) {
        let snapshot_sequence = from_sql_u64(raw_sequence)?;
        let cutoff = UtcTimestamp::parse_rfc3339(&raw_at)?;
        let judged = validate_account_balance_ledger_at(
            &fixture.store.connection,
            &fixture.account,
            cutoff,
            &deposited,
            Some(HistoricalLedgerRead {
                snapshot_sequence,
                cutoff,
            }),
        );
        if snapshot_sequence < acknowledged_sequence {
            // Observed after the deposit, recorded before the acknowledgement.
            assert!(matches!(judged, Err(LabError::Conflict(_))));
        } else {
            judged?;
        }
    }
    Ok(())
}

const SNAPSHOTS: &str = "SELECT COUNT(*) FROM automation_account_snapshots";
const FLOW_FENCE: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";

/// Up to the balance freshness bound past the last recorded read, a read
/// taken while an own order is in flight is not judged. Past it the read is
/// compared: a match is recorded and changes nothing, a difference fences once
/// the order was read back. (Before, past the bound even a matching read
/// fenced the session with the account flow reason.)
#[test]
fn reads_are_compared_once_past_the_balance_freshness_bound() -> Result<(), LabError> {
    let mut fixture = Fixture::new("bound", &[krw(100_000)], None)?;
    fixture.order_in_flight(5, "bound-entry")?;
    let bound = i64::from(baseline_test_risk_policy()?.max_balance_age_seconds);
    let snapshots = fixture.count(SNAPSHOTS)?;
    assert_eq!(
        fixture.read(bound, &[krw(150_000)])?,
        AccountReadOutcome::NotComparable {
            diverges: true,
            own_orders_in_flight: true,
        }
    );
    assert_eq!(fixture.view(bound)?.state, AutomationSessionState::Running);
    assert_eq!(fixture.count(SNAPSHOTS)?, snapshots);

    // Past the bound a matching read is recorded and the session runs on.
    assert_eq!(
        fixture.read(bound + 1, &[krw(100_000)])?,
        AccountReadOutcome::Recorded
    );
    let running = fixture.view(bound + 1)?;
    assert_eq!(running.state, AutomationSessionState::Running);
    assert_eq!(running.recovery_reason, None);
    assert_eq!(fixture.count(SNAPSHOTS)?, snapshots + 1);

    // Past it again, a difference first asks for the order readback, then
    // the read taken after it is judged.
    let overdue = 2 * bound + 2;
    assert_eq!(
        fixture.read(overdue, &[krw(150_000)])?,
        AccountReadOutcome::NotComparable {
            diverges: true,
            own_orders_in_flight: true,
        }
    );
    assert_eq!(
        fixture.view(overdue)?.state,
        AutomationSessionState::Running
    );
    let judged = fixture.read_after_readback(overdue, &[krw(150_000)]);
    assert!(
        matches!(&judged, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")),
        "{judged:?}"
    );
    let fenced = fixture.view(overdue)?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(fenced.recovery_reason.as_deref(), Some(FLOW_FENCE));
    Ok(())
}

/// An own order the venue never confirms stays in flight longer than the
/// bound; matching reads keep the session RUNNING throughout.
#[test]
fn an_unconfirmed_own_order_past_the_bound_with_matching_reads_keeps_running()
-> Result<(), LabError> {
    let mut fixture = Fixture::new("unconfirmed-match", &[krw(100_000)], None)?;
    fixture.order_in_state(5, "unconfirmed-match-entry", "SUBMITTED_UNKNOWN")?;
    let bound = i64::from(baseline_test_risk_policy()?.max_balance_age_seconds);
    for seconds in [10, bound, bound + 1, 2 * bound + 5, 4 * bound] {
        fixture.read(seconds, &[krw(100_000)])?;
        let view = fixture.view(seconds)?;
        assert_eq!(view.state, AutomationSessionState::Running, "at {seconds}");
        assert_eq!(view.recovery_reason, None, "at {seconds}");
    }
    Ok(())
}

/// The same unconfirmed order past the bound does not hide a genuine
/// external deposit: once the order was read back the read fences.
#[test]
fn an_unconfirmed_own_order_past_the_bound_does_not_hide_a_deposit() -> Result<(), LabError> {
    let mut fixture = Fixture::new("unconfirmed-deposit", &[krw(100_000)], None)?;
    fixture.order_in_state(5, "unconfirmed-deposit-entry", "SUBMITTED_UNKNOWN")?;
    let bound = i64::from(baseline_test_risk_policy()?.max_balance_age_seconds);
    let deposited = [krw(150_000)];
    assert!(matches!(
        fixture.read(bound + 1, &deposited)?,
        AccountReadOutcome::NotComparable { diverges: true, .. }
    ));
    assert_eq!(
        fixture.view(bound + 1)?.state,
        AutomationSessionState::Running
    );
    let judged = fixture.read_after_readback(bound + 1, &deposited);
    assert!(
        matches!(&judged, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")),
        "{judged:?}"
    );
    let fenced = fixture.view(bound + 1)?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(fenced.recovery_reason.as_deref(), Some(FLOW_FENCE));
    Ok(())
}

/// A PAUSED session waiting on an order readback keeps that reason while the
/// account's reads are not comparable, and past the bound when they match.
/// (Before the bound compared reads, past it the read fenced the session with
/// the account flow reason and a later matching read left it PAUSED with no
/// reason, so the order readback no longer selected it.)
#[test]
fn a_paused_session_keeps_its_order_readback_reason_while_reads_are_not_comparable()
-> Result<(), LabError> {
    const ORDER_READBACK: &str = "ORDER_READBACK_REQUIRED";
    let mut fixture = Fixture::new("paused-readback", &[krw(100_000)], None)?;
    fixture.order_in_state(5, "paused-readback-entry", "NEEDS_RECONCILIATION")?;
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET state='PAUSED',recovery_reason=?1 WHERE session_id=?2",
            params![ORDER_READBACK, fixture.session.as_str()],
        )
        .map_err(sql_error)?;
    let bound = i64::from(baseline_test_risk_policy()?.max_balance_age_seconds);
    let held = |fixture: &Fixture, seconds: i64| -> Result<(), LabError> {
        let view = fixture.view(seconds)?;
        assert_eq!(view.state, AutomationSessionState::Paused, "at {seconds}");
        assert_eq!(
            view.recovery_reason.as_deref(),
            Some(ORDER_READBACK),
            "at {seconds}"
        );
        Ok(())
    };
    assert!(matches!(
        fixture.read(10, &[krw(150_000)])?,
        AccountReadOutcome::NotComparable { .. }
    ));
    held(&fixture, 10)?;
    for seconds in [bound + 1, 2 * bound + 5] {
        assert_eq!(
            fixture.read(seconds, &[krw(100_000)])?,
            AccountReadOutcome::Recorded
        );
        held(&fixture, seconds)?;
    }
    Ok(())
}

/// An own fill is judged by when this process recorded it, not by the
/// venue's trade clock. With the venue clock behind ours the fill is stamped
/// before the read was requested although it was recorded after; the read,
/// computed before the fill, is not comparable. (Before, the venue stamp made
/// it comparable and the session was fenced for its own fill.)
#[test]
fn an_own_fill_is_judged_by_its_local_recording_time_not_the_venue_clock() -> Result<(), LabError> {
    let mut fixture = Fixture::new("venue-clock", &[krw(100_000)], None)?;
    let order = fixture.admit_entry(5, "venue-clock-entry")?;
    let identifier = order.client_identifier.as_str().to_owned();
    let venue_time = fixture.at(2).to_rfc3339();
    let recorded = fixture.at(9).to_rfc3339();
    fixture
        .store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET state='FILLED',executed_volume='500',remaining_volume='0',\
                 paid_fee_krw='0',remaining_fee_krw='0',trades_count=1,updated_at_utc='{recorded}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{recorded}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_intents SET state='ORDER_RECONCILED' \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('venue-clock-fill','{identifier}','{session}','KRW-BTC','BID','10','500','5000',\
                       '{venue_time}','fixture','{recorded}');",
            session = fixture.session.as_str(),
        ))
        .map_err(sql_error)?;
    // Requested at 8, before the fill was recorded at 9; computed without it.
    assert_eq!(
        fixture.read_requested(8, 10, &[krw(100_000)], false)?,
        AccountReadOutcome::NotComparable {
            diverges: true,
            own_orders_in_flight: false,
        }
    );
    assert_eq!(fixture.view(10)?.state, AutomationSessionState::Running);
    // Requested after the fill's recorded second: it reflects the fill.
    assert_eq!(
        fixture.read(10, &[coin("BTC", 500), krw(95_000)])?,
        AccountReadOutcome::Recorded
    );
    let running = fixture.view(10)?;
    assert_eq!(running.state, AutomationSessionState::Running);
    assert_eq!(running.recovery_reason, None);
    Ok(())
}

#[test]
fn a_restart_keeps_no_not_comparable_read_as_agreement() -> Result<(), LabError> {
    let mut fixture = Fixture::new("restart", &[krw(100_000)], None)?;
    fixture.order_in_flight(5, "restart-entry")?;
    let snapshots = fixture.count(SNAPSHOTS)?;
    for balances in [[krw(150_000)], [krw(100_000)]] {
        assert!(matches!(
            fixture.read(10, &balances)?,
            AccountReadOutcome::NotComparable { .. }
        ));
    }
    // The process restarts: the reads left nothing durable.
    fixture.store = Store::open(&fixture.root.0)?;
    assert_eq!(fixture.count(SNAPSHOTS)?, snapshots);
    let reopened = fixture.view(10)?;
    assert_eq!(reopened.state, AutomationSessionState::Running);
    assert_eq!(
        reopened.last_balance_observed_at,
        Some(fixture.at(0)),
        "the last balance is still the reference read"
    );
    // Once the order is final, the first comparable read judges the deposit.
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_orders SET state='CANCELLED' WHERE state='OPEN'",
            [],
        )
        .map_err(sql_error)?;
    assert!(fixture.read(20, &[krw(150_000)]).is_err());
    let fenced = fixture.view(20)?;
    assert_eq!(fenced.state, AutomationSessionState::NeedsReconciliation);
    assert_eq!(fenced.recovery_reason.as_deref(), Some(FLOW_FENCE));
    Ok(())
}

#[test]
fn a_read_requested_in_the_second_of_an_own_effect_is_not_comparable() -> Result<(), LabError> {
    let mut fixture = Fixture::new("effect-second", &[krw(100_000)], None)?;
    // The reference itself was recorded at second 0.
    assert_eq!(
        fixture.read(0, &[krw(150_000)])?,
        AccountReadOutcome::NotComparable {
            diverges: true,
            own_orders_in_flight: false,
        }
    );
    assert_eq!(fixture.view(0)?.state, AutomationSessionState::Running);
    assert!(fixture.read(1, &[locked(krw(150_000))]).is_err());
    assert_eq!(
        fixture.view(1)?.state,
        AutomationSessionState::NeedsReconciliation
    );
    Ok(())
}

#[test]
fn a_second_unexplained_flow_fences_again() -> Result<(), LabError> {
    let mut fixture = Fixture::new("second", &[krw(100_000)], None)?;
    assert!(fixture.record(10, &[krw(150_000)]).is_err());
    fixture.acknowledge("ack-first", 20, "50000", &[krw(150_000)])?;
    assert_eq!(fixture.view(20)?.state, AutomationSessionState::Paused);
    assert!(matches!(
        fixture.record(30, &[krw(170_000)]),
        Err(LabError::BlockedEvidence(_))
    ));
    assert_eq!(
        fixture.view(30)?.state,
        AutomationSessionState::NeedsReconciliation
    );
    let flow = fixture.flow(30)?;
    assert_eq!(flow.acknowledged_flow_krw, amount("50000")?);
    assert_eq!(
        flow.unexplained
            .and_then(|unexplained| unexplained.delta_krw),
        Some(amount("20000")?)
    );
    Ok(())
}

/// The owner's account with only `STOPPED` LIVE sessions: a divergent read has
/// nothing to fence, so it is recorded and the read succeeds (the private
/// stream bootstrap completes). A session running later is still refused by
/// the ledger check at admission and fenced by its first read.
#[test]
fn a_divergent_read_without_a_held_session_is_recorded_and_fences_a_later_session()
-> Result<(), LabError> {
    let mut fixture = Fixture::new("no-held-session", &[krw(100_000)], None)?;
    let session = fixture.session.clone();
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET state='STOPPED' WHERE session_id=?1",
            [session.as_str()],
        )
        .map_err(sql_error)?;
    let sequence = fixture.sequence_of(&session)?;
    let withdrawn = [krw(60_000)];
    for seconds in [10, 20] {
        // Compared again on every read, never cached as settled.
        assert_eq!(
            fixture.read(seconds, &withdrawn)?,
            AccountReadOutcome::DivergedWithoutActiveSession
        );
    }
    assert_eq!(fixture.state_of(&session)?, ("STOPPED".to_owned(), None));
    assert_eq!(fixture.sequence_of(&session)?, sequence);
    assert_eq!(fixture.events_of(&session, "NEEDS_RECONCILIATION")?, 0);
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_account_snapshots")?,
        3
    );

    // Running again before any read: the latest read does not reconcile, so
    // admission refuses and no order exists.
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET state='RUNNING' WHERE session_id=?1",
            [session.as_str()],
        )
        .map_err(sql_error)?;
    assert!(matches!(
        plain(fixture.admit_entry(25, "after-unfenced-divergence")),
        Err(LabError::Conflict(reason)) if reason.contains("unreconciled account divergence")
    ));
    assert_eq!(fixture.count("SELECT COUNT(*) FROM automation_orders")?, 0);
    assert!(matches!(
        fixture.read(30, &withdrawn),
        Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")
    ));
    assert_eq!(
        fixture.view(30)?.state,
        AutomationSessionState::NeedsReconciliation
    );
    assert_eq!(
        fixture
            .flow(30)?
            .unexplained
            .and_then(|unexplained| unexplained.delta_krw),
        Some(amount("-40000")?)
    );
    Ok(())
}

/// A session held in `NEEDS_RECONCILIATION` for another reason is not fenced
/// again, but its account's divergent read still fails as before.
#[test]
fn a_divergent_read_with_only_a_held_session_still_blocks() -> Result<(), LabError> {
    let mut fixture = Fixture::new("only-held-session", &[krw(100_000)], None)?;
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET state='STOPPED' WHERE session_id=?1",
            [fixture.session.as_str()],
        )
        .map_err(sql_error)?;
    let restart_reason = "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";
    let held = fixture.seed_session("only-held", "NEEDS_RECONCILIATION", Some(restart_reason))?;
    assert!(matches!(
        fixture.read(10, &[krw(60_000)]),
        Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")
    ));
    assert_eq!(
        fixture.state_of(&held)?,
        (
            "NEEDS_RECONCILIATION".to_owned(),
            Some(restart_reason.to_owned())
        )
    );
    Ok(())
}

const AUTO: &str = account_flow::SYSTEM_AUTO_KRW_INFLOW;

/// The owner deposits while away: a compared read that differs only by a KRW
/// inflow is acknowledged by the server on the operator's path, without a
/// pause. (Before, it fenced every LIVE session on the account until someone
/// acknowledged it, and the acknowledgement left them PAUSED.)
#[test]
fn a_pure_krw_inflow_is_acknowledged_automatically_and_no_session_changes_state()
-> Result<(), LabError> {
    let mut fixture = Fixture::new("auto-inflow", &[krw(300_000)], None)?;
    let running = fixture.session.clone();
    let paused = fixture.seed_session("auto-inflow-paused", "PAUSED", None)?;
    fixture.allocate(&running)?;
    fixture.allocate(&paused)?;
    let before = [
        fixture.sequence_of(&running)?,
        fixture.sequence_of(&paused)?,
    ];
    assert_eq!(
        fixture.read(10, &[krw(600_000)])?,
        AccountReadOutcome::Recorded
    );

    assert_eq!(fixture.state_of(&running)?, ("RUNNING".to_owned(), None));
    assert_eq!(fixture.state_of(&paused)?, ("PAUSED".to_owned(), None));
    // A command prepared before the acknowledgement conflicts.
    assert_eq!(
        [
            fixture.sequence_of(&running)?,
            fixture.sequence_of(&paused)?
        ],
        [before[0] + 1, before[1] + 1]
    );
    for session in [&running, &paused] {
        assert_eq!(fixture.events_of(session, "PAUSED")?, 0);
        assert_eq!(fixture.events_of(session, "NEEDS_RECONCILIATION")?, 0);
        let detail: String = fixture
            .store
            .connection
            .query_row(
                "SELECT detail_json FROM automation_session_events \
                 WHERE session_id=?1 AND kind='BASELINE_RECORDED'",
                [session.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let detail: serde_json::Value = serde_json::from_str(&detail).map_err(json_error)?;
        assert_eq!(detail["reason"], "EXTERNAL_ACCOUNT_FLOW_ACKNOWLEDGED");
        assert_eq!(detail["source"], AUTO);
        assert_eq!(detail["amount_krw"], "300000");
        assert_eq!(detail["observed_at_utc"], fixture.at(10).to_rfc3339());
    }
    let (request_id, amount_krw, acknowledged_at): (String, String, String) = fixture
        .store
        .connection
        .query_row(
            "SELECT request_id,amount_krw,acknowledged_at_utc \
             FROM automation_account_flow_acknowledgements",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map_err(sql_error)?;
    assert!(request_id.starts_with(AUTO), "{request_id}");
    assert_eq!(amount_krw, "300000");
    assert_eq!(acknowledged_at, fixture.at(10).to_rfc3339());

    // The loss reference moved by exactly the inflow.
    let flow = fixture.flow(10)?;
    assert_eq!(flow.acknowledged_flow_krw, amount("300000")?);
    assert_eq!(flow.adjusted_reference_equity_krw, Some(amount("600000")?));
    assert_eq!(flow.unexplained, None);
    assert_eq!(
        flow.last_auto_acknowledgement,
        Some(AutomationAutoAcknowledgedDeposit {
            amount_krw: QuoteAmount::new(Decimal::from(300_000))?,
            observed_at_utc: fixture.at(10),
        })
    );
    Ok(())
}

/// Anything but a pure KRW inflow under the operator path's preconditions
/// fences as before and records no acknowledgement: an inflow while an order
/// is reserved, an inflow with a coin difference, and an outflow. A session
/// so fenced settles to PAUSED, never RUNNING, once a later inflow read is
/// acknowledged automatically.
#[test]
fn every_other_difference_fences_and_an_automatic_acknowledgement_never_resumes()
-> Result<(), LabError> {
    let fenced = |fixture: &mut Fixture, seconds, balances: &[UpbitAccountBalance]| {
        let read = fixture.read(seconds, balances);
        assert!(
            matches!(&read, Err(LabError::BlockedEvidence(reason))
                if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")),
            "{read:?}"
        );
        assert_eq!(
            fixture.state_of(&fixture.session.clone())?,
            (
                "NEEDS_RECONCILIATION".to_owned(),
                Some(FLOW_FENCE.to_owned())
            )
        );
        assert_eq!(
            fixture.count("SELECT COUNT(*) FROM automation_account_flow_acknowledgements")?,
            0
        );
        Ok::<(), LabError>(())
    };

    let mut reserved = Fixture::new("auto-reserved", &[krw(100_000)], None)?;
    let order = reserved.admit_entry(5, "auto-reserved-entry")?;
    reserved.allocate(&reserved.session.clone())?;
    fenced(&mut reserved, 10, &[krw(150_000)])?;
    // The order ends unsent; the next inflow read is acknowledged and the
    // fenced session waits for an explicit resume.
    reserved
        .store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET state='REJECTED' WHERE client_identifier='{id}';
             UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{at}' \
               WHERE client_identifier='{id}';",
            id = order.client_identifier.as_str(),
            at = reserved.at(15).to_rfc3339(),
        ))
        .map_err(sql_error)?;
    assert_eq!(
        reserved.read(20, &[krw(150_000)])?,
        AccountReadOutcome::Recorded
    );
    assert_eq!(
        reserved.state_of(&reserved.session.clone())?,
        ("PAUSED".to_owned(), None)
    );
    assert_eq!(
        reserved.count("SELECT COUNT(*) FROM automation_account_flow_acknowledgements")?,
        1
    );

    let mut coin_moved = Fixture::new("auto-coin", &[coin("BTC", 10), krw(100_000)], Some(10_000))?;
    coin_moved.allocate(&coin_moved.session.clone())?;
    fenced(&mut coin_moved, 10, &[coin("BTC", 9), krw(150_000)])?;
    let mut withdrawn = Fixture::new("auto-outflow", &[krw(100_000)], None)?;
    withdrawn.allocate(&withdrawn.session.clone())?;
    fenced(&mut withdrawn, 10, &[krw(70_000)])?;
    Ok(())
}

/// The hazard an unacknowledged or unreferenced deposit would open: the loss
/// guard measures against the reference plus acknowledged flows, so after a
/// 300,000 KRW automatic acknowledgement on a 300,000 KRW reference, a 25,000
/// KRW loss still trips a 25,000 KRW limit instead of hiding in the deposit.
#[test]
fn a_loss_after_an_automatic_inflow_trips_the_original_absolute_limit() -> Result<(), LabError> {
    // Reference: 200,000 KRW + 10 BTC at 10,000 = 300,000 KRW.
    let mut fixture = Fixture::new("auto-loss", &[coin("BTC", 10), krw(200_000)], Some(10_000))?;
    fixture.allocate(&fixture.session.clone())?;
    let raw: String = fixture
        .store
        .connection
        .query_row(
            "SELECT risk_json FROM automation_sessions WHERE session_id=?1",
            [fixture.session.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    let mut risk: AutomationRiskPolicy = serde_json::from_str(&raw).map_err(json_error)?;
    risk.activation_loss_limit_krw = Some(QuoteAmount::new(Decimal::from(25_000))?);
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET risk_json=?1 WHERE session_id=?2",
            params![
                serde_json::to_string(&risk).map_err(json_error)?,
                fixture.session.as_str()
            ],
        )
        .map_err(sql_error)?;
    let deposited = [coin("BTC", 10), krw(500_000)];
    assert_eq!(fixture.read(10, &deposited)?, AccountReadOutcome::Recorded);

    // BTC falls to 7,500 an hour later: equity 75,000 + 500,000 = 575,000,
    // above the 300,000 reference but 25,000 below the adjusted 600,000.
    let observation = completed_market_observation(
        "KRW-BTC",
        "2026-10-15T12:00:00Z",
        "2026-10-15T13:00:00Z",
        Decimal::from(7_500),
    )?;
    let session = fixture.session.clone();
    insert_test_candle(&mut fixture.store, &session, &observation)?;
    assert_eq!(
        fixture.read(3_600, &deposited)?,
        AccountReadOutcome::Recorded
    );
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET last_feed_received_at_utc=?1 WHERE session_id=?2",
            params![fixture.at(3_600).to_rfc3339(), session.as_str()],
        )
        .map_err(sql_error)?;
    let risk = fixture.risk(3_600)?;
    assert_eq!(
        risk.effective_loss.limit_krw,
        Some(QuoteAmount::new(Decimal::from(25_000))?)
    );
    assert_eq!(
        risk.effective_loss.used_krw,
        Some(QuoteAmount::new(Decimal::from(25_000))?)
    );
    assert!(
        risk.effective_loss
            .block_reasons
            .iter()
            .any(|reason| reason == "LIVE_ACTIVATION_LOSS_LIMIT_REACHED"),
        "{:?}",
        risk.effective_loss.block_reasons
    );
    Ok(())
}

/// A read judged only because it is overdue is not provably comparable: an
/// own fill recorded in the second it was requested might be missing from
/// it, so even a KRW-only inflow on it fences instead of being acknowledged.
#[test]
fn an_overdue_read_that_is_not_comparable_never_acknowledges_an_inflow() -> Result<(), LabError> {
    let mut fixture = Fixture::new("auto-overdue", &[krw(100_000)], None)?;
    let order = fixture.admit_entry(5, "auto-overdue-entry")?;
    fixture.allocate(&fixture.session.clone())?;
    let bound = i64::from(baseline_test_risk_policy()?.max_balance_age_seconds);
    let filled = fixture.at(bound).to_rfc3339();
    fixture
        .store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET state='FILLED',executed_volume='500',remaining_volume='0',\
                 paid_fee_krw='0',remaining_fee_krw='0',trades_count=1,updated_at_utc='{filled}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{filled}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_intents SET state='ORDER_RECONCILED' \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('auto-overdue-fill','{identifier}','{session}','KRW-BTC','BID','10','500','5000',\
                       '{filled}','fixture','{filled}');",
            identifier = order.client_identifier.as_str(),
            session = fixture.session.as_str(),
        ))
        .map_err(sql_error)?;
    // Requested in the fill's second, answered past the freshness bound.
    let read = fixture.read_requested(bound, bound + 1, &[coin("BTC", 500), krw(145_000)], false);
    assert!(
        matches!(&read, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")),
        "{read:?}"
    );
    assert_eq!(
        fixture.state_of(&fixture.session.clone())?,
        (
            "NEEDS_RECONCILIATION".to_owned(),
            Some(FLOW_FENCE.to_owned())
        )
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_account_flow_acknowledgements")?,
        0
    );
    Ok(())
}

/// No LIVE session buys on a deposit: an allocated one buys only from its
/// allocation and an unallocated one never buys (`CAPITAL_ALLOCATION_REQUIRED`).
/// So a deposit is acknowledged automatically beside an allocated RUNNING
/// session, an unallocated PAUSED one, and an unallocated RUNNING one, which
/// keeps running.
#[test]
fn an_inflow_is_acknowledged_whatever_allocation_a_session_has() -> Result<(), LabError> {
    let acknowledgements = "SELECT COUNT(*) FROM automation_account_flow_acknowledgements";
    let mut fixture = Fixture::new("auto-unallocated-paused", &[krw(300_000)], None)?;
    let running = fixture.session.clone();
    fixture.allocate(&running)?;
    let paused = fixture.seed_session("auto-unallocated-paused-sibling", "PAUSED", None)?;
    assert_eq!(
        fixture.read(10, &[krw(600_000)])?,
        AccountReadOutcome::Recorded
    );
    assert_eq!(fixture.state_of(&running)?, ("RUNNING".to_owned(), None));
    assert_eq!(fixture.state_of(&paused)?, ("PAUSED".to_owned(), None));
    assert_eq!(fixture.count(acknowledgements)?, 1);

    let mut unallocated = Fixture::new("auto-unallocated-running", &[krw(300_000)], None)?;
    let session = unallocated.session.clone();
    assert_eq!(
        unallocated.read(10, &[krw(600_000)])?,
        AccountReadOutcome::Recorded
    );
    assert_eq!(
        unallocated.state_of(&session)?,
        ("RUNNING".to_owned(), None)
    );
    assert_eq!(unallocated.count(acknowledgements)?, 1);
    Ok(())
}

/// A session paused for an order readback may stand on a ledger that misses
/// an own effect, as a held one may: a deposit then fences instead of being
/// acknowledged automatically, and the readback reason stays.
#[test]
fn a_paused_session_held_for_a_readback_blocks_the_automatic_acknowledgement()
-> Result<(), LabError> {
    let mut fixture = Fixture::new("auto-paused-readback", &[krw(300_000)], None)?;
    fixture.allocate(&fixture.session.clone())?;
    let held = fixture.seed_session(
        "auto-paused-readback-held",
        "PAUSED",
        Some("ORDER_READBACK_REQUIRED"),
    )?;
    let read = fixture.read(10, &[krw(600_000)]);
    assert!(
        matches!(&read, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")),
        "{read:?}"
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_account_flow_acknowledgements")?,
        0
    );
    assert_eq!(
        fixture.state_of(&held)?,
        (
            "PAUSED".to_owned(),
            Some("ORDER_READBACK_REQUIRED".to_owned())
        )
    );
    Ok(())
}

/// With every LIVE session on the account STOPPED a divergence fences nothing,
/// and before nothing could acknowledge it either. A STOPPED session now acts
/// for the account: the acknowledgement applies, no session leaves STOPPED,
/// and the next read reconciles.
#[test]
fn a_stopped_session_acknowledges_a_divergence_no_active_session_can() -> Result<(), LabError> {
    let mut fixture = Fixture::new("stopped-ack", &[krw(100_000)], None)?;
    let acting = fixture.session.clone();
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET state='STOPPED' WHERE session_id=?1",
            [acting.as_str()],
        )
        .map_err(sql_error)?;
    let other = fixture.seed_session("stopped-ack-other", "STOPPED", None)?;
    let deposited = [krw(150_000)];
    assert_eq!(
        fixture.read(10, &deposited)?,
        AccountReadOutcome::DivergedWithoutActiveSession
    );
    // The stopped session's view shows the difference as acknowledgeable,
    // with no session it would settle.
    let unexplained = fixture
        .flow(10)?
        .unexplained
        .ok_or_else(|| LabError::DataCorrupt("deposit must be unexplained".into()))?;
    assert!(
        unexplained.acknowledgeable,
        "{:?}",
        unexplained.blocked_reasons
    );
    assert_eq!(unexplained.affected_sessions, Some(Vec::new()));

    let applied = fixture.acknowledge("ack-stopped-only", 20, "50000", &deposited)?;
    assert_eq!(applied.session.state, AutomationSessionState::Stopped);
    let acknowledgement = applied
        .account_flow_acknowledgement
        .ok_or_else(|| LabError::DataCorrupt("acknowledgement receipt missing".into()))?;
    assert_eq!(acknowledgement.session_id, acting);
    assert_eq!(
        acknowledgement.affected_sessions,
        vec![AutomationAccountFlowAffectedSession {
            session_id: acting.clone(),
            previous_state: AutomationSessionState::Stopped,
            state: AutomationSessionState::Stopped,
            holds_position: false,
        }]
    );
    for session in [&acting, &other] {
        assert_eq!(fixture.state_of(session)?, ("STOPPED".to_owned(), None));
        assert_eq!(fixture.events_of(session, "PAUSED")?, 0);
    }
    assert_eq!(fixture.events_of(&acting, "BASELINE_RECORDED")?, 1);
    assert_eq!(fixture.events_of(&other, "BASELINE_RECORDED")?, 0);

    assert_eq!(fixture.read(30, &deposited)?, AccountReadOutcome::Recorded);
    let flow = fixture.flow(30)?;
    assert_eq!(flow.unexplained, None);
    assert_eq!(flow.acknowledged_flow_krw, amount("50000")?);
    assert_eq!(flow.adjusted_reference_equity_krw, Some(amount("150000")?));
    Ok(())
}

/// The automatic request-id prefix is the server's: an operator or agent
/// acknowledgement naming it is refused before anything is recorded, and an
/// automatic acknowledgement whose id or read is already taken fences instead
/// of failing every later read on a constraint.
#[test]
fn the_automatic_request_id_is_reserved_and_a_taken_one_fences() -> Result<(), LabError> {
    let mut fixture = Fixture::new("auto-reserved-id", &[krw(300_000)], None)?;
    fixture.allocate(&fixture.session.clone())?;
    let reserved_id = format!("{AUTO}-2");
    assert!(matches!(
        fixture.acknowledge(&reserved_id, 5, "300000", &[krw(600_000)]),
        Err(LabError::InvalidConfig(reason)) if reason.contains("reserved")
    ));
    assert_eq!(
        fixture.request_state(&reserved_id)?,
        AutomationRequestReadbackState::NotRecorded
    );
    assert_eq!(fixture.count(SNAPSHOTS)?, 1);

    // An acknowledgement already holding the id the next read would take.
    let next =
        fixture.count("SELECT MAX(snapshot_sequence)+1 FROM automation_account_snapshots")?;
    let connection = &fixture.store.connection;
    connection
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .map_err(sql_error)?;
    let planted = connection.execute(
        "INSERT INTO automation_account_flow_acknowledgements(request_id,account_identity,\
             session_id,currency,amount_krw,snapshot_sequence,control_sequence,\
             acknowledged_at_utc) VALUES (?1,?2,?3,'KRW','1',999,0,?4)",
        params![
            format!("{AUTO}-{next}"),
            fixture.account,
            fixture.session.as_str(),
            fixture.start.to_rfc3339()
        ],
    );
    connection
        .execute_batch("PRAGMA foreign_keys=ON;")
        .map_err(sql_error)?;
    planted.map_err(sql_error)?;
    let read = fixture.read(10, &[krw(600_000)]);
    assert!(
        matches!(&read, Err(LabError::BlockedEvidence(reason))
            if reason.starts_with("LIVE_ACCOUNT_FLOW_UNRECONCILED")),
        "{read:?}"
    );
    assert_eq!(
        fixture.count("SELECT COUNT(*) FROM automation_account_flow_acknowledgements")?,
        1
    );
    Ok(())
}

#[test]
fn account_flow_acknowledgement_table_is_strict_append_only_and_requestable() -> Result<(), LabError>
{
    let fixture = Fixture::new("schema", &[krw(100_000)], None)?;
    let sql: String = fixture
        .store
        .connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' \
             AND name='automation_account_flow_acknowledgements'",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    assert!(sql.trim_end().ends_with("STRICT"), "{sql}");
    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='trigger' \
             AND tbl_name='automation_account_flow_acknowledgements'"
        )?,
        3
    );
    let requests: String = fixture
        .store
        .connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='table' AND name='automation_session_requests'",
            [],
            |row| row.get(0),
        )
        .map_err(sql_error)?;
    assert!(requests.contains("'ACKNOWLEDGE_ACCOUNT_FLOW'"));
    Ok(())
}

impl Fixture {
    /// An ACTIVE capital allocation for `session`, valid around the fixture
    /// time. Only its presence is under test, so its approval row is not
    /// seeded and foreign keys are off for the insert.
    fn allocate(&mut self, session: &AutomationSessionId) -> Result<(), LabError> {
        let digest = ContentHash::of_bytes(b"account-flow-allocation").to_string();
        let day = chrono::Duration::days(1);
        let connection = &self.store.connection;
        connection
            .execute_batch("PRAGMA foreign_keys=OFF;")
            .map_err(sql_error)?;
        let inserted = connection.execute(
            "INSERT INTO automation_strategy_capital_allocations(allocation_id,account_identity,\
                 mode,policy_id,revision_id,definition_digest,session_id,approval_id,\
                 approval_digest,allocated_amount_krw,strategy_held_funds_krw,\
                 max_order_notional_krw,max_asset_exposure_krw,max_loss_krw,hard_stop_loss_bps,\
                 valid_from_utc,valid_until_utc,version,state,created_at_utc,updated_at_utc,\
                 last_request_id,note) \
             VALUES (?1,?2,'LIVE','flow-policy','flow-revision',?3,?4,'flow-approval',?3,\
                 '1000000','0','1000000','1000000','50000',NULL,?5,?6,1,'ACTIVE',?7,?7,\
                 'flow-allocation-request',NULL)",
            params![
                format!("allocation-{}", session.as_str()),
                self.account,
                digest,
                session.as_str(),
                UtcTimestamp(self.start.0 - day).to_rfc3339(),
                UtcTimestamp(self.start.0 + day).to_rfc3339(),
                self.start.to_rfc3339(),
            ],
        );
        connection
            .execute_batch("PRAGMA foreign_keys=ON;")
            .map_err(sql_error)?;
        inserted.map_err(sql_error)?;
        Ok(())
    }

    /// Another LIVE session on the same account, moved to `state`.
    fn seed_session(
        &mut self,
        raw_id: &str,
        state: &str,
        recovery_reason: Option<&str>,
    ) -> Result<AutomationSessionId, LabError> {
        let mut risk = baseline_test_risk_policy()?;
        risk.activation_loss_limit_krw = Some(QuoteAmount::new(Decimal::from(50_000))?);
        let account = self.account.clone();
        let session =
            seed_live_automation_session(&mut self.store, raw_id, &account, &risk, self.start)?;
        self.store
            .connection
            .execute(
                "UPDATE automation_sessions SET state=?1,recovery_reason=?2 WHERE session_id=?3",
                params![state, recovery_reason, session.as_str()],
            )
            .map_err(sql_error)?;
        Ok(session)
    }

    fn state_of(
        &self,
        session: &AutomationSessionId,
    ) -> Result<(String, Option<String>), LabError> {
        self.store
            .connection
            .query_row(
                "SELECT state,recovery_reason FROM automation_sessions WHERE session_id=?1",
                [session.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(sql_error)
    }

    fn sequence_of(&self, session: &AutomationSessionId) -> Result<u64, LabError> {
        let sequence: i64 = self
            .store
            .connection
            .query_row(
                "SELECT sequence FROM automation_sessions WHERE session_id=?1",
                [session.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        from_sql_u64(sequence)
    }

    /// An explicit command on the fixture session at `seconds`.
    fn command(
        &mut self,
        seconds: i64,
        request_id: &str,
        pause: bool,
    ) -> Result<AutomationSessionCommandResponse, LabError> {
        let (request_id, session_id) = (RequestId::new(request_id)?, self.session.clone());
        let expected_sequence = self.view(seconds)?.sequence;
        let write = if pause {
            AutomationSessionWrite::Pause {
                request_id,
                session_id,
                expected_sequence,
            }
        } else {
            AutomationSessionWrite::Resume {
                request_id,
                session_id,
                expected_sequence,
            }
        };
        let at = self.at(seconds);
        self.store.automation_begin_request(&write, None, at)?;
        self.store
            .automation_write_with_policy(&write, None, None, at, POLICY)
    }

    fn events_of(&self, session: &AutomationSessionId, kind: &str) -> Result<i64, LabError> {
        self.store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM automation_session_events WHERE session_id=?1 AND kind=?2",
                params![session.as_str(), kind],
                |row| row.get(0),
            )
            .map_err(sql_error)
    }
}

fn krw_exact(text: &str) -> Result<UpbitAccountBalance, LabError> {
    Ok(UpbitAccountBalance {
        balance: amount(text)?.get(),
        ..krw(0)
    })
}

/// A session paused while fenced keeps the flow reason (and its stop). Each
/// path that clears the fence, a matching read, an automatic inflow
/// acknowledgement and an operator acknowledgement, releases it to PAUSED
/// without a reason, so the existing resume rules apply. A session paused for
/// an order readback keeps that reason through the fence and the clear.
#[test]
fn a_session_paused_under_the_flow_fence_is_released_by_every_clearing_path() -> Result<(), LabError>
{
    let fenced_and_paused = |fixture: &mut Fixture, balances: &[UpbitAccountBalance]| {
        assert!(fixture.read(10, balances).is_err());
        fixture.command(15, "pause-under-fence", true)?;
        assert_eq!(
            fixture.state_of(&fixture.session.clone())?,
            ("PAUSED".to_owned(), Some(FLOW_FENCE.to_owned()))
        );
        Ok::<(), LabError>(())
    };
    let readback = (
        "PAUSED".to_owned(),
        Some("ORDER_READBACK_REQUIRED".to_owned()),
    );

    let mut read = Fixture::new("paused-fence-read", &[krw(100_000)], None)?;
    fenced_and_paused(&mut read, &[krw(60_000)])?;
    assert_eq!(
        read.read(20, &[krw(100_000)])?,
        AccountReadOutcome::Recorded
    );
    assert_eq!(
        read.state_of(&read.session.clone())?,
        ("PAUSED".to_owned(), None)
    );
    let resumed = read.command(30, "resume-after-matching-read", false)?;
    assert_eq!(resumed.session.state, AutomationSessionState::Running);

    // Fenced by an outflow; the next read is the reference plus a deposit.
    let mut auto = Fixture::new("paused-fence-auto", &[krw(300_000)], None)?;
    fenced_and_paused(&mut auto, &[krw(200_000)])?;
    assert_eq!(
        auto.read(20, &[krw(600_000)])?,
        AccountReadOutcome::Recorded
    );
    assert_eq!(
        auto.count("SELECT COUNT(*) FROM automation_account_flow_acknowledgements")?,
        1
    );
    assert_eq!(
        auto.state_of(&auto.session.clone())?,
        ("PAUSED".to_owned(), None)
    );

    let mut operator = Fixture::new("paused-fence-ack", &[krw(100_000)], None)?;
    let held = operator.seed_session(
        "paused-fence-readback",
        "PAUSED",
        Some("ORDER_READBACK_REQUIRED"),
    )?;
    fenced_and_paused(&mut operator, &[krw(60_000)])?;
    assert_eq!(operator.state_of(&held)?, readback);
    let applied = operator.acknowledge("ack-paused-fence", 20, "-40000", &[krw(60_000)])?;
    assert_eq!(applied.session.state, AutomationSessionState::Paused);
    assert_eq!(
        operator.state_of(&operator.session.clone())?,
        ("PAUSED".to_owned(), None)
    );
    assert_eq!(operator.state_of(&held)?, readback);
    Ok(())
}

#[test]
fn acknowledgement_from_a_running_unfenced_session_ends_paused() -> Result<(), LabError> {
    let mut fixture = Fixture::new("running", &[krw(100_000)], None)?;
    assert_eq!(fixture.view(5)?.state, AutomationSessionState::Running);
    let applied = fixture.acknowledge("ack-running", 10, "50000", &[krw(150_000)])?;
    assert_eq!(applied.session.state, AutomationSessionState::Paused);
    assert_eq!(fixture.events_of(&fixture.session, "PAUSED")?, 1);
    Ok(())
}

#[test]
fn acknowledgement_settles_each_live_session_on_the_account_by_its_state() -> Result<(), LabError> {
    let mut fixture = Fixture::new("sessions", &[krw(100_000)], None)?;
    let acting = fixture.session.clone();
    let running = fixture.seed_session("flow-running", "RUNNING", None)?;
    let paused = fixture.seed_session("flow-paused", "PAUSED", None)?;
    let restart_reason = "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";
    let held = fixture.seed_session("flow-held", "NEEDS_RECONCILIATION", Some(restart_reason))?;
    let stopped = fixture.seed_session("flow-stopped", "STOPPED", None)?;
    let paused_before = fixture.sequence_of(&paused)?;
    let applied = fixture.acknowledge("ack-sessions", 10, "50000", &[krw(150_000)])?;

    let affected = |session: &AutomationSessionId,
                    previous_state: AutomationSessionState,
                    state: AutomationSessionState| {
        AutomationAccountFlowAffectedSession {
            session_id: session.clone(),
            previous_state,
            state,
            holds_position: false,
        }
    };
    let acknowledgement = applied
        .account_flow_acknowledgement
        .ok_or_else(|| LabError::DataCorrupt("acknowledgement receipt missing".into()))?;
    assert_eq!(
        acknowledgement.affected_sessions,
        vec![
            affected(
                &acting,
                AutomationSessionState::Running,
                AutomationSessionState::Paused
            ),
            affected(
                &held,
                AutomationSessionState::NeedsReconciliation,
                AutomationSessionState::NeedsReconciliation
            ),
            affected(
                &paused,
                AutomationSessionState::Paused,
                AutomationSessionState::Paused
            ),
            affected(
                &running,
                AutomationSessionState::Running,
                AutomationSessionState::Paused
            ),
        ]
    );
    // Every session that received the acknowledgement event advanced its
    // sequence, so a command prepared before it conflicts.
    assert_eq!(fixture.sequence_of(&paused)?, paused_before + 1);
    let stale_resume = AutomationSessionWrite::Resume {
        request_id: RequestId::new("stale-resume-after-acknowledgement")?,
        session_id: paused.clone(),
        expected_sequence: paused_before,
    };
    let resume_at = fixture.at(20);
    fixture
        .store
        .automation_begin_request(&stale_resume, None, resume_at)?;
    match fixture
        .store
        .automation_write_with_policy(&stale_resume, None, None, resume_at, POLICY)
    {
        Err(LabError::Conflict(reason)) => {
            assert!(reason.contains("sequence conflict"), "{reason}");
        }
        other => panic!("expected a stale resume to conflict, got {other:?}"),
    }

    for session in [&acting, &running] {
        assert_eq!(fixture.state_of(session)?, ("PAUSED".to_owned(), None));
        assert_eq!(fixture.events_of(session, "PAUSED")?, 1);
        assert_eq!(fixture.events_of(session, "BASELINE_RECORDED")?, 1);
    }
    assert_eq!(fixture.state_of(&paused)?, ("PAUSED".to_owned(), None));
    assert_eq!(fixture.events_of(&paused, "PAUSED")?, 0);
    assert_eq!(fixture.events_of(&paused, "BASELINE_RECORDED")?, 1);
    assert_eq!(
        fixture.state_of(&held)?,
        (
            "NEEDS_RECONCILIATION".to_owned(),
            Some(restart_reason.to_owned())
        )
    );
    assert_eq!(fixture.events_of(&held, "PAUSED")?, 0);
    assert_eq!(fixture.events_of(&held, "BASELINE_RECORDED")?, 1);
    assert_eq!(fixture.state_of(&stopped)?, ("STOPPED".to_owned(), None));
    assert_eq!(
        fixture.count(
            "SELECT COUNT(*) FROM automation_session_events WHERE session_id='flow-stopped'"
        )?,
        0
    );
    Ok(())
}

#[test]
fn a_divergent_read_leaves_a_held_session_reason_through_the_acknowledgement()
-> Result<(), LabError> {
    let reference = [krw(100_000), coin("BTC", 1)];
    let mut fixture = Fixture::new("held-fence", &reference, Some(1_000))?;
    let acting = fixture.session.clone();
    let restart_reason = "PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK";
    let held = fixture.seed_session("flow-held", "NEEDS_RECONCILIATION", Some(restart_reason))?;
    let held_state = (
        "NEEDS_RECONCILIATION".to_owned(),
        Some(restart_reason.to_owned()),
    );
    let deposited = [krw(150_000), coin("BTC", 1)];

    // The read taken for the held session diverges before anyone acknowledges.
    assert!(matches!(
        fixture.record(5, &deposited),
        Err(LabError::BlockedEvidence(_))
    ));
    assert_eq!(
        fixture.state_of(&acting)?,
        (
            "NEEDS_RECONCILIATION".to_owned(),
            Some(ACCOUNT_FLOW_RECONCILIATION_REASON.to_owned())
        )
    );
    assert_eq!(fixture.state_of(&held)?, held_state);
    assert_eq!(fixture.events_of(&held, "NEEDS_RECONCILIATION")?, 0);

    let applied = fixture.acknowledge("ack-held", 10, "50000", &deposited)?;
    assert_eq!(fixture.state_of(&acting)?, ("PAUSED".to_owned(), None));
    assert_eq!(fixture.state_of(&held)?, held_state);
    assert_eq!(fixture.events_of(&held, "PAUSED")?, 0);
    let affected = applied
        .account_flow_acknowledgement
        .map(|acknowledgement| acknowledgement.affected_sessions)
        .unwrap_or_default();
    assert_eq!(
        affected,
        vec![
            AutomationAccountFlowAffectedSession {
                session_id: acting,
                previous_state: AutomationSessionState::NeedsReconciliation,
                state: AutomationSessionState::Paused,
                holds_position: true,
            },
            AutomationAccountFlowAffectedSession {
                session_id: held,
                previous_state: AutomationSessionState::NeedsReconciliation,
                state: AutomationSessionState::NeedsReconciliation,
                holds_position: true,
            },
        ]
    );
    Ok(())
}

#[test]
fn a_stale_unevaluable_read_still_renders_the_view_with_a_block_reason() -> Result<(), LabError> {
    let fixture = Fixture::new("unevaluable", &[krw(100_000)], None)?;
    // A recorded read the ledger comparison rejects as corrupt.
    let balances = [krw(100_000), krw(0)];
    let balances_json = serde_json::to_string(&balances).map_err(json_error)?;
    let digest = ContentHash::of_value(&balances)?;
    let observed_at = fixture.at(1);
    fixture
        .store
        .connection
        .execute(
            "INSERT INTO automation_account_snapshots(\
                 snapshot_sequence,account_identity,observed_at_utc,source_mode,balances_json,\
                 balances_digest,created_at_utc\
             ) SELECT MAX(snapshot_sequence)+1,?1,?2,'LIVE',?3,?4,?2 \
               FROM automation_account_snapshots",
            params![
                fixture.account,
                observed_at.to_rfc3339(),
                balances_json,
                digest.as_str()
            ],
        )
        .map_err(sql_error)?;

    let stale_at = 2 + i64::from(baseline_test_risk_policy()?.max_balance_age_seconds);
    let risk = fixture.risk(stale_at)?;
    assert!(
        risk.effective_loss
            .block_reasons
            .iter()
            .any(|reason| reason == "LIVE_ACTIVATION_ACCOUNT_SNAPSHOT_NOT_FRESH"),
        "{:?}",
        risk.effective_loss.block_reasons
    );
    let flow = risk
        .external_account_flow
        .ok_or_else(|| LabError::DataCorrupt("external account flow projection missing".into()))?;
    assert!(flow.unexplained.is_none());

    // A fresh read the loss guard depends on still fails closed.
    assert!(matches!(fixture.view(1), Err(LabError::DataCorrupt(_))));
    Ok(())
}

#[test]
fn own_fills_and_fees_before_a_deposit_keep_the_loss_guard_exact() -> Result<(), LabError> {
    let mut fixture = Fixture::new("fills", &[krw(100_000)], None)?;
    let order = fixture.admit_entry(5, "fill-before-deposit")?;
    let filled_at = fixture.at(6).to_rfc3339();
    let identifier = order.client_identifier.as_str().to_owned();
    fixture
        .store
        .connection
        .execute_batch(&format!(
            "UPDATE automation_orders SET state='FILLED',executed_volume='500',remaining_volume='0',\
                 paid_fee_krw='2.5',remaining_fee_krw='0',trades_count=1,updated_at_utc='{filled_at}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_risk_reservations SET state='RELEASED',released_at_utc='{filled_at}' \
               WHERE client_identifier='{identifier}';
             UPDATE automation_intents SET state='ORDER_RECONCILED' \
               WHERE intent_id=(SELECT intent_id FROM automation_orders WHERE client_identifier='{identifier}');
             INSERT INTO automation_fills(trade_uuid,client_identifier,session_id,market,side,price_krw,\
                 volume,funds_krw,trade_time_utc,source_digest,created_at_utc) \
               VALUES ('own-fill','{identifier}','{session}','KRW-BTC','BID','10','500','5000',\
                       '{filled_at}','fixture','{filled_at}');
             INSERT INTO automation_fee_accruals(client_identifier,sequence,delta_paid_fee_krw,\
                 cumulative_paid_fee_krw,observed_at_utc) \
               VALUES ('{identifier}',1,'2.5','2.5','{filled_at}');",
            session = fixture.session.as_str(),
        ))
        .map_err(sql_error)?;
    let traded = [coin("BTC", 500), krw_exact("94997.5")?];
    fixture.record(7, &traded)?;
    let deposited = [coin("BTC", 500), krw_exact("144997.5")?];
    assert!(fixture.record(10, &deposited).is_err());
    assert_eq!(
        fixture
            .flow(10)?
            .unexplained
            .and_then(|unexplained| unexplained.delta_krw),
        Some(amount("50000")?)
    );
    fixture.acknowledge("ack-after-fills", 20, "50000", &deposited)?;
    // 144,997.5 KRW + 500 BTC at 10 = 149,997.5 against 100,000 + 50,000:
    // only the 2.5 KRW fee is a loss.
    let risk = fixture.risk(20)?;
    assert_eq!(
        risk.effective_loss.used_krw,
        Some(QuoteAmount::new(amount("2.5")?.get())?)
    );
    assert!(!risk.effective_loss.admission_blocked);
    Ok(())
}

#[test]
fn projection_separates_acknowledged_deposits_and_withdrawals() -> Result<(), LabError> {
    let mut fixture = Fixture::new("split", &[krw(100_000)], None)?;
    fixture.acknowledge("ack-split-deposit", 10, "50000", &[krw(150_000)])?;
    fixture.acknowledge("ack-split-withdrawal", 20, "-20000", &[krw(130_000)])?;
    let flow = fixture.flow(20)?;
    assert_eq!(flow.acknowledged_flow_krw, amount("30000")?);
    assert_eq!(
        flow.acknowledged_deposits_krw,
        QuoteAmount::new(Decimal::from(50_000))?
    );
    assert_eq!(
        flow.acknowledged_withdrawals_krw,
        QuoteAmount::new(Decimal::from(20_000))?
    );
    assert_eq!(flow.acknowledgement_count, 2);
    assert_eq!(flow.adjusted_reference_equity_krw, Some(amount("130000")?));
    Ok(())
}

#[test]
fn acknowledgement_rows_survive_insert_or_replace() -> Result<(), LabError> {
    let mut fixture = Fixture::new("replace", &[krw(100_000)], None)?;
    fixture.acknowledge("ack-replace", 10, "50000", &[krw(150_000)])?;
    let original: (String, i64) = fixture
        .store
        .connection
        .query_row(
            "SELECT amount_krw,snapshot_sequence FROM automation_account_flow_acknowledgements",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sql_error)?;
    for statement in [
        "INSERT OR REPLACE INTO automation_account_flow_acknowledgements \
         SELECT request_id,account_identity,session_id,currency,'1',snapshot_sequence,\
                control_sequence,acknowledged_at_utc FROM automation_account_flow_acknowledgements",
        "REPLACE INTO automation_account_flow_acknowledgements \
         SELECT 'ack-other',account_identity,session_id,currency,'1',snapshot_sequence,\
                control_sequence,acknowledged_at_utc FROM automation_account_flow_acknowledgements",
    ] {
        let replaced = fixture.store.connection.execute(statement, []);
        assert!(
            matches!(&replaced, Err(error) if error.to_string().contains("append-only")),
            "{replaced:?}"
        );
    }
    let after: (String, i64) = fixture
        .store
        .connection
        .query_row(
            "SELECT amount_krw,snapshot_sequence FROM automation_account_flow_acknowledgements",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sql_error)?;
    assert_eq!(after, original);
    Ok(())
}

#[test]
fn a_later_acknowledgement_leaves_a_past_debrief_observation_unchanged() -> Result<(), LabError> {
    let mut fixture = Fixture::new("debrief", &[krw(100_000)], None)?;
    let deposited = [krw(150_000)];
    assert!(fixture.record(10, &deposited).is_err());
    let session = fixture.view(10)?;
    let window_end = fixture.at(10);
    let as_of = fixture.at(100);
    let before = fixture.store.automation_debrief_equity(
        &session,
        fixture.start,
        Some(window_end),
        as_of,
    )?;
    fixture.acknowledge("ack-debrief", 20, "50000", &deposited)?;
    fixture.record(30, &deposited)?;
    let after = fixture.store.automation_debrief_equity(
        &session,
        fixture.start,
        Some(window_end),
        as_of,
    )?;
    assert!(before.1.is_some());
    assert_eq!(
        ContentHash::of_value(&before)?,
        ContentHash::of_value(&after)?
    );
    Ok(())
}

fn refusal_code(
    result: Result<AutomationSessionCommandResponse, LabError>,
) -> Option<RefusalReasonCode> {
    match result {
        Ok(response) => panic!("expected a refusal, got {response:?}"),
        Err(error) => {
            let hint = serde_json::to_value(error.actionable_hint())
                .unwrap_or_else(|failure| panic!("hint must serialize: {failure}"));
            let code = error.actionable_hint().reason_code;
            assert_eq!(
                hint.get("reason_code").and_then(serde_json::Value::as_str),
                code.map(RefusalReasonCode::as_str),
                "{error}"
            );
            code
        }
    }
}

#[test]
fn every_acknowledgement_refusal_carries_its_reason_code() -> Result<(), LabError> {
    let mut fixture = Fixture::new("codes", &[coin("BTC", 10), krw(100_000)], Some(10_000))?;
    assert_eq!(
        refusal_code(fixture.acknowledge("ack-nothing", 5, "1", &[coin("BTC", 10), krw(100_000)])),
        Some(RefusalReasonCode::NoKrwDifference)
    );
    // The same request again replays the durable rejection with its code.
    let replayed = fixture.acknowledge("ack-nothing", 5, "1", &[coin("BTC", 10), krw(100_000)]);
    assert!(
        matches!(&replayed, Err(error) if error.to_string().starts_with("CONFLICT: CONFLICT: NO_KRW_DIFFERENCE: ")),
        "{replayed:?}"
    );
    assert_eq!(
        refusal_code(replayed),
        Some(RefusalReasonCode::NoKrwDifference)
    );
    let deposited = [coin("BTC", 10), krw(150_000)];
    assert!(fixture.record(10, &deposited).is_err());
    let sequence = fixture.view(10)?.sequence;
    let unconfirmed = fixture.write("ack-unconfirmed", sequence, "50000", "yes")?;
    assert_eq!(
        refusal_code(fixture.acknowledge_write(&unconfirmed, 10, &deposited)),
        Some(RefusalReasonCode::ConfirmationRequired)
    );
    let stale = fixture.write(
        "ack-stale",
        sequence + 1,
        "50000",
        ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
    )?;
    assert_eq!(
        refusal_code(fixture.acknowledge_write(&stale, 10, &deposited)),
        Some(RefusalReasonCode::SessionSequenceConflict)
    );
    assert_eq!(
        refusal_code(fixture.acknowledge("ack-wrong", 20, "40000", &deposited)),
        Some(RefusalReasonCode::AccountFlowDeltaMismatch)
    );
    // A replayed rejection keeps the code of the refusal it replays.
    assert_eq!(
        refusal_code(fixture.acknowledge("ack-wrong", 30, "40000", &deposited)),
        Some(RefusalReasonCode::AccountFlowDeltaMismatch)
    );
    assert_eq!(
        refusal_code(fixture.acknowledge("ack-coin", 40, "50000", &[coin("BTC", 9), krw(150_000)])),
        Some(RefusalReasonCode::NonKrwCurrencyDiffers)
    );

    let mut pending = Fixture::new("codes-pending", &[coin("BTC", 10), krw(100_000)], None)?;
    assert_eq!(
        refusal_code(pending.acknowledge(
            "ack-pending",
            10,
            "50000",
            &[coin("BTC", 10), krw(150_000)]
        )),
        Some(RefusalReasonCode::LiveActivationReferenceMarksPending)
    );
    let mut missing = Fixture::without_reference("codes-missing", None)?;
    assert_eq!(
        refusal_code(missing.acknowledge("ack-missing", 10, "50000", &[krw(150_000)])),
        Some(RefusalReasonCode::LiveActivationReferenceMissing)
    );
    let mut orders = Fixture::new("codes-orders", &[krw(100_000)], None)?;
    orders.admit_entry(5, "reserved-before-code")?;
    assert_eq!(
        refusal_code(orders.acknowledge("ack-orders", 10, "50000", &[krw(150_000)])),
        Some(RefusalReasonCode::OpenOrReservedOrders)
    );
    let mut stopped = Fixture::new("codes-stopped", &[krw(100_000)], None)?;
    stopped
        .store
        .connection
        .execute(
            "UPDATE automation_sessions SET state='STOPPED' WHERE session_id=?1",
            [stopped.session.as_str()],
        )
        .map_err(sql_error)?;
    stopped.seed_session("codes-stopped-beside-running", "RUNNING", None)?;
    assert_eq!(
        refusal_code(stopped.acknowledge("ack-stopped", 10, "50000", &[krw(150_000)])),
        Some(RefusalReasonCode::SessionStateNotAcknowledgeable)
    );
    let mut unknown = Fixture::new("codes-unknown", &[krw(100_000)], None)?;
    unknown.session = AutomationSessionId::new("automation-session-that-does-not-exist")?;
    let write = unknown.write(
        "ack-unknown",
        1,
        "50000",
        ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
    )?;
    assert_eq!(
        refusal_code(unknown.acknowledge_write(&write, 10, &[krw(150_000)])),
        Some(RefusalReasonCode::UnknownSession)
    );
    // An error outside the classified refusals carries no code at all.
    let unclassified = LabError::Conflict("automation command was previously rejected".into());
    assert_eq!(unclassified.actionable_hint().reason_code, None);
    assert!(
        serde_json::to_value(unclassified.actionable_hint())
            .map_err(|error| LabError::Internal(error.to_string()))?
            .get("reason_code")
            .is_none()
    );
    Ok(())
}

#[test]
fn disabled_live_trading_and_a_session_changed_mid_write_refuse_with_their_codes()
-> Result<(), LabError> {
    let mut disabled = Fixture::new("disabled", &[krw(100_000)], None)?;
    let deposited = [krw(150_000)];
    assert!(disabled.record(5, &deposited).is_err());
    let sequence = disabled.view(5)?.sequence;
    let write = disabled.write(
        "ack-disabled",
        sequence,
        "50000",
        ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
    )?;
    let at = disabled.at(10);
    let refused = disabled
        .store
        .automation_acknowledge_account_flow_with_policy(
            &write,
            at,
            &deposited,
            LiveExecutionPolicy::Disabled,
        );
    assert!(
        matches!(&refused, Err(error) if error.to_string() == "BLOCKED_EVIDENCE: LIVE_TRADING_DISABLED"),
        "{refused:?}"
    );
    assert_eq!(
        refusal_code(refused),
        Some(RefusalReasonCode::LiveTradingDisabled)
    );

    // The session row refuses the guarded update, as a concurrent change would.
    let mut changed = Fixture::new("changed", &[krw(100_000)], None)?;
    assert!(changed.record(5, &deposited).is_err());
    changed
        .store
        .connection
        .execute_batch(
            "CREATE TEMP TRIGGER hold_session BEFORE UPDATE ON automation_sessions \
             BEGIN SELECT RAISE(IGNORE); END;",
        )
        .map_err(sql_error)?;
    let refused = changed.acknowledge("ack-changed", 10, "50000", &deposited);
    assert!(
        matches!(&refused, Err(error) if error.to_string().starts_with("CONFLICT: SESSION_CHANGED: ")),
        "{refused:?}"
    );
    assert_eq!(
        refusal_code(refused),
        Some(RefusalReasonCode::SessionChanged)
    );
    assert_eq!(
        changed.request_state("ack-changed")?,
        AutomationRequestReadbackState::Rejected
    );

    // Unclassified rejections carry no code: a request id reused with
    // another payload, and a read the ledger cannot judge yet.
    let other_payload = changed.write(
        "ack-changed",
        changed.view(10)?.sequence,
        "40000",
        ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW_CONFIRMATION,
    )?;
    let refused = changed.acknowledge_write(&other_payload, 10, &deposited);
    assert!(
        matches!(&refused, Err(LabError::Conflict(reason)) if reason.contains("was reused")),
        "{refused:?}"
    );
    assert_eq!(refusal_code(refused), None);
    Ok(())
}

#[test]
fn the_unexplained_flow_previews_the_sessions_an_acknowledgement_would_settle()
-> Result<(), LabError> {
    let preview = |session: &AutomationSessionId, state, holds_position| {
        AutomationAccountFlowSessionPreview {
            session_id: session.clone(),
            state,
            holds_position,
        }
    };
    let reference = [krw(100_000), coin("BTC", 1)];
    let mut holding = Fixture::new("preview-holding", &reference, Some(1_000))?;
    let acting = holding.session.clone();
    // The divergent read fences the paused session as well; the stopped one
    // is not settled by an acknowledgement and is not listed.
    let paused = holding.seed_session("preview-paused", "PAUSED", None)?;
    holding.seed_session("preview-stopped", "STOPPED", None)?;
    assert!(holding.record(5, &[krw(150_000), coin("BTC", 1)]).is_err());
    let unexplained = holding
        .flow(5)?
        .unexplained
        .ok_or_else(|| LabError::DataCorrupt("deposit must be unexplained".into()))?;
    assert_eq!(
        unexplained.affected_sessions,
        Some(vec![
            preview(&acting, AutomationSessionState::NeedsReconciliation, true),
            preview(&paused, AutomationSessionState::NeedsReconciliation, true),
        ])
    );

    let mut flat = Fixture::new("preview-flat", &[krw(100_000)], None)?;
    let acting = flat.session.clone();
    assert!(flat.record(5, &[krw(150_000)]).is_err());
    let unexplained = flat
        .flow(5)?
        .unexplained
        .ok_or_else(|| LabError::DataCorrupt("deposit must be unexplained".into()))?;
    assert_eq!(
        unexplained.affected_sessions,
        Some(vec![preview(
            &acting,
            AutomationSessionState::NeedsReconciliation,
            false
        )])
    );
    // A projection stored before the preview existed reads as not evaluated,
    // never as "no session affected".
    let mut stored = serde_json::to_value(&unexplained)
        .map_err(|error| LabError::Internal(error.to_string()))?;
    if let Some(object) = stored.as_object_mut() {
        object.remove("affected_sessions");
    }
    let legacy: AutomationUnexplainedAccountFlow = serde_json::from_value(stored)
        .map_err(|error| LabError::ContractParse(error.to_string()))?;
    assert_eq!(legacy.affected_sessions, None);
    Ok(())
}

/// Rows the compatibility fixture adds by raw SQL with placeholder `'{}'`
/// JSON that no test decodes: a policy and its revision, a paper session and
/// its market checkpoint, a plan, a job and its attempt, a run and its run
/// models.
const COMPATIBILITY_FIXTURE_SQL: &str = r#"
INSERT INTO policies(policy_id,family,origin,created_at_ms,head_revision_id,revision_count,name)
VALUES ('compat-policy','RULES','OPERATOR',1792152000000,'compat-revision',1,'compat');
INSERT INTO policy_revisions(policy_id,revision_id,revision_number,parent_revision_id,request_id,
    request_digest,definition_digest,created_at_ms,name,definition_json)
VALUES ('compat-policy','compat-revision',1,NULL,'compat-policy-request',
    'sha256:compat-request','sha256:compat-definition',1792152000000,'compat','{}');
INSERT INTO paper_sessions(session_id,origin_request_id,state,sequence,schema_version,
    engine_version,policy_id,policy_revision_id,policy_ref_json,decision_interval,
    execution_resolution,latency_ms,execution_json,markets_json,created_at_utc,started_at_utc,
    event_count,view_json)
VALUES ('compat-paper','compat-paper-request','PAUSED',3,'1','compat-engine','compat-policy',
    'compat-revision','{"policy_id":"compat-policy"}','h1','m1',0,'{}','["KRW-BTC"]',
    '2026-10-15T12:00:00Z','2026-10-15T12:00:00Z',0,'{}');
INSERT INTO paper_market_checkpoints(session_id,market_order,market,sequence,schema_version,
    engine_version,checkpoint_digest,checkpoint_json,updated_at_utc)
VALUES ('compat-paper',0,'KRW-BTC',3,'1','compat-engine','sha256:compat-checkpoint',
    '{"market":"KRW-BTC","cursor":3}','2026-10-15T13:00:00Z');
INSERT INTO plans(id,request_id,config_digest,input_digest,original_request_json,resolved_plan_json)
VALUES ('compat-plan','compat-plan-request',
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb','{}','{}');
INSERT INTO jobs VALUES ('compat-job','compat-job-request',
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','BACKTEST','{}',1,'SUCCEEDED',0);
INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,state_json,progress_stage,
    committed_records,last_committed_event_seq,queued_at_ms,started_at_ms)
VALUES ('compat-attempt','compat-job',1,
    'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa','SUCCEEDED','{}','done',0,0,0,0);
INSERT INTO runs(id,job_id,attempt_id,plan_id,state,created_at_ms,last_committed_event_seq,manifest_json)
VALUES ('compat-run','compat-job','compat-attempt','compat-plan','COMPLETED',0,0,'{}');
INSERT INTO run_models(run_id,model_id,market,strategy_kind,strategy_json)
VALUES ('compat-run','compat-model','KRW-BTC','S1','{}');
"#;

/// Writes the gzip-compressed storage compatibility fixture to the path in
/// `SKY_BACKCRAFT_STORAGE_COMPAT_FIXTURE`; the compatibility pins in
/// `storage/migrations/compatibility_tests.rs` read the result. The committed
/// fixture is never regenerated; this stays so what wrote it can be read.
///
/// What the fixture holds:
/// - written by store calls: the trading control, account reads, an
///   account-flow acknowledgement and the resume after it, one decided and
///   admitted order with its intent and risk reservation, and the live-order
///   control;
/// - the LIVE automation session row itself: inserted by raw SQL with a real
///   frozen policy and risk policy, its feed cursors then set by raw SQL;
/// - written by raw SQL with placeholder `'{}'` JSON that no test decodes: a
///   policy and its revision, a paper session and its market checkpoint, a
///   plan, a job and its attempt, a run and its run models;
/// - no rows at all: automation fills, fee accruals, private-stream
///   observations, account day baselines, debrief receipts, paper events,
///   run orders and fills, the run ledger and live-order fail-safe closures.
///
/// The journey fixture in the runtime's job tests covers those with real
/// writes and decodes every row through the production readers.
#[test]
#[ignore = "generates the storage compatibility fixture on request"]
fn generate_storage_compatibility_fixture() -> Result<(), LabError> {
    use std::io::Write as _;
    let output = std::env::var_os("SKY_BACKCRAFT_STORAGE_COMPAT_FIXTURE")
        .map(PathBuf::from)
        .ok_or_else(|| {
            LabError::InvalidConfig("SKY_BACKCRAFT_STORAGE_COMPAT_FIXTURE is not set".into())
        })?;
    let mut fixture = Fixture::new("compat", &[krw(100_000)], None)?;
    let deposited = [krw(150_000)];
    let applied = fixture.acknowledge("compat-acknowledgement", 10, "50000", &deposited)?;
    let resume = AutomationSessionWrite::Resume {
        request_id: RequestId::new("compat-resume")?,
        session_id: fixture.session.clone(),
        expected_sequence: applied.session.sequence,
    };
    let resume_at = fixture.at(30);
    fixture
        .store
        .automation_begin_request(&resume, None, resume_at)?;
    fixture
        .store
        .automation_write_with_policy(&resume, None, None, resume_at, POLICY)?;
    fixture.admit_entry(30, "compat-entry")?;

    let observed = fixture.at(40).to_rfc3339();
    fixture
        .store
        .initialize_live_order_control("compat-boot", true, &observed)?;
    fixture.store.live_order_control_begin(
        backcraft_upbit::upbit::live_order_control::LiveOrderControlAction::Enable,
        "compat-live-order-enable",
        0,
        "compat-boot",
        None,
        false,
        false,
        &observed,
    )?;
    fixture
        .store
        .live_order_control_finish("compat-live-order-enable", true, None, &observed)?;
    fixture
        .store
        .connection
        .execute_batch(COMPATIBILITY_FIXTURE_SQL)
        .map_err(sql_error)?;

    let database = output.with_extension("vacuum");
    fixture
        .store
        .connection
        .execute("VACUUM INTO ?1", [database.to_string_lossy().as_ref()])
        .map_err(sql_error)?;
    let bytes = std::fs::read(&database).map_err(|error| LabError::Internal(error.to_string()))?;
    std::fs::remove_file(&database).map_err(|error| LabError::Internal(error.to_string()))?;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    encoder
        .write_all(&bytes)
        .map_err(|error| LabError::Internal(error.to_string()))?;
    let compressed = encoder
        .finish()
        .map_err(|error| LabError::Internal(error.to_string()))?;
    std::fs::write(&output, compressed).map_err(|error| LabError::Internal(error.to_string()))
}

/// A venue fee with more than eight decimals leaves the ledger
/// 0.000000005 KRW above the 8-decimal venue balance. That is not an account flow.
#[test]
fn venue_rounding_of_krw_is_not_an_account_flow() {
    let totals = |krw: &str, btc: &str| {
        std::collections::BTreeMap::from([
            ("KRW".to_owned(), Decimal::from_str_exact(krw).unwrap()),
            ("BTC".to_owned(), Decimal::from_str_exact(btc).unwrap()),
        ])
    };
    let rounded = super::AccountLedgerComparison {
        expected: totals("500000.123456785", "0.00025001"),
        actual: totals("500000.12345678", "0.00025001"),
    };
    assert_eq!(rounded.first_divergence(), None);

    let flows = super::AccountLedgerComparison {
        expected: totals("500000.123456785", "0.00025001"),
        actual: totals("500000.11345678", "0.00025000"),
    };
    assert_eq!(flows.differing_currencies(), ["BTC", "KRW"]);
}
