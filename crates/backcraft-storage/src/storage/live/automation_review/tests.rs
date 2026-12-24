use super::*;
use backcraft_contracts::{
    AssetQuantity, CandleRecord, PolicyDefinition, PolicyId, PolicyOrigin, PolicyRevisionId,
    StrategyKind,
};
use backcraft_upbit::upbit::client::UpbitAccountBalance;
use rusqlite::params;
use rust_decimal::Decimal;
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};

static ROOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct ReviewFixture {
    root: std::path::PathBuf,
    store: Store,
    session_id: AutomationSessionId,
}

impl ReviewFixture {
    fn new() -> Result<Self, LabError> {
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-review-{}-{}",
            std::process::id(),
            ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root)
            .map_err(|error| LabError::Internal(format!("create review test root: {error}")))?;
        let store = Store::open(&root)?;
        let definition =
            backcraft_engine::engine::test_support::always_long_policy("review-policy").definition;
        let frozen_policy = test_frozen_policy(StrategyKind::Other, definition)?;
        let session_id = AutomationSessionId::new("review-session")?;
        let created = time("2026-10-14T00:00:00Z")?;
        let risk = AutomationRiskPolicy {
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_order_notional_krw: QuoteAmount::new(Decimal::from(50_000))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(500_000))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(100_000))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(10_000))?,
            max_open_orders: 2,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 3_600,
            max_feed_age_seconds: 3_600,
            max_spread_bps: None,
            max_estimated_slippage_bps: None,
            max_orderbook_age_seconds: None,
            block_warning_market_entries: false,
            trailing_stop_bps: None,
            breakeven_trigger_bps: None,
            breakeven_offset_bps: None,
        };
        store
            .connection
            .execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                 ) VALUES (?1,'review-start','mock:review-account','MOCK','RUNNING',1,?2,?3,\
                           'KRW-BTC','h1',?4,'{}',?5,?5)",
                params![
                    session_id.as_str(),
                    serde_json::to_string(&frozen_policy.reference).map_err(super::super::super::json_error)?,
                    serde_json::to_string(&frozen_policy).map_err(super::super::super::json_error)?,
                    serde_json::to_string(&risk).map_err(super::super::super::json_error)?,
                    created.to_rfc3339(),
                ],
            )
            .map_err(super::super::super::sql_error)?;
        Ok(Self {
            root,
            store,
            session_id,
        })
    }

    fn add_decision(
        &mut self,
        sequence: u32,
        action: &str,
        evaluation: &serde_json::Value,
    ) -> Result<AutomationIntentId, LabError> {
        let base = time("2026-10-14T00:00:00Z")?;
        let open_at = UtcTimestamp(base.0 + chrono::Duration::hours(i64::from(sequence)));
        self.add_decision_at(sequence, open_at, action, evaluation)
    }

    fn add_decision_at(
        &mut self,
        sequence: u32,
        open_at: UtcTimestamp,
        action: &str,
        evaluation: &serde_json::Value,
    ) -> Result<AutomationIntentId, LabError> {
        let close_at = UtcTimestamp(open_at.0 + CandleInterval::H1.duration());
        let open_text = open_at.0.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let close_text = close_at
            .0
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let observation = observation_at(
            &open_text,
            &close_text,
            Decimal::from(100 + i64::from(sequence)),
        )?;
        let intent_id = AutomationIntentId::from_seed(&format!("review-decision-{sequence}"));
        let received =
            UtcTimestamp(observation.candle.close_time_utc.0 + chrono::Duration::seconds(1));
        self.store.automation_record_decision(
            &self.session_id,
            &observation,
            "{}",
            &intent_id,
            action,
            evaluation,
            received,
        )?;
        Ok(intent_id)
    }

    fn add_prestart_decision(
        &mut self,
        action: &str,
        marker_key: &str,
        marker_value: &str,
    ) -> Result<AutomationIntentId, LabError> {
        self.store
            .connection
            .execute(
                "UPDATE automation_sessions SET state='NEEDS_RECONCILIATION', \
                 recovery_reason='PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' \
                 WHERE session_id=?1",
                [self.session_id.as_str()],
            )
            .map_err(super::super::super::sql_error)?;
        let candle = observation_at(
            "2026-01-01T22:00:00Z",
            "2026-01-01T23:00:00Z",
            Decimal::from(90),
        )?;
        let intent_id = AutomationIntentId::from_seed("review-prestart-intent");
        let mut evaluation = serde_json::json!({
            "decision_time": candle.candle.close_time_utc,
            "completed_bars_seen": 10,
        });
        evaluation
            .as_object_mut()
            .ok_or_else(|| LabError::Internal("warmup fixture evaluation is not an object".into()))?
            .insert(marker_key.to_owned(), serde_json::json!(marker_value));
        self.store.automation_record_decision(
            &self.session_id,
            &candle,
            "{}",
            &intent_id,
            action,
            &evaluation,
            time("2026-10-14T00:00:01Z")?,
        )?;
        Ok(intent_id)
    }

    fn add_warmup_candle(&mut self) -> Result<CandleObservation, LabError> {
        let candle = observation_at(
            "2026-10-13T23:00:00Z",
            "2026-10-14T00:00:00Z",
            Decimal::from(90),
        )?;
        assert!(self.store.automation_record_candle(
            &self.session_id,
            &candle,
            "{}",
            time("2026-10-14T00:00:01Z")?,
        )?);
        Ok(candle)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the synthetic partial order fixture seeds mutually linked order, fill, fee and event facts"
    )]
    fn add_partial_buy(
        &mut self,
        intent_id: &AutomationIntentId,
        opening_base: Option<Decimal>,
        opening_mode: &str,
        opening_observed_at: &str,
    ) -> Result<(), LabError> {
        let client_identifier = AutomationOrderIdentifier::from_intent(intent_id);
        let order_time = time("2026-10-14T02:00:02Z")?;
        if let Some(base_balance) = opening_base {
            let observed_at = time(opening_observed_at)?;
            let recorded_at = UtcTimestamp(observed_at.0 + chrono::Duration::seconds(1));
            let balances = vec![UpbitAccountBalance {
                currency: "BTC".into(),
                balance: base_balance,
                locked: Decimal::new(5, 2),
                avg_buy_price: Decimal::from(80),
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            }];
            self.store
                .connection
                .execute(
                    "INSERT INTO automation_account_snapshots(\
                         snapshot_sequence,account_identity,observed_at_utc,source_mode,\
                         balances_json,balances_digest,created_at_utc\
                     ) VALUES (1,'mock:review-account',?1,?2,?3,?4,?5)",
                    params![
                        observed_at.to_rfc3339(),
                        opening_mode,
                        serde_json::to_string(&balances)
                            .map_err(super::super::super::json_error)?,
                        ContentHash::of_value(&balances)?.as_str(),
                        recorded_at.to_rfc3339(),
                    ],
                )
                .map_err(super::super::super::sql_error)?;
        }
        self.store
            .connection
            .execute(
                "INSERT INTO automation_orders(\
                     client_identifier,intent_id,session_id,account_identity,order_request_json,\
                     rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                     decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                     reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                     locked_amount,locked_currency,trades_count,venue_created_at_utc,created_at_utc,updated_at_utc\
                 ) VALUES (?1,?2,?3,'mock:review-account','{}','{}',?4,'KRW-BTC','BID',\
                           'PARTIALLY_FILLED','1000','101','1001','BTC','0','1','0.8','2','3','0.2',\
                           '800','KRW',1,?5,?5,?6)",
                params![
                    client_identifier.as_str(),
                    intent_id.as_str(),
                    self.session_id.as_str(),
                    ContentHash::of_bytes(b"review-order").as_str(),
                    order_time.to_rfc3339(),
                    time("2026-10-14T02:02:00Z")?.to_rfc3339(),
                ],
            )
            .map_err(super::super::super::sql_error)?;
        self.store
            .connection
            .execute(
                "UPDATE automation_intents SET state='ORDER_SUBMITTED' WHERE intent_id=?1",
                [intent_id.as_str()],
            )
            .map_err(super::super::super::sql_error)?;
        self.store
            .connection
            .execute(
                "INSERT INTO automation_fills(\
                     trade_uuid,client_identifier,session_id,market,side,price_krw,volume,funds_krw,\
                     trade_time_utc,source_digest,created_at_utc\
                 ) VALUES ('review-partial-fill',?1,?2,'KRW-BTC','BID','101','2','202','\
                           2026-10-14T02:01:00Z',?3,'2026-10-14T02:02:00Z')",
                params![
                    client_identifier.as_str(),
                    self.session_id.as_str(),
                    ContentHash::of_bytes(b"review-fill-source").as_str(),
                ],
            )
            .map_err(super::super::super::sql_error)?;
        self.store
            .connection
            .execute(
                "INSERT INTO automation_fee_accruals(\
                     client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
                 ) VALUES (?1,1,'0.2','0.2','2026-10-14T02:02:00Z')",
                [client_identifier.as_str()],
            )
            .map_err(super::super::super::sql_error)?;
        let next_sequence: i64 = self
            .store
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence),0)+1 FROM automation_session_events WHERE session_id=?1",
                [self.session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(super::super::super::sql_error)?;
        self.store
            .connection
            .execute(
                "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                 VALUES (?1,?2,'ORDER_ADMITTED','2026-10-14T02:00:02Z',?3)",
                params![
                    self.session_id.as_str(),
                    next_sequence,
                    serde_json::json!({
                        "intent_id": intent_id,
                        "client_identifier": client_identifier,
                        "notional_krw": "1000",
                    })
                    .to_string(),
                ],
            )
            .map_err(super::super::super::sql_error)?;
        Ok(())
    }

    fn add_account_snapshot(
        &mut self,
        sequence: i64,
        observed_at: &str,
        recorded_at: &str,
        base_balance: Decimal,
        base_locked: Decimal,
    ) -> Result<(), LabError> {
        let balances = vec![UpbitAccountBalance {
            currency: "BTC".into(),
            balance: base_balance,
            locked: base_locked,
            avg_buy_price: Decimal::from(80),
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        self.store
            .connection
            .execute(
                "INSERT INTO automation_account_snapshots(\
                     snapshot_sequence,account_identity,observed_at_utc,source_mode,\
                     balances_json,balances_digest,created_at_utc\
                 ) VALUES (?1,'mock:review-account',?2,'MOCK',?3,?4,?5)",
                params![
                    sequence,
                    observed_at,
                    serde_json::to_string(&balances).map_err(super::super::super::json_error)?,
                    ContentHash::of_value(&balances)?.as_str(),
                    recorded_at,
                ],
            )
            .map_err(super::super::super::sql_error)?;
        Ok(())
    }

    fn close(self) -> Result<(), LabError> {
        self.store.close()?;
        fs::remove_dir_all(self.root)
            .map_err(|error| LabError::Internal(format!("remove review test root: {error}")))
    }
}

fn test_frozen_policy(
    family: StrategyKind,
    definition: PolicyDefinition,
) -> Result<FrozenPolicyRevision, LabError> {
    let definition_digest = ContentHash::of_value(&definition)?;
    Ok(FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new("review-policy")?,
            revision_id: PolicyRevisionId::new("review-revision")?,
            definition_digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family,
        origin: PolicyOrigin::User,
        definition,
    })
}

fn time(value: &str) -> Result<UtcTimestamp, LabError> {
    UtcTimestamp::parse_rfc3339(value)
}

