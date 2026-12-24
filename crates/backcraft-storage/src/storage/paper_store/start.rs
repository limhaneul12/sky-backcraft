//! Persistent paper-session start: frozen plan admission, pre-start source-bar
//! warmup bounds, and the initial session/checkpoint rows.

use super::persistence::insert_session_row;
use super::{
    BTreeMap, BTreeSet, CandleInterval, ContentHash, LabError, MAX_PAPER_MARKETS_PER_SESSION,
    MarketId, PaperCommandOutcome, PaperMarketCheckpoint, PaperSessionCommandAction,
    PaperSessionCommandResponse, PaperSessionId, PaperSessionReceipt, PaperSessionState,
    PaperSessionView, PolicyRevisionRef, RequestId, Store, UtcTimestamp, insert_receipt_row,
    load_completed_bars_up_to, sql_error, upsert_checkpoint_row,
};
use backcraft_contracts::{
    PaperMarketStart, PaperOrderbookExecutionPolicy, PaperSessionMode, PositionProtectionPolicy,
};
use backcraft_paper::paper::MAX_ACTIVE_PAPER_SESSIONS;

impl Store {
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) fn paper_start_session(
        &mut self,
        request_id: &RequestId,
        payload_digest: &ContentHash,
        policy_ref: &PolicyRevisionRef,
        decision_interval: CandleInterval,
        execution_resolution: CandleInterval,
        latency_ms: u64,
        execution: &backcraft_contracts::ExecutionPolicy,
        orderbook_execution: Option<&PaperOrderbookExecutionPolicy>,
        protection: Option<&PositionProtectionPolicy>,
        markets: &[PaperMarketStart],
        now: UtcTimestamp,
    ) -> Result<PaperSessionCommandResponse, LabError> {
        if markets.is_empty()
            || markets.len()
                > usize::try_from(MAX_PAPER_MARKETS_PER_SESSION)
                    .map_err(|_| LabError::ResourceLimit("market limit overflow".into()))?
        {
            return Err(LabError::InvalidConfig(format!(
                "paper session requires 1..={MAX_PAPER_MARKETS_PER_SESSION} markets"
            )));
        }
        let unique_markets: BTreeSet<&MarketId> = markets.iter().map(|m| &m.market).collect();
        if unique_markets.len() != markets.len() {
            return Err(LabError::InvalidConfig(
                "paper session markets must not contain duplicates".into(),
            ));
        }
        let active_count: i64 = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM paper_sessions WHERE state IN ('RUNNING', 'PAUSED')",
                [],
                |row| row.get(0),
            )
            .map_err(sql_error)?;
        if active_count >= i64::from(MAX_ACTIVE_PAPER_SESSIONS) {
            return Err(LabError::ResourceLimit(format!(
                "active paper session limit ({MAX_ACTIVE_PAPER_SESSIONS}) reached; stop an existing session first"
            )));
        }
        let policy_revision = self.load_policy_revision(policy_ref)?.ok_or_else(|| {
            LabError::InvalidConfig(format!(
                "unknown policy revision {}:{}",
                policy_ref.policy_id.as_str(),
                policy_ref.revision_id.as_str()
            ))
        })?;

        let session_id = PaperSessionId::from_seed(&format!(
            "paper:{}:{}",
            request_id.as_str(),
            payload_digest.as_str()
        ));

        let mut checkpoints = Vec::with_capacity(markets.len());
        let mut market_snapshots = Vec::with_capacity(markets.len());
        for market_start in markets {
            let mut checkpoint = PaperMarketCheckpoint::new(
                &session_id,
                market_start.market.clone(),
                &policy_revision.snapshot,
                decision_interval,
                execution_resolution,
                latency_ms,
                execution.clone(),
                market_start.initial_cash,
                market_start.costs.clone(),
                market_start.market_rules.clone(),
                now,
            )?
            .with_orderbook_execution(orderbook_execution.cloned())?
            .with_protection(protection.cloned())?;
            let decision_rows = pre_start_decision_rows(&checkpoint);
            let pre_start_decision_bars = load_completed_bars_up_to(
                &self.connection,
                &market_start.market,
                decision_interval,
                None,
                now,
                decision_rows,
            )?;
            let mut pre_start_source_bars = BTreeMap::new();
            for stream in checkpoint.source_streams() {
                let rows = match pre_start_source_requirement(
                    &checkpoint,
                    &stream.market,
                    stream.interval,
                    stream.required_bars,
                    now,
                )? {
                    PreStartSourceRows::Load(rows) => rows,
                    PreStartSourceRows::AboveBound(reason) => {
                        return Err(LabError::ResourceLimit(reason));
                    }
                };
                let bars = load_completed_bars_up_to(
                    &self.connection,
                    &stream.market,
                    stream.interval,
                    None,
                    now,
                    decision_rows.max(rows),
                )?;
                pre_start_source_bars.insert((stream.market, stream.interval), bars);
            }
            checkpoint.warm_up_pre_start(&pre_start_decision_bars, &pre_start_source_bars, now)?;
            market_snapshots.push(checkpoint.to_market_snapshot()?);
            checkpoints.push(checkpoint);
        }

        let sequence = 0_u64;
        let last_evaluated_at = checkpoints
            .iter()
            .filter_map(|cp| cp.last_source_event_at)
            .max();
        let session_view = PaperSessionView {
            session_id: session_id.clone(),
            origin_request_id: request_id.clone(),
            state: PaperSessionState::Running,
            sequence,
            policy_ref: policy_ref.clone(),
            decision_interval,
            execution_resolution,
            orderbook_execution: orderbook_execution.cloned(),
            protection: protection.cloned(),
            mode: PaperSessionMode::Simulated,
            created_at: now,
            started_at: now,
            paused_at: None,
            stopped_at: None,
            last_evaluated_at,
            event_count: 0,
            markets: market_snapshots,
            recovery_cause: None,
            recovery_detail: None,
        };
        let receipt = PaperSessionReceipt {
            request_id: request_id.clone(),
            session_id: session_id.clone(),
            action: PaperSessionCommandAction::Start,
            outcome: PaperCommandOutcome::Applied,
            expected_sequence: None,
            sequence,
            created_at: now,
            cancelled_pending_orders: Vec::new(),
        };

        let transaction = self.connection.transaction().map_err(sql_error)?;
        insert_session_row(&transaction, execution, latency_ms, None, &session_view)?;
        for (order, checkpoint) in checkpoints.iter().enumerate() {
            upsert_checkpoint_row(&transaction, order, sequence, now, checkpoint)?;
        }
        insert_receipt_row(&transaction, "start", payload_digest, &receipt)?;
        transaction.commit().map_err(sql_error)?;

        Ok(PaperSessionCommandResponse {
            receipt,
            session: session_view,
        })
    }
}

