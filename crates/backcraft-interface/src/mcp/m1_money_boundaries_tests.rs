//! M1 autonomous money-boundary integration tests across Trading control and Desktop exposures.

use super::*;
use crate::contracts::{
    AutomationAdoptionApprovalInput, AutomationAdoptionWrite, AutomationApprovalId,
    AutomationCapitalAllocationId, AutomationCapitalWrite, AutomationStrategyRiskLimits, DatasetId,
    FrozenPolicyRevision, RunId,
};
use backcraft_engine::automation::VenueAdapter as _;

#[derive(Clone, Copy)]
struct CapSpec {
    max_capital: i64,
    max_order: i64,
    max_daily_notional: i64,
    max_exposure: i64,
    max_daily_loss: i64,
    held_funds: i64,
}

struct AllocSpec<'a> {
    allocation_id: &'a str,
    approval: &'a AutomationAdoptionApprovalInput,
    session_id: Option<AutomationSessionId>,
    allocated_krw: i64,
    max_loss_krw: i64,
    hard_stop_loss_bps: Option<u32>,
}

struct M1Harness {
    _root: TempRoot,
    owner: DatabaseOwner,
    database: backcraft_storage::storage::owner::DatabaseHandle,
    private_server: LocalHttpServer,
    runtime: JobRuntime,
    desktop_server: LocalHttpServer,
    trading_server: LocalHttpServer,
    desktop: McpClient,
    control: McpClient,
    account_identity: String,
    frozen_policy: FrozenPolicyRevision,
}

impl M1Harness {
    async fn start() -> Result<Self, Box<dyn Error>> {
        install_crypto_provider()?;
        let root = TempRoot::new()?;
        let (private_server, _private_fixture) = start_private_api_fixture().await?;
        let owner = DatabaseOwner::open(root.0.clone())?;
        let database = owner.handle();

        let mut definition =
            backcraft_engine::engine::test_support::always_long_policy("m1-boundary").definition;
        definition.name = "M1 money boundary fixture".into();
        let policy_write = PolicyWrite::Create {
            request_id: RequestId::new("m1-boundary-policy-create")?,
            definition,
        };
        let policy_resp = database
            .call("m1_seed_policy", move |store| {
                store.write_policy(&policy_write, UtcTimestamp::now())
            })
            .await?;

        let upbit = UpbitClient::synthetic_local(&private_server.url)?;
        let private_client = UpbitPrivateClient::loopback_fixture(
            &private_server.url,
            LiveExecutionPolicy::Disabled,
        )?;
        let account_identity = private_client.account_identity();
        let runtime = JobRuntime::start_with_venue(
            database.clone(),
            upbit.clone(),
            private_client.clone(),
            root.0.clone(),
            None,
        )
        .await?;

        let (desktop_exchange, desktop_controllers) =
            UpbitExchangeService::from_fixture_client(private_client.clone(), None);
        let desktop_service = LabMcpService::new_with_exchange_controllers(
            database.clone(),
            upbit.clone(),
            runtime.service(),
            McpExposure::Desktop,
            desktop_exchange,
            &desktop_controllers,
        )
        .with_operator_approval(approval_issuer()?);

        let (trading_exchange, trading_controllers) =
            UpbitExchangeService::from_fixture_client(private_client, None);
        let trading_service = LabMcpService::new_with_exchange_controllers(
            database.clone(),
            upbit,
            runtime.service(),
            McpExposure::Trading,
            trading_exchange,
            &trading_controllers,
        )
        .with_operator_approval(approval_issuer()?)
        .with_local_trading();

        let desktop_server = start_mcp_http_fixture(desktop_service).await?;
        let trading_server = start_mcp_http_fixture(trading_service).await?;
        let desktop = connect_mcp(&desktop_server.url, Some("native-desktop-fixture")).await?;
        let control = connect_mcp(&trading_server.url, Some("control-fixture")).await?;

        Ok(Self {
            _root: root,
            owner,
            database,
            private_server,
            runtime,
            desktop_server,
            trading_server,
            desktop,
            control,
            account_identity,
            frozen_policy: policy_resp.snapshot,
        })
    }

