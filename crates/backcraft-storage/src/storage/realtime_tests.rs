use super::*;
use backcraft_contracts::{
    AutomationSessionMode, AutomationSessionWrite, BasisPoints, CandleInterval, ContentHash,
    CostPolicy, ExecutionPolicy, FrozenPolicyRevision, MarketDataOrigin, MarketId,
    PaperMarketRuleScenario, PaperMarketStart, PaperRecoveryCause, PaperSessionState,
    PaperSessionWrite, PolicyDefinition, PolicyIndicator, PolicyIndicatorKind, PolicyProgram,
    PolicySignalExpiry, PolicyTarget, PolicyWrite, QuoteAmount, RawObjectRef,
    RawWebSocketTransport, RequestId, RulesProgram, TickBand, UtcTimestamp, Weight,
};
use rust_decimal::Decimal;
use std::collections::BTreeSet;

fn realtime_fixture_time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("fixture timestamp")
}

fn start_observer_session(
    store: &mut Store,
    policy_ref: &backcraft_contracts::PolicyRevisionRef,
    request_label: &str,
    market: MarketId,
    interval: CandleInterval,
    at: UtcTimestamp,
) -> backcraft_contracts::PaperSessionView {
    start_observer_session_for_markets(store, policy_ref, request_label, &[market], interval, at)
}

fn start_observer_session_for_markets(
    store: &mut Store,
    policy_ref: &backcraft_contracts::PolicyRevisionRef,
    request_label: &str,
    markets: &[MarketId],
    interval: CandleInterval,
    at: UtcTimestamp,
) -> backcraft_contracts::PaperSessionView {
    let zero = BasisPoints::new(Decimal::ZERO).expect("zero cost");
    store
        .paper_write(
            &PaperSessionWrite::Start {
                request_id: RequestId::new(format!("start-{request_label}"))
                    .expect("fixture request id"),
                policy_ref: policy_ref.clone(),
                decision_interval: interval,
                execution_resolution: interval,
                latency_ms: 0,
                execution: ExecutionPolicy::NextBarOpen {
                    participation_cap: Weight::new(Decimal::ONE).expect("unit participation"),
                },
                orderbook_execution: None,
                markets: markets
                    .iter()
                    .cloned()
                    .map(|market| PaperMarketStart {
                        market,
                        initial_cash: QuoteAmount::new(Decimal::from(100_000))
                            .expect("fixture cash"),
                        costs: CostPolicy {
                            buy_fee_bps: zero,
                            sell_fee_bps: zero,
                            maker_fee_bps: zero,
                            half_spread_bps: zero,
                            slippage_bps: zero,
                            impact_bps: zero,
                            assumption_label: "observer union fixture".into(),
                            dynamic: None,
                        },
                        market_rules: PaperMarketRuleScenario::SimulatedScenario {
                            min_notional: QuoteAmount::new(Decimal::from(10))
                                .expect("fixture minimum"),
                            quantity_step: AssetQuantity::new(Decimal::new(1, 4))
                                .expect("fixture quantity step"),
                            ticks: vec![TickBand {
                                lower_bound: QuoteAmount::new(Decimal::ZERO)
                                    .expect("fixture tick lower bound"),
                                tick: PriceKrw::new(Decimal::ONE).expect("fixture price tick"),
                            }],
                            assumption_label: "SIMULATED_SCENARIO fixture".into(),
                        },
                    })
                    .collect(),
            },
            at,
        )
        .expect("start valid observer fixture")
        .session
}

fn mark_gap_observer(
    store: &mut Store,
    view: &mut backcraft_contracts::PaperSessionView,
    cause: PaperRecoveryCause,
) {
    view.state = PaperSessionState::RecoveryRequired;
    view.recovery_cause = Some(cause);
    view.recovery_detail = Some("fixture durable data gap".into());
    store
        .connection
        .execute(
            "UPDATE paper_sessions SET state='RECOVERY_REQUIRED',recovery_reason=?1,view_json=?2 \
             WHERE session_id=?3",
            rusqlite::params![
                format!("{cause:?}"),
                serde_json::to_string(view).expect("serialize recovery observer"),
                view.session_id.as_str(),
            ],
        )
        .expect("persist observation-only recovery state");
}

fn write_feed_observer_policy(
    store: &mut Store,
    request_id: &str,
    name: &str,
    source_interval: Option<CandleInterval>,
    source_market: Option<&str>,
    at: UtcTimestamp,
) -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: name.into(),
        description: "synthetic active feed observer fixture".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: source_interval
                    .into_iter()
                    .map(|source_interval| PolicyIndicator {
                        id: "source-close".into(),
                        indicator: PolicyIndicatorKind::Close,
                        source_interval: Some(source_interval),
                        source_market: source_market
                            .map(|code| MarketId::parse_upbit(code).expect("fixture market")),
                    })
                    .collect(),
                states: Vec::new(),
                rules: Vec::new(),
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    };
    store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new(request_id).expect("policy request ID"),
                definition,
            },
            at,
        )
        .expect("write synthetic feed observer policy")
        .snapshot
}

fn realtime_input_state_digest(store: &Store) -> String {
    let paper_sessions = store
        .connection
        .prepare(
            "SELECT session_id,state,recovery_reason,view_json FROM paper_sessions ORDER BY session_id",
        )
        .expect("prepare paper state snapshot")
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .expect("query paper state snapshot")
        .collect::<Result<Vec<_>, _>>()
        .expect("read paper state snapshot");
    let checkpoints = store
        .connection
        .prepare(
            "SELECT session_id,market_order,schema_version,engine_version,checkpoint_digest,checkpoint_json \
             FROM paper_market_checkpoints ORDER BY session_id,market_order",
        )
        .expect("prepare checkpoint snapshot")
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .expect("query checkpoint snapshot")
        .collect::<Result<Vec<_>, _>>()
        .expect("read checkpoint snapshot");
    let automation_sessions = store
        .connection
        .prepare(
            "SELECT session_id,state,frozen_policy_json FROM automation_sessions ORDER BY session_id",
        )
        .expect("prepare automation state snapshot")
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .expect("query automation state snapshot")
        .collect::<Result<Vec<_>, _>>()
        .expect("read automation state snapshot");
    let bytes = serde_json::to_vec(&(paper_sessions, checkpoints, automation_sessions))
        .expect("serialize realtime input state");
    ContentHash::of_bytes(&bytes).to_string()
}

#[test]
fn websocket_raw_provenance_round_trips_and_legacy_json_stays_unchanged() {
    let root = TempRoot::new("websocket-raw-provenance");
    let mut store = Store::open(&root.0).expect("open isolated raw store");
    let received_at =
        UtcTimestamp::parse_rfc3339("2026-10-17T00:00:01Z").expect("fixture UTC instant");
    let transport = RawWebSocketTransport {
        connection_epoch: 1,
        message_sequence: 7,
        provider_at: Some(received_at),
        received_at,
    };
    let input = || RawObjectInput {
        source_url: "wss://api.upbit.com/websocket/v1".into(),
        fetched_at: received_at,
        persisted_at: received_at,
        http_status: 101,
        remaining_req: None,
        origin: MarketDataOrigin::ExchangeObserved,
        body: br#"{"type":"candle.1m","code":"KRW-BTC"}"#.to_vec(),
    };
    let first = store
        .publish_websocket_raw(input(), transport.clone())
        .expect("publish actual websocket frame provenance");
    store
        .catalog_raw(&first.object)
        .expect("catalog websocket raw");
    let replay = store
        .publish_websocket_raw(input(), transport)
        .expect("idempotent websocket publication");
    assert_eq!(first.object.id, replay.object.id);
    assert!(first.object.transport.is_some());
    let bytes = store
        .raw_objects()
        .read_verified(&first.object)
        .expect("read and verify websocket raw");
    assert_eq!(bytes, first.body);
    let mut legacy = first.object.clone();
    legacy.transport = None;
    let json = serde_json::to_value(&legacy).expect("serialize legacy raw shape");
    assert!(json.get("transport").is_none());
    let decoded: RawObjectRef = serde_json::from_value(json).expect("read legacy shape");
    assert!(decoded.transport.is_none());
}

