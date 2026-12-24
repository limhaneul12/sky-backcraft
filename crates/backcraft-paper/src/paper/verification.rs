//! Independent verification of persisted paper-session accounting facts.
//!
//! This module folds saved typed events. It does not execute the policy,
//! evaluator, execution planner, or engine account transition methods.

use std::collections::{BTreeMap, BTreeSet};

use rust_decimal::Decimal;

use backcraft_contracts::{
    AccountMark, CandleInterval, CandleObservation, ContentHash, EventContext, FillId, FillRecord,
    MarketId, ObservationId, OrderId, OrderRecord, OrderStatus, PaperEventKind,
    PaperProviderRecoveryPhase, PaperSessionEvent, PaperSessionView, PaperVerification,
    PaperVerificationStatus, Side, SignalId, SignalRecord, SimulatedOrderType, UtcTimestamp,
    VerifiedProviderCoverage, observation_digest,
};

use super::PaperMarketCheckpoint;

mod event_shape;
mod facts;
mod projections;
mod protection;
mod provider_recovery;
mod replay;

use facts::collect_market_facts;
use projections::verify_market_projections;
use protection::verify_market_protection;
use provider_recovery::verify_provider_recovery_history;
use replay::replay_market_facts;

pub const MAX_PAPER_SESSION_VERIFICATION_EVENTS: usize = 20_000;
pub const MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS: usize = 40_000;
pub const MAX_PAPER_SESSION_VERIFICATION_EVENT_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_PAPER_SESSION_VERIFICATION_OBSERVATION_BYTES: usize = 128 * 1024 * 1024;
pub const MAX_PAPER_SESSION_VERIFICATION_JSON_BYTES: usize = 512 * 1024 * 1024;
const MAX_FINDINGS: usize = 8;
const VERIFICATION_SCOPE: &str = "SCOPE=ACCOUNTING+EVENT+REFERENCES+FACT_IDEMPOTENCE; NOT_VERIFIED=STRATEGY_LOGIC,PROVIDER_FIRST_SEEN,DYNAMIC_COST_PROVENANCE,BENCHMARK_ACCOUNTING,EVENT_HASH_CHAIN,REQUEST_RECEIPT_REPLAY,EPISODE_ANALYTICS";

// These tuples retain the SQL row metadata needed for parity checks. They are
// storage rows, not duplicate/normalized versions of the persisted DTOs.
pub struct StoredEventRow {
    pub sql_sequence: i64,
    pub sql_market: Option<String>,
    pub sql_kind: String,
    pub event: PaperSessionEvent,
}
pub type StoredCheckpointRow = (String, i64, PaperMarketCheckpoint);
pub(crate) type StoredSessionRow = (i64, i64);

#[must_use]
pub fn unavailable_paper_verification(
    session: &PaperSessionView,
    code: &'static str,
) -> BTreeMap<MarketId, PaperVerification> {
    let findings = Findings {
        unavailable: vec![code],
        ..Findings::default()
    };
    all_markets_with(session, &findings)
}

#[must_use]
pub fn failed_paper_verification(
    session: &PaperSessionView,
    code: &'static str,
) -> BTreeMap<MarketId, PaperVerification> {
    let findings = Findings {
        failed: vec![code],
        ..Findings::default()
    };
    all_markets_with(session, &findings)
}

#[must_use]
pub fn verification_observation_ids(
    event_rows: &[StoredEventRow],
    checkpoint_rows: &[StoredCheckpointRow],
) -> BTreeSet<ObservationId> {
    let mut ids = BTreeSet::new();
    for row in event_rows {
        let event = &row.event;
        if let Some(candle) = &event.candle {
            ids.insert(candle.observation_id.clone());
        }
        for signal in &event.signals {
            ids.extend(signal.source_bar_ids.iter().cloned());
        }
        for fill in &event.fills {
            ids.insert(fill.source_bar_id.clone());
            ids.insert(fill.liquidity_source_bar_id.clone());
        }
        for mark in &event.account_marks {
            ids.insert(mark.source_bar_id.clone());
        }
    }
    for (_, _, checkpoint) in checkpoint_rows {
        if let Some(mark) = &checkpoint.initial_mark {
            ids.insert(mark.source_bar_id.clone());
        }
        if let Some(mark) = &checkpoint.latest_mark {
            ids.insert(mark.source_bar_id.clone());
        }
        if let Some(bar) = &checkpoint.prior_execution_bar {
            ids.insert(bar.id.clone());
        }
        if let Some(bar) = &checkpoint.prior_passive_liquidity_bar {
            ids.insert(bar.id.clone());
        }
    }
    ids
}

