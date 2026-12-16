//! LIVE private stream consumption, bootstrap and bounded REST order reconciliation.

use super::account::AccountReadSource;
use super::{bounded_reason, client_error, is_terminal_order_state};
use crate::contracts::venue::VenueClientError;
use crate::contracts::{
    AutomationOrderIdentifier, AutomationSessionMode, ContentHash, LabError,
    PrivateStreamObservation, PrivateStreamObservationKind, RawWebSocketTransport, UtcTimestamp,
};
use crate::jobs::JobService;
use backcraft_engine::automation::VenueAdapter as _;
use backcraft_upbit::upbit::client::UpbitOrderDetail;
use backcraft_upbit::upbit::realtime::{
    PrivateAccountBaseline, PrivateAccountEvent, PrivateAssetObservation,
    PrivateOrderEventIdentity, PrivateOrderHistoryScope, PrivateOrderObservation,
    PrivateRealtimeFailure, authorization_failure,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};

const PRIVATE_CLOSED_ORDER_LIMIT: u32 = 1_000;
const PRIVATE_CLOSED_ORDER_REQUEST_BUDGET: usize = 32;
const PRIVATE_CLOSED_ORDER_RECORD_BUDGET: usize = 10_000;
const PRIVATE_CLOSED_ORDER_MAX_WINDOW_DAYS: i64 = 7;

impl JobService {
    /// Drive one private event without the ready side of the fence: tests that
    /// feed events without a coordinator do not refresh the reconciliation clock.
    #[cfg(test)]
    pub(in crate::jobs) async fn consume_private_stream_event(
        &self,
        event: &PrivateAccountEvent,
    ) -> Result<Option<u64>, LabError> {
        self.consume_private_stream_event_with_readiness(event, None)
            .await
    }

    /// `readiness` is the coordinator's controller of this venue's fence; the
    /// coordinator always passes it.
    pub(in crate::jobs) async fn consume_private_stream_event_with_readiness(
        &self,
        event: &PrivateAccountEvent,
        readiness: Option<&backcraft_upbit::upbit::realtime::PrivateReadinessController>,
    ) -> Result<Option<u64>, LabError> {
        if !self.inner.automation_live_venue.is_live() {
            return Err(LabError::BlockedEvidence(
                "private stream event arrived without a configured LIVE account".into(),
            ));
        }
        ensure_private_stream_generation(
            &self.inner.automation_live_venue,
            private_account_event_generation(event),
        )?;
        let account_identity = self.inner.automation_live_venue.account_identity();
        match event {
            PrivateAccountEvent::Baseline {
                baseline,
                history_scope,
            } => {
                let observation =
                    private_baseline_observation(&account_identity, baseline, *history_scope)?;
                let sequence = self.record_private_stream_observation(observation).await?;
                for order in &baseline.open_orders {
                    ensure_private_stream_generation(
                        &self.inner.automation_live_venue,
                        baseline.generation,
                    )?;
                    if let Some(identifier) = order.identifier.as_deref() {
                        self.readback_known_private_order(
                            identifier,
                            &account_identity,
                            baseline.generation,
                            false,
                        )
                        .await?;
                    }
                }
                Ok(Some(sequence))
            }
            PrivateAccountEvent::OrderObserved(observation) => {
                self.record_private_stream_observation(private_order_stream_observation(
                    &account_identity,
                    observation,
                )?)
                .await?;
                if let Some(identifier) = observation.client_identifier.as_deref() {
                    self.readback_known_private_order(
                        identifier,
                        &account_identity,
                        observation.generation,
                        self.inner
                            .automation_live_venue
                            .private_readiness_fence()
                            .is_ready(),
                    )
                    .await?;
                }
                self.record_live_private_reconciliation(observation.generation, readiness)?;
                Ok(None)
            }
            PrivateAccountEvent::AssetObserved(observation) => {
                self.record_private_stream_observation(private_asset_stream_observation(
                    &account_identity,
                    observation,
                ))
                .await?;
                // myAsset is a change signal. The account projection comes from
                // a fresh REST snapshot, never from stream balances. During
                // bootstrap, defer projection publication until known-order
                // readbacks and bounded history reconciliation finish.
                if self
                    .inner
                    .automation_live_venue
                    .private_readiness_fence()
                    .is_ready()
                {
                    self.refresh_private_account_snapshot(
                        &account_identity,
                        observation.generation,
                    )
                    .await?;
                }
                self.record_live_private_reconciliation(observation.generation, readiness)?;
                Ok(None)
            }
            PrivateAccountEvent::BootstrapComplete { .. } => Ok(None),
        }
    }