#[test]
fn websocket_raw_rejects_credentials_and_fabricated_upgrade_metadata() {
    let root = TempRoot::new("websocket-raw-security");
    let store = Store::open(&root.0).expect("open isolated raw store");
    let received_at =
        UtcTimestamp::parse_rfc3339("2026-10-17T00:00:01Z").expect("fixture UTC instant");
    for (url, status) in [
        (
            "wss://api.upbit.com/websocket/v1?authorization=not-a-credential",
            101,
        ),
        ("wss://api.upbit.com/websocket/v1", 200),
    ] {
        let result = store.publish_websocket_raw(
            RawObjectInput {
                source_url: url.into(),
                fetched_at: received_at,
                persisted_at: received_at,
                http_status: status,
                remaining_req: None,
                origin: MarketDataOrigin::ExchangeObserved,
                body: b"{}".to_vec(),
            },
            RawWebSocketTransport {
                connection_epoch: 1,
                message_sequence: 1,
                provider_at: None,
                received_at,
            },
        );
        assert!(matches!(result, Err(LabError::InvalidConfig(_))));
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one isolated journal journey verifies replay and identity, provenance, cursor and payload corruption"
)]
fn private_stream_journal_deduplicates_facts_and_detects_conflicts_and_corruption() {
    use backcraft_contracts::{PrivateStreamObservation, PrivateStreamObservationKind};
    let root = TempRoot::new("private-stream-journal");
    let mut store = Store::open(&root.0).expect("open isolated journal");
    let at = UtcTimestamp::parse_rfc3339("2026-10-17T00:00:01Z").expect("fixture clock");
    let mut event = PrivateStreamObservation {
        account_identity: "isolated-account".into(),
        generation: 1,
        kind: PrivateStreamObservationKind::OrderObserved,
        event_key: "observed-order-one".into(),
        provider_at_utc: Some(at),
        received_at_utc: at,
        transport: Some(RawWebSocketTransport {
            connection_epoch: 1,
            message_sequence: 1,
            provider_at: Some(at),
            received_at: at,
        }),
        payload: serde_json::json!({"order_uuid":"fixture-order", "volume":"0.25"}),
    };
    let first = store
        .record_private_stream_observation(&event)
        .expect("record provider facts");
    event.generation = 2;
    event.received_at_utc =
        UtcTimestamp::parse_rfc3339("2026-10-17T00:00:02Z").expect("later receipt");
    event.transport = Some(RawWebSocketTransport {
        connection_epoch: event.generation,
        message_sequence: 2,
        provider_at: event.provider_at_utc,
        received_at: event.received_at_utc,
    });
    assert_eq!(
        store
            .record_private_stream_observation(&event)
            .expect("replay provider facts"),
        first
    );
    let recorded = store
        .private_stream_observation_by_key("isolated-account", &event.event_key)
        .expect("exact durable readback")
        .expect("record exists");
    assert_eq!(recorded.observation.generation, 1);
    assert_eq!(recorded.observation.received_at_utc, at);
    assert!(
        store
            .private_stream_observations("different-account", 0, 100)
            .expect("isolated history scope")
            .is_empty()
    );
    assert!(
        store
            .private_stream_latest_reconciliation("isolated-account")
            .expect("empty recovery coverage")
            .is_none()
    );
    let mut coverage = event.clone();
    coverage.kind = PrivateStreamObservationKind::RestReconciled;
    coverage.transport = None;
    coverage.event_key = "coverage-one".into();
    coverage.payload = serde_json::json!({"covered_through":"2026-10-17T00:00:01Z"});
    store
        .record_private_stream_observation(&coverage)
        .expect("durable recovery coverage");
    assert_eq!(
        store
            .private_stream_latest_reconciliation("isolated-account")
            .expect("verified account watermark")
            .expect("coverage exists")
            .observation
            .event_key,
        coverage.event_key
    );
    assert!(
        store
            .private_stream_latest_reconciliation("different-account")
            .expect("isolated coverage")
            .is_none()
    );
    coverage.event_key = "transport-mismatch".into();
    coverage.transport = Some(RawWebSocketTransport {
        connection_epoch: coverage.generation + 1,
        message_sequence: 1,
        provider_at: coverage.provider_at_utc,
        received_at: coverage.received_at_utc,
    });
    assert!(matches!(
        store.record_private_stream_observation(&coverage),
        Err(LabError::InvalidConfig(_))
    ));
    event.payload["volume"] = "0.5".into();
    assert!(matches!(
        store.record_private_stream_observation(&event),
        Err(LabError::DataCorrupt(_))
    ));
    let mut missing_provenance = event.clone();
    missing_provenance.event_key = "missing-provenance".into();
    missing_provenance.transport = None;
    assert!(matches!(
        store.record_private_stream_observation(&missing_provenance),
        Err(LabError::InvalidConfig(_))
    ));
    store
        .connection
        .execute(
            "UPDATE private_stream_observations SET event_key='altered-key' WHERE sequence=?1",
            [i64::try_from(first).expect("SQL sequence")],
        )
        .expect("tamper isolated identity");
    assert!(matches!(
        store.private_stream_observations("isolated-account", 0, 100),
        Err(LabError::DataCorrupt(_))
    ));
    store
        .connection
        .execute(
            "UPDATE private_stream_observations SET event_key=?1 WHERE sequence=?2",
            rusqlite::params![event.event_key, i64::try_from(first).expect("SQL sequence")],
        )
        .expect("restore isolated identity");
    let original_sequence = i64::try_from(first).expect("SQL sequence");
    let altered_sequence = original_sequence + 1_000_000;
    store
        .connection
        .execute(
            "UPDATE private_stream_observations SET sequence=?1 WHERE sequence=?2",
            rusqlite::params![altered_sequence, original_sequence],
        )
        .expect("tamper isolated journal order");
    assert!(matches!(
        store.private_stream_observations("isolated-account", 0, 100),
        Err(LabError::DataCorrupt(_))
    ));
    store
        .connection
        .execute(
            "UPDATE private_stream_observations SET sequence=?1 WHERE sequence=?2",
            rusqlite::params![original_sequence, altered_sequence],
        )
        .expect("restore isolated journal order");
    event.event_key = "credential-field-rejected".into();
    event.payload = serde_json::json!({"Authorization":"forbidden-field"});
    assert!(matches!(
        store.record_private_stream_observation(&event),
        Err(LabError::InvalidConfig(_))
    ));
    store
        .connection
        .execute(
            "UPDATE private_stream_observations SET payload_json='{}' WHERE sequence=?1",
            [i64::try_from(first).expect("SQL sequence")],
        )
        .expect("tamper isolated test row");
    assert!(matches!(
        store.private_stream_observations("isolated-account", 0, 100),
        Err(LabError::DataCorrupt(_))
    ));
    assert!(
        store
            .active_realtime_market_requirements()
            .expect("empty session requirements")
            .is_empty()
    );
}