#[derive(Default)]
struct Findings {
    failed: Vec<&'static str>,
    unavailable: Vec<&'static str>,
}

impl Findings {
    fn fail(&mut self, code: &'static str) {
        if self.failed.len() < MAX_FINDINGS && !self.failed.contains(&code) {
            self.failed.push(code);
        }
    }

    fn unavailable(&mut self, code: &'static str) {
        if self.unavailable.len() < MAX_FINDINGS && !self.unavailable.contains(&code) {
            self.unavailable.push(code);
        }
    }

    fn merge(&mut self, other: Findings) {
        for code in other.failed {
            self.fail(code);
        }
        for code in other.unavailable {
            self.unavailable(code);
        }
    }

    fn into_verification(self) -> PaperVerification {
        let (status, reason) = if !self.failed.is_empty() {
            (
                PaperVerificationStatus::Fail,
                format!(
                    "PAPER_INDEPENDENT_VERIFICATION_FAIL[{}]; {VERIFICATION_SCOPE}",
                    self.failed.join(",")
                ),
            )
        } else if !self.unavailable.is_empty() {
            (
                PaperVerificationStatus::NotAvailable,
                format!(
                    "PAPER_INDEPENDENT_VERIFICATION_NOT_AVAILABLE[{}]; {VERIFICATION_SCOPE}",
                    self.unavailable.join(",")
                ),
            )
        } else {
            (
                PaperVerificationStatus::Pass,
                "PAPER_INDEPENDENT_VERIFICATION_PASS; VERIFIED=ACCOUNTING+EVENT+REFERENCES+FACT_IDEMPOTENCE; NOT_VERIFIED=STRATEGY_LOGIC,PROVIDER_FIRST_SEEN,DYNAMIC_COST_PROVENANCE,BENCHMARK_ACCOUNTING,EVENT_HASH_CHAIN,REQUEST_RECEIPT_REPLAY,EPISODE_ANALYTICS"
                    .into(),
            )
        };
        PaperVerification { status, reason }
    }
}

pub fn verify_paper_session(
    session: &PaperSessionView,
    session_row: StoredSessionRow,
    event_rows: &[StoredEventRow],
    checkpoint_rows: &[StoredCheckpointRow],
    observations: &BTreeMap<ObservationId, CandleObservation>,
    provider_coverage: &VerifiedProviderCoverage,
) -> BTreeMap<MarketId, PaperVerification> {
    if event_rows.len() > MAX_PAPER_SESSION_VERIFICATION_EVENTS {
        let findings = Findings {
            unavailable: vec!["EVENT_HISTORY_OVER_20000"],
            ..Findings::default()
        };
        return all_markets_with(session, &findings);
    }
    if observations.len() > MAX_PAPER_SESSION_VERIFICATION_OBSERVATIONS {
        let findings = Findings {
            unavailable: vec!["OBSERVATION_REFERENCES_OVER_40000"],
            ..Findings::default()
        };
        return all_markets_with(session, &findings);
    }

    let mut global = Findings::default();
    if session.mode != backcraft_contracts::PaperSessionMode::Simulated {
        global.fail("SESSION_MODE");
    }
    if u64::try_from(session_row.0).ok() != Some(session.sequence)
        || u64::try_from(session_row.1).ok() != Some(session.event_count)
    {
        global.fail("SESSION_SQL_JSON_SEQUENCE_OR_COUNT");
    }
    let mut snapshot_markets = BTreeSet::new();
    for snapshot in &session.markets {
        if !snapshot_markets.insert(snapshot.market.clone()) {
            global.fail("DUPLICATE_MARKET_SNAPSHOT");
        }
    }
    if session.markets.is_empty() {
        return BTreeMap::new();
    }

    for (index, row) in event_rows.iter().enumerate() {
        let event = &row.event;
        let expected = i64::try_from(index + 1).unwrap_or(i64::MAX);
        if row.sql_sequence != expected || event.sequence != u64::try_from(expected).unwrap_or(0) {
            global.fail("EVENT_SQL_JSON_SEQUENCE");
        }
        if row.sql_market.as_deref() != event.market.as_ref().map(MarketId::code).as_deref()
            || row.sql_kind != event_kind_text(event.kind)
        {
            global.fail("EVENT_SQL_JSON_METADATA");
        }
        if let Some(event_market) = &event.market
            && !snapshot_markets.contains(event_market)
        {
            global.fail("EVENT_FOR_UNKNOWN_MARKET");
        }
        if event_context_market_mismatch(event) {
            global.fail("EVENT_CONTEXT_MARKET");
        }
    }
    let last_sequence = event_rows.last().map_or(0, |row| row.event.sequence);
    if session.sequence != last_sequence
        || session.event_count != u64::try_from(event_rows.len()).unwrap_or(u64::MAX)
    {
        global.fail("SESSION_EVENT_SEQUENCE_OR_COUNT");
    }

    let mut checkpoint_by_market = BTreeMap::new();
    for (row_market, row_sequence, checkpoint) in checkpoint_rows {
        if checkpoint.session_id != session.session_id
            || row_market != &checkpoint.market.code()
            || u64::try_from(*row_sequence).ok() != Some(session.sequence)
            || checkpoint.policy_ref != session.policy_ref
        {
            global.fail("CHECKPOINT_ROW_IDENTITY_OR_SEQUENCE");
        }
        if checkpoint_by_market
            .insert(checkpoint.market.clone(), checkpoint)
            .is_some()
        {
            global.fail("DUPLICATE_CHECKPOINT_MARKET");
        }
    }
    if checkpoint_by_market.len() != session.markets.len() {
        global.fail("CHECKPOINT_MARKET_COUNT");
    }

    verify_provider_recovery_history(
        session,
        event_rows,
        &checkpoint_by_market,
        provider_coverage,
        &mut global,
    );

    let validated_observations = prevalidate_observations(observations);
    verify_market_snapshots(
        session,
        &checkpoint_by_market,
        event_rows,
        &validated_observations,
        provider_coverage,
        &global,
    )
}