    pub(in crate::jobs) async fn record_private_bootstrap_complete(
        &self,
        generation: u64,
        baseline_sequence: u64,
        gap_reconciliation_required: bool,
        known_order_readbacks_required: bool,
        closed_order_history_complete: bool,
    ) -> Result<(), LabError> {
        let account_identity = self.inner.automation_live_venue.account_identity();
        let observation = PrivateStreamObservation {
            account_identity,
            generation,
            kind: PrivateStreamObservationKind::BootstrapComplete,
            event_key: format!("bootstrap:{baseline_sequence}:{generation}"),
            provider_at_utc: None,
            received_at_utc: UtcTimestamp::now(),
            transport: None,
            payload: serde_json::json!({
                "gap_reconciliation_required": gap_reconciliation_required,
                "known_order_readbacks_required": known_order_readbacks_required,
                "closed_order_history_complete": closed_order_history_complete,
                "bounded_closed_order_history_reconciled": true,
            }),
        };
        self.record_private_stream_observation(observation).await?;
        Ok(())
    }

    pub(in crate::jobs) async fn complete_private_stream_bootstrap(
        &self,
        generation: u64,
        _gap_reconciliation_required: bool,
        _known_order_readbacks_required: bool,
        _closed_order_history_complete: bool,
    ) -> Result<(), LabError> {
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        let account_identity = self.inner.automation_live_venue.account_identity();
        self.readback_all_pending_private_orders(&account_identity, generation)
            .await?;
        self.reconcile_private_closed_order_history(generation)
            .await?;
        self.refresh_private_account_snapshot(&account_identity, generation)
            .await?;
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        Ok(())
    }

    async fn readback_all_pending_private_orders(
        &self,
        expected_account_identity: &str,
        generation: u64,
    ) -> Result<(), LabError> {
        let account = expected_account_identity.to_owned();
        let pending = self
            .inner
            .database
            .call("automation_account_order_readback_targets", move |store| {
                store.automation_account_order_readback_targets(&account)
            })
            .await?;
        for order in pending {
            ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
            if order.account_identity != expected_account_identity {
                return Err(LabError::DataCorrupt(
                    "account-scoped private readback returned another account".into(),
                ));
            }
            self.readback_private_order_target(
                &order.request.client_identifier,
                expected_account_identity,
                generation,
                false,
            )
            .await?;
        }
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        Ok(())
    }

    async fn reconcile_private_closed_order_history(
        &self,
        generation: u64,
    ) -> Result<(), LabError> {
        let account_identity = self.inner.automation_live_venue.account_identity();
        let now = UtcTimestamp::now();
        let covered_from = self
            .private_closed_order_coverage_start(&account_identity, now)
            .await?;
        if covered_from == now {
            return Ok(());
        }
        let mut windows = private_closed_order_windows(covered_from, now)?;
        let (request_count, order_count) = self
            .scan_private_closed_order_windows(&account_identity, generation, &mut windows)
            .await?;

        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        let payload = serde_json::json!({
            "coverage_kind": "CLOSED_ORDER_CREATED_TIME_RANGE",
            "time_basis": "PROVIDER_ORDER_CREATED_AT",
            "covered_from_utc": covered_from,
            "covered_through_utc": now,
            "window_complete": true,
            "full_history_complete": false,
            "rest_request_count": request_count,
            "order_count": order_count,
        });
        let digest = ContentHash::of_value(&payload)?;
        let marker = PrivateStreamObservation {
            account_identity,
            generation,
            kind: PrivateStreamObservationKind::RestReconciled,
            event_key: format!(
                "rest-reconciled:{}:{}:{}",
                covered_from.0.timestamp_millis(),
                now.0.timestamp_millis(),
                digest.as_str()
            ),
            provider_at_utc: None,
            received_at_utc: now,
            transport: None,
            payload,
        };
        self.record_private_stream_observation(marker).await?;
        Ok(())
    }