#[test]
fn websocket_raw_uppercase_scheme_cannot_bypass_provenance() {
    let root = TempRoot::new("websocket-uppercase-scheme");
    let store = Store::open(&root.0).expect("open isolated raw store");
    let now = UtcTimestamp::now();
    let result = store.publish_raw(RawObjectInput {
        source_url: "WSS://api.upbit.com/websocket/v1".into(),
        fetched_at: now,
        persisted_at: now,
        http_status: 101,
        remaining_req: None,
        origin: MarketDataOrigin::ExchangeObserved,
        body: b"{}".to_vec(),
    });
    assert!(matches!(result, Err(LabError::InvalidConfig(_))));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one durable store journey proves the exact union of strategy-running and gap-observer feed keys"
)]
fn feed_union_retains_running_feed_gap_and_provider_gap_observers_without_resuming_them() {
    use backcraft_contracts::{PolicyProgram, RulesProgram};

    let root = TempRoot::new("feed-gap-observer-union");
    let mut store = Store::open(&root.0).expect("open isolated paper database");
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "feed_observer_fixture".into(),
        description: "synthetic feed observer union test".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: Vec::new(),
                states: Vec::new(),
                rules: Vec::new(),
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    };
    let revision = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("feed-observer-policy").expect("policy request"),
                definition,
            },
            realtime_fixture_time("2025-01-01T00:00:00Z"),
        )
        .expect("create immutable fixture policy");
    let policy_ref = revision.snapshot.reference;
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");

    let running = start_observer_session(
        &mut store,
        &policy_ref,
        "running",
        MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
        CandleInterval::M1,
        at,
    );
    let mut feed_gap = start_observer_session(
        &mut store,
        &policy_ref,
        "feed-gap",
        MarketId::parse_upbit("KRW-ETH").expect("ETH market"),
        CandleInterval::H1,
        at,
    );
    mark_gap_observer(&mut store, &mut feed_gap, PaperRecoveryCause::FeedGap);
    let mut provider_gap = start_observer_session(
        &mut store,
        &policy_ref,
        "provider-gap",
        MarketId::parse_upbit("KRW-XRP").expect("XRP market"),
        CandleInterval::M5,
        at,
    );
    mark_gap_observer(
        &mut store,
        &mut provider_gap,
        PaperRecoveryCause::ProviderGap,
    );
    let paused = start_observer_session(
        &mut store,
        &policy_ref,
        "paused",
        MarketId::parse_upbit("KRW-DOGE").expect("DOGE market"),
        CandleInterval::M15,
        at,
    );
    store
        .paper_write(
            &PaperSessionWrite::Pause {
                request_id: RequestId::new("pause-observer-fixture").expect("pause request"),
                session_id: paused.session_id,
                expected_sequence: paused.sequence,
            },
            realtime_fixture_time("2025-01-01T00:02:00Z"),
        )
        .expect("pause unrelated session");
    let stopped = start_observer_session(
        &mut store,
        &policy_ref,
        "stopped",
        MarketId::parse_upbit("KRW-SOL").expect("SOL market"),
        CandleInterval::D1,
        at,
    );
    store
        .paper_write(
            &PaperSessionWrite::Stop {
                request_id: RequestId::new("stop-observer-fixture").expect("stop request"),
                session_id: stopped.session_id,
                expected_sequence: stopped.sequence,
            },
            realtime_fixture_time("2025-01-01T00:02:00Z"),
        )
        .expect("stop unrelated session");

    let requirements = store
        .active_realtime_market_requirements()
        .expect("read bounded observer union");
    assert_eq!(
        requirements,
        [
            (
                MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
                CandleInterval::M1,
            ),
            (
                MarketId::parse_upbit("KRW-ETH").expect("ETH market"),
                CandleInterval::H1,
            ),
            (
                MarketId::parse_upbit("KRW-XRP").expect("XRP market"),
                CandleInterval::M5,
            ),
        ]
        .into_iter()
        .collect()
    );
    let persisted: Vec<(String, String)> = store
        .connection
        .prepare("SELECT state,view_json FROM paper_sessions ORDER BY session_id")
        .expect("prepare session state readback")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query session states")
        .collect::<Result<_, _>>()
        .expect("read session states");
    assert_eq!(
        store
            .paper_get_session(&running.session_id, at)
            .expect("unchanged running observer")
            .session
            .state,
        PaperSessionState::Running
    );
    assert!(persisted.iter().any(|(state, view)| {
        state == "RECOVERY_REQUIRED"
            && serde_json::from_str::<backcraft_contracts::PaperSessionView>(view)
                .is_ok_and(|view| view.recovery_cause == Some(PaperRecoveryCause::FeedGap))
    }));
    assert!(persisted.iter().any(|(state, view)| {
        state == "RECOVERY_REQUIRED"
            && serde_json::from_str::<backcraft_contracts::PaperSessionView>(view)
                .is_ok_and(|view| view.recovery_cause == Some(PaperRecoveryCause::ProviderGap))
    }));
    assert!(persisted.iter().any(|(state, _)| state == "PAUSED"));
    assert!(persisted.iter().any(|(state, _)| state == "STOPPED"));
}

#[test]
fn feed_union_preserves_database_view_mismatches() {
    let root = TempRoot::new("feed-view-mismatch");
    let mut store = Store::open(&root.0).expect("open isolated paper database");
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");
    let policy = write_feed_observer_policy(
        &mut store,
        "feed-view-mismatch-policy",
        "feed_view_mismatch_fixture",
        None,
        None,
        realtime_fixture_time("2025-01-01T00:00:00Z"),
    );

    let mut running = start_observer_session(
        &mut store,
        &policy.reference,
        "running-view-paused",
        MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
        CandleInterval::M1,
        at,
    );
    running.state = PaperSessionState::Paused;
    running.paused_at = Some(at);
    store
        .connection
        .execute(
            "UPDATE paper_sessions SET view_json=?1 WHERE session_id=?2",
            rusqlite::params![
                serde_json::to_string(&running).expect("serialize mismatched view"),
                running.session_id.as_str(),
            ],
        )
        .expect("persist running row with a paused view");

    let mut recovery = start_observer_session(
        &mut store,
        &policy.reference,
        "recovery-view-running",
        MarketId::parse_upbit("KRW-ETH").expect("ETH market"),
        CandleInterval::H1,
        at,
    );
    mark_gap_observer(&mut store, &mut recovery, PaperRecoveryCause::FeedGap);
    recovery.state = PaperSessionState::Running;
    store
        .connection
        .execute(
            "UPDATE paper_sessions SET view_json=?1 WHERE session_id=?2",
            rusqlite::params![
                serde_json::to_string(&recovery).expect("serialize mismatched recovery view"),
                recovery.session_id.as_str(),
            ],
        )
        .expect("persist recovery row with a running view");

    let state_before = realtime_input_state_digest(&store);
    let requirements = store
        .active_realtime_market_requirements()
        .expect("mismatched active rows remain readable");
    assert_eq!(
        requirements.iter().cloned().collect::<Vec<_>>(),
        vec![(
            MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
            CandleInterval::M1,
        )]
    );
    assert_eq!(realtime_input_state_digest(&store), state_before);
}

