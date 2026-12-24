//! The JobRuntime-owned coordinator schedules bounded producer and realtime work.

mod schedule_recovery;

use super::JobService;
use crate::contracts::{
    CandleInterval, CollectionScheduleRecord, CollectionScheduleStatus, JobPayload, JobSubmission,
    LabError, MarketId, PlanRequest, RequestId, RunRequest, ScheduleFireStatus, ScheduleId,
    SuiteCase, SuiteCaseStatus, SuiteId, SuitePhase, SuiteRecord, SuiteStatus, UtcTimestamp,
};
use crate::realtime::PublicMarketSubscription;
use backcraft_engine::scheduling::ScheduleTick;
use backcraft_upbit::upbit::realtime::{
    PrivateAccountEvent, PrivateRealtimeConsumer, PrivateRealtimeError,
};
use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

enum CoordinatorWake {
    Safety,
    MarketData,
    PublicHealth,
    PrivateHealth,
    PrivateEvent(Box<PrivateAccountEvent>),
    PrivateEventClosed,
    PrivateHealthClosed,
}

fn private_event_generation(event: &PrivateAccountEvent) -> u64 {
    match event {
        PrivateAccountEvent::Baseline { baseline, .. } => baseline.generation,
        PrivateAccountEvent::OrderObserved(observation) => observation.generation,
        PrivateAccountEvent::AssetObserved(observation) => observation.generation,
        PrivateAccountEvent::BootstrapComplete { generation, .. } => *generation,
    }
}

fn invalidate_private_generation(
    readiness: &backcraft_upbit::upbit::realtime::PrivateReadinessFence,
    generation: u64,
) -> Result<Option<u64>, LabError> {
    match readiness.invalidate_for_recovery(generation) {
        Ok(next_generation) => Ok(Some(next_generation)),
        // A late readback can outlive the private stream. Its owner already
        // closed admission; there is no active generation left to recover.
        Err(PrivateRealtimeError::StaleGeneration | PrivateRealtimeError::OwnerDisabled) => {
            Ok(None)
        }
        Err(error) => Err(LabError::Internal(format!(
            "private readiness invalidation failed: {error}"
        ))),
    }
}

fn private_recovery_error_is_transient(error: &LabError) -> bool {
    matches!(
        error,
        LabError::NetworkUnavailable(_)
            | LabError::RateLimited(_)
            | LabError::TemporarilyBlocked(_)
            | LabError::BlockedEvidence(_)
            | LabError::OutcomeUnknown(_)
    )
}

fn is_transient_storage_backpressure(error: &LabError) -> bool {
    backcraft_storage::storage::owner::is_command_queue_full(error)
}