    async fn private_closed_order_coverage_start(
        &self,
        account_identity: &str,
        now: UtcTimestamp,
    ) -> Result<UtcTimestamp, LabError> {
        let account_for_lookup = account_identity.to_owned();
        let latest = self
            .inner
            .database
            .call("private_stream_latest_reconciliation", move |store| {
                store.private_stream_latest_reconciliation(&account_for_lookup)
            })
            .await?;
        let Some(record) = latest else {
            return Ok(UtcTimestamp(
                now.0 - chrono::Duration::days(PRIVATE_CLOSED_ORDER_MAX_WINDOW_DAYS),
            ));
        };
        let through = record
            .observation
            .payload
            .get("covered_through_utc")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                LabError::DataCorrupt(
                    "private REST coverage marker omitted covered_through_utc".into(),
                )
            })?;
        let through = UtcTimestamp::parse_rfc3339(through)?;
        if through > now {
            return Err(LabError::DataCorrupt(
                "private REST coverage watermark is in the future".into(),
            ));
        }
        Ok(through)
    }

    async fn scan_private_closed_order_windows(
        &self,
        account_identity: &str,
        generation: u64,
        windows: &mut VecDeque<(UtcTimestamp, UtcTimestamp)>,
    ) -> Result<(usize, usize), LabError> {
        let mut request_count = 0_usize;
        let mut order_count = 0_usize;
        let mut observed_order_facts = BTreeMap::<String, ContentHash>::new();
        while let Some((start, end)) = windows.pop_front() {
            if request_count >= PRIVATE_CLOSED_ORDER_REQUEST_BUDGET {
                return Err(LabError::ResourceLimit(
                    "private closed-order reconciliation exhausted its REST request budget".into(),
                ));
            }
            ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
            let start_text = start.0.timestamp_millis().to_string();
            let end_text = end.0.timestamp_millis().to_string();
            let orders = self
                .inner
                .automation_live_venue
                .get_closed_orders(
                    None,
                    Some(&start_text),
                    Some(&end_text),
                    Some(PRIVATE_CLOSED_ORDER_LIMIT),
                )
                .await
                .map_err(|error| self.private_readback_error(generation, error))?;
            request_count = request_count.saturating_add(1);
            if Self::split_private_closed_order_window(start, end, orders.len(), windows)? {
                continue;
            }
            order_count = order_count.checked_add(orders.len()).ok_or_else(|| {
                LabError::ResourceLimit("private closed-order count overflow".into())
            })?;
            if order_count > PRIVATE_CLOSED_ORDER_RECORD_BUDGET {
                return Err(LabError::ResourceLimit(
                    "private closed-order reconciliation exceeded its record budget".into(),
                ));
            }
            for order in orders {
                self.record_unique_rest_closed_order(
                    account_identity,
                    generation,
                    order,
                    &mut observed_order_facts,
                )
                .await?;
            }
        }
        Ok((request_count, order_count))
    }

    fn split_private_closed_order_window(
        start: UtcTimestamp,
        end: UtcTimestamp,
        order_count: usize,
        windows: &mut VecDeque<(UtcTimestamp, UtcTimestamp)>,
    ) -> Result<bool, LabError> {
        if order_count < PRIVATE_CLOSED_ORDER_LIMIT as usize {
            return Ok(false);
        }
        let width = end.0.signed_duration_since(start.0);
        if width <= chrono::Duration::minutes(1) {
            return Err(LabError::ResourceLimit(
                "closed-order history is too dense for bounded exact coverage".into(),
            ));
        }
        let midpoint = UtcTimestamp(start.0 + width / 2);
        windows.push_front((midpoint, end));
        windows.push_front((start, midpoint));
        Ok(true)
    }

    async fn record_unique_rest_closed_order(
        &self,
        account_identity: &str,
        generation: u64,
        order: UpbitOrderDetail,
        seen: &mut BTreeMap<String, ContentHash>,
    ) -> Result<(), LabError> {
        let payload = upbit_order_payload(&order);
        let digest = ContentHash::of_value(&payload)?;
        if let Some(previous) = seen.get(&order.uuid) {
            if previous != &digest {
                return Err(LabError::DataCorrupt(
                    "closed-order provider facts changed within one reconciliation".into(),
                ));
            }
            return Ok(());
        }
        seen.insert(order.uuid.clone(), digest);
        self.record_rest_closed_order(account_identity, generation, &order)
            .await
    }

    async fn record_rest_closed_order(
        &self,
        account_identity: &str,
        generation: u64,
        detail: &UpbitOrderDetail,
    ) -> Result<(), LabError> {
        if detail.uuid.is_empty() || detail.uuid.len() > 128 {
            return Err(LabError::DataCorrupt(
                "closed-order REST response contains an invalid UUID".into(),
            ));
        }
        let provider_at = UtcTimestamp::parse_rfc3339(&detail.created_at)?;
        let payload = upbit_order_payload(detail);
        let digest = ContentHash::of_value(&payload)?;
        let event_key = format!("rest-order:{}:{}", detail.uuid, digest.as_str());
        self.record_private_stream_observation(PrivateStreamObservation {
            account_identity: account_identity.to_owned(),
            generation,
            kind: PrivateStreamObservationKind::RestOrderObserved,
            event_key,
            provider_at_utc: Some(provider_at),
            received_at_utc: UtcTimestamp::now(),
            transport: None,
            payload,
        })
        .await?;
        if let Some(identifier) = detail.identifier.as_deref() {
            // The history list carries no trades: an owned order is read back in full.
            self.readback_known_private_order(identifier, account_identity, generation, false)
                .await?;
        }
        Ok(())
    }

    async fn readback_known_private_order(
        &self,
        raw_identifier: &str,
        expected_account_identity: &str,
        generation: u64,
        refresh_account_after_terminal: bool,
    ) -> Result<(), LabError> {
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        let Ok(identifier) = AutomationOrderIdentifier::new(raw_identifier.to_owned()) else {
            // Provider identifiers outside the local automation namespace are
            // journal-only manual-order facts; they cannot resolve to a local
            // intent and must not take down private readiness.
            return Ok(());
        };
        let key = identifier.clone();
        let Some(target) = self
            .inner
            .database
            .call("automation_private_order_readback_target", move |store| {
                store.automation_order_readback_target(&key)
            })
            .await?
        else {
            // Manual provider orders stay in the private observation projection.
            return Ok(());
        };
        if target.account_identity != expected_account_identity {
            // The identifier belongs to another durable account scope. It is not
            // an owned order for this configured private connection.
            return Ok(());
        }
        self.readback_private_order_target(
            &identifier,
            expected_account_identity,
            generation,
            refresh_account_after_terminal,
        )
        .await
    }

    async fn readback_private_order_target(
        &self,
        identifier: &AutomationOrderIdentifier,
        expected_account_identity: &str,
        generation: u64,
        refresh_account_after_terminal: bool,
    ) -> Result<(), LabError> {
        let client = &self.inner.automation_live_venue;
        ensure_private_stream_generation(client, generation)?;
        let result = client.automation_order_by_identifier(identifier).await;
        ensure_private_stream_generation(client, generation)?;
        match result {
            Ok(Some(detail)) => {
                self.reconcile_private_venue_detail(
                    identifier,
                    detail,
                    expected_account_identity,
                    generation,
                    refresh_account_after_terminal,
                )
                .await
            }
            Ok(None) => {
                self.mark_order_needs_reconciliation(
                    identifier,
                    "VENUE_IDENTIFIER_NOT_FOUND_OUTCOME_REMAINS_UNKNOWN",
                )
                .await?;
                Err(LabError::BlockedEvidence(
                    "known LIVE order is not yet exactly readable; private readiness remains closed".into(),
                ))
            }
            Err(error) => {
                let error = self.private_readback_error(generation, error);
                self.mark_order_needs_reconciliation(
                    identifier,
                    &bounded_reason(&error.to_string()),
                )
                .await?;
                Err(error)
            }
        }
    }

    async fn reconcile_private_venue_detail(
        &self,
        identifier: &AutomationOrderIdentifier,
        detail: UpbitOrderDetail,
        expected_account_identity: &str,
        generation: u64,
        refresh_account_after_terminal: bool,
    ) -> Result<(), LabError> {
        if detail.identifier.as_deref() != Some(identifier.as_str()) {
            return Err(LabError::DataCorrupt(
                "private REST order readback returned a different identifier".into(),
            ));
        }
        if self.inner.automation_live_venue.account_identity() != expected_account_identity {
            return Err(LabError::Conflict(
                "private order readback adapter differs from the configured account scope".into(),
            ));
        }
        let id = identifier.clone();
        let now = UtcTimestamp::now();
        let result = self
            .inner
            .database
            .call("automation_private_order_reconcile", move |store| {
                store.automation_reconcile_order(&detail, now)
            })
            .await;
        let view = match result {
            Ok(view) => view,
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let Some(view) = self.read_order_view(&id).await? else {
                    return Err(error);
                };
                view
            }
            Err(error) => return Err(error),
        };
        if refresh_account_after_terminal && is_terminal_order_state(view.state) {
            self.refresh_private_account_snapshot(expected_account_identity, generation)
                .await?;
        }
        Ok(())
    }

    async fn refresh_private_account_snapshot(
        &self,
        expected_account_identity: &str,
        generation: u64,
    ) -> Result<(), LabError> {
        ensure_private_stream_generation(&self.inner.automation_live_venue, generation)?;
        let identity = self.inner.automation_live_venue.account_identity();
        if identity != expected_account_identity {
            return Err(LabError::Conflict(
                "private account refresh differs from the configured account scope".into(),
            ));
        }
        // Boxed: the read, its order readback and the second read would
        // otherwise inline into every caller's future.
        Box::pin(self.record_account_read(
            AutomationSessionMode::Live,
            &identity,
            AccountReadSource::PrivateClient { generation },
        ))
        .await
    }

    /// Reject only the stream generation whose REST request was denied.
    /// Keep provider text out of both the account diagnostics and order journal.
    pub(super) fn private_readback_error(
        &self,
        generation: u64,
        error: impl Into<VenueClientError>,
    ) -> LabError {
        let error = error.into();
        if let VenueClientError::Api {
            status: 401 | 403,
            body,
        } = &error
        {
            let code = authorization_failure(body.as_bytes());
            self.inner
                .automation_live_venue
                .private_readiness_fence()
                .mark_owner_failure(
                    generation,
                    PrivateRealtimeFailure::AuthorizationRejected(code),
                );
            return LabError::BlockedEvidence("PRIVATE_STREAM_AUTHORIZATION_REJECTED".into());
        }
        client_error(error)
    }

    fn record_live_private_reconciliation(
        &self,
        generation: u64,
        readiness: Option<&backcraft_upbit::upbit::realtime::PrivateReadinessController>,
    ) -> Result<(), LabError> {
        let client = &self.inner.automation_live_venue;
        ensure_private_stream_generation(client, generation)?;
        let Some(readiness) = readiness else {
            return Ok(());
        };
        if readiness.is_ready() && !readiness.record_reconciled(generation) {
            return Err(LabError::BlockedEvidence(
                "private stream reconciliation raced a recovery fence".into(),
            ));
        }
        Ok(())
    }

    async fn record_private_stream_observation(
        &self,
        observation: PrivateStreamObservation,
    ) -> Result<u64, LabError> {
        let expected = observation.clone();
        match self
            .record_private_stream_observation_once(observation)
            .await
        {
            Err(LabError::OutcomeUnknown(_)) => {
                if let Some(sequence) = self.read_private_stream_observation(&expected).await? {
                    return Ok(sequence);
                }
                // The exact key was absent, so one idempotent retry is safe.
                match self
                    .record_private_stream_observation_once(expected.clone())
                    .await
                {
                    Ok(sequence) => Ok(sequence),
                    Err(retry_error @ LabError::OutcomeUnknown(_)) => self
                        .read_private_stream_observation(&expected)
                        .await?
                        .ok_or(retry_error),
                    Err(retry_error) => Err(retry_error),
                }
            }
            result => result,
        }
    }

    async fn record_private_stream_observation_once(
        &self,
        observation: PrivateStreamObservation,
    ) -> Result<u64, LabError> {
        self.inner
            .database
            .call("record_private_stream_observation", move |store| {
                store.record_private_stream_observation(&observation)
            })
            .await
    }

    async fn read_private_stream_observation(
        &self,
        expected: &PrivateStreamObservation,
    ) -> Result<Option<u64>, LabError> {
        let account_identity = expected.account_identity.clone();
        let event_key = expected.event_key.clone();
        let stored = self
            .inner
            .database
            .call("private_stream_observation_readback", move |store| {
                store.private_stream_observation_by_key(&account_identity, &event_key)
            })
            .await?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        if stored.observation.kind != expected.kind
            || stored.observation.provider_at_utc != expected.provider_at_utc
            || stored.observation.payload != expected.payload
        {
            return Err(LabError::DataCorrupt(
                "private stream readback differs from the exact provider event".into(),
            ));
        }
        Ok(Some(stored.sequence))
    }
}