    async fn shutdown(self) -> Result<(), Box<dyn Error>> {
        let d_cancel = self.desktop.cancel().await;
        let c_cancel = self.control.cancel().await;
        let ds = self.desktop_server.shutdown().await;
        let ts = self.trading_server.shutdown().await;
        let rt = self.runtime.shutdown().await;
        let ps = self.private_server.shutdown().await;
        let ow = self.owner.shutdown();
        d_cancel?;
        c_cancel?;
        ds?;
        ts?;
        rt?;
        ps?;
        ow?;
        Ok(())
    }

    fn live_approval_input(
        &self,
        approval_id: &str,
        market: &str,
        interval: CandleInterval,
        capital_krw: i64,
        hard_stop_loss_bps: Option<u32>,
    ) -> Result<AutomationAdoptionApprovalInput, Box<dyn Error>> {
        let market_id = MarketId::parse_upbit(market)?;
        let warmup_bars = u32::try_from(
            self.frozen_policy
                .definition
                .decision_warmup_bars_for_market(&market_id, interval)?,
        )?;
        let now = UtcTimestamp(
            chrono::DateTime::from_timestamp(UtcTimestamp::now().0.timestamp(), 0)
                .ok_or("whole-second utc")?,
        );
        let frozen_at = UtcTimestamp(now.0 - chrono::Duration::hours(2));
        let eval_at = UtcTimestamp(now.0 - chrono::Duration::hours(1));
        let valid_from = UtcTimestamp(now.0 - chrono::Duration::minutes(5));
        let valid_until = UtcTimestamp(now.0 + chrono::Duration::days(7));
        let risk = AutomationRiskPolicy {
            activation_loss_limit_krw: None,
            hard_stop_loss_bps,
            reentry_cooldown_bars: None,
            max_order_notional_krw: QuoteAmount::new(Decimal::from(capital_krw))?,
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(capital_krw * 2))?,
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(capital_krw))?,
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(50_000))?,
            max_open_orders: 1,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 3_600,
            max_feed_age_seconds: 3_600,
            max_spread_bps: Some(30),
            max_estimated_slippage_bps: Some(30),
            max_orderbook_age_seconds: Some(5),
            block_warning_market_entries: false,
            trailing_stop_bps: None,
            breakeven_trigger_bps: None,
            breakeven_offset_bps: None,
        };
        Ok(AutomationAdoptionApprovalInput {
            approval_id: AutomationApprovalId::new(approval_id)?,
            account_identity: self.account_identity.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: self.frozen_policy.reference.clone(),
            dataset_id: DatasetId::new("ds-m1-fixture")?,
            dataset_semantic_digest: ContentHash::of_bytes(b"m1-dataset-digest"),
            market: market_id,
            decision_interval: interval,
            cost_assumptions_digest: ContentHash::of_bytes(b"m1-cost-digest"),
            fee_bps: 5,
            slippage_bps: 5,
            approved_capital_krw: QuoteAmount::new(Decimal::from(capital_krw))?,
            warmup_bars,
            approved_active_from: None,
            approved_active_until: None,
            hard_stop_loss_bps,
            reentry_cooldown_bars: None,
            approved_risk: risk,
            acceptance_criteria_digest: ContentHash::of_bytes(b"m1-criteria-digest"),
            criteria_frozen_at_utc: frozen_at,
            evaluation_completed_at_utc: eval_at,
            in_sample_run_id: RunId::new("run-m1-fixture")?,
            out_of_sample_run_id: None,
            research_suite_id: None,
            paper_session_id: None,
            valid_from_utc: valid_from,
            valid_until_utc: valid_until,
            review_note: Some("M1 autonomous boundary test proposal".into()),
        })
    }

    fn set_cap_write(
        &self,
        request_id: &str,
        expected_version: u64,
        spec: CapSpec,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        let write = AutomationCapitalWrite::SetAccountCap {
            request_id: RequestId::new(request_id)?,
            account_identity: self.account_identity.clone(),
            mode: AutomationSessionMode::Live,
            expected_version,
            max_account_capital_krw: QuoteAmount::new(Decimal::from(spec.max_capital))?,
            max_account_order_notional_krw: QuoteAmount::new(Decimal::from(spec.max_order))?,
            max_account_daily_notional_krw: QuoteAmount::new(Decimal::from(
                spec.max_daily_notional,
            ))?,
            max_account_asset_exposure_krw: QuoteAmount::new(Decimal::from(spec.max_exposure))?,
            max_account_daily_loss_krw: QuoteAmount::new(Decimal::from(spec.max_daily_loss))?,
            account_held_funds_krw: QuoteAmount::new(Decimal::from(spec.held_funds))?,
            operator_note: Some("M1 cap fixture".into()),
        };
        Ok(serde_json::to_value(write)?)
    }

    fn allocate_write(
        &self,
        request_id: &str,
        spec: AllocSpec<'_>,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        let write = AutomationCapitalWrite::AllocateCapital {
            request_id: RequestId::new(request_id)?,
            allocation_id: AutomationCapitalAllocationId::new(spec.allocation_id)?,
            account_identity: self.account_identity.clone(),
            mode: AutomationSessionMode::Live,
            policy_ref: self.frozen_policy.reference.clone(),
            session_id: spec.session_id,
            approval_id: spec.approval.approval_id.clone(),
            allocated_amount_krw: QuoteAmount::new(Decimal::from(spec.allocated_krw))?,
            strategy_held_funds_krw: QuoteAmount::new(Decimal::ZERO)?,
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: QuoteAmount::new(Decimal::from(spec.allocated_krw))?,
                max_asset_exposure_krw: QuoteAmount::new(Decimal::from(spec.allocated_krw))?,
                max_loss_krw: QuoteAmount::new(Decimal::from(spec.max_loss_krw))?,
                hard_stop_loss_bps: spec.hard_stop_loss_bps,
            },
            valid_from_utc: spec.approval.valid_from_utc,
            valid_until_utc: spec.approval.valid_until_utc,
            note: None,
        };
        Ok(serde_json::to_value(write)?)
    }

    async fn desktop_set_cap(
        &self,
        request_id: &str,
        expected_version: u64,
        spec: CapSpec,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        tool_json(
            call_tool(
                &self.desktop,
                "automation_capital_write",
                self.set_cap_write(request_id, expected_version, spec)?,
            )
            .await?,
        )
    }

    async fn desktop_register_approval(
        &self,
        request_id: &str,
        approval: AutomationAdoptionApprovalInput,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        tool_json(
            call_tool(
                &self.desktop,
                "automation_adoption_write",
                serde_json::to_value(AutomationAdoptionWrite::RegisterApproval {
                    request_id: RequestId::new(request_id)?,
                    approval: Box::new(approval),
                    require_local_evidence: false,
                })?,
            )
            .await?,
        )
    }

    async fn seed_unapproved_live_session(
        &self,
        request_id: &str,
        market: &str,
        interval: CandleInterval,
        hard_stop_loss_bps: Option<u32>,
    ) -> Result<AutomationSessionId, Box<dyn Error>> {
        let mut start = typed_start_with_mode(
            RequestId::new(request_id)?,
            self.frozen_policy.reference.clone(),
            market,
            AutomationSessionMode::Live,
        )?;
        if let AutomationSessionWrite::Start {
            decision_interval,
            risk,
            ..
        } = &mut start
        {
            *decision_interval = interval;
            risk.hard_stop_loss_bps = hard_stop_loss_bps;
        }
        let frozen = self.frozen_policy.clone();
        let account_identity = self.account_identity.clone();
        let resp = self
            .database
            .call("m1_seed_live_session", move |store| {
                let now = UtcTimestamp::now();
                let approval_id =
                    backcraft_storage::storage::test_support::register_matching_live_approval_for_test(
                        store,
                        &account_identity,
                        &frozen,
                        &start,
                        now,
                    )?;
                if let AutomationSessionWrite::Start {
                    approval_id: slot, ..
                } = &mut start
                {
                    *slot = Some(approval_id);
                }
                store.automation_write_with_policy(
                    &start,
                    Some(frozen),
                    Some(account_identity),
                    now,
                    LiveExecutionPolicy::Disabled,
                )
            })
            .await?;
        Ok(resp.session.session_id)
    }
}