fn handle_reconcile_outcome(outcome: Result<(), LabError>) -> Result<(), LabError> {
    match outcome {
        Ok(()) => Ok(()),
        Err(error) if is_transient_storage_backpressure(&error) => {
            tracing::warn!(target: crate::log_target::COORDINATOR, event = "coordinator_reconcile_deferred", error = %error);
            Ok(())
        }
        Err(error) if matches!(error, LabError::StoragePressure(_)) => {
            tracing::warn!(
                target: crate::log_target::COORDINATOR,
                event = "coordinator_storage_pressure_deferred",
                error = %error,
                disposition = "COORDINATOR_CONTINUES_FOR_MAINTENANCE"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn disable_private_lane(
    readiness: &backcraft_upbit::upbit::realtime::PrivateReadinessFence,
    generation: u64,
    failure: backcraft_upbit::upbit::realtime::PrivateRealtimeFailure,
    baseline_sequence: &mut Option<(u64, u64)>,
) {
    readiness.mark_owner_failure(generation, failure);
    *baseline_sequence = None;
}

#[derive(Debug)]
enum Producer {
    Suite(Box<SuiteRecord>),
    Schedule(Box<CollectionScheduleRecord>),
}
impl Producer {
    fn order(&self) -> (UtcTimestamp, u8, &str) {
        match self {
            Self::Suite(record) => (record.next_action_at, 0, record.frozen.id.as_str()),
            Self::Schedule(record) => (record.next_action_at, 1, record.id.as_str()),
        }
    }
}

impl JobService {
    #[expect(
        clippy::too_many_lines,
        reason = "this one wake-select state machine owns the safety cadence and all producer subscriptions"
    )]
    pub(super) async fn coordinate(
        self,
        private_consumer: Option<PrivateRealtimeConsumer>,
    ) -> Result<(), LabError> {
        let mut poll = tokio::time::interval(std::time::Duration::from_secs(1));
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let market_wake = self
            .inner
            .public_market_feed
            .as_ref()
            .map(crate::realtime::PublicMarketFeed::wake);
        let mut public_health = self
            .inner
            .public_market_feed
            .as_ref()
            .map(crate::realtime::PublicMarketFeed::subscribe_health);
        let (mut private_events, mut private_health, private_readiness) =
            private_consumer.map_or((None, None, None), |consumer| {
                (
                    Some(consumer.events),
                    Some(consumer.health),
                    Some(consumer.readiness),
                )
            });
        let mut active_subscriptions = BTreeSet::new();
        let mut private_baseline_sequence = None::<(u64, u64)>;
        loop {
            let wake = tokio::select! {
                () = self.inner.stop.cancelled() => return Ok(()),
                _ = poll.tick() => CoordinatorWake::Safety,
                () = async {
                    match market_wake.as_ref() {
                        Some(signal) => signal.notified().await,
                        None => std::future::pending().await,
                    }
                } => CoordinatorWake::MarketData,
                changed = async {
                    match public_health.as_mut() {
                        Some(health) => health.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    changed.map_err(|_| LabError::Internal("public feed health channel closed".into()))?;
                    CoordinatorWake::PublicHealth
                },
                changed = async {
                    match private_health.as_mut() {
                        Some(health) => health.changed().await,
                        None => std::future::pending().await,
                    }
                } => {
                    match changed {
                        Ok(()) => CoordinatorWake::PrivateHealth,
                        Err(_) => CoordinatorWake::PrivateHealthClosed,
                    }
                },
                event = async {
                    match private_events.as_mut() {
                        Some(events) => events.recv().await,
                        None => std::future::pending().await,
                    }
                } => match event {
                    Some(event) => CoordinatorWake::PrivateEvent(Box::new(event)),
                    None => CoordinatorWake::PrivateEventClosed,
                },
            };
            if !self.inner.admitting.load(Ordering::Acquire) {
                return Ok(());
            }
            match wake {
                CoordinatorWake::PublicHealth | CoordinatorWake::PrivateHealth => {
                    super::realtime_runtime::publish_status_if_changed(&self);
                }
                CoordinatorWake::PrivateEventClosed | CoordinatorWake::PrivateHealthClosed => {
                    if !self.inner.stop.is_cancelled()
                        && let Some(readiness) = private_readiness.as_ref()
                    {
                        let generation = readiness.snapshot().generation;
                        disable_private_lane(
                            readiness,
                            generation,
                            backcraft_upbit::upbit::realtime::PrivateRealtimeFailure::ConsumerClosed,
                            &mut private_baseline_sequence,
                        );
                        private_health = None;
                        super::realtime_runtime::publish_status_if_changed(&self);
                    }
                }
                CoordinatorWake::MarketData | CoordinatorWake::Safety => {
                    self.reconcile_active_sessions_or_defer(&mut active_subscriptions)
                        .await?;
                }
                CoordinatorWake::PrivateEvent(event) => {
                    let Some(readiness) = private_readiness.as_ref() else {
                        return Err(LabError::Internal(
                            "private event arrived without an owned readiness fence".into(),
                        ));
                    };
                    if readiness.snapshot().state
                        == backcraft_upbit::upbit::realtime::PrivateRealtimeState::Error
                    {
                        continue;
                    }
                    self.handle_private_event(
                        *event,
                        readiness,
                        &mut private_baseline_sequence,
                        &mut active_subscriptions,
                    )
                    .await?;
                }
            }
        }
    }

    async fn reconcile_active_sessions_or_defer(
        &self,
        active_subscriptions: &mut BTreeSet<(MarketId, CandleInterval)>,
    ) -> Result<(), LabError> {
        handle_reconcile_outcome(self.reconcile_active_sessions(active_subscriptions).await)
    }

    async fn reconcile_active_sessions(
        &self,
        active_subscriptions: &mut BTreeSet<(MarketId, CandleInterval)>,
    ) -> Result<(), LabError> {
        self.refresh_public_market_subscriptions(active_subscriptions)
            .await?;
        if let Some(feed) = &self.inner.public_market_feed {
            let count = crate::contracts::ProbeCount::try_from(
                backcraft_paper::paper::MAX_PAPER_RECOVERY_BARS,
            )?;
            if let Err(error) = feed
                .reconcile_one_subscription(count, &self.inner.stop)
                .await
            {
                if self.inner.stop.is_cancelled() {
                    return Ok(());
                }
                if matches!(error, LabError::BlockedEvidence(_)) {
                    tracing::debug!(
                        target: crate::log_target::COORDINATOR,
                        reason = %super::research_control::bounded_note(&error),
                        "public subscription input reconciliation awaiting evidence"
                    );
                } else {
                    tracing::warn!(
                        target: crate::log_target::COORDINATOR,
                        reason = %super::research_control::bounded_note(&error),
                        "public subscription input reconciliation deferred"
                    );
                }
            }
        }
        let now = UtcTimestamp::now();
        self.coordinate_once(now).await?;
        // `coordinate_once` just reconciled paper sessions at this `now`.
        self.poll_due_paper_markets(now, true).await;
        Ok(())
    }

    async fn handle_private_event(
        &self,
        event: PrivateAccountEvent,
        readiness: &backcraft_upbit::upbit::realtime::PrivateReadinessController,
        baseline_sequence: &mut Option<(u64, u64)>,
        active_subscriptions: &mut BTreeSet<(MarketId, CandleInterval)>,
    ) -> Result<(), LabError> {
        let generation = private_event_generation(&event);
        if readiness.snapshot().generation != generation {
            return Ok(());
        }
        match self
            .consume_private_stream_event_with_readiness(&event, Some(readiness))
            .await
        {
            Ok(Some(sequence)) => *baseline_sequence = Some((generation, sequence)),
            Ok(None) => {}
            Err(error) => {
                let recovery_generation = invalidate_private_generation(readiness, generation)?;
                *baseline_sequence = None;
                if private_recovery_error_is_transient(&error) {
                    if recovery_generation.is_some() {
                        tracing::warn!(
                            target: crate::log_target::COORDINATOR,
                            event = "private_stream_consumer_recovery_required",
                            error = %error,
                            readiness = "CLOSED_UNTIL_NEW_GENERATION_BASELINE"
                        );
                    }
                } else if let Some(recovery_generation) = recovery_generation {
                    // Without the cause the operator only sees the stream closed.
                    tracing::error!(
                        target: crate::log_target::COORDINATOR,
                        event = "private_lane_disabled",
                        stage = "STREAM_EVENT",
                        error = %error
                    );
                    disable_private_lane(
                        readiness,
                        recovery_generation,
                        backcraft_upbit::upbit::realtime::PrivateRealtimeFailure::Reconciliation,
                        baseline_sequence,
                    );
                }
                super::realtime_runtime::publish_status_if_changed(self);
                return Ok(());
            }
        }
        if let PrivateAccountEvent::BootstrapComplete {
            generation,
            gap_reconciliation_required,
            known_order_readbacks_required,
            closed_order_history_complete,
        } = &event
            && let Err(error) = self
                .complete_private_stream_bootstrap_event(
                    *generation,
                    *gap_reconciliation_required,
                    *known_order_readbacks_required,
                    *closed_order_history_complete,
                    baseline_sequence,
                    readiness,
                )
                .await
        {
            let recovery_generation = invalidate_private_generation(readiness, *generation)?;
            *baseline_sequence = None;
            if private_recovery_error_is_transient(&error) {
                if recovery_generation.is_some() {
                    tracing::warn!(
                        target: crate::log_target::COORDINATOR,
                        event = "private_bootstrap_recovery_required",
                        error = %error,
                        readiness = "CLOSED_UNTIL_NEW_GENERATION_BASELINE"
                    );
                }
            } else if let Some(recovery_generation) = recovery_generation {
                // Without the cause the operator only sees the stream closed.
                tracing::error!(
                    target: crate::log_target::COORDINATOR,
                    event = "private_lane_disabled",
                    stage = "BOOTSTRAP",
                    error = %error
                );
                disable_private_lane(
                    readiness,
                    recovery_generation,
                    backcraft_upbit::upbit::realtime::PrivateRealtimeFailure::Reconciliation,
                    baseline_sequence,
                );
            }
            super::realtime_runtime::publish_status_if_changed(self);
            return Ok(());
        }
        self.reconcile_active_sessions_or_defer(active_subscriptions)
            .await?;
        super::realtime_runtime::publish_status_if_changed(self);
        Ok(())
    }

    async fn complete_private_stream_bootstrap_event(
        &self,
        generation: u64,
        gap_reconciliation_required: bool,
        known_order_readbacks_required: bool,
        closed_order_history_complete: bool,
        baseline_sequence: &mut Option<(u64, u64)>,
        readiness: &backcraft_upbit::upbit::realtime::PrivateReadinessController,
    ) -> Result<(), LabError> {
        let Some((baseline_generation, sequence)) = *baseline_sequence else {
            return Err(LabError::DataCorrupt(
                "private bootstrap completed without its durable baseline".into(),
            ));
        };
        if baseline_generation != generation {
            return Err(LabError::DataCorrupt(
                "private bootstrap generation differs from its baseline".into(),
            ));
        }
        self.complete_private_stream_bootstrap(
            generation,
            gap_reconciliation_required,
            known_order_readbacks_required,
            closed_order_history_complete,
        )
        .await?;
        self.record_private_bootstrap_complete(
            generation,
            sequence,
            gap_reconciliation_required,
            known_order_readbacks_required,
            closed_order_history_complete,
        )
        .await?;
        if readiness.mark_ready(generation) && readiness.record_reconciled(generation) {
            tracing::info!(
                target: crate::log_target::COORDINATOR,
                event = "private_realtime_ready",
                generation,
                sequence,
                gap_reconciliation_required,
                known_order_readbacks_required,
                closed_order_history_complete,
            );
        } else {
            let _ = invalidate_private_generation(readiness, generation)?;
            *baseline_sequence = None;
        }
        Ok(())
    }

    async fn refresh_public_market_subscriptions(
        &self,
        active: &mut BTreeSet<(MarketId, CandleInterval)>,
    ) -> Result<(), LabError> {
        let Some(feed) = &self.inner.public_market_feed else {
            return Ok(());
        };
        let requirements = self
            .inner
            .database
            .call("active_realtime_market_requirements", |store| {
                store.active_realtime_market_requirements()
            })
            .await?;
        if requirements == *active {
            return Ok(());
        }
        feed.replace_subscriptions(
            requirements
                .iter()
                .map(|(market, interval)| PublicMarketSubscription::new(market.clone(), *interval)),
        )?;
        *active = requirements;
        super::realtime_runtime::publish_status_if_changed(self);
        Ok(())
    }

    async fn coordinate_once(&self, now: UtcTimestamp) -> Result<(), LabError> {
        let orderbook_paper_markets = self
            .inner
            .database
            .call("active_orderbook_paper_markets", |store| {
                store.active_orderbook_paper_markets()
            })
            .await?;
        let mut live_paper_books = std::collections::BTreeMap::new();
        for market in &orderbook_paper_markets {
            if let Some(feed) = &self.inner.public_market_feed {
                feed.watch_microstructure_market(market.clone());
            }
            if let Some((book, _)) = self.peek_realtime_orderbook(market) {
                live_paper_books.insert(market.clone(), book);
            }
        }
        let (schedules, reconciled_recovery) = self
            .inner
            .database
            .call("schedule_reconciliation", move |store| {
                for id in store.collection_schedule_reconciliation_candidates(8)? {
                    store.reconcile_collection_schedule(&id, now)?;
                }
                let recovery_ids = store.schedule_recovery_reconciliation_candidates(8)?;
                let reconciled_recovery = !recovery_ids.is_empty();
                for id in recovery_ids {
                    store.reconcile_schedule_recovery(&id, now)?;
                }
                let _ = store.reconcile_running_paper_sessions_with_orderbooks(
                    &[],
                    &live_paper_books,
                    now,
                )?;
                Ok((store.due_collection_schedules(now, 8)?, reconciled_recovery))
            })
            .await?;
        if reconciled_recovery {
            self.inner.wake.notify_one();
        }
        let recoverable = self
            .inner
            .database
            .call("schedule_recovery_candidates", move |store| {
                store.schedule_recovery_candidates(now, 4)
            })
            .await?;
        for record in recoverable {
            self.recover_schedule(record, now).await;
        }
        let suites = self
            .inner
            .database
            .call("suite_reconciliation", move |store| {
                let mut records = Vec::new();
                for id in store.due_suite_ids(now, 8)? {
                    let record = store.reconcile_research_suite(&id, now)?;
                    if record.status == SuiteStatus::Running {
                        records.push(record);
                    }
                }
                Ok(records)
            })
            .await?;
        let mut producers = Vec::with_capacity(schedules.len() + suites.len());
        producers.extend(
            suites
                .into_iter()
                .map(|record| Producer::Suite(Box::new(record))),
        );
        producers.extend(
            schedules
                .into_iter()
                .map(|record| Producer::Schedule(Box::new(record))),
        );
        producers.sort_by(|a, b| a.order().cmp(&b.order()));
        for producer in producers {
            if self.inner.stop.is_cancelled() {
                return Ok(());
            }
            let admitted = match producer {
                Producer::Suite(record) => self.advance_suite_checked(*record, now).await?,
                Producer::Schedule(record) => self.advance_schedule_checked(*record, now).await?,
            };
            if admitted {
                self.inner.wake.notify_one();
                break;
            }
        }
        self.process_due_automation_sessions(now).await
    }

    async fn advance_suite_checked(
        &self,
        record: SuiteRecord,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let id = record.frozen.id.clone();
        let previous = record
            .cases
            .iter()
            .map(|case| (case.id.clone(), case.status, case.attempt_id.clone()))
            .collect::<Vec<_>>();
        match self.advance_suite(record, now).await {
            Ok(admitted) => Ok(admitted),
            Err(error) => {
                if is_transient_storage_backpressure(&error) {
                    tracing::warn!(
                        target: crate::log_target::COORDINATOR,
                        event = "coordinator_suite_advance_deferred",
                        suite_id = %id,
                        error = %error
                    );
                    return Ok(false);
                }
                let key = id.clone();
                let current = self
                    .inner
                    .database
                    .call("suite_error_readback", move |store| {
                        store.get_research_suite(&key)
                    })
                    .await?;
                let Some(current) = current else {
                    return Ok(false);
                };
                if current.status != SuiteStatus::Running {
                    return Ok(false);
                }
                if matches!(error, LabError::Conflict(_))
                    && current.cases.iter().any(|case| {
                        previous
                            .iter()
                            .find(|(key, _, _)| *key == case.id)
                            .is_some_and(|(_, status, attempt)| {
                                *status != case.status || *attempt != case.attempt_id
                            })
                    })
                {
                    return Ok(false);
                }
                if matches!(error, LabError::OutcomeUnknown(_)) {
                    return Err(error);
                }
                let failure = super::failure_record(&error);
                self.admitted("block_research_suite", move |store| {
                    if store
                        .get_research_suite(&id)?
                        .is_some_and(|record| record.status == SuiteStatus::Running)
                    {
                        store.block_research_suite(&id, &failure, now)?;
                    }
                    Ok(())
                })
                .await?;
                Ok(false)
            }
        }
    }

    async fn advance_schedule_checked(
        &self,
        record: CollectionScheduleRecord,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let id = record.id.clone();
        // A conflict is a producer failure only against the record it was
        // computed from. Admission compares the stored record with the read
        // one in its own storage call and admits nothing on a change, so an
        // operator pause still in effect at admission never reaches here as
        // a conflict.
        // A record that moved after a conflict is still a stale read: the
        // next pass re-reads and decides again instead of blocking.
        let read_digest = crate::contracts::ContentHash::of_value(&record)?;
        match self.advance_schedule(record, now).await {
            Ok(admitted) => Ok(admitted),
            Err(error) => {
                if is_transient_storage_backpressure(&error) {
                    tracing::warn!(
                        target: crate::log_target::COORDINATOR,
                        event = "coordinator_schedule_advance_deferred",
                        schedule_id = %id,
                        error = %error
                    );
                    return Ok(false);
                }
                let key = id.clone();
                let current = self
                    .inner
                    .database
                    .call("schedule_error_readback", move |store| {
                        store.get_collection_schedule(&key)
                    })
                    .await?;
                let Some(current) = current else {
                    return Ok(false);
                };
                if current.status != CollectionScheduleStatus::Active {
                    return Ok(false);
                }
                if matches!(error, LabError::Conflict(_))
                    && crate::contracts::ContentHash::of_value(&current)? != read_digest
                {
                    return Ok(false);
                }
                if matches!(error, LabError::OutcomeUnknown(_)) {
                    return Err(error);
                }
                let failure = super::failure_record(&error);
                self.admitted("block_collection_schedule", move |store| {
                    if store
                        .get_collection_schedule(&id)?
                        .is_some_and(|record| record.status == CollectionScheduleStatus::Active)
                    {
                        store.block_collection_schedule(&id, failure, now)?;
                    }
                    Ok(())
                })
                .await?;
                Ok(false)
            }
        }
    }

    async fn advance_suite(
        &self,
        mut record: SuiteRecord,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let suite_id = record.frozen.id.clone();
        if !self
            .commit_pending_fold_selections(&mut record, now)
            .await?
        {
            return Ok(false);
        }
        let id = suite_id.clone();
        let case = self
            .inner
            .database
            .call("next_suite_case", move |store| store.next_suite_case(&id))
            .await?;
        let Some(case) = case else {
            self.defer_suite(suite_id, now).await?;
            return Ok(false);
        };
        let admitted = if case.status == SuiteCaseStatus::RetryPending {
            self.retry_suite_case(&suite_id, &case, now).await?
        } else {
            self.admit_prepared_suite_case(&suite_id, &record, case, now)
                .await?
        };
        if !admitted {
            return Ok(false);
        }
        self.inner.wake.notify_one();
        self.defer_suite(suite_id, now).await?;
        Ok(true)
    }

    async fn commit_pending_fold_selections(
        &self,
        record: &mut SuiteRecord,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let suite_id = record.frozen.id.clone();
        for fold in record.folds.clone() {
            if fold.selection_digest.is_some() {
                continue;
            }
            let selection = record
                .cases
                .iter()
                .filter(|case| {
                    case.fold_index == Some(fold.index) && case.phase == SuitePhase::Selection
                })
                .collect::<Vec<_>>();
            if selection.is_empty()
                || selection.iter().any(|case| {
                    !matches!(
                        case.status,
                        SuiteCaseStatus::Completed | SuiteCaseStatus::Blocked
                    ) || case.run_id.is_none()
                })
            {
                continue;
            }
            let expected_runs = selection
                .iter()
                .map(|case| {
                    case.run_id
                        .clone()
                        .map(|run| (case.id.clone(), run))
                        .ok_or_else(|| {
                            LabError::DataCorrupt("completed selection case has no run".into())
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut offset = 0;
            let mut rows = Vec::new();
            loop {
                let id = suite_id.clone();
                let page = self
                    .inner
                    .database
                    .call("selection_comparisons", move |store| {
                        store.list_suite_comparisons(&id, offset, 100)
                    })
                    .await?;
                rows.extend(
                    page.items
                        .into_iter()
                        .filter(|row| {
                            row.fold_index == Some(fold.index) && row.phase == SuitePhase::Selection
                        })
                        .map(|row| row.comparison),
                );
                if let Some(next) = page.next_offset {
                    offset = next;
                } else {
                    break;
                }
            }
            let outcome = backcraft_research::research::select_winner(record, fold.index, &rows)?;
            let id = suite_id.clone();
            self.admitted("commit_fold_selection", move |store| {
                store.commit_fold_selection(&id, fold.index, &expected_runs, &outcome)
            })
            .await?;
            let id = suite_id.clone();
            *record = self
                .inner
                .database
                .call("selected_suite", move |store| {
                    store.reconcile_research_suite(&id, now)
                })
                .await?;
            if record.status != SuiteStatus::Running {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn retry_suite_case(
        &self,
        suite_id: &SuiteId,
        case: &SuiteCase,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let case_id = case.id.clone();
        match self
            .admitted("retry_suite_case", move |store| {
                store.retry_suite_case(&case_id, now)
            })
            .await
        {
            Ok(_) => Ok(true),
            Err(LabError::CapacityExceeded(_)) => Ok(false),
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let id = suite_id.clone();
                let case_id = case.id.clone();
                let old_pin = case.attempt_id.clone();
                let linked = self
                    .inner
                    .database
                    .call("suite_retry_readback", move |store| {
                        Ok(store.get_research_suite(&id)?.is_some_and(|suite| {
                            suite.cases.iter().any(|case| {
                                case.id == case_id
                                    && case.attempt_id.is_some()
                                    && case.attempt_id != old_pin
                            })
                        }))
                    })
                    .await?;
                if linked { Ok(true) } else { Err(error) }
            }
            Err(error) => Err(error),
        }
    }

    async fn admit_prepared_suite_case(
        &self,
        suite_id: &SuiteId,
        record: &SuiteRecord,
        case: SuiteCase,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        let spec = backcraft_research::research::case_spec(record, &case)?;
        let plan_request_id = RequestId::from_seed(&format!(
            "research-plan:{}",
            crate::contracts::ContentHash::of_value(&spec)?
        ));
        let (plan, causal_digest) = crate::plan_preparation::prepare_with_causal_digest(
            &self.inner.database,
            PlanRequest {
                request_id: plan_request_id,
                spec,
            },
        )
        .await?;
        let request_id = RequestId::from_seed(case.id.as_str());
        let plan_id = plan.id.clone();
        let submission = JobSubmission {
            request_id: request_id.clone(),
            payload: JobPayload::Backtest {
                request: RunRequest {
                    request_id,
                    plan_id: plan.id,
                    input_digest: plan.input_digest,
                    split_at_utc: None,
                },
            },
        };
        let case_id = case.id.clone();
        let result = self
            .admitted("admit_suite_case", move |store| {
                store.admit_prepared_suite_case(
                    &case_id,
                    &plan_id,
                    &causal_digest,
                    &submission,
                    now,
                )
            })
            .await;
        match result {
            Ok(_) => Ok(true),
            Err(LabError::CapacityExceeded(_)) => Ok(false),
            Err(error @ LabError::OutcomeUnknown(_)) => {
                let id = suite_id.clone();
                let case_id = case.id;
                let linked = self
                    .inner
                    .database
                    .call("suite_admission_readback", move |store| {
                        let suite = store.get_research_suite(&id)?.ok_or_else(|| {
                            LabError::DataCorrupt("suite disappeared during readback".into())
                        })?;
                        Ok(suite.cases.iter().any(|candidate| {
                            candidate.id == case_id
                                && candidate.job_id.is_some()
                                && candidate.attempt_id.is_some()
                        }))
                    })
                    .await?;
                if linked { Ok(true) } else { Err(error) }
            }
            Err(error) => Err(error),
        }
    }

    async fn defer_suite(&self, id: SuiteId, now: UtcTimestamp) -> Result<(), LabError> {
        let next = UtcTimestamp(
            now.0
                .checked_add_signed(chrono::Duration::seconds(1))
                .ok_or_else(|| LabError::ResourceLimit("suite tick overflow".into()))?,
        );
        self.inner
            .database
            .call("defer_suite", move |store| {
                store.defer_research_suite(&id, next)
            })
            .await?;
        Ok(())
    }

    async fn advance_schedule(
        &self,
        record: CollectionScheduleRecord,
        now: UtcTimestamp,
    ) -> Result<bool, LabError> {
        if record.status != CollectionScheduleStatus::Active {
            return Ok(false);
        }
        if record.in_flight.as_ref().is_some_and(|fire| {
            fire.status == ScheduleFireStatus::RetryWait
                && fire.retry_at.is_some_and(|at| at <= now)
        }) {
            let id = record.id.clone();
            let old_fire = record.in_flight.clone();
            match self
                .admit_if_unchanged("retry_schedule_fire", &record, move |store| {
                    store.retry_collection_schedule_fire(&id, now)
                })
                .await
            {
                Ok(Some(_)) => return Ok(true),
                Ok(None) | Err(LabError::CapacityExceeded(_)) => return Ok(false),
                Err(error @ LabError::OutcomeUnknown(_)) => {
                    let old = old_fire
                        .ok_or_else(|| LabError::DataCorrupt("retry fire disappeared".into()))?;
                    let job_id = old
                        .job_id
                        .ok_or_else(|| LabError::DataCorrupt("retry fire has no job".into()))?;
                    let linked = self
                        .inner
                        .database
                        .call("schedule_retry_readback", move |store| {
                            Ok(store.get_job(&job_id)?.is_some_and(|job| {
                                job.attempts.last().is_some_and(|attempt| {
                                    Some(&attempt.id) != old.attempt_id.as_ref()
                                })
                            }))
                        })
                        .await?;
                    if linked {
                        return Ok(true);
                    }
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
        match backcraft_engine::scheduling::schedule_tick(&record, now)? {
            ScheduleTick::NotDue => Ok(false),
            ScheduleTick::NoNewBoundary { check_again_at } => {
                let id = record.id;
                self.inner
                    .database
                    .call("defer_schedule", move |store| {
                        store.defer_collection_schedule(&id, check_again_at)
                    })
                    .await?;
                Ok(false)
            }
            ScheduleTick::Admit {
                boundary,
                submission,
            } => {
                let id = record.id.clone();
                let result = self
                    .admit_if_unchanged("admit_schedule_fire", &record, move |store| {
                        store.admit_collection_schedule_fire(&id, boundary, submission, now)
                    })
                    .await;
                match result {
                    Ok(Some(_)) => Ok(true),
                    Ok(None) | Err(LabError::CapacityExceeded(_)) => Ok(false),
                    Err(error @ LabError::OutcomeUnknown(_)) => {
                        let id: ScheduleId = record.id;
                        let linked = self
                            .inner
                            .database
                            .call("schedule_admission_readback", move |store| {
                                let schedule =
                                    store.get_collection_schedule(&id)?.ok_or_else(|| {
                                        LabError::DataCorrupt(
                                            "schedule disappeared during readback".into(),
                                        )
                                    })?;
                                Ok(schedule.in_flight.is_some_and(|fire| {
                                    fire.boundary == boundary && fire.job_id.is_some()
                                }))
                            })
                            .await?;
                        if linked { Ok(true) } else { Err(error) }
                    }
                    Err(error) => Err(error),
                }
            }
        }
    }

    /// Run a schedule admission only while the stored schedule is still the
    /// `record` the pass decided from; otherwise admit nothing (`None`). The
    /// comparison runs in the admission's own storage call, so the admission
    /// acts only on a stored record byte-identical to the one read: a pause
    /// still in effect there admits nothing, even if a resume later restores
    /// the record. A pause and resume that both finish before that call and
    /// restore the record are not seen, and the fire is admitted against the
    /// same ACTIVE record the pass decided from.
    async fn admit_if_unchanged<T, F>(
        &self,
        operation: &'static str,
        record: &CollectionScheduleRecord,
        work: F,
    ) -> Result<Option<T>, LabError>
    where
        T: Send + 'static,
        F: FnOnce(&mut backcraft_storage::storage::Store) -> Result<T, LabError> + Send + 'static,
    {
        let id = record.id.clone();
        let read_digest = crate::contracts::ContentHash::of_value(record)?;
        self.admitted(operation, move |store| {
            let unchanged = match store.get_collection_schedule(&id)? {
                Some(current) => crate::contracts::ContentHash::of_value(&current)? == read_digest,
                None => false,
            };
            if unchanged {
                work(store).map(Some)
            } else {
                Ok(None)
            }
        })
        .await
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod backpressure_tests {
    use super::{handle_reconcile_outcome, is_transient_storage_backpressure};
    use crate::contracts::{
        AssetQuantity, BasisPoints, CandleInterval, CausalExecutionPolicy,
        CollectionScheduleRequest, CollectionScheduleStatus, CostPolicy, CostSweep, DatasetId,
        ExecutionPolicy, LabError, MarketId, MarketRuleSnapshot, PriceKrw, QuoteAmount,
        ReportClock, RequestId, ResearchDesign, ResearchSuiteRequest, RuleProvenance,
        RuleSnapshotId, ScheduleRetryPolicy, SuiteStatus, TerminalPolicy, TickBand, UtcRange,
        UtcTimestamp, Weight,
    };
    use crate::jobs::JobRuntime;
    use backcraft_market::market_data::UpbitClient;
    use backcraft_storage::storage::owner::DatabaseOwner;
    use rust_decimal::Decimal;

    #[test]
    fn transient_storage_backpressure_matches_only_queue_full_resource_limit() {
        assert!(is_transient_storage_backpressure(&LabError::ResourceLimit(
            "storage command queue is full".into(),
        )));
        assert!(!is_transient_storage_backpressure(
            &LabError::ResourceLimit("job runner admission closed".into(),)
        ));
        assert!(!is_transient_storage_backpressure(
            &LabError::CapacityExceeded("queued job limit is 8".into(),)
        ));
        assert!(!is_transient_storage_backpressure(
            &LabError::OutcomeUnknown("lost reply".into(),)
        ));
    }

    #[test]
    fn storage_pressure_defers_non_fatally_while_fatal_errors_propagate() {
        assert!(
            handle_reconcile_outcome(Err(LabError::StoragePressure(
                "DB_STORAGE_PRESSURE utilization=97%".into(),
            )))
            .is_ok()
        );
        assert!(
            handle_reconcile_outcome(Err(LabError::StoragePressure(
                "WAL_STORAGE_PRESSURE checkpoint required".into(),
            )))
            .is_ok()
        );
        assert!(
            handle_reconcile_outcome(Err(LabError::ResourceLimit(
                "storage command queue is full".into(),
            )))
            .is_ok()
        );
        assert!(matches!(
            handle_reconcile_outcome(Err(LabError::DataCorrupt("corrupt ledger".into()))),
            Err(LabError::DataCorrupt(_))
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    #[expect(
        clippy::too_many_lines,
        reason = "one isolated test saturates the 32-slot storage queue and proves coordinator, suite, and schedule survive without blocking"
    )]
    async fn storage_queue_backpressure_defers_without_stopping_coordinator_or_blocking_producers()
    -> Result<(), Box<dyn std::error::Error>> {
        static TEMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "sky-backcraft-coord-backpressure-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&root)?;
        let result: Result<(), Box<dyn std::error::Error>> = Box::pin(async {
            let owner = DatabaseOwner::open(root.clone())?;
            let database = owner.handle();

            let created_at = UtcTimestamp::now();
            let future_at = UtcTimestamp(created_at.0 + chrono::Duration::seconds(600));
            let schedule_request = CollectionScheduleRequest {
                request_id: RequestId::new("bp-schedule")?,
                markets: vec![MarketId::parse_upbit("KRW-BTC")?],
                interval: CandleInterval::H1,
                lookback_bars: 2,
                cadence_seconds: 3_600,
                freshness_policy: None,
                retry: ScheduleRetryPolicy {
                    max_retries: 1,
                    backoff_seconds: 60,
                },
            };
            let frozen_schedule =
                backcraft_engine::scheduling::create_schedule(schedule_request, created_at)?;
            let schedule_id = frozen_schedule.id.clone();

            let zero = BasisPoints::new(Decimal::ZERO)?;
            let range = UtcRange::new(
                UtcTimestamp::parse_rfc3339("2024-01-01T02:00:00Z")?,
                UtcTimestamp::parse_rfc3339("2024-01-01T08:00:00Z")?,
            )?;
            let policy = database
                .call("bp_rules_policy", move |store| {
                    Ok(store
                        .write_policy(
                            &crate::contracts::PolicyWrite::Create {
                                request_id: RequestId::new("bp-rules-policy")?,
                                definition:
                                    backcraft_engine::engine::test_support::always_long_policy(
                                        "bp-rules-policy",
                                    )
                                    .definition,
                            },
                            created_at,
                        )?
                        .snapshot
                        .reference)
                })
                .await?;
            let policy_for_freeze = policy.clone();
            let policy_snapshot = database
                .call("bp_load_policy_snapshot", move |store| {
                    store
                        .load_policy_revision(&policy_for_freeze)?
                        .map(|policy| policy.snapshot)
                        .ok_or_else(|| LabError::DataCorrupt("policy snapshot missing".into()))
                })
                .await?;
            let suite_request = ResearchSuiteRequest {
                request_id: RequestId::new("bp-suite")?,
                template: crate::contracts::ExperimentSpec {
                    schema_version: "3.0".into(),
                    dataset_ids: vec![DatasetId::new("bp-dataset")?],
                    markets: vec![MarketId::parse_upbit("KRW-BTC")?],
                    range,
                    policy_selections: vec![policy],
                    causal_execution: Some(CausalExecutionPolicy::DeclaredPolicyWarmup),
                    capital_mode: None,
                    decision_interval: CandleInterval::H1,
                    execution_resolution: CandleInterval::H1,
                    latency_ms: 0,
                    initial_cash: QuoteAmount::new(Decimal::from(1_000_000))?,
                    costs: CostPolicy {
                        buy_fee_bps: zero,
                        sell_fee_bps: zero,
                        maker_fee_bps: zero,
                        half_spread_bps: zero,
                        slippage_bps: zero,
                        impact_bps: zero,
                        assumption_label: "zero synthetic costs".into(),
                        dynamic: None,
                    },
                    execution: ExecutionPolicy::NextBarOpen {
                        participation_cap: Weight::new(Decimal::ONE)?,
                    },
                    protection: None,
                    market_rules: MarketRuleSnapshot {
                        id: RuleSnapshotId::new("bp-rules")?,
                        provenance: RuleProvenance::ExplicitScenario,
                        valid_range: range,
                        observed_at: range.start(),
                        source_refs: vec!["synthetic".into()],
                        assumption_label: "synthetic".into(),
                        min_notional: QuoteAmount::new(Decimal::ONE)?,
                        quantity_step: AssetQuantity::new(Decimal::new(1, 4))?,
                        ticks: vec![TickBand {
                            lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                            tick: PriceKrw::new(Decimal::ONE)?,
                        }],
                        fee_schedule: None,
                        trading_state: None,
                        maintenance_windows: Vec::new(),
                    },
                    market_rules_history: Vec::new(),
                    terminal_policy: TerminalPolicy::MarkToMarket,
                    report_clock: ReportClock {
                        timezone: "UTC".into(),
                        min_annualization_days: 1,
                        risk_free_annual: 0.0,
                    },
                    seed: 1,
                },
                design: ResearchDesign::WalkForward {
                    selection_bars: 2,
                    evaluation_bars: 2,
                    step_bars: 2,
                    embargo_bars: 0,
                },
                cost_sweep: CostSweep {
                    fee_bps: vec![zero],
                    slippage_bps: vec![zero],
                },
            };
            let frozen_suite =
                backcraft_research::research::freeze(suite_request, vec![policy_snapshot])?;
            let suite_cases = backcraft_research::research::initial_cases(&frozen_suite)?;
            let suite_id = frozen_suite.id.clone();

            let sched_id_for_defer = schedule_id.clone();
            let suite_id_for_defer = suite_id.clone();
            let (schedule_record, suite_record) = database
                .call("bp_seed_producers", move |store| {
                    let schedule = store.create_collection_schedule(&frozen_schedule)?;
                    let suite =
                        store.create_research_suite(&frozen_suite, &suite_cases, created_at)?;
                    store.defer_collection_schedule(&sched_id_for_defer, future_at)?;
                    store.defer_research_suite(&suite_id_for_defer, future_at)?;
                    Ok((schedule, suite))
                })
                .await?;

            let runtime = JobRuntime::start(
                database.clone(),
                UpbitClient::synthetic_local("http://127.0.0.1:1")?,
                root.clone(),
                None,
            )
            .await?;
            let service = runtime.service();

            // Block the single storage owner thread and fill the 32-slot channel.
            let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let db_hold = database.clone();
            let hold_task = tokio::spawn(async move {
                db_hold
                    .call("bp_hold_storage_owner", move |_store| {
                        let _sent = entered_tx.send(());
                        let _received = release_rx.recv();
                        Ok(())
                    })
                    .await
            });
            tokio::task::spawn_blocking(move || entered_rx.recv()).await??;

            let queue_full = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let full_notify = std::sync::Arc::new(tokio::sync::Notify::new());
            let mut filler_tasks = Vec::with_capacity(40);
            for _ in 0..40 {
                let db = database.clone();
                let queue_full = queue_full.clone();
                let full_notify = full_notify.clone();
                filler_tasks.push(tokio::spawn(async move {
                    let result = db.call("bp_fill_slot", |_store| Ok(())).await;
                    if let Err(ref error) = result
                        && is_transient_storage_backpressure(error)
                    {
                        queue_full.store(true, std::sync::atomic::Ordering::Release);
                        full_notify.notify_waiters();
                    }
                    result
                }));
            }
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let notified = full_notify.notified();
                    if queue_full.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    notified.await;
                }
            })
            .await?;

            // Trigger coordinator wake while queue is full, and invoke advance_*_checked.
            service.inner.wake.notify_one();
            assert!(
                !service
                    .advance_schedule_checked(schedule_record, future_at)
                    .await
                    .map_err(|err| format!("advance_schedule_checked failed: {err}"))?
            );
            assert!(
                !service
                    .advance_suite_checked(suite_record, future_at)
                    .await
                    .map_err(|err| format!("advance_suite_checked failed: {err}"))?
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;

            // Release the storage owner and drain all queued slots.
            let _sent = release_tx.send(());
            hold_task.await??;
            for task in filler_tasks {
                match task.await? {
                    Ok(()) => {}
                    Err(err) if is_transient_storage_backpressure(&err) => {}
                    Err(err) => return Err(err.into()),
                }
            }

            // Both producers remain active/running with no failure recorded, and runtime stays alive.
            let sched_check = schedule_id.clone();
            let suite_check = suite_id.clone();
            let (schedule_after, suite_after) = database
                .call("bp_verify_producers_unblocked", move |store| {
                    Ok((
                        store
                            .get_collection_schedule(&sched_check)?
                            .ok_or_else(|| LabError::DataCorrupt("schedule disappeared".into()))?,
                        store
                            .get_research_suite(&suite_check)?
                            .ok_or_else(|| LabError::DataCorrupt("suite disappeared".into()))?,
                    ))
                })
                .await?;
            assert_eq!(schedule_after.status, CollectionScheduleStatus::Active);
            assert!(schedule_after.failure.is_none());
            assert_eq!(suite_after.status, SuiteStatus::Running);
            assert!(suite_after.failure.is_none());

            runtime.shutdown().await?;
            owner.shutdown()?;
            Ok(())
        })
        .await;
        let _ignored = std::fs::remove_dir_all(&root);
        result
    }
}