fn private_closed_order_windows(
    covered_from: UtcTimestamp,
    now: UtcTimestamp,
) -> Result<VecDeque<(UtcTimestamp, UtcTimestamp)>, LabError> {
    if covered_from > now {
        return Err(LabError::DataCorrupt(
            "private REST coverage range is reversed".into(),
        ));
    }
    let maximum_window = chrono::Duration::days(PRIVATE_CLOSED_ORDER_MAX_WINDOW_DAYS);
    let span_millis = now
        .0
        .signed_duration_since(covered_from.0)
        .num_milliseconds();
    let max_window_millis = maximum_window.num_milliseconds();
    let whole_windows = span_millis.div_euclid(max_window_millis);
    let partial_window = i64::from(span_millis % max_window_millis != 0);
    let base_windows = whole_windows
        .checked_add(partial_window)
        .ok_or_else(|| LabError::ResourceLimit("private order coverage window overflow".into()))?;
    let base_windows = usize::try_from(base_windows)
        .map_err(|_| LabError::ResourceLimit("private order coverage span overflow".into()))?;
    if base_windows > PRIVATE_CLOSED_ORDER_REQUEST_BUDGET {
        return Err(LabError::ResourceLimit(
            "private order coverage exceeds its bounded REST request window".into(),
        ));
    }
    let mut windows = VecDeque::with_capacity(base_windows);
    let mut window_start = covered_from;
    while window_start < now {
        let window_end = UtcTimestamp((window_start.0 + maximum_window).min(now.0));
        windows.push_back((window_start, window_end));
        window_start = window_end;
    }
    Ok(windows)
}