#[test]
fn feed_union_parses_running_sql_ids_before_malformed_views() {
    let root = TempRoot::new("feed-invalid-running-id-order");
    let mut store = Store::open(&root.0).expect("open isolated paper database");
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");
    let policy = write_feed_observer_policy(
        &mut store,
        "invalid-running-id-policy",
        "invalid_running_id_fixture",
        None,
        None,
        realtime_fixture_time("2025-01-01T00:00:00Z"),
    );
    let running = start_observer_session(
        &mut store,
        &policy.reference,
        "invalid-running-id-order",
        MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
        CandleInterval::M1,
        at,
    );
    assert!(backcraft_contracts::PaperSessionId::new("").is_err());
    store
        .connection
        .execute(
            "UPDATE paper_sessions SET view_json='{}' WHERE session_id=?1",
            [running.session_id.as_str()],
        )
        .expect("malform valid-ID active view");
    store
        .connection
        .execute(
            "INSERT INTO paper_sessions( \
                 session_id,origin_request_id,state,sequence,schema_version,engine_version, \
                 policy_id,policy_revision_id,policy_ref_json,decision_interval,execution_resolution, \
                 latency_ms,execution_json,markets_json,created_at_utc,started_at_utc,paused_at_utc, \
                 stopped_at_utc,last_evaluated_at_utc,event_count,recovery_reason,view_json \
             ) SELECT '','invalid-running-session-id',state,sequence,schema_version,engine_version, \
                 policy_id,policy_revision_id,policy_ref_json,decision_interval,execution_resolution, \
                 latency_ms,execution_json,markets_json,created_at_utc,started_at_utc,paused_at_utc, \
                 stopped_at_utc,last_evaluated_at_utc,event_count,recovery_reason,'{}' \
               FROM paper_sessions WHERE session_id=?1",
            [running.session_id.as_str()],
        )
        .expect("insert malformed active row with an invalid SQL session ID");

    assert!(matches!(
        store.active_realtime_market_requirements(),
        Err(LabError::InvalidConfig(_))
    ));
}

#[test]
fn feed_union_preserves_sql_view_session_id_redirection() {
    let root = TempRoot::new("feed-sql-view-session-redirection");
    let mut store = Store::open(&root.0).expect("open isolated paper database");
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");
    let policy = write_feed_observer_policy(
        &mut store,
        "feed-session-redirection-policy",
        "feed_session_redirection_fixture",
        None,
        None,
        realtime_fixture_time("2025-01-01T00:00:00Z"),
    );
    let running = start_observer_session(
        &mut store,
        &policy.reference,
        "sql-session-btc",
        MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
        CandleInterval::M1,
        at,
    );
    let redirected = start_observer_session(
        &mut store,
        &policy.reference,
        "view-session-eth",
        MarketId::parse_upbit("KRW-ETH").expect("ETH market"),
        CandleInterval::H1,
        at,
    );
    let redirected_view = serde_json::to_string(&redirected).expect("serialize redirected view");
    store
        .connection
        .execute(
            "UPDATE paper_sessions SET state='PAUSED' WHERE session_id=?1",
            [redirected.session_id.as_str()],
        )
        .expect("hide redirected target row from active SQL scans");
    store
        .connection
        .execute(
            "UPDATE paper_sessions SET view_json=?1 WHERE session_id=?2",
            rusqlite::params![redirected_view, running.session_id.as_str()],
        )
        .expect("redirect running SQL row to another valid session view");

    let state_before = realtime_input_state_digest(&store);
    let requirements = store
        .active_realtime_market_requirements()
        .expect("read requirements across a valid SQL/view ID redirection");
    assert_eq!(
        requirements.iter().cloned().collect::<Vec<_>>(),
        vec![
            (
                MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
                CandleInterval::M1,
            ),
            (
                MarketId::parse_upbit("KRW-ETH").expect("ETH market"),
                CandleInterval::H1,
            ),
        ]
    );
    assert_eq!(realtime_input_state_digest(&store), state_before);
}

#[test]
fn inactive_paper_sessions_ignore_hidden_corruption() {
    let root = TempRoot::new("hidden-paper-session-corruption");
    let mut store = Store::open(&root.0).expect("open isolated paper database");
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");
    let policy = write_feed_observer_policy(
        &mut store,
        "hidden-corruption-policy",
        "hidden_corruption_fixture",
        None,
        None,
        realtime_fixture_time("2025-01-01T00:00:00Z"),
    );

    let _running = start_observer_session(
        &mut store,
        &policy.reference,
        "visible-running",
        MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
        CandleInterval::M1,
        at,
    );
    let paused = start_observer_session(
        &mut store,
        &policy.reference,
        "hidden-paused",
        MarketId::parse_upbit("KRW-DOGE").expect("DOGE market"),
        CandleInterval::M15,
        at,
    );
    store
        .paper_write(
            &PaperSessionWrite::Pause {
                request_id: RequestId::new("pause-hidden-fixture").expect("pause request"),
                session_id: paused.session_id.clone(),
                expected_sequence: paused.sequence,
            },
            realtime_fixture_time("2025-01-01T00:02:00Z"),
        )
        .expect("pause hidden observer");
    let stopped = start_observer_session(
        &mut store,
        &policy.reference,
        "hidden-stopped",
        MarketId::parse_upbit("KRW-SOL").expect("SOL market"),
        CandleInterval::D1,
        at,
    );
    store
        .paper_write(
            &PaperSessionWrite::Stop {
                request_id: RequestId::new("stop-hidden-fixture").expect("stop request"),
                session_id: stopped.session_id.clone(),
                expected_sequence: stopped.sequence,
            },
            realtime_fixture_time("2025-01-01T00:02:00Z"),
        )
        .expect("stop hidden observer");

    let malformed_digest = ContentHash::of_bytes(b"{}").to_string();
    for session_id in [&paused.session_id, &stopped.session_id] {
        store
            .connection
            .execute(
                "UPDATE paper_sessions SET view_json='{}' WHERE session_id=?1",
                [session_id.as_str()],
            )
            .expect("malform hidden session view");
        store
            .connection
            .execute(
                "UPDATE paper_market_checkpoints SET checkpoint_json='{}' ,checkpoint_digest=?1 \
                 WHERE session_id=?2",
                rusqlite::params![malformed_digest, session_id.as_str()],
            )
            .expect("malform hidden checkpoint with a matching digest");
    }

    let state_before = realtime_input_state_digest(&store);
    assert_eq!(
        store
            .active_realtime_market_requirements()
            .expect("hidden inactive corruption remains unread")
            .into_iter()
            .collect::<Vec<_>>(),
        vec![(
            MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
            CandleInterval::M1,
        )]
    );
    assert_eq!(realtime_input_state_digest(&store), state_before);
}

fn automation_observer_start(
    policy: &FrozenPolicyRevision,
    mode: AutomationSessionMode,
) -> AutomationSessionWrite {
    // A LIVE start requires a hard stop and the entry book guard.
    let live = mode == AutomationSessionMode::Live;
    AutomationSessionWrite::Start {
        request_id: RequestId::new("feed-mtf-automation-start").expect("automation request"),
        policy_ref: policy.reference.clone(),
        market: MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
        decision_interval: CandleInterval::M1,
        mode,
        risk: backcraft_contracts::AutomationRiskPolicy {
            max_order_notional_krw: QuoteAmount::new(Decimal::from(100_000)).expect("order limit"),
            max_daily_notional_krw: QuoteAmount::new(Decimal::from(1_000_000))
                .expect("daily limit"),
            max_asset_exposure_krw: QuoteAmount::new(Decimal::from(100_000))
                .expect("exposure limit"),
            max_daily_loss_krw: QuoteAmount::new(Decimal::from(100_000)).expect("loss limit"),
            activation_loss_limit_krw: None,
            hard_stop_loss_bps: live.then_some(500),
            reentry_cooldown_bars: None,
            max_open_orders: 1,
            max_orders_per_interval: 1,
            max_balance_age_seconds: 3_600,
            max_feed_age_seconds: 3_600,
            max_spread_bps: live.then_some(30),
            max_estimated_slippage_bps: live.then_some(30),
            max_orderbook_age_seconds: live.then_some(5),
            block_warning_market_entries: false,
            trailing_stop_bps: None,
            breakeven_trigger_bps: None,
            breakeven_offset_bps: None,
        },
        active_from: None,
        active_until: None,
        approval_id: None,
    }
}