fn observation_at(
    open_at: &str,
    close_at: &str,
    close_price: Decimal,
) -> Result<CandleObservation, LabError> {
    let open = time(open_at)?;
    let close_time = time(close_at)?;
    let close = PriceKrw::new(close_price)?;
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::H1,
        open_time_utc: open,
        close_time_utc: close_time,
        open: PriceKrw::new(close_price - Decimal::ONE)?,
        high: PriceKrw::new(close_price + Decimal::ONE)?,
        low: PriceKrw::new(close_price - Decimal::from(2))?,
        close,
        volume: AssetQuantity::new(Decimal::from(5))?,
        quote_turnover: QuoteAmount::new(close_price * Decimal::from(5))?,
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

fn evaluation(decision_time: &str, extra: &str) -> serde_json::Value {
    serde_json::json!({
        "decision_time_utc": decision_time,
        "reasons": [extra],
        "indicators": {"ema": "101.25", "volatility": "0.02"},
    })
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the persisted review lifecycle regression checks pagination, linked fills, and restart identity together"
)]
fn review_details_preserve_decisions_partial_fills_and_restart_identity() -> Result<(), LabError> {
    let mut fixture = ReviewFixture::new()?;
    let warmup = fixture.add_warmup_candle()?;
    let first = fixture.add_decision(
        0,
        "HOLD",
        &serde_json::json!({
            "recovery_disposition": "WARMUP_HOLD",
            "decision_time_utc": "2026-10-14T01:00:00Z",
            "policy_evaluation": null,
        }),
    )?;
    let second = fixture.add_decision(1, "BUY", &evaluation("2026-10-14T02:00:00Z", "BUY_RULE"))?;
    fixture.add_partial_buy(&second, None, "MOCK", "2026-10-14T01:59:55Z")?;
    let third =
        fixture.add_decision(2, "SELL", &evaluation("2026-10-14T03:00:00Z", "SELL_RULE"))?;
    fixture.store.automation_reject_intent(
        &third,
        "synthetic risk fixture rejection",
        time("2026-10-14T03:00:02Z")?,
    )?;

    let first_page = fixture
        .store
        .automation_review_decisions(&fixture.session_id, 0, 2)?;
    assert_eq!(first_page.total_count, 3);
    assert_eq!(first_page.returned_count, 2);
    assert_eq!(first_page.next_offset, Some(2));
    assert_eq!(first_page.items[0].intent_id, first);
    assert_eq!(first_page.items[0].action, AutomationReviewAction::Hold);
    assert_eq!(first_page.items[1].intent_id, second);

    let detail = fixture
        .store
        .automation_review_detail(&fixture.session_id, &third)?;
    assert_eq!(detail.decision.action, AutomationReviewAction::Sell);
    assert_eq!(detail.decision.evaluation["reasons"][0], "SELL_RULE");
    let recorded_decision = detail
        .recorded_decision
        .as_ref()
        .ok_or_else(|| LabError::DataCorrupt("saved decision projection was omitted".into()))?;
    assert_eq!(
        recorded_decision.strategy_action,
        backcraft_contracts::RecordedDecisionAction::NotCaptured
    );
    assert_eq!(
        recorded_decision.constrained_action,
        backcraft_contracts::RecordedDecisionAction::NotCaptured
    );
    assert_eq!(
        recorded_decision.condition_trace_capture,
        backcraft_contracts::SavedFactCaptureStatus::NotCaptured
    );
    assert!(recorded_decision.actual_weight_at_decision.is_none());
    assert!(recorded_decision.raw_target_weight.is_none());
    assert!(recorded_decision.constrained_target_weight.is_none());
    assert!(recorded_decision.matched_rule_id.is_none());
    assert_eq!(detail.context_candles.len(), 4);
    assert_eq!(detail.context_candles[0].id, warmup.id);
    assert_eq!(
        detail.context_candles.last().map(|candle| &candle.id),
        Some(&detail.decision.observation_id)
    );
    assert!(
        detail
            .context_candles
            .iter()
            .all(|candle| candle.candle.close_time_utc <= detail.decision.decision_time_utc)
    );
    assert!(detail.events.iter().any(|event| {
        event.kind == AutomationEventKind::IntentRejected
            && event.detail["intent_id"] == third.as_str()
    }));

    let snapshot = fixture
        .store
        .automation_review_snapshot(&fixture.session_id)?;
    assert_eq!(snapshot.candles.len(), 4);
    assert!(snapshot.candles.iter().any(|candle| candle.id == warmup.id));
    assert_eq!(snapshot.orders.len(), 1);
    assert_eq!(snapshot.fills.len(), 1);
    assert_eq!(snapshot.fee_accruals.len(), 1);
    assert_eq!(
        snapshot.orders[0].order.state,
        backcraft_contracts::AutomationOrderState::PartiallyFilled
    );
    assert!(snapshot.opening_inventory.is_none());
    assert_eq!(snapshot.fills[0].fill.volume.get(), Decimal::from(2));
    assert_eq!(snapshot.fills[0].receipt_sequence, Some(1));
    assert!(!snapshot.fills[0].receipt_order_inferred);
    assert_eq!(
        snapshot.fee_accruals[0].cumulative_paid_fee_krw.get(),
        Decimal::new(2, 1)
    );
    let manifest = backcraft_reporting::reporting::automation_review::export_manifest(&snapshot)?;
    assert_eq!(manifest.session_id, fixture.session_id);
    let snapshot_bytes = serde_json::to_vec(&snapshot).map_err(super::super::super::json_error)?;
    let ReviewFixture {
        root,
        store,
        session_id,
    } = fixture;
    store.close()?;
    let mut reopened = Store::open(&root)?;
    let after_reopen = reopened.automation_review_snapshot(&session_id)?;
    assert_eq!(
        serde_json::to_vec(&after_reopen).map_err(super::super::super::json_error)?,
        snapshot_bytes
    );
    reopened.close()?;
    fs::remove_dir_all(root)
        .map_err(|error| LabError::Internal(format!("remove review test root: {error}")))?;
    Ok(())
}

#[test]
fn decision_pages_preserve_order_counts_cursors_and_signal_ownership() -> Result<(), LabError> {
    const DECISION_COUNT: u32 = 205;
    const PAGE_LIMIT: u32 = 100;

    let mut fixture = ReviewFixture::new()?;
    let base = time("2026-10-14T00:00:00Z")?;
    let decision_capacity = usize::try_from(DECISION_COUNT)
        .map_err(|_| LabError::Internal("fixture decision count overflow".into()))?;
    let mut expected_rows = Vec::with_capacity(decision_capacity);
    for index in 0..DECISION_COUNT {
        let open_at = UtcTimestamp(base.0 + chrono::Duration::hours(i64::from(index)));
        let close_at = UtcTimestamp(open_at.0 + CandleInterval::H1.duration());
        let open_text = open_at.0.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let close_text = close_at
            .0
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let evaluation = evaluation(&close_text, "PAGE_HOLD");
        let expected_observation = observation_at(
            &open_text,
            &close_text,
            Decimal::from(100 + i64::from(index)),
        )?;
        let intent_id = fixture.add_decision_at(index, open_at, "HOLD", &evaluation)?;
        expected_rows.push((intent_id, expected_observation.id, close_at));
    }

    let mut actual_ids = Vec::with_capacity(expected_rows.len());
    for offset in [0, PAGE_LIMIT, PAGE_LIMIT * 2] {
        let page =
            fixture
                .store
                .automation_review_decisions(&fixture.session_id, offset, PAGE_LIMIT)?;
        let end = (offset + PAGE_LIMIT).min(DECISION_COUNT);
        let start_index = usize::try_from(offset)
            .map_err(|_| LabError::Internal("fixture page offset overflow".into()))?;
        let end_index = usize::try_from(end)
            .map_err(|_| LabError::Internal("fixture page end overflow".into()))?;
        assert_eq!(page.total_count, u64::from(DECISION_COUNT));
        assert_eq!(page.returned_count, u64::from(end - offset));
        assert_eq!(page.next_offset, (end < DECISION_COUNT).then_some(end));
        let page_ids = page
            .items
            .iter()
            .map(|item| item.intent_id.clone())
            .collect::<Vec<_>>();
        let expected_page = &expected_rows[start_index..end_index];
        assert_eq!(
            page_ids,
            expected_page
                .iter()
                .map(|(intent_id, _, _)| intent_id.clone())
                .collect::<Vec<_>>()
        );
        for (item, (intent_id, observation_id, decision_time)) in
            page.items.iter().zip(expected_page)
        {
            assert_eq!(&item.intent_id, intent_id);
            assert_eq!(&item.observation_id, observation_id);
            assert_eq!(item.decision_time_utc, *decision_time);
            assert_eq!(item.action, AutomationReviewAction::Hold);
        }
        actual_ids.extend(page_ids);
    }
    assert_eq!(
        actual_ids,
        expected_rows
            .iter()
            .map(|(intent_id, _, _)| intent_id.clone())
            .collect::<Vec<_>>()
    );
    fixture.close()?;
    Ok(())
}