fn private_account_event_generation(event: &PrivateAccountEvent) -> u64 {
    match event {
        PrivateAccountEvent::Baseline { baseline, .. } => baseline.generation,
        PrivateAccountEvent::OrderObserved(observation) => observation.generation,
        PrivateAccountEvent::AssetObserved(observation) => observation.generation,
        PrivateAccountEvent::BootstrapComplete { generation, .. } => *generation,
    }
}

fn ensure_private_stream_generation(
    client: &backcraft_upbit::upbit::client::UpbitPrivateClient,
    generation: u64,
) -> Result<(), LabError> {
    if client.private_readiness_fence().generation() == generation {
        Ok(())
    } else {
        Err(LabError::BlockedEvidence(
            "PRIVATE_STREAM_GENERATION_STALE".into(),
        ))
    }
}

fn private_baseline_observation(
    account_identity: &str,
    baseline: &PrivateAccountBaseline,
    history_scope: PrivateOrderHistoryScope,
) -> Result<PrivateStreamObservation, LabError> {
    let payload = serde_json::json!({
        "history_scope": match history_scope {
            PrivateOrderHistoryScope::OpenOrdersOnly => "OPEN_ORDERS_ONLY",
        },
        "open_orders_complete": baseline.open_orders_complete,
        "closed_order_history_complete": baseline.closed_order_history_complete,
        "gap_reconciliation_required": baseline.gap_reconciliation_required,
        "balances": baseline.balances.iter().map(account_balance_payload).collect::<Vec<_>>(),
        "open_orders": baseline.open_orders.iter().map(upbit_order_payload).collect::<Vec<_>>(),
    });
    let digest = ContentHash::of_value(&payload)?;
    let observed = baseline.observed_at_utc.0;
    let observed_nanos = observed.timestamp_subsec_nanos();
    Ok(PrivateStreamObservation {
        account_identity: account_identity.to_owned(),
        generation: baseline.generation,
        kind: PrivateStreamObservationKind::Baseline,
        event_key: format!(
            "baseline:{}:{}:{observed_nanos}:{}",
            baseline.generation,
            observed.timestamp(),
            digest.as_str()
        ),
        provider_at_utc: None,
        received_at_utc: baseline.observed_at_utc,
        transport: None,
        payload,
    })
}