#[test]
fn sole_paused_live_session_keeps_its_feed_until_stopped() -> Result<(), LabError> {
    use backcraft_contracts::AutomationSessionState;
    use backcraft_upbit::upbit::control::{ControlDecisionContext, TradingControlAction};
    use backcraft_upbit::upbit::execution::LiveExecutionPolicy;

    let root = TempRoot::new("feed-paused-automation");
    let mut store = Store::open(&root.0)?;
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");
    let btc = MarketId::parse_upbit("KRW-BTC")?;
    let policy = write_feed_observer_policy(
        &mut store,
        "feed-paused-policy",
        "feed_paused_fixture",
        Some(CandleInterval::D1),
        None,
        at,
    );
    // Storage only. No venue, network client, or runtime order gate.
    store.apply_trading_control(
        TradingControlAction::Start,
        "feed-synthetic-control",
        0,
        ControlDecisionContext {
            live_trading_enabled: true,
            approval_valid: true,
        },
        &at.to_rfc3339(),
    )?;
    let account = format!("live:upbit:{}", "a".repeat(64));
    let mut start = automation_observer_start(&policy, AutomationSessionMode::Live);
    let approval_id = crate::storage::test_support::register_matching_live_approval_for_test(
        &mut store, &account, &policy, &start, at,
    )?;
    if let AutomationSessionWrite::Start {
        approval_id: slot, ..
    } = &mut start
    {
        *slot = Some(approval_id);
    }
    let started = store
        .automation_write_with_policy(
            &start,
            Some(policy),
            Some(account),
            at,
            LiveExecutionPolicy::OperatorEnabled,
        )?
        .session;
    assert_eq!(started.state, AutomationSessionState::Running);
    let paused = store
        .automation_write(
            &AutomationSessionWrite::Pause {
                request_id: RequestId::new("pause-only-consumer")?,
                session_id: started.session_id,
                expected_sequence: started.sequence,
            },
            None,
            None,
            at,
        )?
        .session;
    assert_eq!(paused.state, AutomationSessionState::Paused);
    let before = realtime_input_state_digest(&store);
    let intervals = [CandleInterval::M1, CandleInterval::D1];
    assert_eq!(
        store.active_realtime_market_requirements()?,
        intervals
            .map(|interval| (btc.clone(), interval))
            .into_iter()
            .collect()
    );
    for interval in intervals {
        assert_eq!(
            store.active_feed_consumer_boundary(&btc, interval)?,
            crate::storage::ActiveFeedConsumerBoundary::UnbootstrappedConsumers
        );
    }
    assert_eq!(realtime_input_state_digest(&store), before);
    let current = store.automation_get_session(&paused.session_id, at)?;
    assert_eq!(current.state, AutomationSessionState::Paused);
    assert_eq!(current.unresolved_order_count, 0);
    assert_eq!(current.fill_count, 0);
    store.automation_write(
        &AutomationSessionWrite::Stop {
            request_id: RequestId::new("stop-only-consumer")?,
            session_id: paused.session_id,
            expected_sequence: paused.sequence,
        },
        None,
        None,
        at,
    )?;
    assert!(store.active_realtime_market_requirements()?.is_empty());
    for interval in intervals {
        assert_eq!(
            store.active_feed_consumer_boundary(&btc, interval)?,
            crate::storage::ActiveFeedConsumerBoundary::NoActiveConsumers
        );
    }
    Ok(())
}

#[test]
fn active_mtf_automation_contributes_decision_and_source_intervals_in_order() {
    use backcraft_contracts::AutomationSessionState;

    let root = TempRoot::new("feed-mtf-automation-requirements");
    let mut store = Store::open(&root.0).expect("open isolated automation database");
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");
    let policy = write_feed_observer_policy(
        &mut store,
        "feed-mtf-automation-policy",
        "feed_mtf_automation_fixture",
        Some(CandleInterval::M5),
        None,
        realtime_fixture_time("2025-01-01T00:00:00Z"),
    );
    let start = automation_observer_start(&policy, AutomationSessionMode::Mock);
    let response = store
        .automation_write(&start, Some(policy), Some("mock:upbit-default".into()), at)
        .expect("start synthetic MOCK automation only in the isolated database");
    assert_eq!(response.session.state, AutomationSessionState::Running);

    let state_before = realtime_input_state_digest(&store);
    let requirements = store
        .active_realtime_market_requirements()
        .expect("load active MTF automation requirements");
    assert_eq!(
        requirements.iter().cloned().collect::<Vec<_>>(),
        vec![
            (
                MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
                CandleInterval::M1,
            ),
            (
                MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
                CandleInterval::M5,
            ),
        ]
    );
    assert_eq!(realtime_input_state_digest(&store), state_before);

    store
        .connection
        .execute(
            "UPDATE automation_sessions SET frozen_policy_json='{}' WHERE session_id=?1",
            [response.session.session_id.as_str()],
        )
        .expect("malform active frozen policy");
    assert!(matches!(
        store.active_realtime_market_requirements(),
        Err(LabError::Internal(_))
    ));
}

#[test]
fn active_paper_observer_errors_keep_view_before_checkpoint_order() {
    let root = TempRoot::new("feed-active-observer-error-order");
    let mut store = Store::open(&root.0).expect("open isolated paper database");
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");
    let policy = write_feed_observer_policy(
        &mut store,
        "feed-active-error-policy",
        "feed_active_error_fixture",
        None,
        None,
        realtime_fixture_time("2025-01-01T00:00:00Z"),
    );
    let running = start_observer_session(
        &mut store,
        &policy.reference,
        "active-error-order",
        MarketId::parse_upbit("KRW-BTC").expect("BTC market"),
        CandleInterval::M1,
        at,
    );
    let original_view = serde_json::to_string(&running).expect("serialize active view");
    let original_engine: String = store
        .connection
        .query_row(
            "SELECT engine_version FROM paper_market_checkpoints WHERE session_id=?1",
            [running.session_id.as_str()],
            |row| row.get(0),
        )
        .expect("read active checkpoint fixture");

    store
        .connection
        .execute(
            "UPDATE paper_sessions SET view_json='{}' WHERE session_id=?1",
            [running.session_id.as_str()],
        )
        .expect("malform active view");
    store
        .connection
        .execute(
            "UPDATE paper_market_checkpoints SET checkpoint_digest='sha256:corrupt' WHERE session_id=?1",
            [running.session_id.as_str()],
        )
        .expect("corrupt active checkpoint after view");
    assert!(matches!(
        store.active_realtime_market_requirements(),
        Err(LabError::Internal(_))
    ));

    store
        .connection
        .execute(
            "UPDATE paper_sessions SET view_json=?1 WHERE session_id=?2",
            rusqlite::params![original_view, running.session_id.as_str()],
        )
        .expect("restore active view");
    assert!(matches!(
        store.active_realtime_market_requirements(),
        Err(LabError::DataCorrupt(_))
    ));

    store
        .connection
        .execute(
            "UPDATE paper_market_checkpoints SET engine_version=?1,checkpoint_json='{}' ,checkpoint_digest=?2 \
             WHERE session_id=?3",
            rusqlite::params![
                original_engine,
                ContentHash::of_bytes(b"{}").to_string(),
                running.session_id.as_str(),
            ],
        )
        .expect("malform active checkpoint with a matching digest");
    assert!(matches!(
        store.active_realtime_market_requirements(),
        Err(LabError::Internal(_))
    ));
}

