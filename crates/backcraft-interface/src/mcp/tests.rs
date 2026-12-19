use super::schema::tagged_schema;
use super::*;
use crate::contracts::{
    LabError, PaperReviewQuery, PolicyDeleteWriteRequest, PolicyWrite, RequestId,
};
use rmcp::service::RequestContext;

use rmcp::{
    ServiceError, ServiceExt,
    model::{CallToolRequestParams, ErrorCode, object},
};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one SDK journey verifies the complete tool catalog and shared protocol boundary"
)]
fn full_tool_catalog_and_malformed_inputs_use_protocol_contract()
-> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!("backcraft-mcp-{}-{nonce}", std::process::id()));
    std::fs::create_dir(&root)?;
    let database = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let upbit = UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?;
        let live_fixture_venue = backcraft_upbit::upbit::client::UpbitPrivateClient::loopback_fixture(
            "http://127.0.0.1:9",
            backcraft_upbit::upbit::execution::LiveExecutionPolicy::Disabled,
        )
        .map_err(|error| LabError::Internal(error.to_string()))?;
        let jobs = backcraft_runtime::jobs::JobRuntime::start_with_venue(
            database.handle(),
            upbit.clone(),
            live_fixture_venue,
            root.clone(),
            None,
        )
        .await?;
        let service = LabMcpService::new(
            database.handle(),
            upbit,
            jobs.service(),
            McpExposure::Local,
        );
        let (server_transport, client_transport) = tokio::io::duplex(16_384);
        let (peer_tx, peer_rx) = tokio::sync::oneshot::channel();
        let transport_service = service.clone();
        let server_handle = tokio::spawn(async move {
            let server = transport_service
                .serve(server_transport)
                .await
                .map_err(|error| error.to_string())?;
            let _ = peer_tx.send(server.peer().clone());
            server.waiting().await.map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        });
        let client = ()
            .serve(client_transport)
            .await
            .map_err(|error| LabError::Internal(format!("start MCP regression client: {error}")))?;
        // The CLI-only authoring/maintenance tools are exercised through the
        // loopback CLI exposure; the Local client above no longer serves them.
        let (cli_service_exchange, cli_service_controllers) = UpbitExchangeService::credential_free_mock();
        let cli_service = LabMcpService::new_with_exchange_controllers(
            service.database.clone(),
            service.upbit.clone(),
            service.jobs.clone(),
            McpExposure::Cli,
            cli_service_exchange,
            &cli_service_controllers,
        );
        let (cli_server_transport, cli_client_transport) = tokio::io::duplex(16_384);
        let cli_server_handle = tokio::spawn(async move {
            let server = cli_service
                .serve(cli_server_transport)
                .await
                .map_err(|error| error.to_string())?;
            server.waiting().await.map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        });
        let cli_client = ()
            .serve(cli_client_transport)
            .await
            .map_err(|error| LabError::Internal(format!("start MCP CLI regression client: {error}")))?;

        let peer = peer_rx.await.map_err(|error| LabError::Internal(error.to_string()))?;
        let context = || RequestContext::new(rmcp::model::RequestId::Number(1), peer.clone());
        for (exposure, auth, public) in [
            (McpExposure::Local, "none", false),
            (McpExposure::Desktop, "desktop_bearer", false),
            (McpExposure::PublicNoAuth, "none", true),
            (McpExposure::Bearer, "bearer", false),
            (McpExposure::OAuth, "oauth", false),
            (McpExposure::Cli, "cli_bearer", false),
        ] {
            let mut projection = service.clone();
            projection.exposure = exposure;
            let status_result = projection
                .lab_status(context())
                .await
                .map_err(|error| LabError::Internal(format!("status projection: {error:?}")))?;
            let status: serde_json::Value = serde_json::from_str(&result_text(status_result))?;
            assert_eq!(
                status["transport"],
                serde_json::json!({
                    "auth": auth, "public_no_auth": public, "progress_stream": false,
                    "job_results": "poll job_control by opaque job_id",
                    "realtime_status_stream": "/realtime/events",
                    "realtime_stream_semantics": "latest health snapshots; durable results remain queryable",
                })
            );
            assert_eq!(
                status["deletion"]["public_no_auth_warning"]
                    .as_str()
                    .is_some_and(|warning| !warning.is_empty()),
                public
            );
            let expected_deletion = if public {
                "DISABLED_IN_PUBLIC_NO_AUTH"
            } else {
                "HARD_DELETE_ROWS_AND_EXCLUSIVE_FILES"
            };
            assert_eq!(status["deletion"]["mode"], expected_deletion);
            assert_eq!(status["deletion"]["shared_by_all_callers"], false);
            let expected_reachable_via = match exposure {
                McpExposure::PublicNoAuth => "none",
                McpExposure::Desktop | McpExposure::Cli => "mcp",
                McpExposure::Local | McpExposure::Bearer | McpExposure::OAuth => "backcraft call",
            };
            assert_eq!(status["deletion"]["reachable_via"], expected_reachable_via);
            let expected_cli_only: &[&str] =
                if matches!(exposure, McpExposure::Desktop | McpExposure::Cli) {
                    &[]
                } else {
                    CLI_ONLY_TOOL_NAMES
                };
            assert_eq!(status["cli_only_tools"], serde_json::json!(expected_cli_only));
            assert_eq!(
                status["policy_deletion"],
                serde_json::json!({
                    "mode": if public {
                        "DISABLED_IN_PUBLIC_NO_AUTH"
                    } else {
                        "POLICY_ONLY_CONFIRMED"
                    },
                    "max_items": 100,
                    "archive_available": false,
                    "request_readback": true,
                    "confirmation_required": true,
                })
            );
        }
        let mut preflight_request = CallToolRequestParams::default();
        preflight_request.name = "preflight_backtest".into();
        preflight_request.arguments = Some(object(
            tool_minimal_invocation_example("preflight_backtest")
                .ok_or_else(|| LabError::Internal("preflight example is missing".into()))?,
        ));
        let preflight = cli_client
            .peer()
            .call_tool(preflight_request)
            .await
            .map_err(|error| LabError::Internal(format!("preflight MCP call: {error}")))?;
        assert_ne!(preflight.is_error, Some(true));
        let preflight_value: serde_json::Value = serde_json::from_str(&result_text(preflight))?;
        assert_eq!(preflight_value["within_limits"], true);
        let (desktop_exchange, desktop_controllers) = UpbitExchangeService::credential_free_mock();
        let desktop = LabMcpService::new_with_exchange_controllers(
            service.database.clone(),
            service.upbit.clone(),
            service.jobs.clone(),
            McpExposure::Desktop,
            desktop_exchange,
            &desktop_controllers,
        );
        let closed_orders = desktop
            .upbit_orders_closed(
                object(serde_json::json!({
                    "market": "KRW-BTC",
                    "page": 1,
                    "limit": 25,
                    "snapshot_end_time_utc": "2026-11-11T00:00:00Z"
                })),
                context(),
            )
            .await
            .map_err(|error| LabError::Internal(format!("closed orders MCP read: {error:?}")))?;
        assert_ne!(closed_orders.is_error, Some(true));
        let closed_order_page: serde_json::Value =
            serde_json::from_str(&result_text(closed_orders))?;
        assert_eq!(closed_order_page["page"], 1);
        assert_eq!(closed_order_page["limit"], 25);
        assert_eq!(
            closed_order_page["snapshot_end_time_utc"],
            "2026-11-11T00:00:00Z"
        );
        assert_eq!(
            closed_order_page["snapshot_fence"],
            "CREATED_AT_UPPER_BOUND_ONLY"
        );
        assert_eq!(closed_order_page["records"], serde_json::json!([]));
        let snapshot_digest = closed_order_page["snapshot_digest"]
            .as_str()
            .ok_or_else(|| LabError::Internal("closed order snapshot digest is missing".into()))?;
        let closed_orders_next_page = desktop
            .upbit_orders_closed(
                object(serde_json::json!({
                    "market": "KRW-BTC",
                    "page": 2,
                    "limit": 25,
                    "snapshot_end_time_utc": "2026-11-11T00:00:00Z",
                    "expected_snapshot_digest": snapshot_digest
                })),
                context(),
            )
            .await
            .map_err(|error| LabError::Internal(format!("closed orders continuation: {error:?}")))?;
        assert_ne!(closed_orders_next_page.is_error, Some(true));
        let continued_page: serde_json::Value =
            serde_json::from_str(&result_text(closed_orders_next_page))?;
        assert_eq!(continued_page["page"], 2);
        assert_eq!(continued_page["snapshot_digest"], snapshot_digest);
        let changed_snapshot = desktop
            .upbit_orders_closed(
                object(serde_json::json!({
                    "market": "KRW-BTC",
                    "page": 2,
                    "limit": 25,
                    "snapshot_end_time_utc": "2026-11-11T00:00:00Z",
                    "expected_snapshot_digest": "0000000000000000000000000000000000000000000000000000000000000000"
                })),
                context(),
            )
            .await
            .map_err(|error| LabError::Internal(format!("closed orders snapshot check: {error:?}")))?;
        assert_eq!(changed_snapshot.is_error, Some(true));
        assert!(result_text(changed_snapshot).contains("snapshot changed between pages"));
        let mut desktop_names = desktop
            .tool_router
            .map
            .keys()
            .map(std::convert::AsRef::as_ref)
            .collect::<Vec<_>>();
        desktop_names.sort_unstable();
        let mut expected_desktop = DESKTOP_TOOL_NAMES.to_vec();
        expected_desktop.sort_unstable();
        assert_eq!(desktop_names, expected_desktop);
        let local_private = service
            .upbit_account_balances(context())
            .await
            .map_err(|error| LabError::Internal(format!("local private guard: {error:?}")))?;
        assert_eq!(local_private.is_error, Some(true));
        assert!(result_text(local_private).contains("require the native desktop capability"));
        let desktop_private = desktop
            .upbit_account_balances(context())
            .await
            .map_err(|error| LabError::Internal(format!("desktop private read: {error:?}")))?;
        assert_ne!(desktop_private.is_error, Some(true));
        let desktop_automation = desktop
            .automation_session_query(object(serde_json::json!({
                "action": "list", "offset": 0, "limit": 10
            })), context())
            .await
            .map_err(|error| LabError::Internal(format!("desktop automation query: {error:?}")))?;
        assert_ne!(desktop_automation.is_error, Some(true));
        let rejected_request_id = crate::contracts::RequestId::new(
            "automation-mcp-rejected-request",
        )?;
        let rejected_write = crate::contracts::AutomationSessionWrite::Start {
            request_id: rejected_request_id.clone(),
            policy_ref: crate::contracts::PolicyRevisionRef {
                policy_id: crate::contracts::PolicyId::new("missing-automation-policy")?,
                revision_id: crate::contracts::PolicyRevisionId::new(
                    "missing-automation-revision",
                )?,
                definition_digest: crate::contracts::ContentHash::of_bytes(
                    b"missing automation fixture",
                ),
            },
            market: crate::contracts::MarketId::parse_upbit("KRW-BTC")?,
            decision_interval: crate::contracts::CandleInterval::M1,
            mode: crate::contracts::AutomationSessionMode::Live,
            risk: crate::contracts::AutomationRiskPolicy {
                activation_loss_limit_krw: None,
                hard_stop_loss_bps: Some(500),
                reentry_cooldown_bars: None,
                max_order_notional_krw: crate::contracts::QuoteAmount::new(
                    rust_decimal::Decimal::from(100_000),
                )?,
                max_daily_notional_krw: crate::contracts::QuoteAmount::new(
                    rust_decimal::Decimal::from(1_000_000),
                )?,
                max_asset_exposure_krw: crate::contracts::QuoteAmount::new(
                    rust_decimal::Decimal::from(100_000),
                )?,
                max_daily_loss_krw: crate::contracts::QuoteAmount::new(
                    rust_decimal::Decimal::from(100_000),
                )?,
                max_open_orders: 1,
                max_orders_per_interval: 1,
                max_balance_age_seconds: 3_600,
                max_feed_age_seconds: 3_600,
                max_spread_bps: Some(30),
                max_estimated_slippage_bps: Some(30),
                max_orderbook_age_seconds: Some(5),
                block_warning_market_entries: false,
            },
            active_from: None,
            active_until: None,
            approval_id: None,
        };
        let rejected_write_args = serde_json::to_value(rejected_write)?
            .as_object()
            .cloned()
            .ok_or_else(|| {
                LabError::Internal("automation write did not serialize as an object".into())
            })?;
        let rejected_write_result = desktop
            .automation_session_write(rejected_write_args.clone(), context())
            .await
            .map_err(|error| LabError::Internal(format!("desktop automation write: {error:?}")))?;
        assert_eq!(rejected_write_result.is_error, Some(true));
        let readback_args = object(serde_json::json!({
            "action": "request",
            "request_id": rejected_request_id.as_str(),
        }));
        let request_readback = desktop
            .automation_session_query(readback_args, context())
            .await
            .map_err(|error| LabError::Internal(format!("desktop request readback: {error:?}")))?;
        let request_readback: serde_json::Value =
            serde_json::from_str(&result_text(request_readback))?;
        assert_eq!(request_readback["state"], "REJECTED");
        let mut retired_mock_args = rejected_write_args.clone();
        retired_mock_args.insert(
            "request_id".into(),
            serde_json::json!("automation-mcp-retired-mock"),
        );
        retired_mock_args.insert("mode".into(), serde_json::json!("MOCK"));
        let retired_mock_result = desktop
            .automation_session_write(retired_mock_args, context())
            .await
            .map_err(|error| LabError::Internal(format!("desktop retired mock write: {error:?}")))?;
        assert_eq!(retired_mock_result.is_error, Some(true));
        let retired_mock_text = result_text(retired_mock_result);
        assert!(retired_mock_text.contains("INVALID_CONFIG"));
        assert!(retired_mock_text.contains("MOCK automation mode is retired"));
        for exposure in [
            McpExposure::PublicNoAuth,
            McpExposure::OAuth,
            McpExposure::Bearer,
        ] {
            let mut protected = service.clone();
            protected.exposure = exposure;
            let read = protected
                .automation_session_query(object(serde_json::json!({
                    "action": "list", "offset": 0, "limit": 10
                })), context())
                .await
                .map_err(|error| LabError::Internal(format!("protected automation read: {error:?}")))?;
            assert_eq!(read.is_error, Some(true));
            assert!(result_text(read).contains("require the native desktop capability"));
            let write = protected
                .automation_session_write(rejected_write_args.clone(), context())
                .await
                .map_err(|error| LabError::Internal(format!("protected automation write: {error:?}")))?;
            assert_eq!(write.is_error, Some(true));
            assert!(result_text(write).contains("require the native desktop capability"));
        }
        let local_automation = service
            .automation_session_query(object(serde_json::json!({
                "action": "list", "offset": 0, "limit": 10
            })), context())
            .await
            .map_err(|error| LabError::Internal(format!("local automation query: {error:?}")))?;
        assert_eq!(local_automation.is_error, Some(true));
        assert!(result_text(local_automation).contains("require the native desktop capability"));
        let mut public_service = service.clone();
        public_service.exposure = McpExposure::PublicNoAuth;
        let public_write = public_service
            .policy_delete_write(object(serde_json::json!({})))
            .await
            .map_err(|error| LabError::Internal(format!("public policy delete write: {error:?}")))?;
        assert_eq!(public_write.is_error, Some(true));
        assert!(result_text(public_write).contains("destructive operations are disabled when public_no_auth is enabled"));
        for exposure in [
            McpExposure::Local,
            McpExposure::PublicNoAuth,
            McpExposure::Bearer,
            McpExposure::OAuth,
        ] {
            let mut exposed = service.clone();
            exposed.exposure = exposure;
            let query = exposed
                .policy_delete_query(object(serde_json::json!({
                    "request_id": "policy-delete-missing-query"
                })))
                .await
                .map_err(|error| LabError::Internal(format!("policy delete query: {error:?}")))?;
            assert_ne!(query.is_error, Some(true));
            let query: serde_json::Value = serde_json::from_str(&result_text(query))?;
            assert_eq!(query["found"], false);
        }
        let missing_policy_delete = desktop
            .policy_delete_query(object(serde_json::json!({
                "request_id": "policy-delete-missing-query"
            })))
            .await
            .map_err(|error| LabError::Internal(format!("desktop policy delete readback: {error:?}")))?;
        let missing_policy_delete: serde_json::Value =
            serde_json::from_str(&result_text(missing_policy_delete))?;
        assert_eq!(missing_policy_delete["found"], false);
        let mut definition = crate::contracts::builtin_policy_definitions()?[0].2.clone();
        definition.name = "Synthetic MCP policy deletion".into();
        let policy_write = PolicyWrite::Create {
            request_id: RequestId::new("mcp-policy-delete-fixture-create")?,
            definition,
        };
        let policy = desktop
            .database
            .call("mcp_test_policy_delete_fixture", move |store| {
                store.write_policy(&policy_write, crate::contracts::UtcTimestamp::now())
            })
            .await?;
        let preview = desktop
            .resource_delete_preview(object(serde_json::json!({
                "kind": "policy",
                "policy_id": policy.snapshot.reference.policy_id.as_str(),
            })))
            .await
            .map_err(|error| LabError::Internal(format!("synthetic policy preview: {error:?}")))?;
        let preview: crate::contracts::DeletePreview =
            serde_json::from_str(&result_text(preview))?;
        let invalid_policy_delete = PolicyDeleteWriteRequest {
            request_id: RequestId::new("mcp-policy-delete-invalid-confirm")?,
            items: vec![crate::contracts::PolicyDeleteItemRequest {
                policy_id: policy.snapshot.reference.policy_id.clone(),
                preview: Some(crate::contracts::PolicyDeletePreviewEcho {
                    scope_digest: Some(preview.scope_digest.clone()),
                    expires_at: Some(preview.expires_at),
                    confirmation_token: Some(preview.confirmation_token.clone()),
                }),
            }],
            confirmation_text: "not the policy name or ID".into(),
        };
        let invalid_args = serde_json::to_value(&invalid_policy_delete)?
            .as_object()
            .cloned()
            .ok_or_else(|| LabError::Internal("invalid policy delete was not an object".into()))?;
        let invalid_result = desktop
            .policy_delete_write(invalid_args)
            .await
            .map_err(|error| LabError::Internal(format!("invalid policy delete: {error:?}")))?;
        assert_eq!(invalid_result.is_error, Some(true));
        let invalid_error: crate::contracts::PolicyDeleteWriteError =
            serde_json::from_str(&result_text(invalid_result))?;
        assert_eq!(
            invalid_error.error.code,
            crate::contracts::PolicyDeleteWriteErrorCode::ConfirmationMismatch
        );
        let invalid_readback = desktop
            .policy_delete_query(object(serde_json::json!({
                "request_id": invalid_policy_delete.request_id.as_str(),
            })))
            .await
            .map_err(|error| LabError::Internal(format!("invalid policy delete readback: {error:?}")))?;
        let invalid_readback: serde_json::Value =
            serde_json::from_str(&result_text(invalid_readback))?;
        assert_eq!(invalid_readback["found"], false);
        let policy_delete = PolicyDeleteWriteRequest {
            request_id: RequestId::new("mcp-policy-delete-fixture-confirm")?,
            items: vec![crate::contracts::PolicyDeleteItemRequest {
                policy_id: policy.snapshot.reference.policy_id.clone(),
                preview: Some(crate::contracts::PolicyDeletePreviewEcho {
                    scope_digest: Some(preview.scope_digest),
                    expires_at: Some(preview.expires_at),
                    confirmation_token: Some(preview.confirmation_token),
                }),
            }],
            confirmation_text: policy.snapshot.definition.name,
        };
        let policy_delete_args = serde_json::to_value(&policy_delete)?
            .as_object()
            .cloned()
            .ok_or_else(|| LabError::Internal("policy delete request was not an object".into()))?;
        let policy_delete = desktop
            .policy_delete_write(policy_delete_args)
            .await
            .map_err(|error| LabError::Internal(format!("desktop policy delete write: {error:?}")))?;
        assert_ne!(policy_delete.is_error, Some(true));
        let policy_delete: crate::contracts::PolicyDeleteReadback =
            serde_json::from_str(&result_text(policy_delete))?;
        assert_eq!(
            policy_delete.state,
            Some(crate::contracts::PolicyDeleteRequestState::Complete)
        );
        assert_eq!(
            policy_delete.items.as_ref().unwrap()[0].status,
            crate::contracts::PolicyDeleteItemStatus::Deleted
        );
        let tools = client
            .list_all_tools()
            .await
            .map_err(|error| LabError::Internal(format!("list MCP tools: {error}")))?;
        let mut names = tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "artifact_query",
                "automation_adoption_write",
                "automation_capital_write",
                "automation_session_query",
                "automation_session_write",
                "collect_data",
                "dataset_query",
                "decision_analysis_query",
                "export_report",
                "history_query",
                "job_control",
                "lab_status",
                "live_order_control",
                "live_status",
                "market_catalog_query",
                "market_microstructure_query",
                "paper_session_query",
                "policy_delete_query",
                "policy_delete_write",
                "policy_query",
                "portfolio_overview",
                "probe_upbit",
                "realtime_status",
                "result_query",
                "run_backtests",
                "trading_control",
                "upbit_account_balances",
                "upbit_order_chance",
                "upbit_order_get",
                "upbit_order_preview",
                "upbit_order_reconcile",
                "upbit_order_test",
                "upbit_orders_closed",
                "upbit_orders_open",
                "verify_run",
            ]
        );
        let cli_tools = cli_client
            .list_all_tools()
            .await
            .map_err(|error| LabError::Internal(format!("list CLI MCP tools: {error}")))?;
        for name in CLI_ONLY_TOOL_NAMES {
            assert!(
                cli_tools.iter().any(|tool| tool.name.as_ref() == *name),
                "CLI exposure serves {name}"
            );
        }
        let analysis_tool = tools
            .iter()
            .find(|tool| tool.name.as_ref() == "decision_analysis_query")
            .expect("saved decision analysis is in the catalog");
        let mut analysis_schema = serde_json::to_value(decision_analysis_tool_input_schema().as_ref())?;
        analysis_schema["examples"] =
            serde_json::json!([tool_minimal_invocation_example("decision_analysis_query")
                .expect("decision analysis example")]);
        assert_eq!(serde_json::to_value(&analysis_tool.input_schema)?, analysis_schema);
        for exposure in [
            McpExposure::Local,
            McpExposure::PublicNoAuth,
            McpExposure::Bearer,
            McpExposure::OAuth,
        ] {
            let mut protected = service.clone();
            protected.exposure = exposure;
            let denied = protected
                .decision_analysis_query(
                    object(serde_json::json!({
                        "action": "overview",
                        "population": {
                            "source": {"family": "automation", "session_id": "analysis-private-fixture"},
                            "period": {"start": "2026-10-01T00:00:00Z", "end": "2026-11-01T00:00:00Z"}
                        }
                    })),
                    context(),
                )
                .await
                .map_err(|error| LabError::Internal(format!("protected decision analysis: {error:?}")))?;
            assert_eq!(denied.is_error, Some(true));
            assert!(result_text(denied).contains("require the native desktop capability"));
        }
        let review_tool = cli_tools
            .iter()
            .find(|tool| tool.name.as_ref() == "paper_review_query")
            .expect("paper review tool is in the catalog");
        let review_schema = serde_json::to_value(&review_tool.input_schema)?;
        assert_eq!(
            review_schema,
            serde_json::to_value(paper_review_tool_input_schema().as_ref())?
        );
        let review_variants = review_schema["oneOf"]
            .as_array()
            .expect("paper review input schema is a tagged union");
        let mut review_actions = review_variants
            .iter()
            .map(|variant| {
                variant["properties"]["action"]["const"]
                    .as_str()
                    .expect("paper review variant has a string action")
            })
            .collect::<Vec<_>>();
        review_actions.sort_unstable();
        assert_eq!(
            review_actions,
            [
                "audit_indicators",
                "audit_rules",
                "compare_contract",
                "counterfactual",
                "decision",
                "shadow",
            ]
        );
        let expected_selection = serde_json::json!({
            "type": "object",
            "description": "An immutable event inside an explicitly selected saved prefix.",
            "properties": {
                "session_id": {"type": "string"},
                "event_sequence": {"type": "integer", "format": "uint64", "minimum": 0},
                "as_of_sequence": {"type": "integer", "format": "uint64", "minimum": 0},
                "signal_id": {"type": ["string", "null"]},
            },
            "required": ["session_id", "event_sequence", "as_of_sequence"],
            "additionalProperties": false,
        });
        let selection_schemas = review_variants
            .iter()
            .filter_map(|variant| variant["properties"].get("selection"))
            .collect::<Vec<_>>();
        assert_eq!(selection_schemas.len(), 4);
        for selection_schema in selection_schemas {
            assert_eq!(selection_schema, &expected_selection);
        }
        let domain_review_schema =
            serde_json::to_value(tagged_schema::<PaperReviewQuery>().as_ref())?;
        let domain_review_variants = domain_review_schema["oneOf"]
            .as_array()
            .expect("domain paper review schema is a tagged union");
        for action in [
            "decision",
            "audit_rules",
            "audit_indicators",
            "compare_contract",
        ] {
            let tool_variant = review_variants
                .iter()
                .find(|variant| variant["properties"]["action"]["const"] == action)
                .expect("MCP schema includes each original review action");
            let domain_variant = domain_review_variants
                .iter()
                .find(|variant| variant["properties"]["action"]["const"] == action)
                .expect("domain schema includes each original review action");
            assert_eq!(tool_variant, domain_variant, "original branch {action}");
        }
        let counterfactual_variant = review_variants
            .iter()
            .find(|variant| variant["properties"]["action"]["const"] == "counterfactual")
            .expect("MCP schema includes the counterfactual action");
        let request_schema = &counterfactual_variant["properties"]["request"];
        let counterfactual_request = request_schema
            .get("$ref")
            .and_then(serde_json::Value::as_str)
            .and_then(|reference| reference.strip_prefix('#'))
            .and_then(|pointer| review_schema.pointer(pointer))
            .unwrap_or(request_schema);
        assert_eq!(counterfactual_request["type"], "object");
        assert_eq!(
            counterfactual_request["required"],
            serde_json::json!(["candidates", "variants"])
        );
        for (name, max_items) in [
            ("candidates", crate::contracts::MAX_COUNTERFACTUAL_CANDIDATES),
            ("variants", crate::contracts::MAX_COUNTERFACTUAL_VARIANTS),
        ] {
            let array = &counterfactual_request["properties"][name];
            assert_eq!(array["type"], "array");
            assert_eq!(array["minItems"], 1);
            assert_eq!(array["maxItems"], serde_json::json!(max_items));
            assert_eq!(array["items"]["type"], "object");
            assert!(array["items"].get("properties").is_none());
            assert!(!matches!(
                array["items"].get("additionalProperties"),
                Some(serde_json::Value::Bool(false))
            ));
        }
        for tool in tools.iter().chain(
            cli_tools
                .iter()
                .filter(|tool| CLI_ONLY_TOOL_NAMES.contains(&tool.name.as_ref())),
        ) {
            let annotations = tool
                .annotations
                .as_ref()
                .ok_or_else(|| LabError::Internal(format!("{} lacks annotations", tool.name)))?;
            let expected_read_only = matches!(
                tool.name.as_ref(),
                "lab_status"
                    | "market_catalog_query"
                    | "market_microstructure_query"
                    | "realtime_status"
                    | "preflight_backtest"
                    | "automation_session_query"
                    | "live_status"
                    | "portfolio_overview"
                    | "dataset_query"
                    | "decision_analysis_query"
                    | "history_query"
                    | "policy_query"
                    | "policy_delete_query"
                    | "paper_review_query"
                    | "result_query"
                    | "artifact_query"
                    | "resource_delete_preview"
                    | "upbit_account_balances"
                    | "upbit_order_chance"
                    | "upbit_order_get"
                    | "upbit_orders_open"
                    | "upbit_orders_closed"
                    | "upbit_order_preview"
                    | "upbit_order_reconcile"
            );
            let expected_destructive = matches!(
                tool.name.as_ref(),
                "resource_hard_delete"
                    | "storage_maintenance"
                    | "policy_delete_write"
                    | "live_order_control"
                    | "trading_control"
            );
            assert_eq!(annotations.read_only_hint, Some(expected_read_only));
            assert_eq!(annotations.destructive_hint, Some(expected_destructive));
            assert_eq!(
                annotations.open_world_hint,
                Some(matches!(
                    tool.name.as_ref(),
                    "market_catalog_query"
                        | "market_microstructure_query"
                        | "probe_upbit"
                        | "collect_data"
                        | "collection_schedule"
                        | "upbit_account_balances"
                        | "upbit_order_chance"
                        | "upbit_order_get"
                        | "upbit_orders_open"
                        | "upbit_orders_closed"
                        | "upbit_order_test"
                        | "upbit_order_reconcile"
                        | "automation_session_write"
                ))
            );
            assert_eq!(
                tool.input_schema.get("type"),
                Some(&serde_json::json!("object"))
            );
            let profile = tool_side_effect_profile(tool.name.as_ref())
                .ok_or_else(|| LabError::Internal(format!("{} lacks side-effect profile", tool.name)))?;
            assert_eq!(annotations.read_only_hint, Some(profile.read_only_hint));
            assert_eq!(annotations.destructive_hint, Some(profile.destructive_hint));
            assert_eq!(annotations.idempotent_hint, Some(profile.idempotent_hint));
            assert_eq!(annotations.open_world_hint, Some(profile.open_world_hint));
            if let Some(example) = tool_minimal_invocation_example(tool.name.as_ref()) {
                assert_eq!(
                    tool.input_schema.get("examples"),
                    Some(&serde_json::json!([example])),
                    "{} schema publishes its minimal invocation example",
                    tool.name
                );
            } else {
                assert!(tool.input_schema.get("examples").is_none());
            }
        }

        for (tool_name, arguments, expected) in [
            (
                "decision_analysis_query",
                serde_json::json!({
                    "action": "overview",
                    "population": {
                        "source": {"family": "paper", "session_id": "analysis-period-fixture"},
                        "period": {"start": "2026-11-01T00:00:00Z", "end": "2026-10-01T00:00:00Z"}
                    }
                }),
                "decision analysis period requires start < end",
            ),
            (
                "paper_review_query",
                serde_json::json!({"action":"decision","selection":{"session_id":"fixture","event_sequence":0,"as_of_sequence":1}}),
                "paper review requires 1 <= event_sequence <= as_of_sequence",
            ),
            (
                "paper_review_query",
                serde_json::json!({"action":"audit_indicators","selection":{"session_id":"fixture","event_sequence":1,"as_of_sequence":1},"max_source_bars":0}),
                "source review limit must be in 1..=4096",
            ),
            (
                "paper_review_query",
                serde_json::json!({
                    "action": "counterfactual",
                    "request": {"candidates": [], "variants": []}
                }),
                "counterfactual candidates require 1..=",
            ),
            (
                "probe_upbit",
                serde_json::json!({"count": 0}),
                "count must be in 1..=199",
            ),
            (
                "probe_upbit",
                serde_json::json!({"count": 500}),
                "count must be in 1..=199",
            ),
            (
                "probe_upbit",
                serde_json::json!({"cout": 2}),
                "unknown field `cout`",
            ),
            (
                "collect_data",
                serde_json::json!({"request_id": "request-test", "unknown": true}),
                "unknown field `unknown`",
            ),
            (
                "policy_query",
                serde_json::json!({"action": "list", "after_policy_id": null, "limit": 0}),
                "page limit out of range: limit is 0, allowed 1..=100",
            ),
            (
                "research_suite",
                serde_json::json!({"action": "list", "offset": 0, "limit": 0}),
                "page limit out of range: limit is 0, allowed 1..=100",
            ),
            (
                "collection_schedule",
                serde_json::json!({"action": "list", "offset": 0, "limit": 101}),
                "page limit out of range: limit is 101, allowed 1..=100",
            ),
            (
                "storage_maintenance",
                serde_json::json!({"action": "retention_candidates", "cutoff": "2024-01-01T00:00:00Z", "keep_recent": 1, "offset": 0, "limit": 0}),
                "page limit out of range: limit is 0, allowed 1..=100",
            ),
        ] {
            let mut request = CallToolRequestParams::default();
            request.name = tool_name.into();
            request.arguments = Some(object(arguments));
            let result = if CLI_ONLY_TOOL_NAMES.contains(&tool_name) {
                cli_client.call_tool(request).await
            } else {
                client.call_tool(request).await
            };
            let Err(ServiceError::McpError(error)) = result else {
                return Err(LabError::Internal(format!(
                    "malformed {tool_name} arguments did not return an MCP error"
                )));
            };
            if error.code != ErrorCode::INVALID_PARAMS || !error.message.contains(expected) {
                return Err(LabError::Internal(format!(
                    "malformed {tool_name} returned unexpected MCP error: {error:?}"
                )));
            }
        }

        let mut create = CallToolRequestParams::default();
        create.name = "policy_write".into();
        create.arguments = Some(object(serde_json::json!({
            "action": "create",
            "request_id": "request-mcp-policy-create",
            "definition": {
                "schema_version": "1.0",
                "name": "MCP editable policy",
                "description": "MCP contract regression policy",
                "program": {
                    "kind": "BUILTIN",
                    "strategy": {"kind": "BUY_AND_HOLD"}
                }
            }
        })));
        let created = cli_client
            .call_tool(create)
            .await
            .map_err(|error| LabError::Internal(format!("create policy through MCP: {error}")))?;
        if created.is_error == Some(true) {
            return Err(LabError::Internal(format!(
                "policy_write returned tool error: {}",
                result_text(created)
            )));
        }
        let created: serde_json::Value = serde_json::from_str(&result_text(created))?;
        let reference = created
            .pointer("/snapshot/reference")
            .cloned()
            .ok_or_else(|| LabError::Internal("policy_write omitted revision reference".into()))?;

        for (action, arguments) in [
            (
                "get",
                serde_json::json!({"action": "get", "reference": reference}),
            ),
            (
                "history",
                serde_json::json!({
                    "action": "history",
                    "policy_id": created.pointer("/snapshot/reference/policy_id"),
                    "before_revision_number": null,
                    "limit": 10
                }),
            ),
        ] {
            let mut request = CallToolRequestParams::default();
            request.name = "policy_query".into();
            request.arguments = Some(object(arguments));
            let response = client.call_tool(request).await.map_err(|error| {
                LabError::Internal(format!("policy {action} through MCP: {error}"))
            })?;
            if response.is_error == Some(true) {
                return Err(LabError::Internal(format!(
                    "policy {action} returned tool error: {}",
                    result_text(response)
                )));
            }
        }

        let mut history = CallToolRequestParams::default();
        history.name = "history_query".into();
        history.arguments = Some(object(serde_json::json!({
            "action": "jobs",
            "cursor": null,
            "limit": 10
        })));
        let history = client
            .call_tool(history)
            .await
            .map_err(|error| LabError::Internal(format!("query history through MCP: {error}")))?;
        if history.is_error == Some(true) {
            return Err(LabError::Internal(format!(
                "history_query returned tool error: {}",
                result_text(history)
            )));
        }

        let mut paper_options = CallToolRequestParams::default();
        paper_options.name = "paper_session_query".into();
        paper_options.arguments = Some(object(serde_json::json!({
            "action": "start_options"
        })));
        let paper_options = client
            .call_tool(paper_options)
            .await
            .map_err(|error| LabError::Internal(format!("query paper start_options: {error}")))?;
        if paper_options.is_error == Some(true) {
            return Err(LabError::Internal(format!(
                "paper_session_query start_options returned tool error: {}",
                result_text(paper_options)
            )));
        }

        client.cancel().await.map_err(|error| {
            LabError::Internal(format!("cancel MCP regression client: {error}"))
        })?;
        server_handle
            .await
            .map_err(|error| LabError::Internal(format!("join MCP regression server: {error}")))?
            .map_err(|error| LabError::Internal(format!("MCP regression server: {error}")))?;
        cli_client.cancel().await.map_err(|error| {
            LabError::Internal(format!("cancel MCP CLI regression client: {error}"))
        })?;
        cli_server_handle
            .await
            .map_err(|error| LabError::Internal(format!("join MCP CLI regression server: {error}")))?
            .map_err(|error| LabError::Internal(format!("MCP CLI regression server: {error}")))?;
        jobs.shutdown().await?;
        Ok::<(), LabError>(())
    });
    drop(runtime);
    let closed = database.shutdown();
    let removed = std::fs::remove_dir_all(root);
    result?;
    closed?;
    removed?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one transport journey verifies the full public-no-auth security boundary"
)]
fn public_no_auth_blocks_mutations_and_permits_reads() -> Result<(), Box<dyn std::error::Error>> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-noauth-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&root)?;
    let database = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let upbit = UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?;
        let jobs =
            backcraft_runtime::jobs::JobRuntime::start(database.handle(), upbit.clone(), root.clone(), None)
                .await?;
        let service = LabMcpService::new(
            database.handle(),
            upbit,
            jobs.service(),
            McpExposure::PublicNoAuth,
        );
        // CLI-only tools are absent from the public no-auth router; their
        // handler-level public_no_auth guards stay covered by direct calls.
        let direct = service.clone();

        let (server_transport, client_transport) = tokio::io::duplex(16_384);
        let server_handle = tokio::spawn(async move {
            let server = service
                .serve(server_transport)
                .await
                .map_err(|error| error.to_string())?;
            server.waiting().await.map_err(|error| error.to_string())?;
            Ok::<(), String>(())
        });
        let client = ()
            .serve(client_transport)
            .await
            .map_err(|error| LabError::Internal(format!("start MCP noauth client: {error}")))?;

        // CLI-only mutations are not routed on public no-auth at all.
        for tool_name in ["policy_write", "paper_session_write", "storage_maintenance"] {
            let mut request = CallToolRequestParams::default();
            request.name = tool_name.into();
            request.arguments = Some(object(serde_json::json!({})));
            let Err(ServiceError::McpError(error)) = client.call_tool(request).await else {
                return Err(LabError::Internal(format!(
                    "{tool_name} must not be routed on public no-auth"
                )));
            };
            assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
            assert_eq!(error.message, "tool not found");
        }

        // Mutations must be blocked
        let policy_output = direct
            .policy_write(object(serde_json::json!({
                "action": "create",
                "request_id": "req-blocked",
                "definition": {
                    "schema_version": "1.0",
                    "name": "blocked",
                    "description": "test",
                    "program": { "kind": "BUILTIN", "strategy": { "kind": "BUY_AND_HOLD" } }
                }
            })))
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?;
        assert_eq!(policy_output.is_error, Some(true));
        assert!(result_text(policy_output).contains("policy mutation is disabled"));

        let paper_write_output = direct
            .paper_session_write(object(serde_json::json!({
                "action": "stop",
                "request_id": "req-paper-blocked",
                "session_id": "00000000-0000-0000-0000-000000000001",
                "expected_sequence": 1
            })))
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?;
        assert_eq!(paper_write_output.is_error, Some(true));
        assert!(result_text(paper_write_output).contains("paper session mutation is disabled"));

        let compact_output = direct
            .storage_maintenance(object(serde_json::json!({ "action": "compact" })))
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?;
        assert_eq!(compact_output.is_error, Some(true));
        assert!(result_text(compact_output).contains("disabled when public_no_auth is enabled"));

        for (tool_name, arguments) in [
            (
                "storage_maintenance",
                serde_json::json!({ "action": "create_backup", "request_id": "req-backup-blocked" }),
            ),
            (
                "storage_maintenance",
                serde_json::json!({ "action": "checkpoint", "mode": "PASSIVE" }),
            ),
            (
                "export_report",
                serde_json::json!({
                    "request_id": "req-export-blocked",
                    "run_id": "00000000-0000-0000-0000-000000000001"
                }),
            ),
            (
                "verify_run",
                serde_json::json!({
                    "request_id": "req-verify-blocked",
                    "artifact_id": "00000000-0000-0000-0000-000000000001",
                    "replay": false
                }),
            ),
        ] {
            let output = if tool_name == "storage_maintenance" {
                direct
                    .storage_maintenance(object(arguments))
                    .await
                    .map_err(|error| LabError::Internal(error.to_string()))?
            } else {
                let mut request = CallToolRequestParams::default();
                request.name = tool_name.into();
                request.arguments = Some(object(arguments));
                client
                    .call_tool(request)
                    .await
                    .map_err(|error| LabError::Internal(error.to_string()))?
            };
            assert_eq!(output.is_error, Some(true), "{tool_name} must be denied");
            assert!(
                result_text(output).contains("disabled when public_no_auth is enabled"),
                "{tool_name} must be rejected on public_no_auth"
            );
        }

        // Reads must be permitted
        let mut status_params = CallToolRequestParams::default();
        status_params.name = "lab_status".into();
        status_params.arguments = Some(object(serde_json::json!({})));
        let status_output = client
            .call_tool(status_params)
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?;
        assert_ne!(status_output.is_error, Some(true));

        let mut earlier = None;
        for _ in 0..2 {
            let growth_output = direct
                .storage_maintenance(object(serde_json::json!({
                    "action": "growth", "earlier": earlier
                })))
                .await
                .map_err(|error| LabError::Internal(error.to_string()))?;
            assert_ne!(growth_output.is_error, Some(true), "{growth_output:?}");
            let growth: serde_json::Value = serde_json::from_str(&result_text(growth_output))
                .map_err(|error| LabError::Internal(error.to_string()))?;
            assert_eq!(growth["result"], "growth");
            let observation = &growth["observation"];
            assert_eq!(observation.get("comparison").is_some(), earlier.is_some());
            assert!(observation["sample"]["database_scope_digest"].is_string());
            earlier = Some(observation["sample"].clone());
        }

        let mut list_params = CallToolRequestParams::default();
        list_params.name = "policy_query".into();
        list_params.arguments = Some(object(serde_json::json!({ "action": "list", "limit": 10 })));
        let list_output = client
            .call_tool(list_params)
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?;
        assert_ne!(list_output.is_error, Some(true));

        let mut paper_list_params = CallToolRequestParams::default();
        paper_list_params.name = "paper_session_query".into();
        paper_list_params.arguments =
            Some(object(serde_json::json!({ "action": "list", "limit": 10 })));
        let paper_list_output = client
            .call_tool(paper_list_params)
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?;
        assert_ne!(paper_list_output.is_error, Some(true));

        for (tool_name, arguments) in [
            (
                "automation_session_query",
                serde_json::json!({ "action": "list", "offset": 0, "limit": 10 }),
            ),
            (
                "automation_session_write",
                serde_json::json!({
                    "action": "stop",
                    "request_id": "req-public-automation",
                    "session_id": "automation-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "expected_sequence": 1
                }),
            ),
            ("upbit_account_balances", serde_json::json!({})),
            ("upbit_orders_open", serde_json::json!({"limit": 10})),
            ("trading_control", serde_json::json!({"action": "status"})),
            ("live_order_control", serde_json::json!({"action": "status"})),
            ("live_order_control", serde_json::json!({"action": "enable", "request_id":"public-denied", "expected_sequence":0, "expected_epoch":"uninitialized", "confirmation":"ENABLE_LIVE_ORDER_SENDING"})),
        ] {
            let mut request = CallToolRequestParams::default();
            request.name = tool_name.into();
            request.arguments = Some(object(arguments));
            let output = client
                .call_tool(request)
                .await
                .map_err(|error| LabError::Internal(error.to_string()))?;
            assert_eq!(output.is_error, Some(true), "{tool_name} must be denied");
            assert!(
                result_text(output).contains("require the native desktop capability"),
                "{tool_name} must fail before private-client access"
            );
        }

        client
            .cancel()
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?;
        server_handle
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?
            .map_err(LabError::Internal)?;
        jobs.shutdown().await?;
        Ok::<(), LabError>(())
    });
    drop(runtime);
    let closed = database.shutdown();
    let removed = std::fs::remove_dir_all(root);
    result?;
    closed?;
    removed?;
    Ok(())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one real TCP MCP journey checks correlation, privacy and parse/validation/dispatch outcomes"
)]
fn paper_query_diagnostics_correlate_and_redact_over_http() -> Result<(), Box<dyn std::error::Error>>
{
    const CHILD_PROCESS_ENV: &str = "BACKCRAFT_PAPER_QUERY_DIAGNOSTICS_CHILD";
    const CHILD_PROCESS_VALUE: &str = "isolated-v1";
    const CHILD_TEST: &str = "mcp::tests::paper_query_diagnostics_correlate_and_redact_over_http";

    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::fmt::MakeWriter;
    use tracing_subscriber::{Layer as _, layer::SubscriberExt as _};

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl<'writer> MakeWriter<'writer> for Capture {
        type Writer = CaptureWriter;

        fn make_writer(&'writer self) -> Self::Writer {
            CaptureWriter(Arc::clone(&self.0))
        }
    }

    impl Write for CaptureWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| io::Error::other("trace capture poisoned"))?
                .extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    // Keep this HTTP correlation check separate from other parallel scoped-subscriber tests.
    let is_isolated_child = std::env::var_os(CHILD_PROCESS_ENV).as_deref()
        == Some(std::ffi::OsStr::new(CHILD_PROCESS_VALUE));
    if !is_isolated_child {
        let output = std::process::Command::new(std::env::current_exe()?)
            .args(["--exact", CHILD_TEST, "--nocapture"])
            .env(CHILD_PROCESS_ENV, CHILD_PROCESS_VALUE)
            .output()?;
        if !output.status.success() {
            return Err(format!(
                "isolated test process failed ({:?})\nstdout:\n{}\nstderr:\n{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
            )
            .into());
        }
        let child_stdout = String::from_utf8_lossy(&output.stdout);
        let child_stderr = String::from_utf8_lossy(&output.stderr);
        let child_evidence = format!("{child_stdout}{child_stderr}");
        let expected_test_line = format!("test {CHILD_TEST} ... ok");
        let executed_exactly_one_test = child_evidence.contains("running 1 test")
            && child_evidence.contains(&expected_test_line)
            && child_evidence.contains("test result: ok. 1 passed; 0 failed;");
        if !executed_exactly_one_test {
            return Err(format!(
                "isolated child did not report exactly one passing test:\n{child_evidence}"
            )
            .into());
        }
        println!("{child_evidence}");
        return Ok(());
    }

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-paper-query-diagnostics-{}-{nonce}",
        std::process::id()
    ));
    std::fs::create_dir(&root)?;
    let database = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let capture = Capture::default();
    let layer = tracing_subscriber::fmt::layer()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_span_list(false)
        .with_writer(capture.clone())
        .with_filter(tracing_subscriber::filter::filter_fn(|metadata| {
            metadata.target() == "backcraft::mcp::paper_query_diagnostics"
        }));
    let subscriber = tracing_subscriber::registry().with(layer);

    let result = tracing::subscriber::with_default(subscriber, || {
        runtime.block_on(async {
            use axum::serve::Listener as _;
            use rmcp::transport::streamable_http_server::{
                StreamableHttpServerConfig, StreamableHttpService,
                session::local::LocalSessionManager,
            };
            use tokio_util::sync::CancellationToken;

            let upbit = UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?;
            let jobs = backcraft_runtime::jobs::JobRuntime::start(
                database.handle(),
                upbit.clone(),
                root.clone(),
                None,
            )
            .await?;
            // paper_review_query is CLI-only; the CLI lane shares this HTTP stack.
            let mcp_service =
                LabMcpService::new(database.handle(), upbit, jobs.service(), McpExposure::Cli);

            let shutdown = CancellationToken::new();
            let config = StreamableHttpServerConfig::default()
                .with_legacy_session_mode(false)
                .with_json_response(true)
                .with_cancellation_token(shutdown.child_token());
            let session_service = StreamableHttpService::new(
                move || Ok(mcp_service.clone()),
                LocalSessionManager::default().into(),
                config,
            );
            let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let listener = crate::transport::BoundedListener::new(
                tcp,
                crate::transport::TransportLimits::default(),
            );
            let address = listener.local_addr()?;
            let router = axum::Router::new().nest_service("/mcp", session_service);
            let router = crate::transport::apply_limits(router, listener.state());
            let server_shutdown = shutdown.clone();
            let server = tokio::spawn(async move {
                axum::serve(listener, router)
                    .with_graceful_shutdown(server_shutdown.cancelled_owned())
                    .await
            });

            let endpoint = format!("http://{address}/mcp");
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build()?;
            let initialized = client
                .post(&endpoint)
                .header(
                    reqwest::header::ACCEPT,
                    "application/json, text/event-stream",
                )
                .json(&serde_json::json!({
                    "jsonrpc":"2.0",
                    "id":1,
                    "method":"initialize",
                    "params":{
                        "protocolVersion":"2025-03-26",
                        "capabilities":{},
                        "clientInfo":{"name":"diagnostic-test","version":"1"}
                    }
                }))
                .send()
                .await?;
            let session_id = initialized
                .headers()
                .get("mcp-session-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let initialized_body = initialized.bytes().await?;
            let initialized_json: serde_json::Value = serde_json::from_slice(&initialized_body)?;
            assert!(initialized_json["result"].is_object());

            let calls = [
                (
                    "paper_review_query",
                    "jsonrpc-id-secret-sentinel-unknown",
                    serde_json::json!({
                        "action":"raw-action-secret-sentinel",
                        "selection":{
                            "session_id":"6c9b0244-359d-4d2f-96d0-bb3ce810e2e4",
                            "event_sequence":3329.0,
                            "as_of_sequence":3329.0
                        }
                    }),
                    "parse_error",
                    "other",
                    "object",
                    "floating_point",
                    "floating_point",
                    "invalid_params",
                    Some("?query-secret-sentinel=hidden"),
                ),
                (
                    "paper_session_query",
                    "jsonrpc-id-secret-sentinel-session",
                    serde_json::json!({
                        "action":"review_events",
                        "session_id":"6c9b0244-359d-4d2f-96d0-bb3ce810e2e4",
                        "after_sequence":0,
                        "as_of_sequence":0,
                        "limit":0
                    }),
                    "validation_error",
                    "review_events",
                    "not_applicable",
                    "not_applicable",
                    "unsigned_integer",
                    "invalid_params",
                    None,
                ),
                (
                    "paper_review_query",
                    "jsonrpc-id-secret-sentinel-dispatch",
                    serde_json::json!({
                        "action":"decision",
                        "selection":{
                            "session_id":"6c9b0244-359d-4d2f-96d0-bb3ce810e2e4",
                            "event_sequence":3329,
                            "as_of_sequence":3329
                        }
                    }),
                    "dispatch",
                    "decision",
                    "object",
                    "unsigned_integer",
                    "unsigned_integer",
                    "tool_error",
                    None,
                ),
            ];
            let mut request_ids = Vec::with_capacity(calls.len());
            for (
                tool,
                rpc_id,
                arguments,
                expected_stage,
                expected_action,
                expected_selection_shape,
                expected_event_sequence_repr,
                expected_as_of_sequence_repr,
                expected_outcome,
                query,
            ) in calls
            {
                let request_url =
                    query.map_or_else(|| endpoint.clone(), |query| format!("{endpoint}{query}"));
                let mut request = client
                    .post(request_url)
                    .header(
                        reqwest::header::ACCEPT,
                        "application/json, text/event-stream",
                    )
                    .header("MCP-Protocol-Version", "2025-03-26")
                    .header("x-diagnostic-secret", "raw-header-secret-sentinel")
                    .json(&serde_json::json!({
                        "jsonrpc":"2.0",
                        "id":rpc_id,
                        "method":"tools/call",
                        "params":{"name":tool,"arguments":arguments}
                    }));
                if let Some(session_id) = &session_id {
                    request = request.header("Mcp-Session-Id", session_id);
                }
                let response = request.send().await?;
                assert_eq!(response.status(), reqwest::StatusCode::OK);
                let request_id = response
                    .headers()
                    .get("x-request-id")
                    .and_then(|value| value.to_str().ok())
                    .ok_or("HTTP response omitted x-request-id")?
                    .to_owned();
                let body = response.bytes().await?;
                let rpc_response: serde_json::Value = serde_json::from_slice(&body)?;
                if expected_stage == "dispatch" {
                    assert!(rpc_response["result"].is_object());
                } else {
                    assert_eq!(rpc_response["error"]["code"], -32602);
                }
                request_ids.push((
                    request_id,
                    tool,
                    expected_stage,
                    expected_action,
                    expected_selection_shape,
                    expected_event_sequence_repr,
                    expected_as_of_sequence_repr,
                    expected_outcome,
                ));
            }

            shutdown.cancel();
            server.await??;
            jobs.shutdown().await?;

            let trace = capture
                .0
                .lock()
                .map_err(|_| io::Error::other("trace capture poisoned"))?
                .clone();
            let text = String::from_utf8(trace)?;
            for secret in [
                "raw-action-secret-sentinel",
                "6c9b0244-359d-4d2f-96d0-bb3ce810e2e4",
                "raw-header-secret-sentinel",
                "jsonrpc-id-secret-sentinel",
                "query-secret-sentinel",
                "3329.0",
            ] {
                assert!(!text.contains(secret), "diagnostic leaked {secret}");
            }
            let events = text
                .lines()
                .map(serde_json::from_str::<serde_json::Value>)
                .collect::<Result<Vec<_>, _>>()?;
            for (
                request_id,
                tool,
                stage,
                action,
                selection_shape,
                event_sequence_repr,
                as_of_sequence_repr,
                outcome,
            ) in request_ids
            {
                let entry = events
                    .iter()
                    .find(|event| {
                        event["event"] == "paper_query_entry" && event["request_id"] == request_id
                    })
                    .ok_or("paper query entry was not correlated to x-request-id")?;
                let completion = events
                    .iter()
                    .find(|event| {
                        event["event"] == "paper_query_completion"
                            && event["request_id"] == request_id
                    })
                    .ok_or("paper query completion was not correlated to x-request-id")?;
                assert_eq!(entry["tool"], tool);
                assert_eq!(entry["context_origin"], "http");
                assert_eq!(entry["action"], action);
                assert_eq!(entry["selection_shape"], selection_shape);
                assert_eq!(entry["event_sequence_repr"], event_sequence_repr);
                assert_eq!(entry["as_of_sequence_repr"], as_of_sequence_repr);
                assert_eq!(entry["protocol_version_header"], "known_2025_03_26");
                assert_eq!(completion["stage"], stage);
                assert_eq!(completion["outcome"], outcome);
                assert!(completion["elapsed_ms"].as_u64().is_some());
            }
            Ok::<(), Box<dyn std::error::Error>>(())
        })
    });
    drop(runtime);
    let closed = database.shutdown();
    let removed = std::fs::remove_dir_all(root);
    result?;
    closed?;
    removed?;
    Ok(())
}