#[derive(Clone, Copy)]
struct ValidatedObservation<'a> {
    observation: &'a CandleObservation,
    digest_serializable: bool,
    id_and_digest_valid: bool,
    boundary_valid: bool,
}

type ValidatedObservations<'a> = BTreeMap<ObservationId, ValidatedObservation<'a>>;

fn prevalidate_observations(
    observations: &BTreeMap<ObservationId, CandleObservation>,
) -> ValidatedObservations<'_> {
    observations
        .iter()
        .map(|(key, observation)| {
            let (digest_serializable, id_and_digest_valid) =
                match observation_digest(&observation.candle) {
                    Ok(digest) => (
                        true,
                        &observation.id == key
                            && observation.id == ObservationId::from_seed(digest.as_str())
                            && observation.content_digest == digest,
                    ),
                    Err(_) => (false, false),
                };
            let interval = observation.candle.interval;
            let expected_close = observation
                .candle
                .open_time_utc
                .0
                .checked_add_signed(interval.duration())
                .map(UtcTimestamp);
            let boundary_valid = expected_close == Some(observation.candle.close_time_utc)
                && backcraft_engine::scheduling::latest_completed_boundary(
                    observation.candle.close_time_utc,
                    interval,
                )
                .ok()
                    == Some(observation.candle.close_time_utc);
            (
                key.clone(),
                ValidatedObservation {
                    observation,
                    digest_serializable,
                    id_and_digest_valid,
                    boundary_valid,
                },
            )
        })
        .collect()
}

fn verify_market_snapshots(
    session: &PaperSessionView,
    checkpoint_by_market: &BTreeMap<MarketId, &PaperMarketCheckpoint>,
    event_rows: &[StoredEventRow],
    observations: &ValidatedObservations<'_>,
    provider_coverage: &VerifiedProviderCoverage,
    global: &Findings,
) -> BTreeMap<MarketId, PaperVerification> {
    let mut results = BTreeMap::new();
    for snapshot in &session.markets {
        let mut findings = Findings::default();
        findings.merge(Findings {
            failed: global.failed.clone(),
            unavailable: global.unavailable.clone(),
        });
        let Some(checkpoint) = checkpoint_by_market.get(&snapshot.market).copied() else {
            findings.fail("CHECKPOINT_MISSING");
            results.insert(snapshot.market.clone(), findings.into_verification());
            continue;
        };
        verify_market(
            session,
            snapshot,
            checkpoint,
            event_rows,
            observations,
            provider_coverage,
            &mut findings,
        );
        results.insert(snapshot.market.clone(), findings.into_verification());
    }
    results
}