fn stored_paper_checkpoint(
    store: &Store,
    session_id: &backcraft_contracts::PaperSessionId,
) -> backcraft_paper::paper::PaperMarketCheckpoint {
    let json: String = store
        .connection
        .query_row(
            "SELECT checkpoint_json FROM paper_market_checkpoints WHERE session_id=?1",
            [session_id.as_str()],
            |row| row.get(0),
        )
        .expect("read stored checkpoint");
    serde_json::from_str(&json).expect("decode stored checkpoint")
}

/// Replace one stored checkpoint, keeping its row digest consistent.
fn rewrite_paper_checkpoint(
    store: &Store,
    session_id: &backcraft_contracts::PaperSessionId,
    edit: impl FnOnce(&mut backcraft_paper::paper::PaperMarketCheckpoint),
) {
    let mut checkpoint = stored_paper_checkpoint(store, session_id);
    edit(&mut checkpoint);
    let json = serde_json::to_string(&checkpoint).expect("encode checkpoint");
    store
        .connection
        .execute(
            "UPDATE paper_market_checkpoints SET checkpoint_json=?1,checkpoint_digest=?2 \
             WHERE session_id=?3",
            rusqlite::params![
                json,
                ContentHash::of_bytes(json.as_bytes()).to_string(),
                session_id.as_str(),
            ],
        )
        .expect("store rewritten checkpoint");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one durable journey proves external subscription, backfill anchoring after restart, stray-cursor exclusion and post-restart progress"
)]
fn external_source_stream_is_subscribed_and_anchored_after_restart_without_stray_cursors() {
    let root = TempRoot::new("feed-external-source-anchor");
    let btc = MarketId::parse_upbit("KRW-BTC").expect("BTC market");
    let eth = MarketId::parse_upbit("KRW-ETH").expect("ETH market");
    let started_at = realtime_fixture_time("2025-01-01T01:00:30Z");
    let session_id = {
        let mut store = Store::open(&root.0).expect("open isolated paper database");
        let policy = write_feed_observer_policy(
            &mut store,
            "feed-external-source-policy",
            "feed_external_source_fixture",
            Some(CandleInterval::H1),
            Some("KRW-BTC"),
            realtime_fixture_time("2025-01-01T00:00:00Z"),
        );
        let session = start_observer_session(
            &mut store,
            &policy.reference,
            "external-source",
            eth.clone(),
            CandleInterval::M15,
            started_at,
        );
        let requirements = store
            .active_realtime_market_requirements()
            .expect("read external requirements");
        assert_eq!(
            requirements,
            [
                (btc.clone(), CandleInterval::H1),
                (eth.clone(), CandleInterval::M15)
            ]
            .into_iter()
            .collect()
        );
        assert_eq!(
            store
                .active_feed_consumer_boundary(&btc, CandleInterval::H1)
                .expect("cold external boundary"),
            crate::storage::ActiveFeedConsumerBoundary::UnbootstrappedConsumers
        );
        // The session's own market is not consumed at the external interval.
        assert_eq!(
            store
                .active_feed_consumer_boundary(&eth, CandleInterval::H1)
                .expect("session market at the external interval"),
            crate::storage::ActiveFeedConsumerBoundary::NoActiveConsumers
        );

        let fetched = realtime_fixture_time("2025-01-01T01:00:31Z");
        let raw = publish(&store, b"external-btc-h1", fetched);
        let bar = observation_at(&raw.object, "2025-01-01T00:00:00Z", "100");
        store
            .reconcile_running_paper_sessions(&[(raw.object, vec![bar])], fetched)
            .expect("warm the external stream from the stored source bar");
        session.session_id
    };

    let stored = Store::open(&root.0).expect("reopen paper database");
    let checkpoint = stored_paper_checkpoint(&stored, &session_id);
    assert!(checkpoint.source_cursors.is_empty());
    let cursor = checkpoint.external_source_cursors[&btc][&CandleInterval::H1].clone();
    assert_eq!(
        cursor.last_bar_close_utc,
        Some(realtime_fixture_time("2025-01-01T01:00:00Z"))
    );
    drop(stored);

    // Stray cursors the policy does not read: another market, and the
    // checkpoint's own market filed as external. Both point at no candle, so
    // any attempt to anchor them would fail rather than pass silently.
    let xrp = MarketId::parse_upbit("KRW-XRP").expect("XRP market");
    let stray = |interval| backcraft_paper::paper::PaperSourceCursor {
        interval,
        last_bar_close_utc: Some(realtime_fixture_time("2025-01-01T01:00:00Z")),
        last_bar_digest: Some(ContentHash::of_bytes(b"no such candle")),
        completed_bars: 1,
    };
    {
        let store = Store::open(&root.0).expect("reopen to plant stray cursors");
        rewrite_paper_checkpoint(&store, &session_id, |checkpoint| {
            checkpoint.external_source_cursors.insert(
                xrp.clone(),
                [(CandleInterval::M5, stray(CandleInterval::M5))].into(),
            );
            checkpoint.external_source_cursors.insert(
                eth.clone(),
                [(CandleInterval::H4, stray(CandleInterval::H4))].into(),
            );
        });
    }

    let restarted = Store::open(&root.0).expect("restart paper database");
    assert_eq!(
        restarted
            .active_realtime_market_requirements()
            .expect("requirements after restart"),
        [
            (btc.clone(), CandleInterval::H1),
            (eth.clone(), CandleInterval::M15)
        ]
        .into_iter()
        .collect()
    );
    let polls = restarted
        .active_running_paper_polls()
        .expect("poll requirements after restart");
    assert_eq!(
        polls
            .iter()
            .map(|poll| (poll.market.clone(), poll.interval, poll.last_bar_close_utc))
            .collect::<Vec<_>>(),
        vec![
            (btc.clone(), CandleInterval::H1, cursor.last_bar_close_utc),
            (eth.clone(), CandleInterval::M15, None),
        ]
    );
    let crate::storage::ActiveFeedConsumerBoundary::Accepted(anchor) = restarted
        .active_feed_consumer_boundary(&btc, CandleInterval::H1)
        .expect("external boundary after restart")
    else {
        panic!("the external cursor must anchor KRW-BTC H1 backfill");
    };
    assert_eq!(
        anchor.open_time_utc,
        realtime_fixture_time("2025-01-01T00:00:00Z")
    );
    assert_eq!(
        Some(&anchor.content_digest),
        cursor.last_bar_digest.as_ref()
    );
    for (market, interval) in [
        (&xrp, CandleInterval::M5),
        (&eth, CandleInterval::H4),
        (
            &MarketId::parse_upbit("KRW-DOGE").expect("DOGE market"),
            CandleInterval::H1,
        ),
    ] {
        assert_eq!(
            restarted
                .active_feed_consumer_boundary(market, interval)
                .expect("unconsumed boundary"),
            crate::storage::ActiveFeedConsumerBoundary::NoActiveConsumers,
            "{market} {interval:?} has no consumer"
        );
    }
    drop(restarted);

    // The reopened session keeps advancing on the next decision and external
    // bars. Each decision is evaluated when its successor closes, so the
    // 02:15 decision bar is what feeds the external bar closing at 02:00.
    let mut store = Store::open(&root.0).expect("reopen to publish the next bars");
    let fetched = realtime_fixture_time("2025-01-01T02:15:01Z");
    let btc_raw = publish(&store, b"external-btc-h1-next", fetched);
    let btc_bar = observation_at(&btc_raw.object, "2025-01-01T01:00:00Z", "101");
    let eth_raw = publish(&store, b"external-eth-m15-next", fetched);
    let eth_bars = [
        "2025-01-01T01:00:00Z",
        "2025-01-01T01:15:00Z",
        "2025-01-01T01:30:00Z",
        "2025-01-01T01:45:00Z",
        "2025-01-01T02:00:00Z",
    ]
    .map(|open_at| {
        let mut bar = observation_at(&eth_raw.object, open_at, "100");
        bar.candle.market = eth.code();
        bar.candle.interval = CandleInterval::M15;
        bar.candle.close_time_utc =
            UtcTimestamp(bar.candle.open_time_utc.0 + chrono::Duration::minutes(15));
        bar.content_digest = observation_digest(&bar.candle).expect("decision bar digest");
        bar.id = backcraft_contracts::ObservationId::from_seed(bar.content_digest.as_str());
        bar
    });
    store
        .reconcile_running_paper_sessions(
            &[
                (btc_raw.object, vec![btc_bar.clone()]),
                (eth_raw.object, eth_bars.to_vec()),
            ],
            fetched,
        )
        .expect("advance the reopened session");
    let advanced = store
        .paper_get_session(&session_id, fetched)
        .expect("read advanced session")
        .session;
    assert_eq!(advanced.state, PaperSessionState::Running);
    assert_eq!(
        advanced.markets[0].last_finalized_candle_at,
        Some(realtime_fixture_time("2025-01-01T02:15:00Z"))
    );
    assert_eq!(advanced.markets[0].signal_count, 4);
    // Evaluating the 02:00 decision consumed the new KRW-BTC bar.
    let checkpoint = stored_paper_checkpoint(&store, &session_id);
    let cursor = &checkpoint.external_source_cursors[&btc][&CandleInterval::H1];
    assert_eq!(
        cursor.last_bar_close_utc,
        Some(realtime_fixture_time("2025-01-01T02:00:00Z"))
    );
    assert_eq!(
        cursor.last_bar_digest.as_ref(),
        Some(&btc_bar.content_digest)
    );
    assert_eq!(cursor.completed_bars, 2);
    let crate::storage::ActiveFeedConsumerBoundary::Accepted(anchor) = store
        .active_feed_consumer_boundary(&btc, CandleInterval::H1)
        .expect("external boundary after advancing")
    else {
        panic!("the advanced external cursor must anchor KRW-BTC H1 backfill");
    };
    assert_eq!(
        anchor.open_time_utc,
        realtime_fixture_time("2025-01-01T01:00:00Z")
    );
}