fn private_order_stream_observation(
    account_identity: &str,
    value: &PrivateOrderObservation,
) -> Result<PrivateStreamObservation, LabError> {
    let event_key = match &value.identity {
        PrivateOrderEventIdentity::Trade { trade_uuid } => format!("trade:{trade_uuid}"),
        PrivateOrderEventIdentity::OrderState {
            order_uuid,
            state,
            provider_timestamp_ms,
            event_payload_hash,
        } => format!(
            "order:{order_uuid}:{}:{provider_timestamp_ms}:{event_payload_hash}",
            private_order_state_name(*state)
        ),
    };
    let payload = serde_json::json!({
        "identity": serde_json::to_value(&value.identity)?,
        "order_uuid": value.order_uuid,
        "client_identifier": value.client_identifier,
        "market": value.market.code(),
        "side": match value.side {
            backcraft_upbit::upbit::realtime::PrivateOrderSide::Bid => "BID",
            backcraft_upbit::upbit::realtime::PrivateOrderSide::Ask => "ASK",
        },
        "order_type": value.order_type,
        "state": private_order_state_name(value.state),
        "price": decimal_value(value.price),
        "average_price": decimal_value(value.average_price),
        "volume": decimal_value(value.volume),
        "remaining_volume": decimal_value(value.remaining_volume),
        "executed_volume": decimal_value(value.executed_volume),
        "trades_count": value.trades_count,
        "reserved_fee": decimal_value(value.reserved_fee),
        "remaining_fee": decimal_value(value.remaining_fee),
        "paid_fee": decimal_value(value.paid_fee),
        "locked": decimal_value(value.locked),
        "executed_funds": decimal_value(value.executed_funds),
        "trade_fee": decimal_value(value.trade_fee),
        "is_maker": value.is_maker,
        "smp_type": value.smp_type,
        "prevented_volume": decimal_value(value.prevented_volume),
        "prevented_locked": decimal_value(value.prevented_locked),
        "provider_order_at_utc": value.provider_order_at_utc,
        "provider_trade_at_utc": value.provider_trade_at_utc,
    });
    Ok(PrivateStreamObservation {
        account_identity: account_identity.to_owned(),
        generation: value.generation,
        kind: PrivateStreamObservationKind::OrderObserved,
        event_key,
        provider_at_utc: Some(value.provider_at_utc),
        received_at_utc: value.received_at_utc,
        transport: Some(RawWebSocketTransport {
            connection_epoch: value.generation,
            message_sequence: value.stream_sequence,
            provider_at: Some(value.provider_at_utc),
            received_at: value.received_at_utc,
        }),
        payload,
    })
}