#[test]
fn decision_pages_reject_missing_or_duplicate_signal_events() -> Result<(), LabError> {
    let mut missing = ReviewFixture::new()?;
    let intent_id = missing.add_decision(
        0,
        "HOLD",
        &evaluation("2026-10-14T01:00:00Z", "MISSING_SIGNAL"),
    )?;
    let (sequence, detail_json): (i64, String) = missing
        .store
        .connection
        .query_row(
            "SELECT sequence,detail_json FROM automation_session_events \
             WHERE session_id=?1 AND kind='SIGNAL_OBSERVED' \
               AND json_extract(detail_json,'$.intent_id')=?2",
            params![missing.session_id.as_str(), intent_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(super::super::super::sql_error)?;
    let mut detail: serde_json::Value =
        serde_json::from_str(&detail_json).map_err(super::super::super::json_error)?;
    let unselected_id = AutomationIntentId::from_seed("unselected-page-signal");
    detail["intent_id"] = serde_json::json!(unselected_id.as_str());
    let detail_json = serde_json::to_string(&detail).map_err(super::super::super::json_error)?;
    missing
        .store
        .connection
        .execute(
            "UPDATE automation_session_events SET detail_json=?1 \
             WHERE session_id=?2 AND sequence=?3",
            params![detail_json, missing.session_id.as_str(), sequence],
        )
        .map_err(super::super::super::sql_error)?;
    assert!(matches!(
        missing
            .store
            .automation_review_decisions(&missing.session_id, 0, 100),
        Err(LabError::DataCorrupt(_))
    ));
    missing.close()?;

    let mut duplicate = ReviewFixture::new()?;
    let intent_id = duplicate.add_decision(
        0,
        "HOLD",
        &evaluation("2026-10-14T01:00:00Z", "DUPLICATE_SIGNAL"),
    )?;
    let (at_utc, detail_json): (String, String) = duplicate
        .store
        .connection
        .query_row(
            "SELECT at_utc,detail_json FROM automation_session_events \
             WHERE session_id=?1 AND kind='SIGNAL_OBSERVED' \
               AND json_extract(detail_json,'$.intent_id')=?2",
            params![duplicate.session_id.as_str(), intent_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(super::super::super::sql_error)?;
    let next_sequence: i64 = duplicate
        .store
        .connection
        .query_row(
            "SELECT COALESCE(MAX(sequence),0)+1 FROM automation_session_events WHERE session_id=?1",
            [duplicate.session_id.as_str()],
            |row| row.get(0),
        )
        .map_err(super::super::super::sql_error)?;
    duplicate
        .store
        .connection
        .execute(
            "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
             VALUES (?1,?2,'SIGNAL_OBSERVED',?3,?4)",
            params![
                duplicate.session_id.as_str(),
                next_sequence,
                at_utc,
                detail_json,
            ],
        )
        .map_err(super::super::super::sql_error)?;
    assert!(matches!(
        duplicate
            .store
            .automation_review_decisions(&duplicate.session_id, 0, 100),
        Err(LabError::DataCorrupt(_))
    ));
    duplicate.close()?;
    Ok(())
}

#[test]
fn opening_inventory_requires_a_fresh_persisted_matching_mode_snapshot() -> Result<(), LabError> {
    let mut fixture = ReviewFixture::new()?;
    let _hold = fixture.add_decision(
        0,
        "HOLD",
        &serde_json::json!({
            "decision_time_utc": "2026-10-14T01:00:00Z",
            "policy_evaluation": null,
        }),
    )?;
    let buy = fixture.add_decision(1, "BUY", &evaluation("2026-10-14T02:00:00Z", "BUY_RULE"))?;
    fixture.add_partial_buy(
        &buy,
        Some(Decimal::new(25, 2)),
        "MOCK",
        "2026-10-14T01:59:55Z",
    )?;
    let snapshot = fixture
        .store
        .automation_review_snapshot(&fixture.session_id)?;
    let opening = snapshot.opening_inventory.ok_or_else(|| {
        LabError::DataCorrupt("fresh opening inventory evidence was omitted".into())
    })?;
    assert_eq!(opening.source_mode, AutomationSessionMode::Mock);
    assert_eq!(opening.base_quantity.get(), Decimal::new(30, 2));
    assert_eq!(opening.snapshot_sequence, 1);
    fixture.close()?;

    for (mode, observed_at) in [
        ("MOCK", "2026-10-14T00:30:00Z"),
        ("LIVE", "2026-10-14T01:59:55Z"),
    ] {
        let mut fixture = ReviewFixture::new()?;
        let _hold = fixture.add_decision(
            0,
            "HOLD",
            &serde_json::json!({
                "decision_time_utc": "2026-10-14T01:00:00Z",
                "policy_evaluation": null,
            }),
        )?;
        let buy =
            fixture.add_decision(1, "BUY", &evaluation("2026-10-14T02:00:00Z", "BUY_RULE"))?;
        fixture.add_partial_buy(&buy, Some(Decimal::new(25, 2)), mode, observed_at)?;
        let snapshot = fixture
            .store
            .automation_review_snapshot(&fixture.session_id)?;
        assert!(snapshot.opening_inventory.is_none());
        fixture.close()?;
    }
    Ok(())
}

#[test]
fn same_second_post_fill_snapshot_cannot_shadow_an_earlier_zero_inventory() -> Result<(), LabError>
{
    let mut fixture = ReviewFixture::new()?;
    let _hold = fixture.add_decision(
        0,
        "HOLD",
        &serde_json::json!({
            "decision_time_utc": "2026-10-14T01:00:00Z",
            "policy_evaluation": null,
        }),
    )?;
    let buy = fixture.add_decision(1, "BUY", &evaluation("2026-10-14T02:00:00Z", "BUY_RULE"))?;
    fixture.add_partial_buy(&buy, None, "MOCK", "2026-10-14T01:59:55Z")?;
    let client_identifier = AutomationOrderIdentifier::from_intent(&buy);
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_orders SET created_at_utc='2026-10-14T02:01:00Z', \
             venue_created_at_utc='2026-10-14T02:01:00Z' WHERE client_identifier=?1",
            [client_identifier.as_str()],
        )
        .map_err(super::super::super::sql_error)?;
    fixture.add_account_snapshot(
        1,
        "2026-10-14T01:59:00Z",
        "2026-10-14T01:59:01Z",
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    fixture.add_account_snapshot(
        2,
        "2026-10-14T02:01:00Z",
        "2026-10-14T02:01:00Z",
        Decimal::from(5),
        Decimal::ZERO,
    )?;
    let snapshot = fixture
        .store
        .automation_review_snapshot(&fixture.session_id)?;
    let opening = snapshot
        .opening_inventory
        .ok_or_else(|| LabError::DataCorrupt("earlier zero snapshot was omitted".into()))?;
    assert_eq!(opening.snapshot_sequence, 1);
    assert_eq!(opening.base_quantity.get(), Decimal::ZERO);
    fixture.close()?;

    let mut fixture = ReviewFixture::new()?;
    let _hold = fixture.add_decision(
        0,
        "HOLD",
        &serde_json::json!({
            "decision_time_utc": "2026-10-14T01:00:00Z",
            "policy_evaluation": null,
        }),
    )?;
    let buy = fixture.add_decision(1, "BUY", &evaluation("2026-10-14T02:00:00Z", "BUY_RULE"))?;
    fixture.add_partial_buy(&buy, None, "MOCK", "2026-10-14T01:59:55Z")?;
    let client_identifier = AutomationOrderIdentifier::from_intent(&buy);
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_orders SET created_at_utc='2026-10-14T02:01:00Z', \
             venue_created_at_utc='2026-10-14T02:01:00Z' WHERE client_identifier=?1",
            [client_identifier.as_str()],
        )
        .map_err(super::super::super::sql_error)?;
    fixture.add_account_snapshot(
        1,
        "2026-10-14T02:01:00Z",
        "2026-10-14T02:01:00Z",
        Decimal::from(5),
        Decimal::ZERO,
    )?;
    let snapshot = fixture
        .store
        .automation_review_snapshot(&fixture.session_id)?;
    assert!(snapshot.opening_inventory.is_none());
    fixture.close()?;
    Ok(())
}

#[test]
fn review_snapshot_rejects_changed_evaluation_and_missing_candle_links() -> Result<(), LabError> {
    let mut fixture = ReviewFixture::new()?;
    let intent_id =
        fixture.add_decision(0, "BUY", &evaluation("2026-10-14T01:00:00Z", "BUY_RULE"))?;
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_intents SET evaluation_json='{}' WHERE intent_id=?1",
            [intent_id.as_str()],
        )
        .map_err(super::super::super::sql_error)?;
    assert!(matches!(
        fixture
            .store
            .automation_review_detail(&fixture.session_id, &intent_id),
        Err(LabError::DataCorrupt(_))
    ));
    fixture.close()?;

    let mut fixture = ReviewFixture::new()?;
    let intent_id =
        fixture.add_decision(0, "HOLD", &evaluation("2026-10-14T01:00:00Z", "HOLD_RULE"))?;
    fixture
        .store
        .connection
        .execute_batch("PRAGMA foreign_keys=OFF;")
        .map_err(super::super::super::sql_error)?;
    fixture
        .store
        .connection
        .execute(
            "UPDATE automation_intents SET observation_id='obs-missing' WHERE intent_id=?1",
            [intent_id.as_str()],
        )
        .map_err(super::super::super::sql_error)?;
    assert!(matches!(
        fixture
            .store
            .automation_review_detail(&fixture.session_id, &intent_id),
        Err(LabError::DataCorrupt(_))
    ));
    assert!(matches!(
        fixture
            .store
            .automation_review_decisions(&fixture.session_id, 0, 100),
        Err(LabError::DataCorrupt(_))
    ));
    fixture.close()?;
    Ok(())
}

#[test]
fn restart_replay_prestart_policy_warmup_hold_stays_reviewable_and_fail_closed()
-> Result<(), LabError> {
    let mut fixture = ReviewFixture::new()?;
    let warmup_intent = fixture.add_prestart_decision("HOLD", "phase", "POLICY_WARMUP")?;
    let snapshot = fixture
        .store
        .automation_review_snapshot(&fixture.session_id)?;
    assert_eq!(snapshot.decisions.len(), 1);
    assert_eq!(snapshot.decisions[0].intent_id, warmup_intent);
    assert_eq!(snapshot.decisions[0].action, AutomationReviewAction::Hold);
    assert!(snapshot.decisions[0].decision_time_utc < snapshot.session.created_at_utc);
    assert!(snapshot.decisions[0].recorded_at_utc >= snapshot.session.created_at_utc);
    fixture.close()?;

    let mut fixture = ReviewFixture::new()?;
    let warmup_intent = fixture.add_prestart_decision("HOLD", "kind", "POLICY_WARMUP")?;
    let snapshot = fixture
        .store
        .automation_review_snapshot(&fixture.session_id)?;
    assert_eq!(snapshot.decisions[0].intent_id, warmup_intent);
    assert_eq!(snapshot.decisions[0].action, AutomationReviewAction::Hold);
    fixture.close()?;

    let mut fixture = ReviewFixture::new()?;
    let _invalid_action = fixture.add_prestart_decision("BUY", "phase", "POLICY_WARMUP")?;
    assert!(matches!(
        fixture
            .store
            .automation_review_snapshot(&fixture.session_id),
        Err(LabError::DataCorrupt(_))
    ));
    fixture.close()?;

    let mut fixture = ReviewFixture::new()?;
    let _invalid_phase = fixture.add_prestart_decision("HOLD", "phase", "RECOVERY")?;
    assert!(matches!(
        fixture
            .store
            .automation_review_snapshot(&fixture.session_id),
        Err(LabError::DataCorrupt(_))
    ));
    fixture.close()?;
    Ok(())
}

#[test]
fn review_snapshot_fails_closed_at_fact_and_encoded_size_limits() -> Result<(), LabError> {
    let mut fixture = ReviewFixture::new()?;
    {
        let transaction = fixture
            .store
            .connection
            .transaction()
            .map_err(super::super::super::sql_error)?;
        {
            let mut statement = transaction
                .prepare(
                    "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                     VALUES (?1,?2,'PAUSED','2026-10-14T00:00:00Z','{}')",
                )
                .map_err(super::super::super::sql_error)?;
            for sequence in 1..=50_000_i64 {
                statement
                    .execute(params![fixture.session_id.as_str(), sequence])
                    .map_err(super::super::super::sql_error)?;
            }
        }
        transaction
            .commit()
            .map_err(super::super::super::sql_error)?;
    }
    assert!(matches!(
        fixture
            .store
            .automation_review_snapshot(&fixture.session_id),
        Err(LabError::ResourceLimit(_))
    ));
    fixture.close()?;

    let mut fixture = ReviewFixture::new()?;
    let oversized_json =
        serde_json::Value::String("x".repeat(backcraft_contracts::MAX_AUTOMATION_REVIEW_BYTES + 1))
            .to_string();
    fixture
        .store
        .connection
        .execute(
            "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
             VALUES (?1,1,'PAUSED','2026-10-14T00:00:00Z',?2)",
            params![fixture.session_id.as_str(), oversized_json],
        )
        .map_err(super::super::super::sql_error)?;
    assert!(matches!(
        fixture
            .store
            .automation_review_snapshot(&fixture.session_id),
        Err(LabError::ResourceLimit(_))
    ));
    fixture.close()?;
    Ok(())
}

mod period_review_acceptance_tests {
    use super::*;
    use crate::storage::{json_error, sql_error};
    use backcraft_contracts::{
        AutomationPeriodCompleteness, AutomationPeriodReviewPage, AutomationSessionQuery,
        SignedAmount,
    };
    use backcraft_reporting::reporting::automation_review::{
        build_performance, build_realized_steps,
    };
    use backcraft_reporting::reporting::debrief::project_bounded_automation_debrief;
    use backcraft_reporting::reporting::metrics::kst_day_utc_bounds;
    use std::str::FromStr;

    struct SeedFill<'a> {
        trade_uuid: &'a str,
        price_krw: &'a str,
        volume: &'a str,
        funds_krw: &'a str,
        trade_time_utc: &'a str,
        recorded_at_utc: &'a str,
        inferred: bool,
    }

    struct SeedOrder<'a> {
        intent_id: &'a AutomationIntentId,
        client_id: &'a str,
        side: &'a str,
        state: &'a str,
        requested_notional: &'a str,
        executed_volume: &'a str,
        paid_fee_krw: &'a str,
        created_at_utc: &'a str,
        updated_at_utc: &'a str,
        fills: &'a [SeedFill<'a>],
        accruals: &'a [(&'a str, &'a str, &'a str)],
    }

    fn dec(raw: &str) -> Decimal {
        Decimal::from_str(raw).expect("valid test decimal")
    }

    #[expect(
        clippy::too_many_lines,
        reason = "test helper seeds linked candle, intent, and signal/candle events atomically"
    )]
    fn seed_decision_at_close(
        fixture: &mut ReviewFixture,
        seed: &str,
        close_at_utc: &str,
        recorded_at_utc: &str,
        action: &str,
        close_price: Decimal,
        evaluation: &serde_json::Value,
    ) -> Result<AutomationIntentId, LabError> {
        let close = time(close_at_utc)?;
        let open = UtcTimestamp(close.0 - CandleInterval::H1.duration());
        let observation = observation_at(&open.to_rfc3339(), close_at_utc, close_price)?;
        let intent_id = AutomationIntentId::from_seed(seed);
        let intent_state = if action == "HOLD" {
            "NO_ACTION"
        } else {
            "PENDING"
        };
        let eval_digest = ContentHash::of_value(evaluation)?;
        let candle_json = serde_json::to_string(&observation).map_err(json_error)?;
        let eval_json = serde_json::to_string(evaluation).map_err(json_error)?;
        fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_candles(\
                     session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json\
                 ) VALUES (?1,?2,?3,?4,?5,'{}')",
                params![
                    fixture.session_id.as_str(),
                    observation.id.as_str(),
                    close_at_utc,
                    observation.content_digest.as_str(),
                    candle_json,
                ],
            )
            .map_err(sql_error)?;
        fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_intents(\
                     intent_id,session_id,observation_id,decision_time_utc,action,state,evaluation_json,created_at_utc\
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    intent_id.as_str(),
                    fixture.session_id.as_str(),
                    observation.id.as_str(),
                    close_at_utc,
                    action,
                    intent_state,
                    eval_json,
                    recorded_at_utc,
                ],
            )
            .map_err(sql_error)?;
        let mut next_seq: i64 = fixture
            .store
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence),0)+1 FROM automation_session_events WHERE session_id=?1",
                [fixture.session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                 VALUES (?1,?2,'CANDLE_OBSERVED',?3,?4)",
                params![
                    fixture.session_id.as_str(),
                    next_seq,
                    recorded_at_utc,
                    serde_json::json!({
                        "observation_id": observation.id,
                        "close_time_utc": observation.candle.close_time_utc,
                        "content_digest": observation.content_digest,
                    })
                    .to_string(),
                ],
            )
            .map_err(sql_error)?;
        next_seq += 1;
        fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                 VALUES (?1,?2,'SIGNAL_OBSERVED',?3,?4)",
                params![
                    fixture.session_id.as_str(),
                    next_seq,
                    recorded_at_utc,
                    serde_json::json!({
                        "intent_id": intent_id,
                        "action": action,
                        "decision_time_utc": observation.candle.close_time_utc,
                        "evaluation_digest": eval_digest,
                    })
                    .to_string(),
                ],
            )
            .map_err(sql_error)?;
        fixture
            .store
            .connection
            .execute(
                "UPDATE automation_sessions \
                 SET last_finalized_candle_at_utc=MAX(COALESCE(last_finalized_candle_at_utc,''),?2), \
                     updated_at_utc=MAX(updated_at_utc,?3) \
                 WHERE session_id=?1",
                params![fixture.session_id.as_str(), close_at_utc, recorded_at_utc],
            )
            .map_err(sql_error)?;
        Ok(intent_id)
    }

    fn seed_zero_opening_snapshot(
        fixture: &mut ReviewFixture,
        sequence: i64,
        observed_at: &str,
        recorded_at: &str,
    ) -> Result<(), LabError> {
        fixture.add_account_snapshot(
            sequence,
            observed_at,
            recorded_at,
            Decimal::ZERO,
            Decimal::ZERO,
        )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "test helper seeds linked order, fill, accrual, and reconciliation event rows atomically"
    )]
    fn seed_order_with_fills(
        fixture: &mut ReviewFixture,
        order: &SeedOrder<'_>,
    ) -> Result<(), LabError> {
        let intent_state = match order.state {
            "FILLED" | "CANCELLED" | "REJECTED" => "ORDER_RECONCILED",
            "RESERVED" => "ORDER_RESERVED",
            _ => "ORDER_SUBMITTED",
        };
        let locked_currency = if order.side == "BID" { "KRW" } else { "BTC" };
        let trade_count = i64::try_from(order.fills.len())
            .map_err(|_| LabError::Internal("fill len overflow".into()))?;
        fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_orders(\
                     client_identifier,intent_id,session_id,account_identity,order_request_json,\
                     rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                     decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                     reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                     locked_amount,locked_currency,trades_count,venue_created_at_utc,created_at_utc,updated_at_utc\
                 ) VALUES (?1,?2,?3,'mock:review-account','{}','{}',?4,'KRW-BTC',?5,?6,?7,\
                           '100','0','BTC','0',?8,'0',?9,'0',?8,'0',?10,?11,?12,?12,?13)",
                params![
                    order.client_id,
                    order.intent_id.as_str(),
                    fixture.session_id.as_str(),
                    ContentHash::of_bytes(order.client_id.as_bytes()).as_str(),
                    order.side,
                    order.state,
                    order.requested_notional,
                    order.paid_fee_krw,
                    order.executed_volume,
                    locked_currency,
                    trade_count,
                    order.created_at_utc,
                    order.updated_at_utc,
                ],
            )
            .map_err(sql_error)?;
        fixture
            .store
            .connection
            .execute(
                "UPDATE automation_intents SET state=?1 WHERE intent_id=?2",
                params![intent_state, order.intent_id.as_str()],
            )
            .map_err(sql_error)?;

        for fill in order.fills {
            fixture
                .store
                .connection
                .execute(
                    "INSERT INTO automation_fills(\
                         trade_uuid,client_identifier,session_id,market,side,price_krw,volume,funds_krw,\
                         trade_time_utc,source_digest,created_at_utc,receipt_order_inferred\
                     ) VALUES (?1,?2,?3,'KRW-BTC',?4,?5,?6,?7,?8,?9,?10,?11)",
                    params![
                        fill.trade_uuid,
                        order.client_id,
                        fixture.session_id.as_str(),
                        order.side,
                        fill.price_krw,
                        fill.volume,
                        fill.funds_krw,
                        fill.trade_time_utc,
                        ContentHash::of_bytes(fill.trade_uuid.as_bytes()).as_str(),
                        fill.recorded_at_utc,
                        i64::from(fill.inferred),
                    ],
                )
                .map_err(sql_error)?;
        }

        for (index, (delta, cumulative, observed_at)) in order.accruals.iter().enumerate() {
            let seq = i64::try_from(index + 1)
                .map_err(|_| LabError::Internal("accrual seq overflow".into()))?;
            fixture
                .store
                .connection
                .execute(
                    "INSERT INTO automation_fee_accruals(\
                         client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
                     ) VALUES (?1,?2,?3,?4,?5)",
                    params![order.client_id, seq, delta, cumulative, observed_at],
                )
                .map_err(sql_error)?;
        }

        let mut next_seq: i64 = fixture
            .store
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence),0)+1 FROM automation_session_events WHERE session_id=?1",
                [fixture.session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                 VALUES (?1,?2,'ORDER_ADMITTED',?3,?4)",
                params![
                    fixture.session_id.as_str(),
                    next_seq,
                    order.created_at_utc,
                    serde_json::json!({
                        "intent_id": order.intent_id,
                        "client_identifier": order.client_id,
                    })
                    .to_string(),
                ],
            )
            .map_err(sql_error)?;
        next_seq += 1;
        fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                 VALUES (?1,?2,'ORDER_RECONCILED',?3,?4)",
                params![
                    fixture.session_id.as_str(),
                    next_seq,
                    order.updated_at_utc,
                    serde_json::json!({
                        "client_identifier": order.client_id,
                        "state": order.state,
                        "executed_volume": order.executed_volume,
                        "paid_fee_krw": order.paid_fee_krw,
                    })
                    .to_string(),
                ],
            )
            .map_err(sql_error)?;
        fixture
            .store
            .connection
            .execute(
                "UPDATE automation_sessions SET updated_at_utc=MAX(updated_at_utc,?2) WHERE session_id=?1",
                params![fixture.session_id.as_str(), order.updated_at_utc],
            )
            .map_err(sql_error)?;
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end acceptance test seeds >50k facts and >32MiB then verifies both PeriodReview and bounded debrief"
    )]
    fn period_review_succeeds_above_50k_facts_and_32mib_with_exact_carry_forward()
    -> Result<(), LabError> {
        let mut fixture = ReviewFixture::new()?;
        // Day 1 KST (2026-10-14): [2026-10-13T15:00:00Z, 2026-10-14T15:00:00Z)
        // Day 2 KST (2026-10-15): [2026-10-14T15:00:00Z, 2026-10-15T15:00:00Z)
        seed_zero_opening_snapshot(
            &mut fixture,
            1,
            "2026-10-14T00:50:00Z",
            "2026-10-14T00:50:01Z",
        )?;
        let d1_intent = seed_decision_at_close(
            &mut fixture,
            "long-d1-buy",
            "2026-10-14T01:00:00Z",
            "2026-10-14T01:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T01:00:00Z", "entry-day1"),
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &d1_intent,
                client_id: "auto-long-d1-buy",
                side: "BID",
                state: "FILLED",
                requested_notional: "400",
                executed_volume: "4",
                paid_fee_krw: "2",
                created_at_utc: "2026-10-14T01:00:02Z",
                updated_at_utc: "2026-10-14T01:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "long-fill-d1",
                    price_krw: "100",
                    volume: "4",
                    funds_krw: "400",
                    trade_time_utc: "2026-10-14T01:00:05Z",
                    recorded_at_utc: "2026-10-14T01:00:06Z",
                    inferred: false,
                }],
                accruals: &[("2", "2", "2026-10-14T01:00:10Z")],
            },
        )?;

        let d2_intent = seed_decision_at_close(
            &mut fixture,
            "long-d2-sell",
            "2026-10-15T02:00:00Z",
            "2026-10-15T02:00:01Z",
            "SELL",
            dec("130"),
            &evaluation("2026-10-15T02:00:00Z", "partial-exit-day2"),
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &d2_intent,
                client_id: "auto-long-d2-sell",
                side: "ASK",
                state: "FILLED",
                requested_notional: "260",
                executed_volume: "2",
                paid_fee_krw: "1",
                created_at_utc: "2026-10-15T02:00:02Z",
                updated_at_utc: "2026-10-15T02:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "long-fill-d2",
                    price_krw: "130",
                    volume: "2",
                    funds_krw: "260",
                    trade_time_utc: "2026-10-15T02:00:05Z",
                    recorded_at_utc: "2026-10-15T02:00:06Z",
                    inferred: false,
                }],
                accruals: &[("1", "1", "2026-10-15T02:00:10Z")],
            },
        )?;

        // Add closing candle after Day 2 sell so Day 2 closes with a verified mark and as_of >= Day 2 end.
        let _d3_hold = seed_decision_at_close(
            &mut fixture,
            "long-d3-hold",
            "2026-10-15T15:00:00Z",
            "2026-10-15T15:00:01Z",
            "HOLD",
            dec("140"),
            &evaluation("2026-10-15T15:00:00Z", "post-close-mark"),
        )?;

        // Seed >50,000 events AND >32 MiB stored JSON in a single SQLite transaction.
        let base_seq: i64 = fixture
            .store
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM automation_session_events WHERE session_id=?1",
                [fixture.session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        let oversized_blob = serde_json::Value::String(
            "x".repeat(backcraft_contracts::MAX_AUTOMATION_REVIEW_BYTES + 1),
        )
        .to_string();
        {
            let tx = fixture.store.connection.transaction().map_err(sql_error)?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                         VALUES (?1,?2,'PAUSED','2026-10-14T06:00:00Z',?3)",
                    )
                    .map_err(sql_error)?;
                stmt.execute(params![
                    fixture.session_id.as_str(),
                    base_seq + 1,
                    oversized_blob
                ])
                .map_err(sql_error)?;
                for offset in 2..=50_050_i64 {
                    stmt.execute(params![
                        fixture.session_id.as_str(),
                        base_seq + offset,
                        "{}"
                    ])
                    .map_err(sql_error)?;
                }
            }
            tx.commit().map_err(sql_error)?;
        }

        // Whole-session snapshot MUST fail closed with ResourceLimit.
        assert!(matches!(
            fixture
                .store
                .automation_review_snapshot(&fixture.session_id),
            Err(LabError::ResourceLimit(_))
        ));

        // PeriodReview over KST 2026-10-15 succeeds in bounded memory with exact carry-forward!
        let query_value = fixture.store.automation_query(
            AutomationSessionQuery::PeriodReview {
                session_id: fixture.session_id.clone(),
                kst_date: Some("2026-10-15".into()),
                period_start_utc: None,
                period_end_utc: None,
                ledger_version: None,
                offset: 0,
                limit: Some(50),
            },
            time("2026-10-15T16:00:00Z")?,
        )?;
        let page: AutomationPeriodReviewPage = serde_json::from_value(query_value)?;
        assert_eq!(
            page.completeness,
            AutomationPeriodCompleteness::CompleteWithTrades
        );
        assert!(page.insufficient_evidence_reasons.is_empty());
        // Day 1 bought 4 @ 100 + 2 fee = 402 cost.
        assert_eq!(
            page.opening_state.quantity.map(AssetQuantity::get),
            Some(dec("4"))
        );
        assert_eq!(
            page.opening_state.cost_krw.map(QuoteAmount::get),
            Some(dec("402"))
        );
        assert_eq!(
            page.opening_state.cumulative_fees_krw.map(QuoteAmount::get),
            Some(dec("2"))
        );
        assert_eq!(
            page.opening_state
                .cumulative_realized_pnl_krw
                .map(SignedAmount::get),
            Some(dec("0"))
        );
        // Day 2 sold 2 @ 130 = 260, fee = 1, consumed cost = 402 * (2/4) = 201 -> realized = 260 - 1 - 201 = 58.
        assert_eq!(page.summary.fill_count, 1);
        assert_eq!(page.summary.decision_count, 1);
        assert_eq!(page.summary.sell_funds_krw.get(), dec("260"));
        assert_eq!(
            page.summary.paid_fees_krw.map(QuoteAmount::get),
            Some(dec("1"))
        );
        assert_eq!(
            page.summary.realized_pnl_krw.value.map(SignedAmount::get),
            Some(dec("58"))
        );
        assert_eq!(
            page.summary.remaining_volume.map(AssetQuantity::get),
            Some(dec("2"))
        );
        assert_eq!(
            page.summary.remaining_cost_krw.map(QuoteAmount::get),
            Some(dec("201"))
        );
        // Closing mark at 2026-10-15T15:00:00Z is 140 -> unrealized = 2 * 140 - 201 = 79.
        assert_eq!(
            page.summary.mark_price_krw.map(PriceKrw::get),
            Some(dec("140"))
        );
        assert_eq!(
            page.summary.unrealized_pnl_krw.value.map(SignedAmount::get),
            Some(dec("79"))
        );
        assert_eq!(
            page.closing_state.quantity.map(AssetQuantity::get),
            Some(dec("2"))
        );
        assert_eq!(
            page.closing_state.cost_krw.map(QuoteAmount::get),
            Some(dec("201"))
        );
        assert_eq!(
            page.closing_state.cumulative_fees_krw.map(QuoteAmount::get),
            Some(dec("3"))
        );
        assert_eq!(
            page.closing_state
                .cumulative_realized_pnl_krw
                .map(SignedAmount::get),
            Some(dec("58"))
        );

        // Bounded daily debrief on the same >50k-fact & >32MiB session also succeeds without masquerading as 0-trade day.
        fixture
            .store
            .connection
            .execute(
                "UPDATE automation_sessions SET account_identity='mock:upbit-default' WHERE session_id=?1",
                [fixture.session_id.as_str()],
            )
            .map_err(sql_error)?;
        fixture
            .store
            .connection
            .execute(
                "UPDATE automation_orders SET account_identity='mock:upbit-default' WHERE session_id=?1",
                [fixture.session_id.as_str()],
            )
            .map_err(sql_error)?;
        fixture
            .store
            .connection
            .execute(
                "UPDATE automation_account_snapshots SET account_identity='mock:upbit-default' \
                 WHERE account_identity='mock:review-account'",
                [],
            )
            .map_err(sql_error)?;
        let session_view = fixture.store.automation_get_session_with_policy(
            &fixture.session_id,
            time("2026-10-15T16:00:00Z")?,
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::Disabled,
        )?;
        let (kst_start, kst_end) = kst_day_utc_bounds("2026-10-15")?;
        let bounded_source = fixture.store.automation_bounded_daily_debrief_inputs(
            &session_view,
            "2026-10-15",
            kst_start,
            kst_end,
            time("2026-10-15T16:00:00Z")?,
            None,
            None,
        )?;
        let debrief = project_bounded_automation_debrief(
            &bounded_source,
            &session_view.account_identity,
            "2026-10-15",
            time("2026-10-15T16:00:00Z")?,
            None,
            None,
            None,
        )?;
        assert_eq!(debrief.executed_fill_count, 1);
        assert_eq!(
            debrief.intraday_fees_krw.map(QuoteAmount::get),
            Some(dec("1"))
        );
        assert_eq!(
            debrief.intraday_realized_pnl_krw.map(SignedAmount::get),
            Some(dec("58"))
        );
        assert_ne!(
            debrief.completeness,
            backcraft_contracts::AutomationDailyDebriefCompleteness::CompleteZeroTrades
        );

        fixture.close()?;
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "pagination proof seeds a multi-fill, multi-decision day and walks every page"
    )]
    fn period_review_pagination_has_zero_duplicates_and_zero_drops() -> Result<(), LabError> {
        let mut fixture = ReviewFixture::new()?;
        seed_zero_opening_snapshot(
            &mut fixture,
            1,
            "2026-10-14T00:50:00Z",
            "2026-10-14T00:50:01Z",
        )?;

        // 7 decisions and 5 fills on KST 2026-10-14 ([2026-10-13T15:00:00Z, 2026-10-14T15:00:00Z)).
        let buy1 = seed_decision_at_close(
            &mut fixture,
            "pg-d1",
            "2026-10-14T01:00:00Z",
            "2026-10-14T01:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T01:00:00Z", "b1"),
        )?;
        let hold1 = seed_decision_at_close(
            &mut fixture,
            "pg-d2",
            "2026-10-14T02:00:00Z",
            "2026-10-14T02:00:01Z",
            "HOLD",
            dec("102"),
            &evaluation("2026-10-14T02:00:00Z", "h1"),
        )?;
        let buy2 = seed_decision_at_close(
            &mut fixture,
            "pg-d3",
            "2026-10-14T03:00:00Z",
            "2026-10-14T03:00:01Z",
            "BUY",
            dec("105"),
            &evaluation("2026-10-14T03:00:00Z", "b2"),
        )?;
        let hold2 = seed_decision_at_close(
            &mut fixture,
            "pg-d4",
            "2026-10-14T04:00:00Z",
            "2026-10-14T04:00:01Z",
            "HOLD",
            dec("108"),
            &evaluation("2026-10-14T04:00:00Z", "h2"),
        )?;
        let sell1 = seed_decision_at_close(
            &mut fixture,
            "pg-d5",
            "2026-10-14T05:00:00Z",
            "2026-10-14T05:00:01Z",
            "SELL",
            dec("110"),
            &evaluation("2026-10-14T05:00:00Z", "s1"),
        )?;
        let hold3 = seed_decision_at_close(
            &mut fixture,
            "pg-d6",
            "2026-10-14T06:00:00Z",
            "2026-10-14T06:00:01Z",
            "HOLD",
            dec("112"),
            &evaluation("2026-10-14T06:00:00Z", "h3"),
        )?;
        let hold4 = seed_decision_at_close(
            &mut fixture,
            "pg-d7",
            "2026-10-14T07:00:00Z",
            "2026-10-14T07:00:01Z",
            "HOLD",
            dec("115"),
            &evaluation("2026-10-14T07:00:00Z", "h4"),
        )?;
        // Next KST day candle to close 2026-10-14 cleanly.
        let _next_day = seed_decision_at_close(
            &mut fixture,
            "pg-next",
            "2026-10-14T15:00:00Z",
            "2026-10-14T15:00:01Z",
            "HOLD",
            dec("116"),
            &evaluation("2026-10-14T15:00:00Z", "next-day"),
        )?;

        // 3 partial fills on buy1 + 1 fill on buy2 + 1 fill on sell1 = 5 fills.
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &buy1,
                client_id: "auto-pg-buy1",
                side: "BID",
                state: "FILLED",
                requested_notional: "300",
                executed_volume: "3",
                paid_fee_krw: "1",
                created_at_utc: "2026-10-14T01:00:02Z",
                updated_at_utc: "2026-10-14T01:01:00Z",
                fills: &[
                    SeedFill {
                        trade_uuid: "pg-fill-1",
                        price_krw: "100",
                        volume: "1",
                        funds_krw: "100",
                        trade_time_utc: "2026-10-14T01:00:10Z",
                        recorded_at_utc: "2026-10-14T01:00:11Z",
                        inferred: false,
                    },
                    SeedFill {
                        trade_uuid: "pg-fill-2",
                        price_krw: "100",
                        volume: "1",
                        funds_krw: "100",
                        trade_time_utc: "2026-10-14T01:00:20Z",
                        recorded_at_utc: "2026-10-14T01:00:21Z",
                        inferred: false,
                    },
                    SeedFill {
                        trade_uuid: "pg-fill-3",
                        price_krw: "100",
                        volume: "1",
                        funds_krw: "100",
                        trade_time_utc: "2026-10-14T01:00:30Z",
                        recorded_at_utc: "2026-10-14T01:00:31Z",
                        inferred: false,
                    },
                ],
                accruals: &[("1", "1", "2026-10-14T01:01:00Z")],
            },
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &buy2,
                client_id: "auto-pg-buy2",
                side: "BID",
                state: "FILLED",
                requested_notional: "105",
                executed_volume: "1",
                paid_fee_krw: "0.5",
                created_at_utc: "2026-10-14T03:00:02Z",
                updated_at_utc: "2026-10-14T03:00:20Z",
                fills: &[SeedFill {
                    trade_uuid: "pg-fill-4",
                    price_krw: "105",
                    volume: "1",
                    funds_krw: "105",
                    trade_time_utc: "2026-10-14T03:00:10Z",
                    recorded_at_utc: "2026-10-14T03:00:11Z",
                    inferred: false,
                }],
                accruals: &[("0.5", "0.5", "2026-10-14T03:00:20Z")],
            },
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &sell1,
                client_id: "auto-pg-sell1",
                side: "ASK",
                state: "FILLED",
                requested_notional: "220",
                executed_volume: "2",
                paid_fee_krw: "0.5",
                created_at_utc: "2026-10-14T05:00:02Z",
                updated_at_utc: "2026-10-14T05:00:20Z",
                fills: &[SeedFill {
                    trade_uuid: "pg-fill-5",
                    price_krw: "110",
                    volume: "2",
                    funds_krw: "220",
                    trade_time_utc: "2026-10-14T05:00:10Z",
                    recorded_at_utc: "2026-10-14T05:00:11Z",
                    inferred: false,
                }],
                accruals: &[("0.5", "0.5", "2026-10-14T05:00:20Z")],
            },
        )?;

        let mut collected_decisions = Vec::new();
        let mut collected_fills = Vec::new();
        let mut pinned_version = None;
        let mut offset = 0_u32;
        let mut page_count = 0_u32;

        loop {
            let page = fixture.store.automation_review_period(
                &fixture.session_id,
                Some("2026-10-14"),
                None,
                None,
                pinned_version.as_ref(),
                offset,
                Some(2),
            )?;
            page_count += 1;
            assert_eq!(page.decisions_total_count, 7);
            assert_eq!(page.fills_total_count, 5);
            if let Some(expected) = &pinned_version {
                assert_eq!(&page.ledger_version, expected);
            } else {
                pinned_version = Some(page.ledger_version.clone());
            }
            collected_decisions.extend(page.decisions.into_iter().map(|d| d.intent_id));
            collected_fills.extend(page.fills.into_iter().map(|f| f.fill.trade_uuid));
            match page.next_offset {
                Some(next) => offset = next,
                None => break,
            }
        }

        assert_eq!(page_count, 4);
        assert_eq!(
            collected_decisions,
            vec![buy1, hold1, buy2, hold2, sell1, hold3, hold4]
        );
        assert_eq!(
            collected_fills,
            vec![
                "pg-fill-1",
                "pg-fill-2",
                "pg-fill-3",
                "pg-fill-4",
                "pg-fill-5"
            ]
        );

        // Equivalent explicit UTC range returns exact same ledger_version digest.
        let (start, end) = kst_day_utc_bounds("2026-10-14")?;
        let explicit_page = fixture.store.automation_review_period(
            &fixture.session_id,
            None,
            Some(start),
            Some(end),
            None,
            0,
            Some(100),
        )?;
        assert_eq!(Some(explicit_page.ledger_version), pinned_version);
        fixture.close()?;
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "end-to-end 4-day telescoping conservation proof exercises partial fills, midnight-straddling orders, zero-trade carry day, same-second ties, and late receipts"
    )]
    fn multi_day_period_reviews_telescope_to_exact_whole_session_performance()
    -> Result<(), LabError> {
        let mut fixture = ReviewFixture::new()?;
        seed_zero_opening_snapshot(
            &mut fixture,
            1,
            "2026-10-14T14:50:00Z",
            "2026-10-14T14:50:01Z",
        )?;

        // Day 1 KST (2026-10-14): [2026-10-13T15:00:00Z, 2026-10-14T15:00:00Z)
        // Order 1: 3 partial fills with non-terminating fee split (1 / 3 -> remainder on last fill)
        // AND straddles midnight KST (2 fills on Day 1, 1 fill on Day 2!).
        let d1_buy = seed_decision_at_close(
            &mut fixture,
            "tel-d1-buy",
            "2026-10-14T14:00:00Z",
            "2026-10-14T14:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T14:00:00Z", "d1-entry"),
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &d1_buy,
                client_id: "auto-tel-d1-buy",
                side: "BID",
                state: "FILLED",
                requested_notional: "300",
                executed_volume: "3",
                paid_fee_krw: "1",
                created_at_utc: "2026-10-14T14:55:00Z",
                updated_at_utc: "2026-10-14T15:05:10Z",
                fills: &[
                    SeedFill {
                        trade_uuid: "tel-f1-d1",
                        price_krw: "100",
                        volume: "1",
                        funds_krw: "100",
                        trade_time_utc: "2026-10-14T14:56:00Z",
                        recorded_at_utc: "2026-10-14T14:56:01Z",
                        inferred: false,
                    },
                    SeedFill {
                        trade_uuid: "tel-f2-d1",
                        price_krw: "100",
                        volume: "1",
                        funds_krw: "100",
                        trade_time_utc: "2026-10-14T14:59:50Z",
                        recorded_at_utc: "2026-10-14T14:59:51Z",
                        inferred: false,
                    },
                    // Straddles into Day 2 KST (2026-10-15) at 00:05 KST = 15:05Z!
                    SeedFill {
                        trade_uuid: "tel-f3-d2",
                        price_krw: "100",
                        volume: "1",
                        funds_krw: "100",
                        trade_time_utc: "2026-10-14T15:05:00Z",
                        recorded_at_utc: "2026-10-14T15:05:05Z",
                        inferred: false,
                    },
                ],
                accruals: &[
                    ("0.66", "0.66", "2026-10-14T14:59:55Z"),
                    ("0.34", "1", "2026-10-14T15:05:10Z"),
                ],
            },
        )?;

        // Day 2 KST (2026-10-15): [2026-10-14T15:00:00Z, 2026-10-15T15:00:00Z)
        // Includes a same-second buy+sell pair AND a late-received partial sell (traded 14:50Z on Day 2,
        // recorded 16:00Z on Day 3!).
        let d2_buy = seed_decision_at_close(
            &mut fixture,
            "tel-d2-buy",
            "2026-10-15T01:00:00Z",
            "2026-10-15T01:00:01Z",
            "BUY",
            dec("120"),
            &evaluation("2026-10-15T01:00:00Z", "d2-buy"),
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &d2_buy,
                client_id: "auto-tel-d2-buy",
                side: "BID",
                state: "FILLED",
                requested_notional: "240",
                executed_volume: "2",
                paid_fee_krw: "0.7",
                created_at_utc: "2026-10-15T01:00:02Z",
                updated_at_utc: "2026-10-15T01:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "zzz-same-sec-buy",
                    price_krw: "120",
                    volume: "2",
                    funds_krw: "240",
                    trade_time_utc: "2026-10-15T01:00:05Z",
                    recorded_at_utc: "2026-10-15T01:00:06Z",
                    inferred: false,
                }],
                accruals: &[("0.7", "0.7", "2026-10-15T01:00:10Z")],
            },
        )?;

        let d2_sell = seed_decision_at_close(
            &mut fixture,
            "tel-d2-sell",
            "2026-10-15T14:00:00Z",
            "2026-10-15T14:00:01Z",
            "SELL",
            dec("150"),
            &evaluation("2026-10-15T14:00:00Z", "d2-late-sell"),
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &d2_sell,
                client_id: "auto-tel-d2-sell",
                side: "ASK",
                state: "FILLED",
                requested_notional: "300",
                executed_volume: "2",
                paid_fee_krw: "1.1",
                created_at_utc: "2026-10-15T14:40:00Z",
                updated_at_utc: "2026-10-15T16:00:00Z",
                fills: &[
                    SeedFill {
                        trade_uuid: "aaa-same-sec-sell-part1",
                        price_krw: "150",
                        volume: "1",
                        funds_krw: "150",
                        trade_time_utc: "2026-10-15T14:45:00Z",
                        recorded_at_utc: "2026-10-15T14:45:01Z",
                        inferred: false,
                    },
                    // Traded on Day 2 (14:50Z), received late on Day 3 (16:00Z >= Day 2 end 15:00Z)!
                    SeedFill {
                        trade_uuid: "tel-f5-d2-late",
                        price_krw: "150",
                        volume: "1",
                        funds_krw: "150",
                        trade_time_utc: "2026-10-15T14:50:00Z",
                        recorded_at_utc: "2026-10-15T16:00:00Z",
                        inferred: false,
                    },
                ],
                accruals: &[
                    ("0.55", "0.55", "2026-10-15T14:45:02Z"),
                    ("0.55", "1.1", "2026-10-15T16:00:00Z"),
                ],
            },
        )?;

        // Day 3 KST (2026-10-16): [2026-10-15T15:00:00Z, 2026-10-16T15:00:00Z) — genuine 0-trade day holding 3 BTC!
        let _d3_hold = seed_decision_at_close(
            &mut fixture,
            "tel-d3-hold",
            "2026-10-16T03:00:00Z",
            "2026-10-16T03:00:01Z",
            "HOLD",
            dec("155"),
            &evaluation("2026-10-16T03:00:00Z", "d3-hold"),
        )?;

        // Day 4 KST (2026-10-17): [2026-10-16T15:00:00Z, 2026-10-17T15:00:00Z) — sells 1 BTC, retains 2 BTC.
        let d4_sell = seed_decision_at_close(
            &mut fixture,
            "tel-d4-sell",
            "2026-10-17T02:00:00Z",
            "2026-10-17T02:00:01Z",
            "SELL",
            dec("160"),
            &evaluation("2026-10-17T02:00:00Z", "d4-sell"),
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &d4_sell,
                client_id: "auto-tel-d4-sell",
                side: "ASK",
                state: "FILLED",
                requested_notional: "160",
                executed_volume: "1",
                paid_fee_krw: "0.3",
                created_at_utc: "2026-10-17T02:00:02Z",
                updated_at_utc: "2026-10-17T02:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "tel-f6-d4",
                    price_krw: "160",
                    volume: "1",
                    funds_krw: "160",
                    trade_time_utc: "2026-10-17T02:00:05Z",
                    recorded_at_utc: "2026-10-17T02:00:06Z",
                    inferred: false,
                }],
                accruals: &[("0.3", "0.3", "2026-10-17T02:00:10Z")],
            },
        )?;
        // Day 5 opening candle closes Day 4 cleanly.
        let _d5_close = seed_decision_at_close(
            &mut fixture,
            "tel-d5-hold",
            "2026-10-17T15:00:00Z",
            "2026-10-17T15:00:01Z",
            "HOLD",
            dec("165"),
            &evaluation("2026-10-17T15:00:00Z", "d5-boundary"),
        )?;

        let whole_snapshot = fixture
            .store
            .automation_review_snapshot(&fixture.session_id)?;
        let whole = build_performance(&whole_snapshot)?;

        let days = ["2026-10-14", "2026-10-15", "2026-10-16", "2026-10-17"];
        let mut pages = Vec::new();
        for day in days {
            pages.push(fixture.store.automation_review_period(
                &fixture.session_id,
                Some(day),
                None,
                None,
                None,
                0,
                Some(100),
            )?);
        }

        // Verify completeness per day (Day 3 is CompleteZeroTrades with carried-over position!).
        assert_eq!(
            pages[0].completeness,
            AutomationPeriodCompleteness::CompleteWithTrades
        );
        assert_eq!(
            pages[1].completeness,
            AutomationPeriodCompleteness::CompleteWithTrades
        );
        assert_eq!(pages[1].summary.late_received_fill_count, 1);
        assert!(
            pages[1]
                .fills
                .iter()
                .any(|f| f.fill.trade_uuid == "tel-f5-d2-late" && f.late_received)
        );
        assert_eq!(
            pages[2].completeness,
            AutomationPeriodCompleteness::CompleteZeroTrades
        );
        assert_eq!(pages[2].summary.fill_count, 0);
        assert_eq!(
            pages[2].opening_state.quantity.map(AssetQuantity::get),
            Some(dec("3"))
        );
        assert_eq!(
            pages[2].closing_state.quantity.map(AssetQuantity::get),
            Some(dec("3"))
        );
        assert_eq!(
            pages[3].completeness,
            AutomationPeriodCompleteness::CompleteWithTrades
        );

        // Verify boundary-to-boundary telescoping continuity across every midnight KST.
        for pair in pages.windows(2) {
            assert_eq!(
                pair[0].closing_state.quantity,
                pair[1].opening_state.quantity
            );
            assert_eq!(
                pair[0].closing_state.cost_krw,
                pair[1].opening_state.cost_krw
            );
            assert_eq!(
                pair[0].closing_state.cumulative_fees_krw,
                pair[1].opening_state.cumulative_fees_krw
            );
            assert_eq!(
                pair[0].closing_state.cumulative_realized_pnl_krw,
                pair[1].opening_state.cumulative_realized_pnl_krw
            );
        }

        // Verify exact Decimal telescoping conservation against independent whole-session build_performance!
        let sum_buys = pages
            .iter()
            .fold(Decimal::ZERO, |acc, p| acc + p.summary.buy_funds_krw.get());
        let sum_sells = pages
            .iter()
            .fold(Decimal::ZERO, |acc, p| acc + p.summary.sell_funds_krw.get());
        let sum_fees = pages.iter().fold(Decimal::ZERO, |acc, p| {
            acc + p.summary.paid_fees_krw.expect("verified day fees").get()
        });
        let sum_realized = pages.iter().fold(Decimal::ZERO, |acc, p| {
            acc + p
                .summary
                .realized_pnl_krw
                .value
                .expect("verified day realized pnl")
                .get()
        });
        let sum_fills: u64 = pages.iter().map(|p| p.summary.fill_count).sum();
        let sum_orders: u64 = pages.iter().map(|p| p.summary.order_count).sum();

        assert_eq!(sum_buys, whole.buy_funds_krw.get());
        assert_eq!(sum_sells, whole.sell_funds_krw.get());
        assert_eq!(sum_fees, whole.paid_fees_krw.get());
        assert_eq!(
            Some(SignedAmount::new(sum_realized)?),
            whole.realized_pnl_krw.value
        );
        assert_eq!(sum_fills, whole.fill_count);
        assert_eq!(sum_orders, whole.order_count);
        assert_eq!(pages[3].summary.remaining_volume, whole.remaining_volume);
        assert_eq!(
            pages[3].summary.remaining_cost_krw,
            whole.remaining_cost_krw
        );
        assert_eq!(
            pages[3].closing_state.cumulative_fees_krw,
            Some(whole.paid_fees_krw)
        );
        assert_eq!(
            pages[3].closing_state.cumulative_realized_pnl_krw,
            whole.realized_pnl_krw.value
        );
        fixture.close()?;
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "proves late-fill version pinning across both new orders and existing partially-filled orders"
    )]
    fn late_fill_during_pagination_keeps_pinned_version_unmodified_and_exposes_correction()
    -> Result<(), LabError> {
        let mut fixture = ReviewFixture::new()?;
        seed_zero_opening_snapshot(
            &mut fixture,
            1,
            "2026-10-14T00:50:00Z",
            "2026-10-14T00:50:01Z",
        )?;

        let buy1 = seed_decision_at_close(
            &mut fixture,
            "late-d1-b1",
            "2026-10-14T01:00:00Z",
            "2026-10-14T01:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T01:00:00Z", "b1"),
        )?;
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &buy1,
                client_id: "auto-late-b1",
                side: "BID",
                state: "FILLED",
                requested_notional: "200",
                executed_volume: "2",
                paid_fee_krw: "1",
                created_at_utc: "2026-10-14T01:00:02Z",
                updated_at_utc: "2026-10-14T01:00:20Z",
                fills: &[
                    SeedFill {
                        trade_uuid: "late-f1",
                        price_krw: "100",
                        volume: "1",
                        funds_krw: "100",
                        trade_time_utc: "2026-10-14T01:00:05Z",
                        recorded_at_utc: "2026-10-14T01:00:06Z",
                        inferred: false,
                    },
                    SeedFill {
                        trade_uuid: "late-f2",
                        price_krw: "100",
                        volume: "1",
                        funds_krw: "100",
                        trade_time_utc: "2026-10-14T01:00:15Z",
                        recorded_at_utc: "2026-10-14T01:00:16Z",
                        inferred: false,
                    },
                ],
                accruals: &[("1", "1", "2026-10-14T01:00:20Z")],
            },
        )?;
        let late_sell_intent = seed_decision_at_close(
            &mut fixture,
            "late-d1-s1",
            "2026-10-14T14:00:00Z",
            "2026-10-14T14:00:01Z",
            "SELL",
            dec("125"),
            &evaluation("2026-10-14T14:00:00Z", "s1"),
        )?;
        let _close_day1 = seed_decision_at_close(
            &mut fixture,
            "late-d2-open",
            "2026-10-14T15:00:00Z",
            "2026-10-14T15:00:01Z",
            "HOLD",
            dec("125"),
            &evaluation("2026-10-14T15:00:00Z", "close-d1"),
        )?;

        // Page 1 issued at V1 (before late sell order + fill arrive!).
        let page1 = fixture.store.automation_review_period(
            &fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            None,
            0,
            Some(1),
        )?;
        let v1 = page1.ledger_version.clone();
        assert!(!page1.correction_available);
        assert_eq!(page1.late_fill_count_after_version, 0);
        assert_eq!(page1.fills_total_count, 2);
        assert_eq!(page1.fills.len(), 1);
        assert_eq!(page1.fills[0].fill.trade_uuid, "late-f1");
        assert_eq!(page1.next_offset, Some(1));

        // Now a late sell order + fill arrives at 16:30Z (after V1 and after Day 1 end 15:00Z),
        // with exchange trade_time_utc inside Day 1 (14:55Z)!
        seed_order_with_fills(
            &mut fixture,
            &SeedOrder {
                intent_id: &late_sell_intent,
                client_id: "auto-late-s1",
                side: "ASK",
                state: "FILLED",
                requested_notional: "125",
                executed_volume: "1",
                paid_fee_krw: "0.5",
                created_at_utc: "2026-10-14T16:30:00Z",
                updated_at_utc: "2026-10-14T16:30:05Z",
                fills: &[SeedFill {
                    trade_uuid: "late-f3-arrived-after-v1",
                    price_krw: "125",
                    volume: "1",
                    funds_krw: "125",
                    trade_time_utc: "2026-10-14T14:55:00Z",
                    recorded_at_utc: "2026-10-14T16:30:02Z",
                    inferred: false,
                }],
                accruals: &[("0.5", "0.5", "2026-10-14T16:30:05Z")],
            },
        )?;

        // Page 2 pinned to V1 MUST remain completely unchanged while flagging correction_available!
        let page2 = fixture.store.automation_review_period(
            &fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            Some(&v1),
            1,
            Some(1),
        )?;
        assert_eq!(page2.ledger_version, v1);
        assert_eq!(page2.summary, page1.summary);
        assert_eq!(page2.fills_total_count, 2);
        assert_eq!(page2.fills.len(), 1);
        assert_eq!(page2.fills[0].fill.trade_uuid, "late-f2");
        assert!(page2.correction_available);
        assert_eq!(page2.late_fill_count_after_version, 1);
        assert_ne!(page2.latest_ledger_version, v1);

        // Reading the newly issued corrected version returns all 3 fills and clears correction_available!
        let v2 = page2.latest_ledger_version.clone();
        let corrected = fixture.store.automation_review_period(
            &fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            Some(&v2),
            0,
            Some(10),
        )?;
        assert_eq!(corrected.ledger_version, v2);
        assert!(!corrected.correction_available);
        assert_eq!(corrected.late_fill_count_after_version, 0);
        assert_eq!(corrected.fills_total_count, 3);
        assert_eq!(corrected.summary.late_received_fill_count, 1);
        assert!(corrected.fills[2].late_received);
        assert_eq!(
            corrected.summary.remaining_volume.map(AssetQuantity::get),
            Some(dec("1"))
        );
        // Bought 2 for 201 (100.5/unit), sold 1 for 125 - 0.5 fee = 124.5 -> realized = 24.0!
        assert_eq!(
            corrected
                .summary
                .realized_pnl_krw
                .value
                .map(SignedAmount::get),
            Some(dec("24.0"))
        );

        // Tampered version_digest fails closed with InputHashMismatch; future sequence fails InvalidConfig.
        let mut tampered = v1.clone();
        tampered.version_digest = ContentHash::of_bytes(b"tampered");
        assert!(matches!(
            fixture.store.automation_review_period(
                &fixture.session_id,
                Some("2026-10-14"),
                None,
                None,
                Some(&tampered),
                0,
                Some(10),
            ),
            Err(LabError::InputHashMismatch(_))
        ));
        let mut future_ver = v2;
        future_ver.max_receipt_sequence += 1;
        assert!(matches!(
            fixture.store.automation_review_period(
                &fixture.session_id,
                Some("2026-10-14"),
                None,
                None,
                Some(&future_ver),
                0,
                Some(10),
            ),
            Err(LabError::InvalidConfig(_))
        ));
        fixture.close()?;

        // Existing PARTIALLY_FILLED order receiving a final late fill mid-pagination:
        // pinned V1 stays bit-for-bit identical while latest_ledger_version resolves cleanly.
        let mut partial_fixture = ReviewFixture::new()?;
        seed_zero_opening_snapshot(
            &mut partial_fixture,
            1,
            "2026-10-14T00:50:00Z",
            "2026-10-14T00:50:01Z",
        )?;
        let p_buy = seed_decision_at_close(
            &mut partial_fixture,
            "part-late-buy",
            "2026-10-14T01:00:00Z",
            "2026-10-14T01:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T01:00:00Z", "part-buy"),
        )?;
        seed_order_with_fills(
            &mut partial_fixture,
            &SeedOrder {
                intent_id: &p_buy,
                client_id: "auto-part-late",
                side: "BID",
                state: "PARTIALLY_FILLED",
                requested_notional: "200",
                executed_volume: "1",
                paid_fee_krw: "0.5",
                created_at_utc: "2026-10-14T01:00:02Z",
                updated_at_utc: "2026-10-14T01:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "part-late-f1",
                    price_krw: "100",
                    volume: "1",
                    funds_krw: "100",
                    trade_time_utc: "2026-10-14T01:00:05Z",
                    recorded_at_utc: "2026-10-14T01:00:06Z",
                    inferred: false,
                }],
                accruals: &[("0.5", "0.5", "2026-10-14T01:00:10Z")],
            },
        )?;
        let _p_d2 = seed_decision_at_close(
            &mut partial_fixture,
            "part-late-d2",
            "2026-10-14T15:00:00Z",
            "2026-10-14T15:00:01Z",
            "HOLD",
            dec("110"),
            &evaluation("2026-10-14T15:00:00Z", "d2-close"),
        )?;
        let before_late = partial_fixture.store.automation_review_period(
            &partial_fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            None,
            0,
            Some(10),
        )?;
        assert_eq!(
            before_late.completeness,
            AutomationPeriodCompleteness::InsufficientEvidence
        );
        assert_eq!(before_late.fills_total_count, 1);
        let pv1 = before_late.ledger_version.clone();

        // Now fill #2 completes the existing order at 16:00Z with trade_time_utc inside Day 1 (14:50Z).
        partial_fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_fills(\
                     trade_uuid,client_identifier,session_id,market,side,price_krw,volume,funds_krw,\
                     trade_time_utc,source_digest,created_at_utc\
                 ) VALUES ('part-late-f2','auto-part-late',?1,'KRW-BTC','BID','100','1','100',\
                           '2026-10-14T14:50:00Z',?2,'2026-10-14T16:00:00Z')",
                params![
                    partial_fixture.session_id.as_str(),
                    ContentHash::of_bytes(b"part-late-f2").as_str(),
                ],
            )
            .map_err(sql_error)?;
        partial_fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_fee_accruals(\
                     client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
                 ) VALUES ('auto-part-late',2,'0.5','1','2026-10-14T16:00:00Z')",
                [],
            )
            .map_err(sql_error)?;
        partial_fixture
            .store
            .connection
            .execute(
                "UPDATE automation_orders \
                 SET state='FILLED',executed_volume='2',paid_fee_krw='1',trades_count=2,updated_at_utc='2026-10-14T16:00:00Z' \
                 WHERE client_identifier='auto-part-late'",
                [],
            )
            .map_err(sql_error)?;
        let next_seq: i64 = partial_fixture
            .store
            .connection
            .query_row(
                "SELECT COALESCE(MAX(sequence),0)+1 FROM automation_session_events WHERE session_id=?1",
                [partial_fixture.session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        partial_fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                 VALUES (?1,?2,'ORDER_RECONCILED','2026-10-14T16:00:00Z',?3)",
                params![
                    partial_fixture.session_id.as_str(),
                    next_seq,
                    serde_json::json!({
                        "client_identifier": "auto-part-late",
                        "state": "FILLED",
                        "executed_volume": "2",
                        "paid_fee_krw": "1",
                    })
                    .to_string(),
                ],
            )
            .map_err(sql_error)?;
        partial_fixture
            .store
            .connection
            .execute(
                "UPDATE automation_sessions SET updated_at_utc='2026-10-14T16:00:00Z' WHERE session_id=?1",
                [partial_fixture.session_id.as_str()],
            )
            .map_err(sql_error)?;

        let pinned_after = partial_fixture.store.automation_review_period(
            &partial_fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            Some(&pv1),
            0,
            Some(10),
        )?;
        assert_eq!(pinned_after.ledger_version, pv1);
        assert_eq!(pinned_after.summary, before_late.summary);
        assert_eq!(pinned_after.fills_total_count, 1);
        assert!(pinned_after.correction_available);
        assert_eq!(pinned_after.late_fill_count_after_version, 1);

        let resolved_v2 = partial_fixture.store.automation_review_period(
            &partial_fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            Some(&pinned_after.latest_ledger_version),
            0,
            Some(10),
        )?;
        assert_eq!(
            resolved_v2.completeness,
            AutomationPeriodCompleteness::CompleteWithTrades
        );
        assert_eq!(resolved_v2.fills_total_count, 2);
        assert_eq!(
            resolved_v2.summary.paid_fees_krw.map(QuoteAmount::get),
            Some(dec("1"))
        );
        assert_eq!(
            resolved_v2.summary.remaining_volume.map(AssetQuantity::get),
            Some(dec("2"))
        );
        assert_eq!(
            resolved_v2.summary.remaining_cost_krw.map(QuoteAmount::get),
            Some(dec("201"))
        );
        assert!(!resolved_v2.correction_available);
        partial_fixture.close()?;
        Ok(())
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "matrix test proves distinct outcomes for zero-trade day, partial window, invalid queries, and every insufficient-evidence cause"
    )]
    fn distinguishes_insufficient_evidence_query_failure_partial_window_and_zero_trade_day()
    -> Result<(), LabError> {
        // 1. Genuine 0-trade day vs PartialWindow vs NoPeriodEvidence vs InvalidQuery failure.
        let mut zero_fixture = ReviewFixture::new()?;
        let _h1 = seed_decision_at_close(
            &mut zero_fixture,
            "zero-d1-h1",
            "2026-10-14T06:00:00Z",
            "2026-10-14T06:00:01Z",
            "HOLD",
            dec("100"),
            &evaluation("2026-10-14T06:00:00Z", "hold-only"),
        )?;
        // Before Day 1 ends (as_of = 06:00:01Z < 15:00:00Z) -> PartialWindow!
        let partial = zero_fixture.store.automation_review_period(
            &zero_fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            None,
            0,
            None,
        )?;
        assert_eq!(
            partial.completeness,
            AutomationPeriodCompleteness::PartialWindow
        );
        assert!(partial.insufficient_evidence_reasons.is_empty());

        // Close Day 1 with a Day 2 boundary candle -> CompleteZeroTrades!
        let _d2_open = seed_decision_at_close(
            &mut zero_fixture,
            "zero-d2-open",
            "2026-10-14T15:00:00Z",
            "2026-10-14T15:00:01Z",
            "HOLD",
            dec("101"),
            &evaluation("2026-10-14T15:00:00Z", "next-day"),
        )?;
        let zero_day = zero_fixture.store.automation_review_period(
            &zero_fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            None,
            0,
            None,
        )?;
        assert_eq!(
            zero_day.completeness,
            AutomationPeriodCompleteness::CompleteZeroTrades
        );
        assert_eq!(zero_day.summary.fill_count, 0);
        assert_eq!(
            zero_day.opening_state.quantity.map(AssetQuantity::get),
            Some(dec("0"))
        );
        assert_eq!(zero_day.opening_state.unavailable_reason, None);

        // Day before session start -> InsufficientEvidence (PERIOD_BEFORE_SESSION_START)!
        let pre_session = zero_fixture.store.automation_review_period(
            &zero_fixture.session_id,
            Some("2026-10-10"),
            None,
            None,
            None,
            0,
            None,
        )?;
        assert_eq!(
            pre_session.completeness,
            AutomationPeriodCompleteness::InsufficientEvidence
        );
        assert!(
            pre_session
                .insufficient_evidence_reasons
                .iter()
                .any(|r| r == "PERIOD_BEFORE_SESSION_START")
        );

        // Missing session & malformed query -> hard LabError::InvalidConfig!
        let missing_session = AutomationSessionId::new("does-not-exist")?;
        assert!(matches!(
            zero_fixture.store.automation_review_period(
                &missing_session,
                Some("2026-10-14"),
                None,
                None,
                None,
                0,
                None,
            ),
            Err(LabError::InvalidConfig(_))
        ));
        assert!(matches!(
            zero_fixture.store.automation_review_period(
                &zero_fixture.session_id,
                None,
                None,
                None,
                None,
                0,
                None,
            ),
            Err(LabError::InvalidConfig(_))
        ));
        zero_fixture.close()?;

        // 2. Unverified opening inventory -> NEVER guesses 0 on subsequent 0-trade day!
        let mut unverified_fixture = ReviewFixture::new()?;
        let buy = seed_decision_at_close(
            &mut unverified_fixture,
            "unv-d1-buy",
            "2026-10-14T01:00:00Z",
            "2026-10-14T01:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T01:00:00Z", "buy-without-opening-snapshot"),
        )?;
        seed_order_with_fills(
            &mut unverified_fixture,
            &SeedOrder {
                intent_id: &buy,
                client_id: "auto-unv-b1",
                side: "BID",
                state: "FILLED",
                requested_notional: "100",
                executed_volume: "1",
                paid_fee_krw: "0.5",
                created_at_utc: "2026-10-14T01:00:02Z",
                updated_at_utc: "2026-10-14T01:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "unv-f1",
                    price_krw: "100",
                    volume: "1",
                    funds_krw: "100",
                    trade_time_utc: "2026-10-14T01:00:05Z",
                    recorded_at_utc: "2026-10-14T01:00:06Z",
                    inferred: false,
                }],
                accruals: &[("0.5", "0.5", "2026-10-14T01:00:10Z")],
            },
        )?;
        let _d2_hold = seed_decision_at_close(
            &mut unverified_fixture,
            "unv-d2-hold",
            "2026-10-15T06:00:00Z",
            "2026-10-15T06:00:01Z",
            "HOLD",
            dec("105"),
            &evaluation("2026-10-15T06:00:00Z", "d2-hold"),
        )?;
        let _d3_open = seed_decision_at_close(
            &mut unverified_fixture,
            "unv-d3-open",
            "2026-10-15T15:00:00Z",
            "2026-10-15T15:00:01Z",
            "HOLD",
            dec("106"),
            &evaluation("2026-10-15T15:00:00Z", "d3-open"),
        )?;
        let unverified_day2 = unverified_fixture.store.automation_review_period(
            &unverified_fixture.session_id,
            Some("2026-10-15"),
            None,
            None,
            None,
            0,
            None,
        )?;
        assert_eq!(
            unverified_day2.completeness,
            AutomationPeriodCompleteness::InsufficientEvidence
        );
        assert_eq!(unverified_day2.opening_state.quantity, None);
        assert_eq!(unverified_day2.opening_state.cost_krw, None);
        assert_eq!(
            unverified_day2.opening_state.unavailable_reason.as_deref(),
            Some("OPENING_INVENTORY_UNVERIFIED")
        );
        unverified_fixture.close()?;

        // 3. Unpriced position release before period -> opening carry-forward fails closed!
        let mut release_fixture = ReviewFixture::new()?;
        seed_zero_opening_snapshot(
            &mut release_fixture,
            1,
            "2026-10-14T00:50:00Z",
            "2026-10-14T00:50:01Z",
        )?;
        let r_buy = seed_decision_at_close(
            &mut release_fixture,
            "rel-d1-buy",
            "2026-10-14T01:00:00Z",
            "2026-10-14T01:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T01:00:00Z", "rel-buy"),
        )?;
        seed_order_with_fills(
            &mut release_fixture,
            &SeedOrder {
                intent_id: &r_buy,
                client_id: "auto-rel-b1",
                side: "BID",
                state: "FILLED",
                requested_notional: "200",
                executed_volume: "2",
                paid_fee_krw: "1",
                created_at_utc: "2026-10-14T01:00:02Z",
                updated_at_utc: "2026-10-14T01:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "rel-f1",
                    price_krw: "100",
                    volume: "2",
                    funds_krw: "200",
                    trade_time_utc: "2026-10-14T01:00:05Z",
                    recorded_at_utc: "2026-10-14T01:00:06Z",
                    inferred: false,
                }],
                accruals: &[("1", "1", "2026-10-14T01:00:10Z")],
            },
        )?;
        release_fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_position_releases(\
                     request_id,session_id,account_identity,market,quantity,reason,approval_evidence,released_at_utc\
                 ) VALUES ('rel-req-1',?1,'mock:review-account','KRW-BTC','2','sold outside app','owner-approval','2026-10-14T05:00:00Z')",
                [release_fixture.session_id.as_str()],
            )
            .map_err(sql_error)?;
        let _r_d2_hold = seed_decision_at_close(
            &mut release_fixture,
            "rel-d2-hold",
            "2026-10-15T06:00:00Z",
            "2026-10-15T06:00:01Z",
            "HOLD",
            dec("110"),
            &evaluation("2026-10-15T06:00:00Z", "rel-d2-hold"),
        )?;
        let _r_d3_open = seed_decision_at_close(
            &mut release_fixture,
            "rel-d3-open",
            "2026-10-15T15:00:00Z",
            "2026-10-15T15:00:01Z",
            "HOLD",
            dec("111"),
            &evaluation("2026-10-15T15:00:00Z", "rel-d3-open"),
        )?;
        let release_day2 = release_fixture.store.automation_review_period(
            &release_fixture.session_id,
            Some("2026-10-15"),
            None,
            None,
            None,
            0,
            None,
        )?;
        assert_eq!(
            release_day2.completeness,
            AutomationPeriodCompleteness::InsufficientEvidence
        );
        assert_eq!(release_day2.opening_state.quantity, None);
        assert_eq!(
            release_day2.opening_state.unavailable_reason.as_deref(),
            Some("POSITION_RELEASED_UNPRICED")
        );
        release_fixture.close()?;

        // 4. Unreconciled pre-window order -> opening carry-forward fails closed!
        let mut unreconciled_fixture = ReviewFixture::new()?;
        seed_zero_opening_snapshot(
            &mut unreconciled_fixture,
            1,
            "2026-10-14T00:50:00Z",
            "2026-10-14T00:50:01Z",
        )?;
        let open_intent = seed_decision_at_close(
            &mut unreconciled_fixture,
            "unrec-d1-buy",
            "2026-10-14T01:00:00Z",
            "2026-10-14T01:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T01:00:00Z", "unrec-buy"),
        )?;
        seed_order_with_fills(
            &mut unreconciled_fixture,
            &SeedOrder {
                intent_id: &open_intent,
                client_id: "auto-unrec-b1",
                side: "BID",
                state: "PARTIALLY_FILLED",
                requested_notional: "500",
                executed_volume: "1",
                paid_fee_krw: "0.5",
                created_at_utc: "2026-10-14T01:00:02Z",
                updated_at_utc: "2026-10-14T01:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "unrec-f1",
                    price_krw: "100",
                    volume: "1",
                    funds_krw: "100",
                    trade_time_utc: "2026-10-14T01:00:05Z",
                    recorded_at_utc: "2026-10-14T01:00:06Z",
                    inferred: false,
                }],
                accruals: &[("0.5", "0.5", "2026-10-14T01:00:10Z")],
            },
        )?;
        let _u_d2_hold = seed_decision_at_close(
            &mut unreconciled_fixture,
            "unrec-d2-hold",
            "2026-10-15T06:00:00Z",
            "2026-10-15T06:00:01Z",
            "HOLD",
            dec("105"),
            &evaluation("2026-10-15T06:00:00Z", "unrec-d2"),
        )?;
        let _u_d3_open = seed_decision_at_close(
            &mut unreconciled_fixture,
            "unrec-d3-open",
            "2026-10-15T15:00:00Z",
            "2026-10-15T15:00:01Z",
            "HOLD",
            dec("106"),
            &evaluation("2026-10-15T15:00:00Z", "unrec-d3"),
        )?;
        let unrec_day2 = unreconciled_fixture.store.automation_review_period(
            &unreconciled_fixture.session_id,
            Some("2026-10-15"),
            None,
            None,
            None,
            0,
            None,
        )?;
        assert_eq!(
            unrec_day2.completeness,
            AutomationPeriodCompleteness::InsufficientEvidence
        );
        assert_eq!(unrec_day2.opening_state.quantity, None);
        assert_eq!(
            unrec_day2.opening_state.unavailable_reason.as_deref(),
            Some("UNRECONCILED_ORDER_OR_FILL_COVERAGE")
        );
        assert_eq!(unrec_day2.summary.paid_fees_krw, None);
        unreconciled_fixture.close()?;

        // 5. Ambiguous mixed-side inferred receipt order -> fails closed!
        let mut tie_fixture = ReviewFixture::new()?;
        seed_zero_opening_snapshot(
            &mut tie_fixture,
            1,
            "2026-10-14T00:50:00Z",
            "2026-10-14T00:50:01Z",
        )?;
        let t_buy = seed_decision_at_close(
            &mut tie_fixture,
            "tie-d1-buy",
            "2026-10-14T01:00:00Z",
            "2026-10-14T01:00:01Z",
            "BUY",
            dec("100"),
            &evaluation("2026-10-14T01:00:00Z", "tie-buy"),
        )?;
        let t_sell = seed_decision_at_close(
            &mut tie_fixture,
            "tie-d1-sell",
            "2026-10-14T02:00:00Z",
            "2026-10-14T02:00:01Z",
            "SELL",
            dec("100"),
            &evaluation("2026-10-14T02:00:00Z", "tie-sell"),
        )?;
        seed_order_with_fills(
            &mut tie_fixture,
            &SeedOrder {
                intent_id: &t_buy,
                client_id: "auto-tie-b1",
                side: "BID",
                state: "FILLED",
                requested_notional: "100",
                executed_volume: "1",
                paid_fee_krw: "0",
                created_at_utc: "2026-10-14T01:00:02Z",
                updated_at_utc: "2026-10-14T02:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "tie-f-buy",
                    price_krw: "100",
                    volume: "1",
                    funds_krw: "100",
                    trade_time_utc: "2026-10-14T02:00:05Z",
                    recorded_at_utc: "2026-10-14T02:00:06Z",
                    inferred: true,
                }],
                accruals: &[],
            },
        )?;
        seed_order_with_fills(
            &mut tie_fixture,
            &SeedOrder {
                intent_id: &t_sell,
                client_id: "auto-tie-s1",
                side: "ASK",
                state: "FILLED",
                requested_notional: "100",
                executed_volume: "1",
                paid_fee_krw: "0",
                created_at_utc: "2026-10-14T02:00:02Z",
                updated_at_utc: "2026-10-14T02:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "tie-f-sell",
                    price_krw: "100",
                    volume: "1",
                    funds_krw: "100",
                    trade_time_utc: "2026-10-14T02:00:05Z",
                    recorded_at_utc: "2026-10-14T02:00:06Z",
                    inferred: true,
                }],
                accruals: &[],
            },
        )?;
        let _t_d2_open = seed_decision_at_close(
            &mut tie_fixture,
            "tie-d2-open",
            "2026-10-14T15:00:00Z",
            "2026-10-14T15:00:01Z",
            "HOLD",
            dec("100"),
            &evaluation("2026-10-14T15:00:00Z", "tie-d2-open"),
        )?;
        let tie_day1 = tie_fixture.store.automation_review_period(
            &tie_fixture.session_id,
            Some("2026-10-14"),
            None,
            None,
            None,
            0,
            None,
        )?;
        assert_eq!(
            tie_day1.completeness,
            AutomationPeriodCompleteness::InsufficientEvidence
        );
        assert_eq!(tie_day1.closing_state.quantity, None);
        assert_eq!(
            tie_day1.closing_state.unavailable_reason.as_deref(),
            Some("FILL_RECEIPT_ORDER_UNCERTAIN")
        );
        tie_fixture.close()?;
        Ok(())
    }

    /// KST 2026-10-15 00:00.
    const LIVE_WINDOW_START: &str = "2026-10-14T15:00:00Z";

    /// A buy before the window, then a partial sell, a second buy, a full sell and a buy inside
    /// it; every order pays a fee. Trades at close + 5 s, recorded at close + 6 s.
    fn seed_live_round_trips(fixture: &mut ReviewFixture) -> Result<(), LabError> {
        seed_zero_opening_snapshot(fixture, 1, "2026-10-14T13:59:00Z", "2026-10-14T13:59:01Z")?;
        for (seed, close, action, side, price, volume, funds, fee) in [
            (
                "lw-b1",
                "2026-10-14T14:00:00Z",
                "BUY",
                "BID",
                "100",
                "2",
                "200",
                "0.1",
            ),
            (
                "lw-s1",
                "2026-10-15T01:00:00Z",
                "SELL",
                "ASK",
                "120",
                "0.5",
                "60",
                "0.03",
            ),
            (
                "lw-b2",
                "2026-10-15T02:00:00Z",
                "BUY",
                "BID",
                "110",
                "1.5",
                "165",
                "0.15",
            ),
            (
                "lw-s2",
                "2026-10-15T16:00:00Z",
                "SELL",
                "ASK",
                "130",
                "3",
                "390",
                "0.39",
            ),
            (
                "lw-b3",
                "2026-10-15T17:00:00Z",
                "BUY",
                "BID",
                "100",
                "1",
                "100",
                "0.1",
            ),
        ] {
            let at = |seconds: i64| -> Result<String, LabError> {
                Ok(UtcTimestamp(time(close)?.0 + chrono::Duration::seconds(seconds)).to_rfc3339())
            };
            let intent = seed_decision_at_close(
                fixture,
                seed,
                close,
                &at(1)?,
                action,
                dec(price),
                &evaluation(close, seed),
            )?;
            let (created, traded, recorded, updated) = (at(2)?, at(5)?, at(6)?, at(10)?);
            seed_order_with_fills(
                fixture,
                &SeedOrder {
                    intent_id: &intent,
                    client_id: &format!("auto-{seed}"),
                    side,
                    state: "FILLED",
                    requested_notional: funds,
                    executed_volume: volume,
                    paid_fee_krw: fee,
                    created_at_utc: &created,
                    updated_at_utc: &updated,
                    fills: &[SeedFill {
                        trade_uuid: seed,
                        price_krw: price,
                        volume,
                        funds_krw: funds,
                        trade_time_utc: &traded,
                        recorded_at_utc: &recorded,
                        inferred: false,
                    }],
                    accruals: &[(fee, fee, &updated)],
                },
            )?;
        }
        Ok(())
    }

    fn make_live(fixture: &ReviewFixture) -> Result<(), LabError> {
        fixture
            .store
            .connection
            .execute_batch(
                "UPDATE automation_sessions SET mode='LIVE'; \
                 UPDATE automation_account_snapshots SET source_mode='LIVE';",
            )
            .map_err(sql_error)
    }

    fn live_waveform(
        fixtures: &mut [&mut ReviewFixture],
    ) -> Result<crate::storage::LivePnlWaveformSource, LabError> {
        let mut sessions = Vec::new();
        for fixture in fixtures {
            let snapshot = fixture
                .store
                .automation_review_snapshot(&fixture.session_id)?;
            sessions.push(Ok(build_realized_steps(&snapshot)?));
        }
        crate::storage::live_pnl_waveform(&sessions, time(LIVE_WINDOW_START)?, 100, None)
    }

    fn curve_lines(source: &crate::storage::LivePnlWaveformSource) -> Vec<String> {
        source
            .days
            .iter()
            .map(|day| {
                let points = day
                    .points
                    .iter()
                    .map(|point| format!("{}:{}", point.minute, point.pnl_krw.get().normalize()));
                let fills = day
                    .fills
                    .iter()
                    .map(|fill| format!("{}{:?}", fill.minute, fill.side));
                format!(
                    "{} {} [{}] [{}]",
                    day.day_kst,
                    day.pnl_krw.get().normalize(),
                    points.collect::<Vec<_>>().join(" "),
                    fills.collect::<Vec<_>>().join(" ")
                )
            })
            .collect()
    }

    #[test]
    fn live_waveform_steps_net_realized_per_kst_day_and_a_release_adds_none() -> Result<(), LabError>
    {
        let mut fixture = ReviewFixture::new()?;
        seed_live_round_trips(&mut fixture)?;
        fixture
            .store
            .connection
            .execute(
                "INSERT INTO automation_position_releases(request_id,session_id,account_identity,\
                     market,quantity,reason,approval_evidence,released_at_utc) \
                 VALUES ('lw-release',?1,'mock:review-account','KRW-BTC','0.4','moved by hand',\
                     'owner','2026-10-15T18:00:00Z')",
                [fixture.session_id.as_str()],
            )
            .map_err(sql_error)?;
        make_live(&fixture)?;

        let source = live_waveform(&mut [&mut fixture])?;

        // Basis 200.1 for 2; sell 0.5 for 60 - 0.03 - 50.025 = 9.945. Basis 150.075 + 165.15
        // = 315.225 for 3; sell all for 390 - 0.39 - 315.225 = 74.385. The release realizes 0.
        assert_eq!(
            curve_lines(&source),
            [
                "2026-10-15 9.945 [0:0 595:0 600:9.945] [600Sell 660Buy]",
                "2026-10-16 74.385 [0:0 55:0 60:74.385] [60Sell 120Buy]",
            ]
        );
        assert_eq!(source.session_count, 1);
        assert!(source.unavailable.is_empty() && !source.fills_capped);
        fixture.close()
    }

    #[test]
    fn live_waveform_days_match_the_period_review_and_sum_to_the_session_review()
    -> Result<(), LabError> {
        let mut fixture = ReviewFixture::new()?;
        seed_live_round_trips(&mut fixture)?;
        make_live(&fixture)?;

        let source = live_waveform(&mut [&mut fixture])?;

        let mut window_total = Decimal::ZERO;
        for day in &source.days {
            let page = fixture.store.automation_review_period(
                &fixture.session_id,
                Some(day.day_kst.as_str()),
                None,
                None,
                None,
                0,
                Some(100),
            )?;
            assert_eq!(Some(day.pnl_krw), page.summary.realized_pnl_krw.value);
            window_total += day.pnl_krw.get();
        }
        let snapshot = fixture
            .store
            .automation_review_snapshot(&fixture.session_id)?;
        assert_eq!(
            Some(SignedAmount::new(window_total)?),
            build_performance(&snapshot)?.realized_pnl_krw.value
        );
        assert_eq!(window_total, dec("84.33"));
        fixture.close()
    }

    #[test]
    fn live_waveform_from_the_kept_fills_matches_the_one_from_every_fill() -> Result<(), LabError> {
        let mut first = ReviewFixture::new()?;
        let mut second = ReviewFixture::new()?;
        let mut sessions: Vec<Result<_, &str>> = Vec::new();
        for (fixture, id) in [
            (&mut first, "review-session"),
            (&mut second, "review-session-2"),
        ] {
            seed_live_round_trips(fixture)?;
            make_live(fixture)?;
            let snapshot = fixture
                .store
                .automation_review_snapshot(&fixture.session_id)?;
            let mut steps = build_realized_steps(&snapshot)?;
            // Two sessions with the same trades, counted apart.
            steps.report.session.session_id = AutomationSessionId::new(id)?;
            sessions.push(Ok(steps));
        }
        let summary = |source: &crate::storage::LivePnlWaveformSource| {
            (
                curve_lines(source),
                source.session_count,
                source.fills_capped,
            )
        };
        // KST 10-15 00:00, 10-16 00:00 and 10-16 01:30 hold 8, 4 and 2 of the 10 fills.
        for window in [
            LIVE_WINDOW_START,
            "2026-10-15T15:00:00Z",
            "2026-10-15T16:30:00Z",
        ] {
            for max_fills in 1..=10 {
                let whole =
                    crate::storage::live_pnl_waveform(&sessions, time(window)?, max_fills, None)?;
                // As the overview pass does: trim after each session's review.
                let (mut kept, mut beyond) = (Vec::new(), None);
                for session in &sessions {
                    kept.push(session.clone());
                    beyond = crate::storage::keep_newest_live_fills(&mut kept, max_fills, beyond);
                }
                let held = kept.iter().flatten().map(|steps| steps.fills.len());
                assert!(held.sum::<usize>() <= max_fills + 2);
                let trimmed =
                    crate::storage::live_pnl_waveform(&kept, time(window)?, max_fills, beyond)?;
                assert_eq!(summary(&trimmed), summary(&whole), "{window} {max_fills}");
            }
        }
        first.close()?;
        second.close()
    }

    #[test]
    fn live_waveform_ignores_mock_sessions() -> Result<(), LabError> {
        let mut fixture = ReviewFixture::new()?;
        seed_live_round_trips(&mut fixture)?;

        let source = live_waveform(&mut [&mut fixture])?;

        assert!(source.days.is_empty() && source.unavailable.is_empty());
        assert_eq!(source.session_count, 0);
        fixture.close()
    }

    #[test]
    fn live_waveform_is_unavailable_when_a_session_sells_more_than_it_holds() -> Result<(), LabError>
    {
        let mut good = ReviewFixture::new()?;
        seed_live_round_trips(&mut good)?;
        make_live(&good)?;
        let mut oversold = ReviewFixture::new()?;
        seed_zero_opening_snapshot(
            &mut oversold,
            1,
            "2026-10-15T00:59:00Z",
            "2026-10-15T00:59:01Z",
        )?;
        let intent = seed_decision_at_close(
            &mut oversold,
            "lw-oversell",
            "2026-10-15T01:00:00Z",
            "2026-10-15T01:00:01Z",
            "SELL",
            dec("120"),
            &evaluation("2026-10-15T01:00:00Z", "lw-oversell"),
        )?;
        seed_order_with_fills(
            &mut oversold,
            &SeedOrder {
                intent_id: &intent,
                client_id: "auto-lw-oversell",
                side: "ASK",
                state: "FILLED",
                requested_notional: "120",
                executed_volume: "1",
                paid_fee_krw: "0.06",
                created_at_utc: "2026-10-15T01:00:02Z",
                updated_at_utc: "2026-10-15T01:00:10Z",
                fills: &[SeedFill {
                    trade_uuid: "lw-oversell",
                    price_krw: "120",
                    volume: "1",
                    funds_krw: "120",
                    trade_time_utc: "2026-10-15T01:00:05Z",
                    recorded_at_utc: "2026-10-15T01:00:06Z",
                    inferred: false,
                }],
                accruals: &[("0.06", "0.06", "2026-10-15T01:00:10Z")],
            },
        )?;
        make_live(&oversold)?;

        let source = live_waveform(&mut [&mut good, &mut oversold])?;

        assert!(source.days.is_empty(), "no partial sum of the good session");
        assert_eq!(
            source.unavailable.into_iter().collect::<Vec<_>>(),
            [("OPENING_INVENTORY_COST_UNKNOWN".to_owned(), 1)]
        );
        good.close()?;
        oversold.close()
    }
}
