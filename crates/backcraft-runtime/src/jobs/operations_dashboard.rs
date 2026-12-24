//! Bounded saved-evidence projection for the automation dashboard.

use super::JobService;
use crate::contracts::{
    AlexandriaDebriefReceipt, AlexandriaSessionDigest, AutomationOperationalDashboard,
    AutomationOperationalReview, AutomationReviewSnapshot, AutomationSessionId,
    AutomationSessionMode, AutomationSessionView, CandleInterval, CandleObservation,
    DebriefEquityObservation, DebriefReceiptImportResult, LabError, MarketId, ProbeCount,
    RealtimeConnectionState, RealtimeStatus, UtcTimestamp, validate_automation_account_identity,
};
use backcraft_engine::automation::VerifiedMarketRules;
use backcraft_reporting::reporting::debrief::{
    AccountReceiptMatchContext, BoundedDailyDebriefSource, OwnedAccountDailySettlementInputs,
};
use backcraft_reporting::reporting::operational_entry::protection::{self, Admission, Controls};
use backcraft_reporting::reporting::{metrics, operational_regime};
use backcraft_storage::storage::Store;
use backcraft_upbit::upbit::execution::LiveExecutionPolicy;
use serde_json::Value;

impl JobService {
    /// Project the bounded operational dashboard for an automation session without
    /// intermediate `serde_json::Value` serialization.
    ///
    /// # Errors
    /// Rejects future `KST` debrief dates and propagates bounded review/storage failures.
    pub async fn automation_operational_dashboard_typed(
        &self,
        session_id: AutomationSessionId,
        kst_date: Option<String>,
    ) -> Result<AutomationOperationalDashboard, LabError> {
        let policy = self.live_execution_policy();
        let observed_at = UtcTimestamp::now();
        let kst_date = kst_date.map_or_else(|| metrics::utc_to_kst_date_string(observed_at), Ok)?;
        let (kst_start, kst_end) = metrics::kst_day_utc_bounds(&kst_date)?;
        if kst_start > observed_at {
            return Err(LabError::InvalidConfig(
                "dashboard debrief day is in the future".into(),
            ));
        }
        let period = DebriefPeriod {
            kst_date,
            start: kst_start,
            end: kst_end,
            exact_end: (kst_end <= observed_at).then_some(kst_end),
        };
        let realtime = self.realtime_status();
        let live_send_enabled = policy.is_enabled()
            && self
                .inner
                .automation_live_venue
                .live_order_send_gate()
                .is_some_and(|gate| gate.is_enabled());
        let admission = if self.inner.risk_guard.is_emergency_stopped() {
            Admission::Emergency
        } else if self
            .inner
            .admitting
            .load(std::sync::atomic::Ordering::Acquire)
            && !self.inner.stop.is_cancelled()
            && self
                .inner
                .risk_guard
                .with_order_admission(|| Ok(()))
                .is_ok()
        {
            Admission::Open
        } else {
            Admission::Blocked
        };
        let venue = self.automation_venue(crate::contracts::AutomationSessionMode::Live);
        let account = venue.is_live().then(|| venue.account_identity());
        let feed = self.inner.public_market_feed.clone();
        let service = self.clone();
        self.bounded_saved_review(
            "automation_operational_dashboard",
            move |store| load_dashboard_inputs(store, &session_id, observed_at, policy, period),
            move |mut input| {
                let session = &input.session;
                if session.mode == crate::contracts::AutomationSessionMode::Live {
                    let cached =
                        service.live_market_rules_state(&session.account_identity, &session.market);
                    input.rules = resolve_market_rules(cached, input.rules);
                }
                let controls = Controls {
                    admission,
                    live_send_enabled,
                    private_ready: account.as_ref() == Some(&session.account_identity)
                        && realtime.private.state == RealtimeConnectionState::Ready
                        && realtime.private.ready_for_decisions,
                    market_ready: feed.is_some_and(|feed| {
                        feed.is_ready(&session.market, session.decision_interval)
                            && input
                                .sources
                                .iter()
                                .all(|(market, interval, _)| feed.is_ready(market, *interval))
                    }),
                };
                project_dashboard(input, observed_at, realtime, &controls)
            },
        )
        .await
    }

    pub(super) async fn automation_operational_dashboard(
        &self,
        session_id: AutomationSessionId,
        kst_date: Option<String>,
    ) -> Result<Value, LabError> {
        let dashboard = self
            .automation_operational_dashboard_typed(session_id, kst_date)
            .await?;
        Ok(serde_json::to_value(dashboard)?)
    }

    pub(super) async fn automation_account_daily_settlement(
        &self,
        account_identity: String,
        mode: AutomationSessionMode,
        kst_date: Option<String>,
    ) -> Result<Value, LabError> {
        validate_automation_account_identity(mode, &account_identity)?;
        let policy = self.live_execution_policy();
        let observed_at = UtcTimestamp::now();
        let kst_date = kst_date.map_or_else(|| metrics::utc_to_kst_date_string(observed_at), Ok)?;
        let (kst_start, _) = metrics::kst_day_utc_bounds(&kst_date)?;
        if kst_start > observed_at {
            return Err(LabError::InvalidConfig(
                "daily settlement day is in the future".into(),
            ));
        }
        let settlement = self
            .bounded_saved_review(
                "automation_account_daily_settlement",
                move |store| {
                    store.automation_account_daily_settlement_inputs(
                        &account_identity,
                        mode,
                        &kst_date,
                        observed_at,
                        policy,
                    )
                },
                |inputs| inputs.project(None),
            )
            .await?;
        Ok(serde_json::to_value(settlement)?)
    }

    /// Verify an Alexandria debrief receipt against the server's persisted daily settlement
    /// facts and import it atomically through the sole database owner.
    ///
    /// # Errors
    /// Rejects invalid receipts, digest mismatches, partial multi-session coverage,
    /// pre-migration-0031 boundary mismatches, and conflicting note identities.
    pub async fn import_daily_debrief_receipt(
        &self,
        receipt: AlexandriaDebriefReceipt,
    ) -> Result<DebriefReceiptImportResult, LabError> {
        receipt.validate()?;
        validate_automation_account_identity(receipt.mode, &receipt.account_identity)?;
        let now = UtcTimestamp::now();
        let policy = self.live_execution_policy();
        self.inner
            .database
            .call("daily_debrief_receipt", move |store| {
                store.automation_verify_and_import_debrief_receipt(&receipt, now, policy, true)
            })
            .await
    }
}