#[test]
fn compile_preview_and_actionable_error_hint_work_over_mcp()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!(
        "backcraft-mcp-compile-preview-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    std::fs::create_dir_all(&root)?;
    let database = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let outcome = runtime.block_on(async {
        let upbit = UpbitClient::new(crate::TEST_UPBIT_USER_AGENT)?;
        let jobs =
            backcraft_runtime::jobs::JobRuntime::start(database.handle(), upbit.clone(), root.clone(), None)
                .await?;
        let service = LabMcpService::new(
            database.handle(),
            upbit,
            jobs.service(),
            McpExposure::PublicNoAuth,
        );
        let preview = service
            .policy_write(object(serde_json::json!({
                "action": "compile_preview",
                "decision_interval": "m15",
                "spec": {
                    "name": "BTC-Gated Scalper",
                    "description": "Exit first, cross-market BTC filter",
                    "indicators": [
                        {"id": "ema_fast", "expr": "ema(close, 12)"},
                        {"id": "ema_slow", "expr": "ema(close, 26)"},
                        {"id": "btc_ema", "expr": "ema(close, 50, interval=h1, market=KRW-BTC)"}
                    ],
                    "states": [],
                    "rules": [
                        {
                            "id": "stop_exit",
                            "role": "EXIT",
                            "when": "position == LONG and liquidation_net_return_bps <= -120",
                            "target": "0.0"
                        },
                        {
                            "id": "trend_enter",
                            "role": "ENTRY",
                            "when": "position == CASH and btc_ema > 0 and crosses_above(ema_fast, ema_slow)",
                            "target": "0.9"
                        }
                    ],
                    "fallback": "HOLD"
                }
            })))
            .await?;
        let preview_is_error = preview.is_error;
        let preview_text = result_text(preview);
        assert_ne!(preview_is_error, Some(true), "{preview_text}");
        let report: serde_json::Value = serde_json::from_str(&preview_text)?;
        assert_eq!(report["definition"]["name"], "BTC-Gated Scalper");
        assert_eq!(
            report["definition"]["program"]["program"]["indicators"][2]["source_market"],
            "KRW-BTC"
        );
        assert!(report["definition_digest"].as_str().is_some_and(|d| d.len() == 64));

        let missing_diag = service
            .result_query(object(serde_json::json!({
                "action": "diagnostic_digest",
                "run_id": "run-does-not-exist",
                "trial_count": 8
            })))
            .await?;
        assert_eq!(missing_diag.is_error, Some(true));
        let diag_hint = missing_diag
            .structured_content
            .as_ref()
            .ok_or("missing structured_content")?;
        assert_eq!(diag_hint["error_code"], "INVALID_CONFIG");

        jobs.shutdown().await?;
        Ok::<(), Box<dyn std::error::Error>>(())
    });
    drop(runtime);
    let closed = database.shutdown();
    let _ = std::fs::remove_dir_all(root);
    outcome?;
    closed?;
    Ok(())
}