fn private_asset_stream_observation(
    account_identity: &str,
    value: &PrivateAssetObservation,
) -> PrivateStreamObservation {
    let payload = serde_json::json!({
        "asset_uuid": value.asset_uuid,
        "assets": value.assets.iter().map(|asset| serde_json::json!({
            "currency": asset.currency,
            "balance": asset.balance.to_string(),
            "locked": asset.locked.to_string(),
        })).collect::<Vec<_>>(),
        "provider_asset_at_utc": value.provider_asset_at_utc,
    });
    PrivateStreamObservation {
        account_identity: account_identity.to_owned(),
        generation: value.generation,
        kind: PrivateStreamObservationKind::AssetObserved,
        event_key: format!("asset:{}:{}", value.asset_uuid, value.event_payload_hash),
        provider_at_utc: Some(value.provider_at_utc),
        received_at_utc: value.received_at_utc,
        transport: Some(RawWebSocketTransport {
            connection_epoch: value.generation,
            message_sequence: value.stream_sequence,
            provider_at: Some(value.provider_at_utc),
            received_at: value.received_at_utc,
        }),
        payload,
    }
}

fn account_balance_payload(value: &backcraft_upbit::upbit::client::UpbitAccountBalance) -> Value {
    serde_json::json!({
        "currency": value.currency,
        "balance": value.balance.to_string(),
        "locked": value.locked.to_string(),
        "avg_buy_price": value.avg_buy_price.to_string(),
        "avg_buy_price_modified": value.avg_buy_price_modified,
        "unit_currency": value.unit_currency,
    })
}