#[derive(Clone, Default)]
struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("log capture lock")
            .extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for CapturedLog {
    type Writer = Self;

    fn make_writer(&self) -> Self::Writer {
        self.clone()
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "two reconcile passes prove an unwarmable stored session stays as stored with one warning while a later session advances"
)]
fn stored_session_above_the_pre_start_bound_defers_with_a_warning_without_blocking_others() {
    let root = TempRoot::new("feed-pre-start-bound");
    let mut store = Store::open(&root.0).expect("open isolated paper database");
    let btc = MarketId::parse_upbit("KRW-BTC").expect("BTC market");
    let started_at = realtime_fixture_time("2025-01-10T00:00:30Z");
    let indicator = |id: &str, indicator, source_interval| PolicyIndicator {
        id: id.into(),
        indicator,
        source_interval,
        source_market: Some(btc.clone()),
    };
    let bound_policy = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new("feed-pre-start-bound-policy").expect("request id"),
                definition: PolicyDefinition {
                    schema_version: "1.0".into(),
                    name: "feed_pre_start_bound_fixture".into(),
                    description: "synthetic pre-start bound fixture".into(),
                    program: PolicyProgram::Rules {
                        program: RulesProgram {
                            condition_roles: Vec::new(),
                            indicators: vec![
                                indicator(
                                    "btc_d1_sma9",
                                    PolicyIndicatorKind::Sma {
                                        window: 9,
                                        series: backcraft_contracts::PolicySeries::Close,
                                    },
                                    None,
                                ),
                                indicator(
                                    "btc_m1_close",
                                    PolicyIndicatorKind::Close,
                                    Some(CandleInterval::M1),
                                ),
                            ],
                            states: Vec::new(),
                            rules: Vec::new(),
                            fallback: PolicyTarget::Hold,
                            signal_expiry: PolicySignalExpiry::EndOfRange,
                        },
                    },
                },
            },
            started_at,
        )
        .expect("write bound fixture policy")
        .snapshot;
    let stuck = start_observer_session(
        &mut store,
        &bound_policy.reference,
        "pre-start-bound",
        MarketId::parse_upbit("KRW-XRP").expect("XRP market"),
        CandleInterval::D1,
        started_at,
    );
    // Stand in for a session an older binary stored: nine decision warmup bars
    // put eight warmup closes, seven days of KRW-BTC M1 bars, before the start.
    rewrite_paper_checkpoint(&store, &stuck.session_id, |checkpoint| {
        checkpoint.warmup_required_bars = 9;
    });
    let observer = write_feed_observer_policy(
        &mut store,
        "feed-pre-start-bound-observer",
        "feed_pre_start_bound_observer",
        None,
        None,
        started_at,
    );
    // Created later, so every pass reconciles the stuck session first.
    let healthy = start_observer_session(
        &mut store,
        &observer.reference,
        "pre-start-bound-healthy",
        btc.clone(),
        CandleInterval::H1,
        realtime_fixture_time("2025-01-10T00:00:31Z"),
    );
    assert!(stuck.created_at < healthy.created_at);

    // Everything the stuck checkpoint would seed its first warmup close
    // (2025-01-03) from: its eight KRW-XRP D1 warmup closes, nine KRW-BTC D1
    // closes for the SMA9, and the one KRW-BTC M1 close at that boundary.
    let fetched = realtime_fixture_time("2025-01-10T02:00:01Z");
    let seed_raw = publish(&store, b"pre-start-bound-seed", fetched);
    let seed_bar =
        |market: &str, interval: CandleInterval, open_at: chrono::DateTime<chrono::Utc>| {
            let mut bar = observation_at(&seed_raw.object, "2025-01-01T00:00:00Z", "100");
            bar.candle.market = market.into();
            bar.candle.interval = interval;
            bar.candle.open_time_utc = UtcTimestamp(open_at);
            bar.candle.close_time_utc = UtcTimestamp(open_at + interval.duration());
            bar.content_digest = observation_digest(&bar.candle).expect("seed bar digest");
            bar.id = backcraft_contracts::ObservationId::from_seed(bar.content_digest.as_str());
            bar
        };
    let day = |offset: i32| {
        started_at.0 - chrono::Duration::seconds(30) - chrono::Duration::days(i64::from(offset))
    };
    let mut seed = (1..=8)
        .map(|back| seed_bar("KRW-XRP", CandleInterval::D1, day(back)))
        .chain((8..=16).map(|back| seed_bar("KRW-BTC", CandleInterval::D1, day(back))))
        .collect::<Vec<_>>();
    seed.push(seed_bar(
        "KRW-BTC",
        CandleInterval::M1,
        day(7) - chrono::Duration::minutes(1),
    ));
    let stored_checkpoint = |store: &Store| {
        stored_paper_checkpoint(store, &stuck.session_id)
            .checkpoint_digest()
            .expect("stuck checkpoint digest")
    };
    let stored_sequence = |store: &Store, at: UtcTimestamp| {
        store
            .paper_get_session(&stuck.session_id, at)
            .expect("read stuck session")
            .session
            .sequence
    };
    let digest_before = stored_checkpoint(&store);
    let sequence_before = stored_sequence(&store, started_at);

    let raw = publish(&store, b"pre-start-bound-btc-h1", fetched);
    let bars = vec![
        observation_at(&raw.object, "2025-01-10T00:00:00Z", "100"),
        observation_at(&raw.object, "2025-01-10T01:00:00Z", "100"),
    ];
    let log = CapturedLog::default();
    let dispatch = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(log.clone())
            .finish(),
    );
    let passes = [
        (
            vec![(seed_raw.object.clone(), seed), (raw.object, bars)],
            fetched,
        ),
        (Vec::new(), realtime_fixture_time("2025-01-10T02:00:02Z")),
    ];
    for (batches, at) in passes {
        tracing::dispatcher::with_default(&dispatch, || {
            store
                .reconcile_running_paper_sessions(&batches, at)
                .expect("an unwarmable session does not fail the pass");
        });
        assert_eq!(stored_checkpoint(&store), digest_before);
        assert_eq!(stored_sequence(&store, at), sequence_before);
    }

    let stuck = store
        .paper_get_session(&stuck.session_id, fetched)
        .expect("read deferred session")
        .session;
    assert_eq!(stuck.state, PaperSessionState::Running);
    assert_eq!(stuck.markets[0].last_finalized_candle_at, None);
    let healthy = store
        .paper_get_session(&healthy.session_id, fetched)
        .expect("read healthy session")
        .session;
    assert_eq!(
        healthy.markets[0].last_finalized_candle_at,
        Some(realtime_fixture_time("2025-01-10T02:00:00Z"))
    );
    let text =
        String::from_utf8(log.0.lock().expect("log capture lock").clone()).expect("utf-8 log");
    assert_eq!(
        text.matches("paper session can never reach a first decision")
            .count(),
        1,
        "{text}"
    );
    for expected in [
        stuck.session_id.as_str(),
        "market=KRW-BTC",
        "interval=M1",
        "needs up to 11520 completed pre-start bars",
    ] {
        assert!(text.contains(expected), "{expected} missing from {text}");
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one journey proves feed skip, a single held record, readable history, refused resume and stop"
)]
fn a_running_session_from_an_earlier_engine_is_held_once_and_stays_stoppable() {
    const EARLIER_ENGINE: &str = "spot-lab-engine-v2-policy-state";
    let root = TempRoot::new("feed-earlier-engine");
    let mut store = Store::open(&root.0).expect("open isolated paper database");
    let at = realtime_fixture_time("2025-01-01T00:01:00Z");
    let policy = write_feed_observer_policy(
        &mut store,
        "feed-earlier-engine-policy",
        "feed_earlier_engine_fixture",
        None,
        None,
        realtime_fixture_time("2025-01-01T00:00:00Z"),
    );
    let btc = MarketId::parse_upbit("KRW-BTC").expect("BTC market");
    let eth = MarketId::parse_upbit("KRW-ETH").expect("ETH market");
    let earlier = start_observer_session(
        &mut store,
        &policy.reference,
        "earlier-engine",
        btc.clone(),
        CandleInterval::M1,
        at,
    )
    .session_id;
    let current = start_observer_session(
        &mut store,
        &policy.reference,
        "current-engine",
        eth.clone(),
        CandleInterval::M1,
        at,
    )
    .session_id;
    rewrite_paper_checkpoint(&store, &earlier, |checkpoint| {
        checkpoint.engine_version = EARLIER_ENGINE.into();
    });
    store
        .connection
        .execute(
            "UPDATE paper_market_checkpoints SET engine_version=?1 WHERE session_id=?2",
            rusqlite::params![EARLIER_ENGINE, earlier.as_str()],
        )
        .expect("label the checkpoint with the earlier engine");

    // Start-up: the feed observes only the current session, and
    // reconciliation holds the earlier one, once, with the refusal.
    assert_eq!(
        store
            .active_realtime_market_requirements()
            .expect("feed requirements"),
        BTreeSet::from([(eth, CandleInterval::M1)])
    );
    store
        .reconcile_running_paper_sessions(&[], at)
        .expect("reconcile");
    let held = store.paper_get_session(&earlier, at).expect("get").session;
    assert_eq!(held.state, PaperSessionState::RecoveryRequired);
    assert_eq!(held.recovery_cause, None);
    let detail = held.recovery_detail.clone().unwrap_or_default();
    assert!(
        detail.starts_with("ENGINE_VERSION_CHANGED")
            && detail.contains(EARLIER_ENGINE)
            && detail.contains(backcraft_contracts::ENGINE_VERSION),
        "{detail}"
    );
    store
        .reconcile_running_paper_sessions(&[], at)
        .expect("reconcile again");
    assert_eq!(
        store
            .paper_get_session(&earlier, at)
            .expect("get")
            .session
            .sequence,
        held.sequence
    );
    assert_eq!(
        store
            .paper_get_session(&current, at)
            .expect("get")
            .session
            .state,
        PaperSessionState::Running
    );
    assert_eq!(
        store
            .paper_list_events(&earlier, None, 100)
            .expect("history")
            .total_count,
        held.event_count
    );

    let refused = store.paper_write(
        &PaperSessionWrite::Resume {
            request_id: RequestId::new("resume-earlier-engine").expect("request id"),
            session_id: earlier.clone(),
            expected_sequence: held.sequence,
        },
        at,
    );
    assert!(
        matches!(&refused, Err(LabError::Conflict(reason)) if reason == &detail),
        "{refused:?}"
    );
    let stopped = store
        .paper_write(
            &PaperSessionWrite::Stop {
                request_id: RequestId::new("stop-earlier-engine").expect("request id"),
                session_id: earlier.clone(),
                expected_sequence: held.sequence,
            },
            at,
        )
        .expect("stop");
    assert_eq!(stopped.session.state, PaperSessionState::Stopped);
    assert_eq!(
        stored_paper_checkpoint(&store, &earlier).engine_version,
        EARLIER_ENGINE
    );
}

/// Automation sessions, intents, decisions and activation references carry
/// no engine label, so an engine version change never holds a MOCK or LIVE
/// session or its exits. Only paper sessions store one.
#[test]
fn only_paper_sessions_store_an_engine_label() {
    let root = TempRoot::new("engine-label-tables");
    let store = Store::open(&root.0).expect("open isolated database");
    let mut statement = store
        .connection
        .prepare(
            "SELECT m.name FROM sqlite_master m, pragma_table_info(m.name) c \
             WHERE m.type='table' AND c.name='engine_version' ORDER BY m.name",
        )
        .expect("prepare");
    let tables = statement
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query")
        .collect::<Result<Vec<_>, _>>()
        .expect("rows");
    assert_eq!(tables, ["paper_market_checkpoints", "paper_sessions"]);
}