fn all_markets_with(
    session: &PaperSessionView,
    findings: &Findings,
) -> BTreeMap<MarketId, PaperVerification> {
    session
        .markets
        .iter()
        .map(|snapshot| {
            let mut per_market = Findings::default();
            per_market.merge(Findings {
                failed: findings.failed.clone(),
                unavailable: findings.unavailable.clone(),
            });
            (snapshot.market.clone(), per_market.into_verification())
        })
        .collect()
}

fn event_context_market_mismatch(event: &PaperSessionEvent) -> bool {
    let Some(event_market) = event.market.as_ref() else {
        return false;
    };
    event
        .signals
        .iter()
        .map(|fact| &fact.context.market)
        .chain(event.orders.iter().map(|fact| &fact.context.market))
        .chain(event.order_events.iter().map(|fact| &fact.context.market))
        .chain(event.fills.iter().map(|fact| &fact.context.market))
        .chain(event.account_marks.iter().map(|fact| &fact.context.market))
        .any(|market| market != event_market)
        || event
            .episodes
            .iter()
            .any(|episode| &episode.market != event_market)
}

fn event_kind_text(kind: PaperEventKind) -> &'static str {
    match kind {
        PaperEventKind::CandleProcessed => "CANDLE_PROCESSED",
        PaperEventKind::DecisionDeferred => "DECISION_DEFERRED",
        PaperEventKind::Pause => "PAUSE",
        PaperEventKind::Resume => "RESUME",
        PaperEventKind::Stop => "STOP",
        PaperEventKind::RecoveryRequired => "RECOVERY_REQUIRED",
        PaperEventKind::ProviderRecovery => "PROVIDER_RECOVERY",
    }
}

fn provider_recovery_target_valid(
    target: UtcTimestamp,
    previous: Option<UtcTimestamp>,
    interval: CandleInterval,
    processed_at: UtcTimestamp,
) -> bool {
    target <= processed_at
        && previous.is_none_or(|previous| target >= previous)
        && backcraft_engine::scheduling::latest_completed_boundary(target, interval).ok()
            == Some(target)
}

fn verify_market(
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    event_rows: &[StoredEventRow],
    observations: &ValidatedObservations<'_>,
    provider_coverage: &VerifiedProviderCoverage,
    findings: &mut Findings,
) {
    verify_checkpoint_identity(session, snapshot, checkpoint, findings);
    let mut facts = collect_market_facts(
        session,
        snapshot,
        checkpoint,
        event_rows,
        observations,
        provider_coverage,
        findings,
    );
    let replay = replay_market_facts(snapshot, checkpoint, observations, &mut facts, findings);
    verify_market_protection(snapshot, checkpoint, event_rows, observations, findings);
    verify_market_projections(session, snapshot, checkpoint, &facts, &replay, findings);
}

fn verify_checkpoint_identity(
    session: &PaperSessionView,
    snapshot: &backcraft_contracts::PaperMarketSnapshot,
    checkpoint: &PaperMarketCheckpoint,
    findings: &mut Findings,
) {
    if checkpoint.market != snapshot.market
        || checkpoint.model_id != snapshot.model_id
        || checkpoint.initial_cash != snapshot.initial_cash
        || checkpoint.plan.spec.decision_interval != session.decision_interval
        || checkpoint.plan.spec.execution_resolution != session.execution_resolution
        || checkpoint.engine_state.model_id != snapshot.model_id
        || checkpoint.engine_state.market != snapshot.market
    {
        findings.fail("CHECKPOINT_IMMUTABLE_IDENTITY");
    }
    if checkpoint
        .verify_integrity(
            &session.session_id,
            &snapshot.market,
            &session.policy_ref,
            snapshot.initial_cash,
        )
        .is_err()
    {
        findings.fail("CHECKPOINT_INTEGRITY");
    }
    let frozen_policy_matches = checkpoint
        .plan
        .policy_revisions
        .iter()
        .find(|revision| revision.reference == session.policy_ref)
        .is_some_and(|revision| {
            ContentHash::of_value(&revision.definition)
                .is_ok_and(|digest| digest == session.policy_ref.definition_digest)
        });
    if !checkpoint
        .plan
        .spec
        .policy_selections
        .contains(&session.policy_ref)
        || !frozen_policy_matches
    {
        findings.fail("FROZEN_POLICY_IDENTITY");
    }
    if checkpoint.costs != checkpoint.plan.spec.costs {
        findings.fail("FROZEN_COST_POLICY");
    }
    if checkpoint.plan.spec.protection != session.protection {
        findings.fail("PROTECTION_CONFIG_MISMATCH");
    }
    let expected_run_id = format!("run-{}", session.session_id.as_str());
    if checkpoint.engine_state.run_id.as_str() != expected_run_id
        || checkpoint.engine_state.record_count() != 0
        || !checkpoint.engine_state.signals().is_empty()
        || !checkpoint.engine_state.orders().is_empty()
        || !checkpoint.engine_state.order_events.is_empty()
        || !checkpoint.engine_state.fills.is_empty()
        || !checkpoint.engine_state.marks().is_empty()
        || !checkpoint.engine_state.episodes.is_empty()
    {
        findings.fail("CHECKPOINT_UNDRAINED_OR_RUN_ID");
    }
}