fn upbit_order_payload(value: &UpbitOrderDetail) -> Value {
    serde_json::json!({
        "uuid": value.uuid,
        "identifier": value.identifier,
        "side": value.side,
        "ord_type": value.ord_type,
        "price": decimal_value(value.price),
        "state": value.state,
        "market": value.market,
        "created_at": value.created_at,
        "volume": decimal_value(value.volume),
        "remaining_volume": decimal_value(value.remaining_volume),
        "reserved_fee": decimal_value(value.reserved_fee),
        "remaining_fee": decimal_value(value.remaining_fee),
        "paid_fee": decimal_value(value.paid_fee),
        "locked": decimal_value(value.locked),
        "executed_volume": decimal_value(value.executed_volume),
        "trades_count": value.trades_count,
        "trades": value.trades,
    })
}

fn decimal_value(value: Option<Decimal>) -> Value {
    value.map_or(Value::Null, |decimal| Value::String(decimal.to_string()))
}

const fn private_order_state_name(
    state: backcraft_upbit::upbit::realtime::PrivateOrderState,
) -> &'static str {
    match state {
        backcraft_upbit::upbit::realtime::PrivateOrderState::Wait => "wait",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Watch => "watch",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Trade => "trade",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Done => "done",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Cancel => "cancel",
        backcraft_upbit::upbit::realtime::PrivateOrderState::Prevented => "prevented",
    }
}