/// Hard bound on pre-start rows loaded for one source stream. It exceeds the
/// largest single-indicator warmup the policy contract admits (9,999 bars).
const MAX_PRE_START_SOURCE_BARS: usize = 10_000;

/// Pre-start rows loaded for the decision stream, ending at the start.
///
/// Pre-start warmup feeds the `warmup_required_bars - 1` decision closes that
/// end at the start boundary, so the load covers at least those; the 4x
/// headroom floor (64..=1,500 rows) keeps every smaller warmup loading what it
/// always loaded. It needs no bound check: the policy contract caps decision
/// warmup at 10,000 bars (a 5,000-bar MACD slow window plus a 5,000-bar signal
/// window less one, plus one for a cross), so this is at most 9,999 rows, within
/// `MAX_PRE_START_SOURCE_BARS`.
pub(super) fn pre_start_decision_rows(checkpoint: &PaperMarketCheckpoint) -> usize {
    let warmup_bars = checkpoint.warmup_required_bars as usize;
    warmup_bars
        .max(1)
        .saturating_mul(4)
        .clamp(64, 1_500)
        .max(warmup_bars.saturating_sub(1))
}

/// Pre-start rows one source stream needs, ending at `up_to`.
///
/// Pre-start warmup seeds a cold stream at its first feed, the first warmup
/// decision close (`up_to` when the decision needs no warmup bars), from a
/// contiguous suffix of `required_bars` rows ending at that close's source
/// boundary. The loader returns the latest rows up to `up_to`, so the stream
/// needs its own window plus every source bar after that boundary. The
/// returned count is exact for `up_to`. Callers load the larger of this and
/// the decision-stream rows, so a stream that fits those loads exactly them.
///
/// The bound is judged instead against the worst case over every `up_to`, so
/// the verdict depends on the policy and intervals but never on the wall clock,
/// and start and reconcile agree. With `w` warmup closes, decision interval `D`
/// and source interval `I` (nested, epoch-aligned grids), the first feed sits
/// `(w - 1) * D` before the start boundary and `up_to` lies less than `D` after
/// it, so at most `ceil((w * D - min(D, I)) / I)` source boundaries follow the
/// first feed's: `w * D / I - 1` for a source no coarser than `D`, reached one
/// second before the next decision boundary, and `ceil((w - 1) * D / I)` for a
/// coarser source at its worst alignment. The exact count never exceeds it.
///
/// Returns `AboveBound` when `required_bars` plus that worst case exceeds
/// `MAX_PRE_START_SOURCE_BARS`: a start late enough in a decision interval
/// could never warm that stream.
///
/// # Errors
/// Propagates boundary arithmetic failures.
pub(super) fn pre_start_source_requirement(
    checkpoint: &PaperMarketCheckpoint,
    market: &MarketId,
    interval: CandleInterval,
    required_bars: usize,
    up_to: UtcTimestamp,
) -> Result<PreStartSourceRows, LabError> {
    let decision_interval = checkpoint.plan.spec.decision_interval;
    let warmup_bars = checkpoint.warmup_required_bars.saturating_sub(1);
    let decision_seconds = interval_seconds(decision_interval)?;
    let source_seconds = interval_seconds(interval)?;
    let worst_later_bars = if warmup_bars == 0 {
        0
    } else {
        (u64::from(warmup_bars) * decision_seconds - decision_seconds.min(source_seconds))
            .div_ceil(source_seconds)
    };
    let worst_bars = usize::try_from(worst_later_bars)
        .map_or(usize::MAX, |later| required_bars.saturating_add(later));
    if worst_bars > MAX_PRE_START_SOURCE_BARS {
        return Ok(PreStartSourceRows::AboveBound(format!(
            "paper source {market} {interval:?} needs up to {worst_bars} completed pre-start bars \
             at the latest start time in a decision interval, above the \
             {MAX_PRE_START_SOURCE_BARS}-bar bound"
        )));
    }
    let first_feed = if warmup_bars == 0 {
        up_to
    } else {
        let last_close =
            backcraft_engine::scheduling::latest_completed_boundary(up_to, decision_interval)?;
        i32::try_from(warmup_bars - 1)
            .ok()
            .and_then(|earlier_closes| decision_interval.duration().checked_mul(earlier_closes))
            .and_then(|span| last_close.0.checked_sub_signed(span))
            .map(UtcTimestamp)
            .ok_or_else(|| LabError::DataCorrupt("paper warmup span overflows time".into()))?
    };
    let later_bars = (backcraft_engine::scheduling::latest_completed_boundary(up_to, interval)?.0
        - backcraft_engine::scheduling::latest_completed_boundary(first_feed, interval)?.0)
        .num_seconds()
        / interval.duration().num_seconds();
    let later_bars = usize::try_from(later_bars)
        .map_err(|_| LabError::DataCorrupt("paper pre-start source span is negative".into()))?;
    debug_assert!(u64::try_from(later_bars).is_ok_and(|later| later <= worst_later_bars));
    Ok(PreStartSourceRows::Load(
        required_bars.saturating_add(later_bars),
    ))
}

/// Verdict of [`pre_start_source_requirement`] for one source stream.
pub(super) enum PreStartSourceRows {
    /// Exact rows to load for this start, within the bound.
    Load(usize),
    /// The worst-case requirement exceeds the bound; carries the reason.
    AboveBound(String),
}

fn interval_seconds(interval: CandleInterval) -> Result<u64, LabError> {
    u64::try_from(interval.duration().num_seconds())
        .map_err(|_| LabError::Internal("candle interval duration is negative".into()))
}