#[derive(Default)]
struct CandleSequence {
    seen_close_ids: BTreeSet<(UtcTimestamp, ObservationId)>,
    last_processed_close: Option<UtcTimestamp>,
    last_processed_digest: Option<ContentHash>,
}

#[derive(Default)]
struct MarketFacts<'a> {
    facts: Vec<Fact<'a>>,
    signal_by_id: BTreeMap<SignalId, &'a SignalRecord>,
    fill_ids: BTreeSet<FillId>,
    fill_by_mark_sequence: BTreeMap<u64, &'a FillRecord>,
    order_projections: Vec<&'a OrderRecord>,
    candle_sequence: CandleSequence,
    processed_event_count: u64,
    signal_count: u64,
    last_source_event_at: Option<UtcTimestamp>,
}

fn created_order_parent_is_causal(
    order: &OrderRecord,
    signals: &BTreeMap<SignalId, &SignalRecord>,
) -> bool {
    signals.get(&order.parent_signal_id).is_some_and(|signal| {
        signal.context.market == order.context.market
            && signal.context.event_seq < order.context.event_seq
    })
}

fn passive_fill_matches_limit(
    order_type: SimulatedOrderType,
    order_side: Side,
    requested_price: Option<backcraft_contracts::PriceKrw>,
    fill_side: Side,
    fill_price: backcraft_contracts::PriceKrw,
) -> bool {
    order_type != SimulatedOrderType::PassiveBuyLimit
        || (order_side == Side::Buy
            && fill_side == Side::Buy
            && requested_price == Some(fill_price))
}

fn provider_coverage_covers_event_gap(
    event: &PaperSessionEvent,
    market: &MarketId,
    interval: CandleInterval,
    start: UtcTimestamp,
    end: UtcTimestamp,
    coverage: &VerifiedProviderCoverage,
) -> bool {
    let Some(recovery) = event.provider_recovery.as_ref() else {
        return false;
    };
    if recovery.phase != PaperProviderRecoveryPhase::CatchUp || recovery.proof_ids.is_empty() {
        return false;
    }
    let proof_ids = recovery
        .proof_ids
        .iter()
        .map(|proof_id| proof_id.as_str().to_owned())
        .collect::<BTreeSet<_>>();
    if proof_ids.len() != recovery.proof_ids.len() {
        return false;
    }
    coverage
        .restricted_to(&recovery.proof_ids)
        .is_some_and(|scoped| scoped.covers(market, interval, start, end))
}

fn verify_observation(
    validated: &ValidatedObservation<'_>,
    expected_id: &ObservationId,
    market: &MarketId,
    expected_interval: Option<CandleInterval>,
    latest_close: Option<UtcTimestamp>,
    findings: &mut Findings,
) {
    if !validated.digest_serializable {
        findings.fail("OBSERVATION_DIGEST_SERIALIZATION");
        return;
    }
    let observation = validated.observation;
    if &observation.id != expected_id || !validated.id_and_digest_valid {
        findings.fail("OBSERVATION_ID_OR_DIGEST");
    }
    if observation.candle.market != market.code()
        || expected_interval.is_some_and(|interval| observation.candle.interval != interval)
        || !observation.candle.completed
    {
        findings.fail("OBSERVATION_MARKET_INTERVAL_OR_COMPLETION");
    }
    if !validated.boundary_valid {
        findings.fail("OBSERVATION_CANDLE_BOUNDARY");
    }
    if latest_close.is_some_and(|at| observation.candle.close_time_utc > at) {
        findings.fail("OBSERVATION_AFTER_DECISION");
    }
}