fn resolve_market_rules(
    cached: Option<super::LiveMarketRulesState>,
    stored: Option<VerifiedMarketRules>,
) -> Option<VerifiedMarketRules> {
    match (cached, stored) {
        (Some(super::LiveMarketRulesState::Verified(live)), Some(saved)) => {
            if live.observed_at_utc >= saved.observed_at_utc {
                Some(*live)
            } else {
                Some(saved)
            }
        }
        (Some(super::LiveMarketRulesState::Verified(live)), None) => Some(*live),
        (Some(super::LiveMarketRulesState::Invalidated { observed_at_utc }), Some(saved)) => {
            (saved.observed_at_utc > observed_at_utc).then_some(saved)
        }
        (Some(super::LiveMarketRulesState::Invalidated { .. }) | None, None) => None,
        (None, Some(saved)) => Some(saved),
    }
}

struct DebriefPeriod {
    kst_date: String,
    start: UtcTimestamp,
    end: UtcTimestamp,
    exact_end: Option<UtcTimestamp>,
}

struct DashboardInputs {
    kst_date: String,
    day_receipt: Option<AlexandriaDebriefReceipt>,
    session: AutomationSessionView,
    sources: Vec<(MarketId, CandleInterval, usize)>,
    rules: Option<VerifiedMarketRules>,
    loss_waiver: bool,
    snapshot: Option<AutomationReviewSnapshot>,
    bounded_debrief: Option<BoundedDailyDebriefSource>,
    candles: Vec<CandleObservation>,
    opening_equity: Option<DebriefEquityObservation>,
    observed_equity: Option<DebriefEquityObservation>,
    latest_receipt: Option<AlexandriaDebriefReceipt>,
    account_settlement_inputs: Option<OwnedAccountDailySettlementInputs>,
}

fn load_dashboard_inputs(
    store: &mut Store,
    session_id: &AutomationSessionId,
    observed_at: UtcTimestamp,
    policy: LiveExecutionPolicy,
    period: DebriefPeriod,
) -> Result<DashboardInputs, LabError> {
    let record = store.automation_runtime_record_with_policy(session_id, observed_at, policy)?;
    let session = record.view;
    let sources = record
        .frozen_policy
        .definition
        .source_requirements_for_market(&session.market, session.decision_interval);
    let (rules, loss_waiver) = store.automation_protection_evidence(&session)?;
    let snapshot = match store.automation_review_snapshot(session_id) {
        Ok(snapshot) => Some(snapshot),
        Err(LabError::ResourceLimit(_)) => None,
        Err(error) => return Err(error),
    };
    let count = u32::try_from(operational_regime::OBSERVATION_BARS)
        .map_err(|_| LabError::Internal("operational regime window exceeds capacity".into()))?;
    let candles = match session.last_finalized_candle_at {
        Some(cutoff) if cutoff <= observed_at => {
            store.automation_review_candle_tail(&session, cutoff, ProbeCount::try_from(count)?)?
        }
        _ => Vec::new(),
    };
    let (opening_equity, observed_equity) =
        store.automation_debrief_equity(&session, period.start, period.exact_end, observed_at)?;
    let bounded_debrief = if snapshot.is_none() {
        Some(store.automation_bounded_daily_debrief_inputs(
            &session,
            &period.kst_date,
            period.start,
            period.end,
            observed_at,
            opening_equity.as_ref(),
            observed_equity.as_ref(),
        )?)
    } else {
        None
    };
    let latest_receipt = store.automation_latest_debrief_receipt(
        &session.account_identity,
        session.mode,
        observed_at,
        None,
    )?;
    let day_receipt = match latest_receipt.as_ref() {
        Some(receipt) if receipt.kst_date == period.kst_date => Some(receipt.clone()),
        Some(_) => store.automation_latest_debrief_receipt(
            &session.account_identity,
            session.mode,
            observed_at,
            Some(&period.kst_date),
        )?,
        None => None,
    };
    let account_settlement_inputs = if day_receipt.is_some() {
        Some(store.automation_account_daily_settlement_inputs(
            &session.account_identity,
            session.mode,
            &period.kst_date,
            observed_at,
            policy,
        )?)
    } else {
        None
    };
    Ok(DashboardInputs {
        kst_date: period.kst_date,
        day_receipt,
        session,
        sources,
        rules,
        loss_waiver,
        snapshot,
        bounded_debrief,
        candles,
        opening_equity,
        observed_equity,
        latest_receipt,
        account_settlement_inputs,
    })
}

