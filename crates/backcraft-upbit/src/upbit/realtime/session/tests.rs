use super::*;
use crate::upbit::realtime::tests::my_order_trade_frame;
use crate::upbit::realtime::wire::decode_event;
use crate::upbit::realtime::{PRIVATE_EVENT_CAPACITY, private_account_realtime_channels};

#[test]
fn provider_auth_rejections_use_only_the_allowlisted_name() {
    use RealtimeFeedFailureCode as Code;
    for (name, expected) in [
        ("no_authorization_ip", Code::AuthenticationIp),
        ("out_of_scope", Code::AuthenticationScope),
        ("invalid_access_key", Code::AuthenticationKey),
        ("jwt_verification", Code::AuthenticationKey),
        ("expired_access_key", Code::AuthenticationExpired),
        ("invalid_jwt", Code::AuthenticationToken),
        ("nonce_used", Code::AuthenticationToken),
        ("no_authorization_token", Code::AuthenticationToken),
        ("INVALID_AUTH", Code::Authentication),
    ] {
        let body =
            serde_json::json!({"error":{"name":name,"message":"SENSITIVE_FIXTURE"}}).to_string();
        assert_eq!(authorization_failure(body.as_bytes()), expected);
        assert!(matches!(
            decode_event(body.as_bytes(), 1, UtcTimestamp::now()),
            Err(DecodeFailure::Authentication(code)) if code == expected
        ));
        for status in [401, 403] {
            let reason = map_baseline_error(&ClientError::Api {
                status,
                body: body.clone(),
            });
            assert_eq!(reason, SessionFailure::Authentication(expected));
            assert!(!format!("{reason:?}").contains("SENSITIVE_FIXTURE"));
        }
    }
    for body in [
        "",
        "not json",
        r#"{"error":{"name":"unknown","message":"no_authorization_ip"}}"#,
    ] {
        assert_eq!(authorization_failure(body.as_bytes()), Code::Authentication);
    }
    assert_eq!(
        map_baseline_error(&ClientError::Api {
            status: 503,
            body: r#"{"error":{"name":"out_of_scope"}}"#.to_owned(),
        }),
        SessionFailure::Baseline
    );
}

#[test]
fn private_stream_rejects_unsupported_endpoint_and_malformed_frames() {
    assert!(validate_endpoint("wss://example.com/websocket/v1/private").is_err());
    assert!(decode_event(b"not-json", 1, UtcTimestamp::now()).is_err());
    assert!(decode_event(br#"{"type":"ticker"}"#, 1, UtcTimestamp::now()).is_err());
    assert!(
        decode_event(
            &vec![b' '; MAX_PRIVATE_MESSAGE_BYTES + 1],
            1,
            UtcTimestamp::now()
        )
        .is_err()
    );
}

#[tokio::test]
async fn saturated_private_event_queue_invalidates_and_advances_the_generation() {
    let client = UpbitPrivateClient::new_mock();
    let (producer, mut consumer) = private_account_realtime_channels(&client).unwrap();
    for _ in 0..PRIVATE_EVENT_CAPACITY {
        producer
            .events
            .try_send(PrivateAccountEvent::BootstrapComplete {
                generation: 0,
                gap_reconciliation_required: false,
                known_order_readbacks_required: true,
                closed_order_history_complete: false,
            })
            .unwrap();
    }
    let generation = producer.readiness.begin_initial().unwrap();
    producer.readiness.mark_recovering(generation).unwrap();
    let event = PrivateAccountEvent::BootstrapComplete {
        generation,
        gap_reconciliation_required: false,
        known_order_readbacks_required: true,
        closed_order_history_complete: false,
    };
    let failure = emit_event(&producer, generation, event).unwrap_err();
    assert_eq!(failure, SessionFailure::OutputBackpressure);

    let mut backoff_attempt = 0;
    let next_generation = recover_from_session(
        &producer.readiness,
        generation,
        failure,
        &mut backoff_attempt,
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    assert!(next_generation > generation);
    let health = consumer.readiness.snapshot();
    assert!(!health.ready_for_decisions);
    assert_eq!(health.reconnect_count, 1);
    assert_eq!(health.dropped_messages, 1);
    consumer.events.close();
}

#[test]
fn duplicate_trade_identities_are_suppressed_without_applying_out_of_order_values() {
    let first_received = UtcTimestamp::parse_rfc3339("2026-10-17T01:02:03Z").unwrap();
    let later_received = UtcTimestamp::parse_rfc3339("2026-10-17T01:02:04Z").unwrap();
    let PrivateAccountEvent::OrderObserved(first) =
        decode_event(my_order_trade_frame(), 3, first_received).unwrap()
    else {
        panic!("expected a trade event");
    };
    let PrivateAccountEvent::OrderObserved(duplicate) =
        decode_event(my_order_trade_frame(), 3, later_received).unwrap()
    else {
        panic!("expected a repeated trade event");
    };
    let mut recent = RecentOrderIdentities::new(8);
    assert!(!is_duplicate_order(
        &PrivateAccountEvent::OrderObserved(first.clone()),
        &mut recent
    ));
    assert!(is_duplicate_order(
        &PrivateAccountEvent::OrderObserved(duplicate),
        &mut recent
    ));

    let older_provider_frame = String::from_utf8(my_order_trade_frame().to_vec())
        .unwrap()
        .replace("1781668800001", "1781668700001")
        .replace("1781668800002", "1781668700002")
        .replace("provider-trade", "provider-trade-older");
    let PrivateAccountEvent::OrderObserved(older_provider_event) = decode_event(
        older_provider_frame.as_bytes(),
        3,
        UtcTimestamp::parse_rfc3339("2026-10-17T01:02:05Z").unwrap(),
    )
    .unwrap() else {
        panic!("expected an older provider trade event");
    };
    assert!(older_provider_event.received_at_utc > first.received_at_utc);
    assert!(older_provider_event.provider_at_utc < first.provider_at_utc);
    assert_ne!(older_provider_event.identity, first.identity);
}