fn same_order_identity(left: &OrderRecord, right: &OrderRecord) -> bool {
    left.order_id == right.order_id
        && left.parent_signal_id == right.parent_signal_id
        && left.side == right.side
        && left.order_type == right.order_type
        && left.requested_price == right.requested_price
        && left.requested_qty == right.requested_qty
        && left.created_at == right.created_at
        && left.effective_at == right.effective_at
        && left.expires_at == right.expires_at
        && left.rule_snapshot_id == right.rule_snapshot_id
        && left.policy_version == right.policy_version
        && left.reserved_cash == right.reserved_cash
        && left.order_origin == right.order_origin
}

fn compare(got: Decimal, expected: Decimal, code: &'static str, findings: &mut Findings) {
    if got != expected {
        findings.fail(code);
    }
}

#[derive(Clone, Copy)]
enum Fact<'a> {
    Signal(&'a SignalRecord),
    Order(&'a OrderRecord),
    Fill(&'a FillRecord),
    Mark(&'a AccountMark),
}

impl Fact<'_> {
    fn context_ref(&self) -> &EventContext {
        match self {
            Self::Signal(signal) => &signal.context,
            Self::Order(order) => &order.context,
            Self::Fill(fill) => &fill.context,
            Self::Mark(mark) => &mark.context,
        }
    }

    fn sort_key(&self) -> (u64, u8) {
        let rank = match self {
            Self::Signal(_) => 0,
            Self::Order(order) if order.status == OrderStatus::Created => 1,
            Self::Fill(_) => 2,
            Self::Order(_) => 3,
            Self::Mark(_) => 4,
        };
        (self.context_ref().event_seq, rank)
    }
}

struct PendingOrderFill {
    cumulative: Decimal,
    status: OrderStatus,
    at: UtcTimestamp,
}

struct OrderReplay {
    created: OrderRecord,
    latest: OrderRecord,
    filled: Decimal,
    open: bool,
    awaiting_fill: Option<PendingOrderFill>,
}

struct Replay {
    cash: Decimal,
    reserved: Decimal,
    quantity: Decimal,
    basis: Decimal,
    realized: Decimal,
    fees: Decimal,
    peak: Decimal,
    reservations: BTreeMap<OrderId, Decimal>,
    orders: BTreeMap<OrderId, OrderReplay>,
    after_fill_marks: BTreeMap<u64, AccountMark>,
    last_mark: Option<AccountMark>,
    last_source_event_at: Option<UtcTimestamp>,
    signals: u64,
    fills: u64,
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod provider_recovery_coverage_tests {
    use super::*;
    use backcraft_contracts::{
        PaperCandleReference, PaperProviderRecovery, PaperProviderRecoveryPhase,
        ProviderAbsenceAnchor, ProviderAbsenceSnapshotRef, ProviderAbsenceSpan, RawObjectId,
    };

    fn time(value: &str) -> UtcTimestamp {
        UtcTimestamp::parse_rfc3339(value).expect("fixture timestamp")
    }

    fn span(proof_seed: &str) -> ProviderAbsenceSpan {
        let market = MarketId::parse_upbit("KRW-BTC").expect("fixture market");
        let pre_open = time("2026-10-18T17:00:00Z");
        let post_open = time("2026-10-18T22:00:00Z");
        let first_read = time("2026-10-18T22:00:01Z");
        ProviderAbsenceSpan {
            proof_id: ContentHash::of_bytes(proof_seed.as_bytes()),
            market,
            interval: CandleInterval::M5,
            start_utc: time("2026-10-18T17:05:00Z"),
            end_utc: post_open,
            pre_anchor: ProviderAbsenceAnchor {
                observation_id: ObservationId::from_seed("pre-anchor"),
                open_time_utc: pre_open,
                content_digest: ContentHash::of_bytes(b"pre-anchor"),
            },
            post_anchor: ProviderAbsenceAnchor {
                observation_id: ObservationId::from_seed("post-anchor"),
                open_time_utc: post_open,
                content_digest: ContentHash::of_bytes(b"post-anchor"),
            },
            snapshots: [
                ProviderAbsenceSnapshotRef {
                    raw_object_id: RawObjectId::from_seed("raw-read-1"),
                    fetched_at_utc: first_read,
                    body_digest: ContentHash::of_bytes(b"raw-response"),
                },
                ProviderAbsenceSnapshotRef {
                    raw_object_id: RawObjectId::from_seed("raw-read-2"),
                    fetched_at_utc: UtcTimestamp(first_read.0 + chrono::Duration::seconds(1)),
                    body_digest: ContentHash::of_bytes(b"raw-response"),
                },
            ],
        }
    }

    fn catchup_event(proof_id: ContentHash) -> PaperSessionEvent {
        let processed_at = time("2026-10-18T22:05:00Z");
        PaperSessionEvent {
            preparation: None,
            sequence: 1,
            kind: PaperEventKind::CandleProcessed,
            market: Some(MarketId::parse_upbit("KRW-BTC").expect("fixture market")),
            candle: Some(PaperCandleReference {
                observation_id: ObservationId::from_seed("post-anchor"),
                interval: CandleInterval::M5,
                open_time: time("2026-10-18T22:00:00Z"),
                close_time: time("2026-10-18T22:05:00Z"),
                content_digest: ContentHash::of_bytes(b"post-anchor"),
            }),
            source_event_at: Some(processed_at),
            finalized_at: Some(time("2026-10-18T22:05:00Z")),
            control: None,
            provider_recovery: Some(PaperProviderRecovery {
                phase: PaperProviderRecoveryPhase::CatchUp,
                processed_at,
                target_completed_at: time("2026-10-18T22:05:00Z"),
                proof_ids: vec![proof_id],
                checkpoint_transitions: Vec::new(),
            }),
            signals: Vec::new(),
            orders: Vec::new(),
            order_events: Vec::new(),
            fills: Vec::new(),
            account_marks: Vec::new(),
            episodes: Vec::new(),
        }
    }

    #[test]
    fn recovery_gap_requires_the_event_to_name_the_raw_verified_proof() {
        let verified = span("verified-btc-m5-gap");
        let coverage =
            VerifiedProviderCoverage::trust_storage_verified_spans(vec![verified.clone()])
                .expect("fixture metadata is bounded and aligned");
        let start = verified.start_utc;
        let end = time("2026-10-18T22:00:00Z");
        let market = MarketId::parse_upbit("KRW-BTC").expect("fixture market");

        assert!(provider_coverage_covers_event_gap(
            &catchup_event(verified.proof_id.clone()),
            &market,
            CandleInterval::M5,
            start,
            end,
            &coverage,
        ));
        assert!(!provider_coverage_covers_event_gap(
            &catchup_event(ContentHash::of_bytes(b"unreferenced-proof")),
            &market,
            CandleInterval::M5,
            start,
            end,
            &coverage,
        ));
        let mut unscoped = catchup_event(verified.proof_id);
        unscoped
            .provider_recovery
            .as_mut()
            .expect("catchup metadata")
            .proof_ids
            .clear();
        assert!(!provider_coverage_covers_event_gap(
            &unscoped,
            &market,
            CandleInterval::M5,
            start,
            end,
            &coverage,
        ));
        let mut ordinary = catchup_event(ContentHash::of_bytes(b"ordinary-event"));
        ordinary.provider_recovery = None;
        assert!(!provider_coverage_covers_event_gap(
            &ordinary,
            &market,
            CandleInterval::M5,
            start,
            end,
            &coverage,
        ));
    }

    #[test]
    fn recovery_target_advances_monotonically_with_completed_interval_boundaries() {
        let first = time("2026-10-18T22:00:00Z");
        let next = time("2026-10-18T22:05:00Z");
        let processed = time("2026-10-18T22:05:01Z");
        assert!(provider_recovery_target_valid(
            first,
            None,
            CandleInterval::M5,
            processed,
        ));
        assert!(provider_recovery_target_valid(
            next,
            Some(first),
            CandleInterval::M5,
            processed,
        ));
        assert!(!provider_recovery_target_valid(
            first,
            Some(next),
            CandleInterval::M5,
            processed,
        ));
        assert!(!provider_recovery_target_valid(
            time("2026-10-18T22:10:00Z"),
            Some(next),
            CandleInterval::M5,
            processed,
        ));
        assert!(!provider_recovery_target_valid(
            time("2026-10-18T22:06:00Z"),
            Some(first),
            CandleInterval::M5,
            processed,
        ));
    }
}