fn project_dashboard(
    input: DashboardInputs,
    observed_at_utc: UtcTimestamp,
    realtime: RealtimeStatus,
    controls: &Controls,
) -> Result<AutomationOperationalDashboard, LabError> {
    let DashboardInputs {
        kst_date,
        day_receipt,
        session,
        sources: _,
        rules,
        loss_waiver,
        snapshot,
        bounded_debrief,
        candles,
        opening_equity,
        observed_equity,
        latest_receipt,
        account_settlement_inputs,
    } = input;
    let market_readiness = realtime
        .market
        .subscription_readiness
        .into_iter()
        .find(|item| item.market == session.market && item.interval == session.decision_interval);
    let market_regime = operational_regime::project(
        &session.market,
        session.decision_interval,
        &candles,
        session.last_finalized_candle_at,
        observed_at_utc,
        session.risk.max_feed_age_seconds,
    )?;
    let daily_debrief = project_dashboard_daily_debrief(
        &session,
        &kst_date,
        observed_at_utc,
        snapshot.as_ref(),
        bounded_debrief.as_ref(),
        opening_equity.as_ref(),
        observed_equity.as_ref(),
        day_receipt.as_ref(),
        account_settlement_inputs.as_ref(),
    )?;
    let review = snapshot
        .as_ref()
        .map(backcraft_reporting::reporting::automation_review::build_performance)
        .transpose()?
        .map(|report| AutomationOperationalReview {
            snapshot_digest: report.snapshot_digest,
            snapshot_at_utc: report.snapshot_at_utc,
            mark_at_utc: report.mark_at_utc,
            strategy_quantity: report.remaining_volume,
            strategy_cost_krw: report.remaining_cost_krw,
            cumulative_net_pnl_krw: report.total_pnl_krw,
            max_drawdown_ratio: report.max_drawdown_ratio,
            position_releases: report.position_releases,
        });
    let entry_readiness = backcraft_reporting::reporting::operational_entry::project(
        &session,
        snapshot.as_ref(),
        review.as_ref(),
        controls.live_send_enabled,
    )?;
    let protection_availability = protection::project(
        &session,
        controls,
        observed_at_utc,
        candles
            .last()
            .filter(|bar| Some(bar.candle.close_time_utc) == session.last_finalized_candle_at)
            .map(|bar| bar.candle.close),
        rules.as_ref(),
        loss_waiver,
    );
    Ok(AutomationOperationalDashboard {
        session,
        observed_at_utc,
        feed_observed_at_utc: realtime.observed_at_utc,
        market_readiness,
        market_regime: Some(market_regime),
        entry_readiness,
        protection_availability,
        daily_debrief,
        latest_alexandria_receipt: latest_receipt,
        review,
        review_limit_reached: snapshot.is_none(),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "projects the session's daily debrief while applying multi-session composite receipt verification context"
)]
fn project_dashboard_daily_debrief(
    session: &AutomationSessionView,
    kst_date: &str,
    observed_at_utc: UtcTimestamp,
    snapshot: Option<&AutomationReviewSnapshot>,
    bounded_debrief: Option<&BoundedDailyDebriefSource>,
    opening_equity: Option<&DebriefEquityObservation>,
    observed_equity: Option<&DebriefEquityObservation>,
    day_receipt: Option<&AlexandriaDebriefReceipt>,
    account_settlement_inputs: Option<&OwnedAccountDailySettlementInputs>,
) -> Result<Option<crate::contracts::AutomationDailyDebrief>, LabError> {
    let account_settlement = account_settlement_inputs
        .map(|inputs| inputs.project(None))
        .transpose()?;
    let account_session_digests: Vec<AlexandriaSessionDigest> = account_settlement
        .as_ref()
        .map(|settlement| {
            settlement
                .sessions
                .iter()
                .map(|item| AlexandriaSessionDigest {
                    session_id: item.session_id.clone(),
                    source_digest: item.source_digest.clone(),
                    source_digest_version: Some(item.source_digest_version),
                })
                .collect()
        })
        .unwrap_or_default();
    let account_context =
        account_settlement
            .as_ref()
            .map(|settlement| AccountReceiptMatchContext {
                account_settlement_digest: &settlement.source_digest,
                account_session_digests: &account_session_digests,
            });
    if let Some(snapshot) = snapshot {
        Ok(Some(
            backcraft_reporting::reporting::debrief::project_automation_debrief_with_context(
                snapshot,
                &session.account_identity,
                kst_date,
                observed_at_utc,
                opening_equity,
                observed_equity,
                day_receipt,
                account_context,
            )?,
        ))
    } else if let Some(bounded) = bounded_debrief {
        Ok(Some(
            backcraft_reporting::reporting::debrief::project_bounded_automation_debrief_with_context(
                bounded,
                &session.account_identity,
                kst_date,
                observed_at_utc,
                opening_equity,
                observed_equity,
                day_receipt,
                account_context,
            )?,
        ))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{
        AssetQuantity, AutomationDailyDebriefCompleteness, AutomationIntentId,
        AutomationRiskPolicy, AutomationSessionId, CandleRecord, ContentHash, FrozenPolicyRevision,
        ObservationId, PolicyId, PolicyOrigin, PolicyRevisionId, PolicyRevisionRef, PriceKrw,
        QuoteAmount, RealtimeFeedStatus, RealtimeStatus, observation_digest,
    };
    use backcraft_upbit::upbit::client::UpbitAccountBalance;
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn dec(raw: &str) -> Decimal {
        Decimal::from_str(raw).expect("valid decimal")
    }

    fn ts(raw: &str) -> Result<UtcTimestamp, LabError> {
        UtcTimestamp::parse_rfc3339(raw)
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "verifies dashboard bounded debrief projection end-to-end on a synthetic session exceeding 50k facts and 32MiB"
    )]
    fn dashboard_projects_bounded_debrief_when_whole_snapshot_hits_resource_limit()
    -> Result<(), LabError> {
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-dash-bounded-{}-{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root)
            .map_err(|error| LabError::Internal(format!("create dashboard test root: {error}")))?;
        let mut store = Store::open(&root)?;
        let definition =
            backcraft_engine::engine::test_support::always_long_policy("dash-policy").definition;
        let frozen_policy = FrozenPolicyRevision {
            reference: PolicyRevisionRef {
                policy_id: PolicyId::new("dash-policy")?,
                revision_id: PolicyRevisionId::new("dash-rev")?,
                definition_digest: ContentHash::of_value(&definition)?,
            },
            revision_number: 1,
            parent_revision_id: None,
            family: backcraft_contracts::StrategyKind::Other,
            origin: PolicyOrigin::User,
            definition,
        };
        let session_id = AutomationSessionId::new("dash-long-session")?;
        let risk = AutomationRiskPolicy {
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_order_notional_krw: QuoteAmount::new(dec("50000"))?,
            max_daily_notional_krw: QuoteAmount::new(dec("500000"))?,
            max_asset_exposure_krw: QuoteAmount::new(dec("100000"))?,
            max_daily_loss_krw: QuoteAmount::new(dec("10000"))?,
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
        let conn = rusqlite::Connection::open(root.join("lab.sqlite"))
            .map_err(|error| LabError::Internal(format!("open test sqlite: {error}")))?;
        conn.execute(
            "INSERT INTO automation_sessions(\
                 session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                 frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
             ) VALUES (?1,'dash-start','mock:upbit-default','MOCK','RUNNING',1,?2,?3,\
                       'KRW-BTC','h1',?4,'{}','2026-10-14T00:00:00Z','2026-10-14T16:00:00Z')",
            rusqlite::params![
                session_id.as_str(),
                serde_json::to_string(&frozen_policy.reference)?,
                serde_json::to_string(&frozen_policy)?,
                serde_json::to_string(&risk)?,
            ],
        )
        .map_err(|error| LabError::Internal(format!("insert session: {error}")))?;

        let opening_balances = vec![UpbitAccountBalance {
            currency: "BTC".into(),
            balance: Decimal::ZERO,
            locked: Decimal::ZERO,
            avg_buy_price: Decimal::ZERO,
            avg_buy_price_modified: false,
            unit_currency: "KRW".into(),
        }];
        conn.execute(
            "INSERT INTO automation_account_snapshots(\
                 snapshot_sequence,account_identity,observed_at_utc,source_mode,balances_json,balances_digest,created_at_utc\
             ) VALUES (1,'mock:upbit-default','2026-10-14T00:50:00Z','MOCK',?1,?2,'2026-10-14T00:50:01Z')",
            rusqlite::params![
                serde_json::to_string(&opening_balances)?,
                ContentHash::of_value(&opening_balances)?.as_str(),
            ],
        )
        .map_err(|error| LabError::Internal(format!("insert opening snapshot: {error}")))?;

        let candle = CandleRecord {
            market: "KRW-BTC".into(),
            interval: CandleInterval::H1,
            open_time_utc: ts("2026-10-14T00:00:00Z")?,
            close_time_utc: ts("2026-10-14T01:00:00Z")?,
            open: PriceKrw::new(dec("99"))?,
            high: PriceKrw::new(dec("101"))?,
            low: PriceKrw::new(dec("98"))?,
            close: PriceKrw::new(dec("100"))?,
            volume: AssetQuantity::new(dec("5"))?,
            quote_turnover: QuoteAmount::new(dec("500"))?,
            completed: true,
        };
        let digest = observation_digest(&candle)?;
        let obs = CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        };
        let intent_id = AutomationIntentId::from_seed("dash-buy-intent");
        store.automation_record_decision(
            &session_id,
            &obs,
            "{}",
            &intent_id,
            "BUY",
            &serde_json::json!({"decision_time_utc": "2026-10-14T01:00:00Z"}),
            ts("2026-10-14T01:00:01Z")?,
        )?;
        conn.execute(
            "INSERT INTO automation_orders(\
                 client_identifier,intent_id,session_id,account_identity,order_request_json,\
                 rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                 decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                 reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                 locked_amount,locked_currency,trades_count,venue_created_at_utc,created_at_utc,updated_at_utc\
             ) VALUES ('auto-dash-b1',?1,?2,'mock:upbit-default','{}','{}',?3,'KRW-BTC','BID','FILLED',\
                       '200','100','0','BTC','0','1','0','2','0','1','0','KRW',1,\
                       '2026-10-14T01:00:02Z','2026-10-14T01:00:02Z','2026-10-14T01:00:10Z')",
            rusqlite::params![
                intent_id.as_str(),
                session_id.as_str(),
                ContentHash::of_bytes(b"auto-dash-b1").as_str(),
            ],
        )
        .map_err(|error| LabError::Internal(format!("insert order: {error}")))?;
        conn.execute(
            "INSERT INTO automation_fills(\
                 trade_uuid,client_identifier,session_id,market,side,price_krw,volume,funds_krw,\
                 trade_time_utc,source_digest,created_at_utc\
             ) VALUES ('dash-fill-1','auto-dash-b1',?1,'KRW-BTC','BID','100','2','200',\
                       '2026-10-14T01:00:05Z',?2,'2026-10-14T01:00:06Z')",
            rusqlite::params![
                session_id.as_str(),
                ContentHash::of_bytes(b"dash-fill-1").as_str(),
            ],
        )
        .map_err(|error| LabError::Internal(format!("insert fill: {error}")))?;
        conn.execute(
            "INSERT INTO automation_fee_accruals(\
                 client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
             ) VALUES ('auto-dash-b1',1,'1','1','2026-10-14T01:00:10Z')",
            [],
        )
        .map_err(|error| LabError::Internal(format!("insert fee accrual: {error}")))?;

        // Push the session over 50,000 facts to force automation_review_snapshot -> ResourceLimit.
        let base_seq: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(sequence),0) FROM automation_session_events WHERE session_id=?1",
                [session_id.as_str()],
                |row| row.get(0),
            )
            .map_err(|error| LabError::Internal(format!("max seq: {error}")))?;
        {
            let tx = conn
                .unchecked_transaction()
                .map_err(|error| LabError::Internal(format!("begin tx: {error}")))?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                         VALUES (?1,?2,'PAUSED','2026-10-14T06:00:00Z','{}')",
                    )
                    .map_err(|error| LabError::Internal(format!("prepare bulk events: {error}")))?;
                for i in 1..=50_050_i64 {
                    stmt.execute(rusqlite::params![session_id.as_str(), base_seq + i])
                        .map_err(|error| LabError::Internal(format!("insert event: {error}")))?;
                }
            }
            tx.commit()
                .map_err(|error| LabError::Internal(format!("commit bulk events: {error}")))?;
        }
        drop(conn);

        assert!(matches!(
            store.automation_review_snapshot(&session_id),
            Err(LabError::ResourceLimit(_))
        ));

        let observed_at = ts("2026-10-14T16:00:00Z")?;
        let (kst_start, kst_end) = metrics::kst_day_utc_bounds("2026-10-14")?;
        let period = DebriefPeriod {
            kst_date: "2026-10-14".into(),
            start: kst_start,
            end: kst_end,
            exact_end: Some(kst_end),
        };
        let inputs = load_dashboard_inputs(
            &mut store,
            &session_id,
            observed_at,
            LiveExecutionPolicy::Disabled,
            period,
        )?;
        assert!(inputs.snapshot.is_none());
        assert!(inputs.bounded_debrief.is_some());

        let realtime = RealtimeStatus {
            observed_at_utc: observed_at,
            market: RealtimeFeedStatus::unavailable(),
            private: RealtimeFeedStatus::unavailable(),
        };
        let controls = Controls {
            admission: Admission::Open,
            live_send_enabled: false,
            private_ready: false,
            market_ready: false,
        };
        let dashboard = project_dashboard(inputs, observed_at, realtime, &controls)?;
        assert!(dashboard.review_limit_reached);
        assert!(dashboard.review.is_none());
        let debrief = dashboard.daily_debrief.expect(
            "bounded KST-day debrief must be projected even when whole snapshot hits limit",
        );
        assert_eq!(debrief.executed_fill_count, 1);
        assert_eq!(
            debrief.intraday_fees_krw.map(QuoteAmount::get),
            Some(dec("1"))
        );
        assert_ne!(
            debrief.completeness,
            AutomationDailyDebriefCompleteness::CompleteZeroTrades
        );

        store.close()?;
        std::fs::remove_dir_all(&root)
            .map_err(|error| LabError::Internal(format!("remove dashboard test root: {error}")))?;
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "verifies JobService DailySettlement bounded fallback, multi-session non-masking in dashboard, and verified receipt import end-to-end"
    )]
    async fn daily_settlement_and_dashboard_enforce_multisession_receipt_and_bounded_fallback()
    -> Result<(), LabError> {
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-dash-settlement-{}-{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root)
            .map_err(|error| LabError::Internal(format!("create settlement test root: {error}")))?;

        let definition =
            backcraft_engine::engine::test_support::always_long_policy("dash-settle-policy")
                .definition;
        let frozen_policy = FrozenPolicyRevision {
            reference: PolicyRevisionRef {
                policy_id: PolicyId::new("dash-settle-policy")?,
                revision_id: PolicyRevisionId::new("dash-settle-rev")?,
                definition_digest: ContentHash::of_value(&definition)?,
            },
            revision_number: 1,
            parent_revision_id: None,
            family: backcraft_contracts::StrategyKind::Other,
            origin: PolicyOrigin::User,
            definition,
        };
        let risk = AutomationRiskPolicy {
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_order_notional_krw: QuoteAmount::new(dec("50000"))?,
            max_daily_notional_krw: QuoteAmount::new(dec("500000"))?,
            max_asset_exposure_krw: QuoteAmount::new(dec("100000"))?,
            max_daily_loss_krw: QuoteAmount::new(dec("10000"))?,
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

        let btc_id = AutomationSessionId::new("dash-sess-btc")?;
        let eth_id = AutomationSessionId::new("dash-sess-eth")?;

        {
            let store = Store::open(&root)?;
            let conn = rusqlite::Connection::open(root.join("lab.sqlite"))
                .map_err(|error| LabError::Internal(format!("open test sqlite: {error}")))?;
            for (sid, market) in [(&btc_id, "KRW-BTC"), (&eth_id, "KRW-ETH")] {
                conn.execute(
                    "INSERT INTO automation_sessions(\
                         session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                         frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                     ) VALUES (?1,?2,'mock:upbit-default','MOCK','RUNNING',1,?3,?4,?5,'h1',?6,'{}',\
                               '2026-10-14T00:00:00Z','2026-10-14T16:00:00Z')",
                    rusqlite::params![
                        sid.as_str(),
                        format!("start-{}", sid.as_str()),
                        serde_json::to_string(&frozen_policy.reference)?,
                        serde_json::to_string(&frozen_policy)?,
                        market,
                        serde_json::to_string(&risk)?,
                    ],
                )
                .map_err(|error| LabError::Internal(format!("insert session: {error}")))?;
            }
            // Push dash-sess-btc past 50,000 facts to prove DailySettlement uses bounded fallback seamlessly.
            let tx = conn
                .unchecked_transaction()
                .map_err(|error| LabError::Internal(format!("begin tx: {error}")))?;
            {
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
                         VALUES (?1,?2,'PAUSED','2026-10-14T06:00:00Z','{}')",
                    )
                    .map_err(|error| LabError::Internal(format!("prepare events: {error}")))?;
                for seq in 1..=50_050_i64 {
                    stmt.execute(rusqlite::params![btc_id.as_str(), seq])
                        .map_err(|error| LabError::Internal(format!("insert event: {error}")))?;
                }
            }
            tx.commit()
                .map_err(|error| LabError::Internal(format!("commit events: {error}")))?;
            drop(conn);
            store.close()?;
        }

        let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
        let upbit =
            backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:9")?;
        let runtime =
            crate::jobs::JobRuntime::start(owner.handle(), upbit, root.clone(), None).await?;
        let service = runtime.service();

        let raw = service
            .automation_session_query(crate::contracts::AutomationSessionQuery::DailySettlement {
                account_identity: "mock:upbit-default".into(),
                mode: AutomationSessionMode::Mock,
                kst_date: Some("2026-10-14".into()),
            })
            .await?;
        let settlement: crate::contracts::AutomationAccountDailySettlement =
            serde_json::from_value(raw)?;
        assert_eq!(settlement.sessions.len(), 2);
        assert_eq!(settlement.sessions[0].session_id, btc_id);
        assert!(settlement.sessions[0].bounded_fallback_used);
        assert_eq!(settlement.sessions[1].session_id, eth_id);
        assert!(!settlement.sessions[1].bounded_fallback_used);

        // Partial receipt covering only BTC is rejected fail-closed by import_daily_debrief_receipt.
        let logical_key = crate::contracts::alexandria_daily_debrief_logical_key(
            "mock:upbit-default",
            "2026-10-14",
        )?;
        let observed = UtcTimestamp::now();
        let btc_only = AlexandriaDebriefReceipt {
            mode: AutomationSessionMode::Mock,
            account_identity: "mock:upbit-default".into(),
            kst_date: "2026-10-14".into(),
            logical_key: logical_key.clone(),
            source_digest: settlement.sessions[0].source_digest.clone(),
            source_digest_version: Some(settlement.sessions[0].source_digest_version),
            session_digests: vec![AlexandriaSessionDigest {
                session_id: btc_id.clone(),
                source_digest: settlement.sessions[0].source_digest.clone(),
                source_digest_version: Some(settlement.sessions[0].source_digest_version),
            }],
            supersedes_source_digest: None,
            note_id: "alex-dash-20261014".into(),
            note_content_hash: ContentHash::of_bytes(b"partial"),
            canonical_identity_resolved: Some(true),
            source_readable: Some(true),
            indexed: Some(true),
            duplicate_safe: Some(true),
            vector_indexed: None,
            graph_linked: None,
            temporal_linked: None,
            provider_verified_at_utc: Some(observed),
            observed_at_utc: observed,
        };
        assert!(
            service
                .import_daily_debrief_receipt(btc_only.clone())
                .await
                .is_err()
        );

        // Import valid composite receipt covering BOTH sessions via server owner.
        let composite = AlexandriaDebriefReceipt {
            source_digest: settlement.source_digest.clone(),
            source_digest_version: Some(
                crate::contracts::DebriefSourceDigestVersion::AccountCompositeV1,
            ),
            session_digests: settlement
                .sessions
                .iter()
                .map(|item| AlexandriaSessionDigest {
                    session_id: item.session_id.clone(),
                    source_digest: item.source_digest.clone(),
                    source_digest_version: Some(item.source_digest_version),
                })
                .collect(),
            note_content_hash: ContentHash::of_bytes(b"composite"),
            ..btc_only
        };
        let imported = service
            .import_daily_debrief_receipt(composite.clone())
            .await?;
        assert!(imported.stored);
        assert_eq!(imported.session_count, 2);
        let duplicate = service
            .import_daily_debrief_receipt(composite.clone())
            .await?;
        assert!(!duplicate.stored);

        // Operational dashboard for BOTH sessions verifies against the composite receipt.
        for sid in [&btc_id, &eth_id] {
            let dash_raw = service
                .automation_session_query(crate::contracts::AutomationSessionQuery::Dashboard {
                    session_id: sid.clone(),
                    kst_date: Some("2026-10-14".into()),
                })
                .await?;
            let dash: AutomationOperationalDashboard = serde_json::from_value(dash_raw)?;
            let debrief = dash.daily_debrief.expect("session daily debrief");
            assert_eq!(debrief.alexandria_receipt, Some(composite.clone()));
        }

        runtime.shutdown().await?;
        owner.shutdown()?;
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "verifies end-to-end exact Decimal conservation across TradeEpisodes, Performance, and DailySettlement over one JobService runtime"
    )]
    async fn trade_episodes_performance_and_daily_settlement_conserve_exact_pnl_and_fees()
    -> Result<(), LabError> {
        use crate::contracts::SignedAmount;
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-stage-c-conservation-{}-{}",
            std::process::id(),
            TEST_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).map_err(|error| {
            LabError::Internal(format!("create conservation test root: {error}"))
        })?;

        let definition =
            backcraft_engine::engine::test_support::always_long_policy("cons-policy").definition;
        let frozen_policy = FrozenPolicyRevision {
            reference: PolicyRevisionRef {
                policy_id: PolicyId::new("cons-policy")?,
                revision_id: PolicyRevisionId::new("cons-rev")?,
                definition_digest: ContentHash::of_value(&definition)?,
            },
            revision_number: 1,
            parent_revision_id: None,
            family: backcraft_contracts::StrategyKind::Other,
            origin: PolicyOrigin::User,
            definition,
        };
        let risk = AutomationRiskPolicy {
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: None,
            reentry_cooldown_bars: None,
            max_order_notional_krw: QuoteAmount::new(dec("2000000"))?,
            max_daily_notional_krw: QuoteAmount::new(dec("10000000"))?,
            max_asset_exposure_krw: QuoteAmount::new(dec("5000000"))?,
            max_daily_loss_krw: QuoteAmount::new(dec("1000000"))?,
            max_open_orders: 4,
            max_orders_per_interval: 2,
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
        let session_id = AutomationSessionId::new("cons-sess-btc")?;

        {
            let mut store = Store::open(&root)?;
            let conn = rusqlite::Connection::open(root.join("lab.sqlite"))
                .map_err(|error| LabError::Internal(format!("open test sqlite: {error}")))?;
            conn.execute(
                "INSERT INTO automation_sessions(\
                     session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                     frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
                 ) VALUES (?1,'start-cons-btc','mock:upbit-default','MOCK','RUNNING',1,?2,?3,'KRW-BTC','h1',?4,'{}',\
                           '2026-10-13T15:00:00Z','2026-10-14T15:05:00Z')",
                rusqlite::params![
                    session_id.as_str(),
                    serde_json::to_string(&frozen_policy.reference)?,
                    serde_json::to_string(&frozen_policy)?,
                    serde_json::to_string(&risk)?,
                ],
            )
            .map_err(|error| LabError::Internal(format!("insert session: {error}")))?;

            // Exact KST day opening balance (2026-10-14 00:00:00 KST = 2026-10-13T15:00:00Z): 5,000,000 KRW, 0 BTC.
            let opening_balances = vec![UpbitAccountBalance {
                currency: "KRW".into(),
                balance: dec("5000000"),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            }];
            // Durable starting balance baseline so historical account balance snapshots reconcile cleanly.
            let opening_json = serde_json::to_string(&opening_balances)?;
            let opening_digest = ContentHash::of_value(&opening_balances)?;
            conn.execute(
                "INSERT INTO automation_account_days(\
                     account_identity,day_utc,baseline_equity_krw,baseline_balances_digest,\
                     baseline_balances_json,created_at_utc\
                 ) VALUES ('mock:upbit-default','2026-10-13','5000000',?1,?2,'2026-10-13T15:00:00Z')",
                rusqlite::params![opening_digest.as_str(), &opening_json],
            )
            .map_err(|error| LabError::Internal(format!("insert account day baseline: {error}")))?;
            conn.execute(
                "INSERT INTO automation_account_snapshots(\
                     snapshot_sequence,account_identity,observed_at_utc,source_mode,balances_json,balances_digest,created_at_utc\
                 ) VALUES (1,'mock:upbit-default','2026-10-13T15:00:00Z','MOCK',?1,?2,'2026-10-13T15:00:01Z')",
                rusqlite::params![&opening_json, opening_digest.as_str()],
            )
            .map_err(|error| LabError::Internal(format!("insert opening snapshot: {error}")))?;
            // Pre-order fresh balance snapshot within max_balance_age_seconds (3,600s) of first order at 16:00:02Z.
            conn.execute(
                "INSERT INTO automation_account_snapshots(\
                     snapshot_sequence,account_identity,observed_at_utc,source_mode,balances_json,balances_digest,created_at_utc\
                 ) VALUES (2,'mock:upbit-default','2026-10-13T15:59:00Z','MOCK',?1,?2,'2026-10-13T15:59:01Z')",
                rusqlite::params![&opening_json, opening_digest.as_str()],
            )
            .map_err(|error| LabError::Internal(format!("insert fresh opening snapshot: {error}")))?;

            // Split buys (1,000,000 + 500,000 KRW; fees 500 + 250) and full split sells (800,000 + 900,000 KRW; fees 400 + 450).
            // Exact hand-computed conservation: gross +200,000 KRW, fees 1,600 KRW, net +198,400 KRW.
            let legs = [
                (
                    "cons-buy-1",
                    "auto-cons-b1",
                    "cons-fill-b1",
                    "BUY",
                    "BID",
                    "2026-10-13T15:00:00Z",
                    "2026-10-13T16:00:00Z",
                    "2026-10-13T16:00:01Z",
                    "2026-10-13T16:00:02Z",
                    "2026-10-13T16:00:05Z",
                    "2026-10-13T16:00:06Z",
                    "2026-10-13T16:00:10Z",
                    "99000",
                    "102000",
                    "98000",
                    "100000",
                    "10",
                    "1000000",
                    "500",
                    "500",
                ),
                (
                    "cons-buy-2",
                    "auto-cons-b2",
                    "cons-fill-b2",
                    "BUY",
                    "BID",
                    "2026-10-13T16:00:00Z",
                    "2026-10-13T17:00:00Z",
                    "2026-10-13T17:00:01Z",
                    "2026-10-13T17:00:02Z",
                    "2026-10-13T17:00:05Z",
                    "2026-10-13T17:00:06Z",
                    "2026-10-13T17:00:10Z",
                    "100000",
                    "105000",
                    "95000",
                    "100000",
                    "5",
                    "500000",
                    "250",
                    "250",
                ),
                (
                    "cons-sell-1",
                    "auto-cons-s1",
                    "cons-fill-s1",
                    "SELL",
                    "ASK",
                    "2026-10-13T17:00:00Z",
                    "2026-10-13T18:00:00Z",
                    "2026-10-13T18:00:01Z",
                    "2026-10-13T18:00:02Z",
                    "2026-10-13T18:00:05Z",
                    "2026-10-13T18:00:06Z",
                    "2026-10-13T18:00:10Z",
                    "100000",
                    "165000",
                    "100000",
                    "160000",
                    "5",
                    "800000",
                    "0",
                    "400",
                ),
                (
                    "cons-sell-2",
                    "auto-cons-s2",
                    "cons-fill-s2",
                    "SELL",
                    "ASK",
                    "2026-10-13T18:00:00Z",
                    "2026-10-13T19:00:00Z",
                    "2026-10-13T19:00:01Z",
                    "2026-10-13T19:00:02Z",
                    "2026-10-13T19:00:05Z",
                    "2026-10-13T19:00:06Z",
                    "2026-10-13T19:00:10Z",
                    "160000",
                    "160000",
                    "88000",
                    "90000",
                    "10",
                    "900000",
                    "0",
                    "450",
                ),
            ];

            for (
                intent_seed,
                order_id,
                trade_uuid,
                decision_action,
                order_side,
                candle_open_utc,
                candle_close_utc,
                decision_recorded_utc,
                order_created_utc,
                trade_time_utc,
                fill_recorded_utc,
                fee_observed_utc,
                open_px,
                high_px,
                low_px,
                close_px,
                volume,
                funds,
                reserved_fee,
                paid_fee,
            ) in legs
            {
                let candle = CandleRecord {
                    market: "KRW-BTC".into(),
                    interval: CandleInterval::H1,
                    open_time_utc: ts(candle_open_utc)?,
                    close_time_utc: ts(candle_close_utc)?,
                    open: PriceKrw::new(dec(open_px))?,
                    high: PriceKrw::new(dec(high_px))?,
                    low: PriceKrw::new(dec(low_px))?,
                    close: PriceKrw::new(dec(close_px))?,
                    volume: AssetQuantity::new(dec(volume))?,
                    quote_turnover: QuoteAmount::new(dec(funds))?,
                    completed: true,
                };
                let digest = observation_digest(&candle)?;
                let obs = CandleObservation {
                    id: ObservationId::from_seed(digest.as_str()),
                    candle,
                    content_digest: digest,
                    raw_object_ids: Vec::new(),
                    constituent_ids: Vec::new(),
                };
                let intent_id = AutomationIntentId::from_seed(intent_seed);
                let recorded = store.automation_record_decision(
                    &session_id,
                    &obs,
                    "{}",
                    &intent_id,
                    decision_action,
                    &serde_json::json!({ "decision_time_utc": candle_close_utc }),
                    ts(decision_recorded_utc)?,
                )?;
                assert!(
                    recorded,
                    "decision {intent_seed} must be admitted without gap"
                );
                let locked_currency = if order_side == "BID" { "KRW" } else { "BTC" };
                conn.execute(
                    "INSERT INTO automation_orders(\
                         client_identifier,intent_id,session_id,account_identity,order_request_json,\
                         rules_snapshot_json,request_digest,market,side,state,requested_notional_krw,\
                         decision_mark_krw,reserve_quote_krw,reserve_asset,reserved_asset_volume,\
                         reserved_fee_krw,remaining_fee_krw,executed_volume,remaining_volume,paid_fee_krw,\
                         locked_amount,locked_currency,trades_count,venue_created_at_utc,created_at_utc,updated_at_utc\
                     ) VALUES (?1,?2,?3,'mock:upbit-default','{}','{}',?4,'KRW-BTC',?5,'FILLED',\
                               ?6,?7,'0','BTC','0',?8,'0',?9,'0',?10,'0',?13,1,?11,?11,?12)",
                    rusqlite::params![
                        order_id,
                        intent_id.as_str(),
                        session_id.as_str(),
                        ContentHash::of_bytes(order_id.as_bytes()).as_str(),
                        order_side,
                        funds,
                        close_px,
                        reserved_fee,
                        volume,
                        paid_fee,
                        order_created_utc,
                        fee_observed_utc,
                        locked_currency,
                    ],
                )
                .map_err(|error| LabError::Internal(format!("insert order {order_id}: {error}")))?;
                conn.execute(
                    "UPDATE automation_intents SET state='ORDER_RECONCILED' WHERE intent_id=?1",
                    [intent_id.as_str()],
                )
                .map_err(|error| {
                    LabError::Internal(format!("reconcile intent {intent_seed}: {error}"))
                })?;
                conn.execute(
                    "INSERT INTO automation_fills(\
                         trade_uuid,client_identifier,session_id,market,side,price_krw,volume,funds_krw,\
                         trade_time_utc,source_digest,created_at_utc\
                     ) VALUES (?1,?2,?3,'KRW-BTC',?4,?5,?6,?7,?8,?9,?10)",
                    rusqlite::params![
                        trade_uuid,
                        order_id,
                        session_id.as_str(),
                        order_side,
                        close_px,
                        volume,
                        funds,
                        trade_time_utc,
                        ContentHash::of_bytes(trade_uuid.as_bytes()).as_str(),
                        fill_recorded_utc,
                    ],
                )
                .map_err(|error| LabError::Internal(format!("insert fill {trade_uuid}: {error}")))?;
                conn.execute(
                    "INSERT INTO automation_fee_accruals(\
                         client_identifier,sequence,delta_paid_fee_krw,cumulative_paid_fee_krw,observed_at_utc\
                     ) VALUES (?1,1,?2,?2,?3)",
                    rusqlite::params![order_id, paid_fee, fee_observed_utc],
                )
                .map_err(|error| {
                    LabError::Internal(format!("insert fee accrual {order_id}: {error}"))
                })?;
            }

            // Exact KST day closing balance (2026-10-15 00:00:00 KST = 2026-10-14T15:00:00Z): 5,198,400 KRW, 0 BTC.
            let closing_balances = vec![UpbitAccountBalance {
                currency: "KRW".into(),
                balance: dec("5198400"),
                locked: Decimal::ZERO,
                avg_buy_price: Decimal::ZERO,
                avg_buy_price_modified: false,
                unit_currency: "KRW".into(),
            }];
            conn.execute(
                "INSERT INTO automation_account_snapshots(\
                     snapshot_sequence,account_identity,observed_at_utc,source_mode,balances_json,balances_digest,created_at_utc\
                 ) VALUES (3,'mock:upbit-default','2026-10-14T15:00:00Z','MOCK',?1,?2,'2026-10-14T15:00:01Z')",
                rusqlite::params![
                    serde_json::to_string(&closing_balances)?,
                    ContentHash::of_value(&closing_balances)?.as_str(),
                ],
            )
            .map_err(|error| LabError::Internal(format!("insert closing snapshot: {error}")))?;

            drop(conn);
            store.close()?;
        }

        let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
        let upbit =
            backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:9")?;
        let runtime =
            crate::jobs::JobRuntime::start(owner.handle(), upbit, root.clone(), None).await?;
        let service = runtime.service();

        let episodes_raw = service
            .automation_session_query(crate::contracts::AutomationSessionQuery::TradeEpisodes {
                session_id: session_id.clone(),
            })
            .await?;
        let episodes: crate::contracts::AutomationTradeEpisodesReport =
            serde_json::from_value(episodes_raw)?;

        let perf_raw = service
            .automation_session_query(crate::contracts::AutomationSessionQuery::Performance {
                session_id: session_id.clone(),
            })
            .await?;
        let performance: crate::contracts::AutomationPerformanceReport =
            serde_json::from_value(perf_raw)?;

        let settlement_raw = service
            .automation_session_query(crate::contracts::AutomationSessionQuery::DailySettlement {
                account_identity: "mock:upbit-default".into(),
                mode: AutomationSessionMode::Mock,
                kst_date: Some("2026-10-14".into()),
            })
            .await?;
        let settlement: crate::contracts::AutomationAccountDailySettlement =
            serde_json::from_value(settlement_raw)?;

        // 1. TradeEpisodes exact values (1 Closed 0 -> >0 -> 0 episode).
        assert_eq!(episodes.episodes.len(), 1);
        let ep = &episodes.episodes[0];
        assert_eq!(
            ep.status,
            crate::contracts::AutomationTradeEpisodeStatus::Closed
        );
        assert_eq!(ep.buy_funds_krw.get(), dec("1500000"));
        assert_eq!(ep.sell_funds_krw.get(), dec("1700000"));
        assert_eq!(
            ep.gross_realized_pnl_krw.map(SignedAmount::get),
            Some(dec("200000"))
        );
        assert_eq!(ep.paid_fees_krw.map(QuoteAmount::get), Some(dec("1600")));
        assert_eq!(
            ep.net_realized_pnl_krw.map(SignedAmount::get),
            Some(dec("198400"))
        );
        assert_eq!(ep.partial_realized_net_pnl_krw, None);
        assert_eq!(episodes.summary.closed_episode_count, 1);
        assert_eq!(
            episodes
                .summary
                .closed_gross_realized_pnl_krw
                .map(SignedAmount::get),
            Some(dec("200000"))
        );
        assert_eq!(
            episodes.summary.closed_paid_fees_krw.map(QuoteAmount::get),
            Some(dec("1600"))
        );
        assert_eq!(
            episodes
                .summary
                .closed_net_realized_pnl_krw
                .map(SignedAmount::get),
            Some(dec("198400"))
        );

        // 2. Performance report conserves exact fees, realized/total P&L, and identical episode_summary.
        assert_eq!(performance.paid_fees_krw.get(), dec("1600"));
        assert_eq!(
            performance.realized_pnl_krw.value.map(SignedAmount::get),
            Some(dec("198400"))
        );
        assert_eq!(
            performance.total_pnl_krw.value.map(SignedAmount::get),
            Some(dec("198400"))
        );
        assert_eq!(performance.episode_summary, Some(episodes.summary.clone()));

        // 3. Account-level DailySettlement conserves exact strategy net P&L, fees, equity delta, and zero residual.
        assert_eq!(settlement.sessions.len(), 1);
        assert_eq!(settlement.sessions[0].session_id, session_id);
        assert_eq!(
            settlement
                .strategy_realized_pnl_total_krw
                .map(SignedAmount::get),
            Some(dec("198400"))
        );
        assert_eq!(
            settlement.strategy_net_pnl_total_krw.map(SignedAmount::get),
            Some(dec("198400"))
        );
        assert_eq!(
            settlement.strategy_fees_total_krw.map(QuoteAmount::get),
            Some(dec("1600"))
        );
        assert_eq!(
            settlement.account_equity_change_krw.map(SignedAmount::get),
            Some(dec("198400"))
        );
        assert_eq!(
            settlement
                .reconciliation_residual_krw
                .map(SignedAmount::get),
            Some(Decimal::ZERO)
        );
        assert_eq!(settlement.balance_reconciled, Some(true));

        runtime.shutdown().await?;
        owner.shutdown()?;
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }
}