fn assert_desktop_approval_required(result: CallToolResult) {
    assert_eq!(result.is_error, Some(true), "expected tool refusal");
    let text = result_text(result);
    assert!(
        text.contains("DESKTOP_APPROVAL_REQUIRED"),
        "expected DESKTOP_APPROVAL_REQUIRED, got: {text}"
    );
}

fn assert_tool_error_contains(result: CallToolResult, needle: &str) {
    assert_eq!(result.is_error, Some(true), "expected tool refusal");
    let text = result_text(result);
    assert!(text.contains(needle), "expected {needle}, got: {text}");
}

#[tokio::test]
async fn m1_approval_above_trial_capital_refused_on_trading_saved_and_allowed_on_desktop()
-> Result<(), Box<dyn Error>> {
    let harness = M1Harness::start().await?;
    let outcome = async {
        let approval = harness.live_approval_input(
            "appr-m1-over-cap",
            "KRW-BTC",
            CandleInterval::M15,
            100_001,
            Some(100),
        )?;
        let req = serde_json::to_value(AutomationAdoptionWrite::RegisterApproval {
            request_id: RequestId::new("req-m1-over-cap-trading")?,
            approval: Box::new(approval.clone()),
            require_local_evidence: false,
        })?;
        assert_desktop_approval_required(
            call_tool(&harness.control, "automation_adoption_write", req).await?,
        );

        let query = serde_json::json!({
            "action": "rejected_adoption_requests",
            "account_identity": harness.account_identity,
            "limit": 20
        });
        let pending = tool_json(
            call_tool(&harness.desktop, "automation_session_query", query.clone()).await?,
        )?;
        assert_eq!(pending["total_count"], 1);
        let item = &pending["items"][0];
        assert_eq!(item["request_id"], "req-m1-over-cap-trading");
        assert_eq!(item["approval_id"], "appr-m1-over-cap");
        assert_eq!(item["reason_code"], "DESKTOP_APPROVAL_REQUIRED");
        assert_eq!(item["local_evidence"]["policy_revision"], "VERIFIED_LOCAL");
        assert_eq!(item["approval"]["approved_capital_krw"], "100001");

        let applied = harness
            .desktop_register_approval("req-m1-over-cap-desktop", approval)
            .await?;
        assert_eq!(applied["receipt"]["outcome"], "APPLIED");
        assert_eq!(applied["approval"]["approval_id"], "appr-m1-over-cap");

        let pending_after =
            tool_json(call_tool(&harness.desktop, "automation_session_query", query).await?)?;
        assert_eq!(pending_after["total_count"], 0);
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    let shutdown = harness.shutdown().await;
    outcome?;
    shutdown?;
    Ok(())
}

#[tokio::test]
async fn m1_approval_missing_stop_loss_or_exceeding_trial_loss_refused_on_trading()
-> Result<(), Box<dyn Error>> {
    let harness = M1Harness::start().await?;
    let outcome = async {
        let no_stop = harness.live_approval_input(
            "appr-m1-no-stop",
            "KRW-BTC",
            CandleInterval::M15,
            50_000,
            None,
        )?;
        assert_desktop_approval_required(
            call_tool(
                &harness.control,
                "automation_adoption_write",
                serde_json::to_value(AutomationAdoptionWrite::RegisterApproval {
                    request_id: RequestId::new("req-m1-no-stop")?,
                    approval: Box::new(no_stop),
                    require_local_evidence: false,
                })?,
            )
            .await?,
        );

        let over_loss = harness.live_approval_input(
            "appr-m1-over-loss",
            "KRW-BTC",
            CandleInterval::M15,
            60_000,
            Some(4_000),
        )?;
        assert_desktop_approval_required(
            call_tool(
                &harness.control,
                "automation_adoption_write",
                serde_json::to_value(AutomationAdoptionWrite::RegisterApproval {
                    request_id: RequestId::new("req-m1-over-loss")?,
                    approval: Box::new(over_loss),
                    require_local_evidence: false,
                })?,
            )
            .await?,
        );

        let exact_cap = harness.live_approval_input(
            "appr-m1-exact-loss",
            "KRW-BTC",
            CandleInterval::M15,
            50_000,
            Some(4_000),
        )?;
        let ok_res = tool_json(
            call_tool(
                &harness.control,
                "automation_adoption_write",
                serde_json::to_value(AutomationAdoptionWrite::RegisterApproval {
                    request_id: RequestId::new("req-m1-exact-loss")?,
                    approval: Box::new(exact_cap),
                    require_local_evidence: false,
                })?,
            )
            .await?,
        )?;
        assert_eq!(ok_res["receipt"]["outcome"], "APPLIED");
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    let shutdown = harness.shutdown().await;
    outcome?;
    shutdown?;
    Ok(())
}

#[tokio::test]
async fn m1_allocation_and_update_above_trial_caps_refused_on_trading_even_with_large_approval()
-> Result<(), Box<dyn Error>> {
    let harness = M1Harness::start().await?;
    let outcome = async {
        harness
            .desktop_set_cap(
                "req-m1-alloc-cap",
                0,
                CapSpec {
                    max_capital: 500_000,
                    max_order: 300_000,
                    max_daily_notional: 600_000,
                    max_exposure: 300_000,
                    max_daily_loss: 50_000,
                    held_funds: 0,
                },
            )
            .await?;
        let large_approval = harness.live_approval_input(
            "appr-m1-large",
            "KRW-BTC",
            CandleInterval::M15,
            200_000,
            Some(300),
        )?;
        harness
            .desktop_register_approval("req-m1-large-appr", large_approval.clone())
            .await?;

        let over_alloc = harness.allocate_write(
            "req-m1-alloc-over",
            AllocSpec {
                allocation_id: "alloc-m1-over",
                approval: &large_approval,
                session_id: None,
                allocated_krw: 100_001,
                max_loss_krw: 10_000,
                hard_stop_loss_bps: Some(300),
            },
        )?;
        assert_desktop_approval_required(
            call_tool(&harness.control, "automation_capital_write", over_alloc).await?,
        );

        let over_loss = harness.allocate_write(
            "req-m1-alloc-loss-over",
            AllocSpec {
                allocation_id: "alloc-m1-loss-over",
                approval: &large_approval,
                session_id: None,
                allocated_krw: 80_000,
                max_loss_krw: 20_001,
                hard_stop_loss_bps: Some(300),
            },
        )?;
        assert_desktop_approval_required(
            call_tool(&harness.control, "automation_capital_write", over_loss).await?,
        );

        let ok_alloc = tool_json(
            call_tool(
                &harness.control,
                "automation_capital_write",
                harness.allocate_write(
                    "req-m1-alloc-ok",
                    AllocSpec {
                        allocation_id: "alloc-m1-ok",
                        approval: &large_approval,
                        session_id: None,
                        allocated_krw: 80_000,
                        max_loss_krw: 15_000,
                        hard_stop_loss_bps: Some(300),
                    },
                )?,
            )
            .await?,
        )?;
        assert_eq!(ok_alloc["receipt"]["outcome"], "APPLIED");

        let update_over = serde_json::to_value(AutomationCapitalWrite::UpdateAllocation {
            request_id: RequestId::new("req-m1-update-over")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-m1-ok")?,
            expected_version: 1,
            allocated_amount_krw: QuoteAmount::new(Decimal::from(100_001))?,
            strategy_held_funds_krw: QuoteAmount::new(Decimal::ZERO)?,
            risk_limits: AutomationStrategyRiskLimits {
                max_order_notional_krw: QuoteAmount::new(Decimal::from(100_001))?,
                max_asset_exposure_krw: QuoteAmount::new(Decimal::from(100_001))?,
                max_loss_krw: QuoteAmount::new(Decimal::from(15_000))?,
                hard_stop_loss_bps: Some(300),
            },
            valid_from_utc: large_approval.valid_from_utc,
            valid_until_utc: large_approval.valid_until_utc,
            note: None,
        })?;
        assert_desktop_approval_required(
            call_tool(&harness.control, "automation_capital_write", update_over).await?,
        );
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    let shutdown = harness.shutdown().await;
    outcome?;
    shutdown?;
    Ok(())
}

#[tokio::test]
async fn m1_binding_allocation_to_unapproved_session_with_looser_stop_refused()
-> Result<(), Box<dyn Error>> {
    let harness = M1Harness::start().await?;
    let outcome = async {
        harness
            .desktop_set_cap(
                "req-m1-stop-cap",
                0,
                CapSpec {
                    max_capital: 300_000,
                    max_order: 100_000,
                    max_daily_notional: 300_000,
                    max_exposure: 100_000,
                    max_daily_loss: 30_000,
                    held_funds: 0,
                },
            )
            .await?;
        let approval = harness.live_approval_input(
            "appr-m1-stop-300",
            "KRW-BTC",
            CandleInterval::M1,
            50_000,
            Some(300),
        )?;
        harness
            .desktop_register_approval("req-m1-stop-appr", approval.clone())
            .await?;
        let loose_session = harness
            .seed_unapproved_live_session(
                "req-m1-loose-sess",
                "KRW-BTC",
                CandleInterval::M1,
                Some(10_000),
            )
            .await?;

        let direct = harness.allocate_write(
            "req-m1-bind-loose-direct",
            AllocSpec {
                allocation_id: "alloc-m1-loose-direct",
                approval: &approval,
                session_id: Some(loose_session.clone()),
                allocated_krw: 50_000,
                max_loss_krw: 10_000,
                hard_stop_loss_bps: Some(300),
            },
        )?;
        assert_tool_error_contains(
            call_tool(&harness.desktop, "automation_capital_write", direct).await?,
            "APPROVAL_HARD_STOP_LOSS_MISMATCH",
        );

        let _unassigned = tool_json(
            call_tool(
                &harness.desktop,
                "automation_capital_write",
                harness.allocate_write(
                    "req-m1-unassigned-alloc",
                    AllocSpec {
                        allocation_id: "alloc-m1-unassigned",
                        approval: &approval,
                        session_id: None,
                        allocated_krw: 50_000,
                        max_loss_krw: 10_000,
                        hard_stop_loss_bps: Some(300),
                    },
                )?,
            )
            .await?,
        )?;
        let bind_later = serde_json::to_value(AutomationCapitalWrite::BindAllocationSession {
            request_id: RequestId::new("req-m1-bind-loose-later")?,
            allocation_id: AutomationCapitalAllocationId::new("alloc-m1-unassigned")?,
            expected_version: 1,
            session_id: loose_session,
        })?;
        assert_tool_error_contains(
            call_tool(&harness.desktop, "automation_capital_write", bind_later).await?,
            "APPROVAL_HARD_STOP_LOSS_MISMATCH",
        );
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    let shutdown = harness.shutdown().await;
    outcome?;
    shutdown?;
    Ok(())
}

#[tokio::test]
async fn m1_binding_allocation_with_mismatched_market_or_interval_refused()
-> Result<(), Box<dyn Error>> {
    let harness = M1Harness::start().await?;
    let outcome = async {
        harness
            .desktop_set_cap(
                "req-m1-mkt-cap",
                0,
                CapSpec {
                    max_capital: 300_000,
                    max_order: 100_000,
                    max_daily_notional: 300_000,
                    max_exposure: 100_000,
                    max_daily_loss: 30_000,
                    held_funds: 0,
                },
            )
            .await?;
        let btc_m15 = harness.live_approval_input(
            "appr-m1-btc-m15",
            "KRW-BTC",
            CandleInterval::M15,
            50_000,
            Some(300),
        )?;
        harness
            .desktop_register_approval("req-m1-btc-m15-appr", btc_m15.clone())
            .await?;
        let eth_session = harness
            .seed_unapproved_live_session(
                "req-m1-eth-sess",
                "KRW-ETH",
                CandleInterval::M15,
                Some(300),
            )
            .await?;
        let btc_m5_session = harness
            .seed_unapproved_live_session(
                "req-m1-btc-m5-sess",
                "KRW-BTC",
                CandleInterval::M5,
                Some(300),
            )
            .await?;

        let wrong_market = harness.allocate_write(
            "req-m1-wrong-market",
            AllocSpec {
                allocation_id: "alloc-m1-wrong-market",
                approval: &btc_m15,
                session_id: Some(eth_session),
                allocated_krw: 50_000,
                max_loss_krw: 10_000,
                hard_stop_loss_bps: Some(300),
            },
        )?;
        assert_tool_error_contains(
            call_tool(&harness.desktop, "automation_capital_write", wrong_market).await?,
            "APPROVAL_MARKET_MISMATCH",
        );

        let wrong_interval = harness.allocate_write(
            "req-m1-wrong-interval",
            AllocSpec {
                allocation_id: "alloc-m1-wrong-interval",
                approval: &btc_m15,
                session_id: Some(btc_m5_session),
                allocated_krw: 50_000,
                max_loss_krw: 10_000,
                hard_stop_loss_bps: Some(300),
            },
        )?;
        assert_tool_error_contains(
            call_tool(&harness.desktop, "automation_capital_write", wrong_interval).await?,
            "APPROVAL_INTERVAL_MISMATCH",
        );
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    let shutdown = harness.shutdown().await;
    outcome?;
    shutdown?;
    Ok(())
}

#[tokio::test]
async fn m1_account_cap_creation_raise_and_held_drop_refused_on_trading_while_tighten_succeeds()
-> Result<(), Box<dyn Error>> {
    let harness = M1Harness::start().await?;
    let outcome = async {
        let base = CapSpec {
            max_capital: 300_000,
            max_order: 100_000,
            max_daily_notional: 300_000,
            max_exposure: 100_000,
            max_daily_loss: 30_000,
            held_funds: 20_000,
        };
        assert_desktop_approval_required(
            call_tool(
                &harness.control,
                "automation_capital_write",
                harness.set_cap_write("req-m1-init-denied", 0, base)?,
            )
            .await?,
        );

        let created = harness
            .desktop_set_cap("req-m1-init-desktop", 0, base)
            .await?;
        assert_eq!(created["receipt"]["version"], 1);

        let raised = CapSpec {
            max_capital: 300_001,
            ..base
        };
        assert_desktop_approval_required(
            call_tool(
                &harness.control,
                "automation_capital_write",
                harness.set_cap_write("req-m1-raise-denied", 1, raised)?,
            )
            .await?,
        );

        let held_dropped = CapSpec {
            held_funds: 19_999,
            ..base
        };
        assert_desktop_approval_required(
            call_tool(
                &harness.control,
                "automation_capital_write",
                harness.set_cap_write("req-m1-held-denied", 1, held_dropped)?,
            )
            .await?,
        );

        let tighter = CapSpec {
            max_capital: 250_000,
            max_order: 90_000,
            max_daily_notional: 250_000,
            max_exposure: 90_000,
            max_daily_loss: 25_000,
            held_funds: 25_000,
        };
        let tighten_args = harness.set_cap_write("req-m1-tighten-ok", 1, tighter)?;
        let tightened = tool_json(
            call_tool(
                &harness.control,
                "automation_capital_write",
                tighten_args.clone(),
            )
            .await?,
        )?;
        assert_eq!(tightened["receipt"]["outcome"], "APPLIED");
        assert_eq!(tightened["receipt"]["version"], 2);

        let replayed = tool_json(
            call_tool(&harness.control, "automation_capital_write", tighten_args).await?,
        )?;
        assert_eq!(replayed["receipt"]["outcome"], "REPLAYED");
        assert_eq!(replayed["receipt"]["version"], 2);

        let stale = CapSpec {
            max_capital: 400_000,
            max_daily_notional: 400_000,
            held_funds: 0,
            ..base
        };
        assert_tool_error_contains(
            call_tool(
                &harness.control,
                "automation_capital_write",
                harness.set_cap_write("req-m1-stale-cas", 1, stale)?,
            )
            .await?,
            "ACCOUNT_CAP_VERSION_CONFLICT",
        );
        Ok::<(), Box<dyn Error>>(())
    }
    .await;
    let shutdown = harness.shutdown().await;
    outcome?;
    shutdown?;
    Ok(())
}
