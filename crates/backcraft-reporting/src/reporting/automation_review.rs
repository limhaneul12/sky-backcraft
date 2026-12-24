//! Pure private strategy review over saved facts, never current account guesses.

mod accounting;
#[cfg(test)]
mod debrief_tests;
mod episodes;
#[cfg(test)]
mod episodes_tests;
mod export;
mod period;
mod trade_stats_fold;
pub use accounting::allocate_order_fees;
pub use export::{export_manifest, export_read};
pub use period::{
    PeriodAccountingFold, PeriodBoundaryFlags, PeriodFillStep, PeriodFoldCompletion,
    PeriodFoldOutcome,
};
pub use trade_stats_fold::{
    EPISODE_SUMMARY_MISSING, NO_SESSION_TRADE_RESULTS, SESSION_SUMMARY_CORRUPT, TradeStatsFold,
};

/// Cumulative session accounting at the two sides of an economic interval.
#[derive(Debug, Clone, Copy)]
pub struct DailyAccountingProjection {
    pub realized_before_start: Option<Decimal>,
    pub realized_at_end: Option<Decimal>,
    pub net_before_start: Option<Decimal>,
    pub net_at_end: Option<Decimal>,
    pub fees_before_start: Option<Decimal>,
    pub fees_at_end: Option<Decimal>,
    pub end_mark_at_utc: Option<UtcTimestamp>,
    pub unavailable_reason: Option<&'static str>,
    pub fill_at_start_boundary: bool,
}

/// Reuse automation-review fill and fee attribution for one economic time window.
pub(crate) fn daily_accounting_projection(
    snapshot: &AutomationReviewSnapshot,
    start_utc: UtcTimestamp,
    end_utc: UtcTimestamp,
    receipt_cutoff_utc: UtcTimestamp,
    include_end: bool,
    start_mark: Option<&backcraft_contracts::CandleObservation>,
    end_mark: Option<&backcraft_contracts::CandleObservation>,
) -> Result<DailyAccountingProjection, LabError> {
    accounting::daily_projection(
        snapshot,
        start_utc,
        end_utc,
        receipt_cutoff_utc,
        include_end,
        start_mark,
        end_mark,
    )
}

use backcraft_contracts::{
    AutomationDecisionRecord, AutomationEvent, AutomationEventKind, AutomationPerformanceReport,
    AutomationReviewAction, AutomationReviewMetric, AutomationReviewSnapshot,
    AutomationTradeEpisodesReport, CandleObservation, ContentHash, LabError,
    MAX_AUTOMATION_REVIEW_BYTES, MAX_AUTOMATION_REVIEW_FACTS, ObservationId, QuoteAmount,
    SignedAmount, UtcTimestamp, observation_digest, validate_frozen_policy,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

struct PreparedReview {
    snapshot: AutomationReviewSnapshot,
    digest: ContentHash,
}

fn corrupt(message: &str) -> LabError {
    LabError::DataCorrupt(format!("automation review: {message}"))
}

fn overflow() -> LabError {
    LabError::ResourceLimit("automation review decimal/resource capacity exceeded".into())
}

fn count(value: usize) -> Result<u64, LabError> {
    u64::try_from(value).map_err(|_| overflow())
}

fn prepare(snapshot: &AutomationReviewSnapshot) -> Result<PreparedReview, LabError> {
    let total = [
        1,
        snapshot.candles.len(),
        snapshot.decisions.len(),
        snapshot.orders.len(),
        snapshot.fills.len(),
        snapshot.fee_accruals.len(),
        snapshot.events.len(),
        usize::from(snapshot.opening_inventory.is_some()),
        snapshot.position_releases.len(),
    ]
    .into_iter()
    .try_fold(0_usize, |sum, n| sum.checked_add(n).ok_or_else(overflow))?;
    if total > MAX_AUTOMATION_REVIEW_FACTS {
        return Err(LabError::ResourceLimit(
            "automation review snapshot exceeds fact cap".into(),
        ));
    }
    validate_frozen_policy(&snapshot.frozen_policy)?;
    if snapshot.session.policy_ref != snapshot.frozen_policy.reference {
        return Err(corrupt("frozen policy identity mismatch"));
    }
    validate_decisions(snapshot)?;
    validate_ledger_links(snapshot)?;
    let mut saved = snapshot.clone();
    saved
        .candles
        .sort_by(|a, b| (a.candle.close_time_utc, &a.id).cmp(&(b.candle.close_time_utc, &b.id)));
    saved.decisions.sort_by(|a, b| {
        (a.decision_time_utc, &a.intent_id).cmp(&(b.decision_time_utc, &b.intent_id))
    });
    saved.orders.sort_by(|a, b| {
        (a.order.created_at_utc, &a.order.client_identifier)
            .cmp(&(b.order.created_at_utc, &b.order.client_identifier))
    });
    saved
        .fills
        .sort_by_key(backcraft_contracts::AutomationReviewFill::execution_order);
    saved.fee_accruals.sort_by(|a, b| {
        (&a.client_identifier, a.sequence).cmp(&(&b.client_identifier, b.sequence))
    });
    saved.events.sort_by_key(|v| v.sequence);
    let bytes = serde_json::to_vec(&saved)?;
    if bytes.len() > MAX_AUTOMATION_REVIEW_BYTES {
        return Err(LabError::ResourceLimit(
            "automation review snapshot exceeds byte cap".into(),
        ));
    }
    Ok(PreparedReview {
        snapshot: saved,
        digest: ContentHash::of_bytes(&bytes),
    })
}

fn synthetic_decision_event_flag(
    decision: &AutomationDecisionRecord,
) -> Result<Option<&'static str>, LabError> {
    match (
        decision.evaluation.get("intrabar_protection"),
        decision.evaluation.get("tactical_order"),
    ) {
        (Some(value), None)
            if value.is_object() && decision.action == AutomationReviewAction::Sell =>
        {
            Ok(Some("intrabar"))
        }
        (None, Some(value))
            if value.is_object() && decision.action != AutomationReviewAction::Hold =>
        {
            Ok(Some("tactical_order"))
        }
        (None, None) => Ok(None),
        _ => Err(corrupt("decision/candle identity, time or digest mismatch")),
    }
}

fn has_matching_synthetic_signal_event(
    decision: &AutomationDecisionRecord,
    events: &[AutomationEvent],
    expected_flag: &str,
) -> bool {
    let mut matching = events.iter().filter(|event| {
        event.kind == AutomationEventKind::SignalObserved
            && event
                .detail
                .get("intent_id")
                .and_then(serde_json::Value::as_str)
                == Some(decision.intent_id.as_str())
    });
    let Some(event) = matching.next() else {
        return false;
    };
    if matching.next().is_some() {
        return false;
    }
    let other_flag = if expected_flag == "intrabar" {
        "tactical_order"
    } else {
        "intrabar"
    };
    let expected_action = match decision.action {
        AutomationReviewAction::Buy => "BUY",
        AutomationReviewAction::Sell => "SELL",
        AutomationReviewAction::Hold => "HOLD",
    };
    let detail = &event.detail;
    let event_time = detail
        .get("decision_time_utc")
        .and_then(serde_json::Value::as_str)
        .and_then(|raw| UtcTimestamp::parse_rfc3339(raw).ok());
    detail.get(expected_flag) == Some(&serde_json::Value::Bool(true))
        && detail.get(other_flag).is_none()
        && detail.get("action").and_then(serde_json::Value::as_str) == Some(expected_action)
        && event_time == Some(decision.decision_time_utc)
        && detail
            .get("evaluation_digest")
            .and_then(serde_json::Value::as_str)
            == Some(decision.evaluation_digest.as_str())
}

fn is_valid_synthetic_decision(
    decision: &AutomationDecisionRecord,
    candles: &BTreeMap<&ObservationId, &CandleObservation>,
    candle_closes: &BTreeSet<UtcTimestamp>,
    events: &[AutomationEvent],
    expected_flag: &str,
) -> bool {
    let c = &decision.candle.candle;
    let interval_secs = c.interval.duration().num_seconds();
    !candles.contains_key(&decision.observation_id)
        && !candle_closes.contains(&decision.decision_time_utc)
        && interval_secs > 1
        && decision
            .decision_time_utc
            .0
            .timestamp()
            .rem_euclid(interval_secs)
            != 0
        && decision.decision_time_utc.0.timestamp_subsec_nanos() == 0
        && c.open == c.close
        && c.high == c.close
        && c.low == c.close
        && c.volume.get().is_zero()
        && c.quote_turnover.get().is_zero()
        && decision.candle.raw_object_ids.is_empty()
        && decision.candle.constituent_ids.is_empty()
        && has_matching_synthetic_signal_event(decision, events, expected_flag)
}

fn validate_decisions(snapshot: &AutomationReviewSnapshot) -> Result<(), LabError> {
    let snapshot_at = snapshot_time(snapshot);
    let expected_market = snapshot.session.market.code();
    let expected_policy = serde_json::to_value(&snapshot.session.policy_ref)?;
    let mut candles = BTreeMap::new();
    let mut candle_closes = BTreeSet::new();
    for observation in &snapshot.candles {
        let c = &observation.candle;
        if c.market != expected_market
            || c.interval != snapshot.session.decision_interval
            || !c.completed
            || c.open_time_utc >= c.close_time_utc
            || c.close_time_utc > snapshot_at
            || c.close_time_utc.0 - c.open_time_utc.0 != c.interval.duration()
            || observation_digest(c)? != observation.content_digest
            || observation.id
                != backcraft_contracts::ObservationId::from_seed(
                    observation.content_digest.as_str(),
                )
            || candles.insert(&observation.id, observation).is_some()
            || !candle_closes.insert(c.close_time_utc)
        {
            return Err(corrupt(
                "saved candle identity, digest or completed interval mismatch",
            ));
        }
    }
    let mut intents = BTreeSet::new();
    let mut observations = BTreeSet::new();
    let mut closes = BTreeSet::new();
    for d in &snapshot.decisions {
        let c = &d.candle.candle;
        let candle_link_ok = match synthetic_decision_event_flag(d)? {
            Some(flag) => {
                is_valid_synthetic_decision(d, &candles, &candle_closes, &snapshot.events, flag)
            }
            None => candles
                .get(&d.observation_id)
                .is_some_and(|saved| saved.content_digest == d.candle.content_digest),
        };
        if d.session_id != snapshot.session.session_id
            || d.observation_id != d.candle.id
            || !candle_link_ok
            || c.market != expected_market
            || c.interval != snapshot.session.decision_interval
            || !c.completed
            || c.close_time_utc != d.decision_time_utc
            || c.open_time_utc >= c.close_time_utc
            || d.recorded_at_utc < d.decision_time_utc
            || c.close_time_utc.0 - c.open_time_utc.0 != c.interval.duration()
            || observation_digest(c)? != d.candle.content_digest
            || d.candle.id
                != backcraft_contracts::ObservationId::from_seed(d.candle.content_digest.as_str())
            || ContentHash::of_value(&d.evaluation)? != d.evaluation_digest
            || !intents.insert(&d.intent_id)
            || !observations.insert(&d.observation_id)
            || !closes.insert(d.decision_time_utc)
        {
            return Err(corrupt("decision/candle identity, time or digest mismatch"));
        }
        let e = saved_evaluation(d);
        if let Some(reference) = e.get("policy_ref")
            && !reference.is_null()
            && *reference != expected_policy
        {
            return Err(corrupt(
                "saved evaluation policy differs from frozen session",
            ));
        }
        if let Some(time) = e
            .get("decision_time_utc")
            .and_then(serde_json::Value::as_str)
            && UtcTimestamp::parse_rfc3339(time)? != d.decision_time_utc
        {
            return Err(corrupt("saved evaluation time differs from its candle"));
        }
    }
    Ok(())
}

fn validate_ledger_links(snapshot: &AutomationReviewSnapshot) -> Result<(), LabError> {
    if let Some(opening) = &snapshot.opening_inventory {
        let first_order = snapshot
            .orders
            .iter()
            .map(|o| o.order.created_at_utc)
            .min()
            .ok_or_else(|| corrupt("opening inventory reference has no first owned order"))?;
        if opening.source_mode != snapshot.session.mode
            || opening.snapshot_sequence == 0
            || opening.observed_at_utc < snapshot.session.created_at_utc
            || opening.observed_at_utc >= first_order
            || first_order.0 - opening.observed_at_utc.0
                > chrono::Duration::seconds(i64::from(
                    snapshot.session.risk.max_balance_age_seconds,
                ))
        {
            return Err(corrupt(
                "opening inventory reference is mismatched, stale or after first order",
            ));
        }
    }
    let intents: BTreeSet<_> = snapshot.decisions.iter().map(|d| &d.intent_id).collect();
    let mut orders = BTreeMap::new();
    for entry in &snapshot.orders {
        let o = &entry.order;
        if o.market != snapshot.session.market
            || !intents.contains(&o.intent_id)
            || orders.insert(&o.client_identifier, o).is_some()
        {
            return Err(corrupt("order has no unique owned decision"));
        }
    }
    let mut fills = BTreeSet::new();
    let mut receipts = BTreeSet::new();
    for row in &snapshot.fills {
        if row
            .receipt_sequence
            .is_some_and(|sequence| sequence == 0 || !receipts.insert(sequence))
        {
            return Err(corrupt("invalid or duplicate fill receipt sequence"));
        }
        let f = &row.fill;
        let order = orders
            .get(&f.client_identifier)
            .ok_or_else(|| corrupt("fill has no owned order"))?;
        if f.market != snapshot.session.market
            || f.side != order.side
            || !fills.insert(&f.trade_uuid)
            || f.volume.get() <= Decimal::ZERO
            || f.funds_krw.get() <= Decimal::ZERO
        {
            return Err(corrupt("fill identity, side or amount mismatch"));
        }
    }
    if !receipts.is_empty() && receipts.len() != fills.len() {
        return Err(corrupt("partially sequenced fill history"));
    }
    let mut fees = BTreeSet::new();
    for row in &snapshot.fee_accruals {
        if !orders.contains_key(&row.client_identifier)
            || !fees.insert((&row.client_identifier, row.sequence))
        {
            return Err(corrupt("fee accrual has no unique owned order"));
        }
    }
    let last_fill_recorded = snapshot.fills.iter().map(|row| row.recorded_at_utc).max();
    for release in &snapshot.position_releases {
        if release.quantity.get() <= Decimal::ZERO
            || last_fill_recorded.is_some_and(|time| release.released_at_utc < time)
        {
            return Err(corrupt(
                "position release is empty or precedes a session fill",
            ));
        }
    }
    let mut events = BTreeSet::new();
    for event in &snapshot.events {
        if event.session_id != snapshot.session.session_id || !events.insert(event.sequence) {
            return Err(corrupt("event identity mismatch"));
        }
    }
    Ok(())
}

fn saved_evaluation(decision: &AutomationDecisionRecord) -> &serde_json::Value {
    decision
        .evaluation
        .get("policy_evaluation")
        .unwrap_or(&decision.evaluation)
}

fn is_warmup(decision: &AutomationDecisionRecord) -> bool {
    decision.action == AutomationReviewAction::Hold
        && ["phase", "kind"].iter().any(|key| {
            saved_evaluation(decision)
                .get(key)
                .and_then(serde_json::Value::as_str)
                == Some("POLICY_WARMUP")
        })
}

fn metric(
    value: Option<Decimal>,
    unit: &str,
    reason: &str,
) -> Result<AutomationReviewMetric, LabError> {
    Ok(AutomationReviewMetric {
        value: value.map(SignedAmount::new).transpose()?,
        unit: unit.into(),
        unavailable_reason: value.is_none().then(|| reason.into()),
    })
}

fn snapshot_time(snapshot: &AutomationReviewSnapshot) -> UtcTimestamp {
    snapshot
        .decisions
        .iter()
        .map(|d| d.recorded_at_utc)
        .chain(snapshot.orders.iter().map(|o| o.order.updated_at_utc))
        .chain(snapshot.fills.iter().map(|f| f.recorded_at_utc))
        .chain(snapshot.fee_accruals.iter().map(|f| f.observed_at_utc))
        .chain(snapshot.events.iter().map(|e| e.at_utc))
        .chain(snapshot.position_releases.iter().map(|r| r.released_at_utc))
        .chain([snapshot.session.updated_at_utc])
        .max()
        .unwrap_or(snapshot.session.created_at_utc)
}

/// Calculate exact session-owned performance without assuming shared account capital.
/// # Errors
/// Rejects corrupt fact links, changed evidence, resource excess and decimal overflow.
pub fn build_performance(
    snapshot: &AutomationReviewSnapshot,
) -> Result<AutomationPerformanceReport, LabError> {
    let prepared = prepare(snapshot)?;
    performance(&prepared)
}

/// Build the `0 -> >0 -> 0` strategy trade-episode journal and strategy statistics over saved facts.
/// # Errors
/// Rejects corrupt fact links, changed evidence, resource excess and decimal overflow.
pub fn build_trade_episodes(
    snapshot: &AutomationReviewSnapshot,
) -> Result<AutomationTradeEpisodesReport, LabError> {
    let prepared = prepare(snapshot)?;
    episodes::build_report(&prepared)
}

/// One sale's realized P&L, net of its allocated fee, at its stored trade time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RealizedStep {
    pub at_utc: UtcTimestamp,
    pub realized_krw: Decimal,
}

/// A session's performance report, its fills in execution order and, only when the report's
/// realized P&L is available, the per-sale steps that sum to exactly that value.
#[derive(Debug, Clone)]
pub struct SessionRealizedSteps {
    pub report: AutomationPerformanceReport,
    pub steps: Vec<RealizedStep>,
    pub fills: Vec<backcraft_contracts::AutomationReviewFill>,
}

/// Split the review's realized P&L into per-sale steps with the review's own fold and fees.
/// # Errors
/// As [`build_performance`]; `AccountingInvariant` if the steps do not sum to the report.
pub fn build_realized_steps(
    snapshot: &AutomationReviewSnapshot,
) -> Result<SessionRealizedSteps, LabError> {
    let prepared = prepare(snapshot)?;
    let report = performance(&prepared)?;
    let mut steps = Vec::new();
    if let Some(total) = report.realized_pnl_krw.value {
        let (allocated, _, _) = accounting::allocate_fees(&prepared.snapshot, &mut Vec::new())?;
        accounting::fold_fills(&prepared.snapshot, &allocated, |row, realized_krw| {
            steps.push(RealizedStep {
                at_utc: row.stored_trade_time_utc,
                realized_krw,
            });
        })?;
        let sum = steps
            .iter()
            .try_fold(Decimal::ZERO, |sum, step| {
                sum.checked_add(step.realized_krw)
            })
            .ok_or_else(overflow)?;
        if sum != total.get() {
            return Err(LabError::AccountingInvariant(
                "realized steps diverged from the session review".into(),
            ));
        }
    }
    Ok(SessionRealizedSteps {
        report,
        steps,
        fills: prepared.snapshot.fills,
    })
}

fn performance(prepared: &PreparedReview) -> Result<AutomationPerformanceReport, LabError> {
    let s = &prepared.snapshot;
    let result = accounting::calculate(s)?;
    let episode_summary = Some(episodes::build_summary_for_performance(prepared, &result)?);
    let mark = result
        .mark_time
        .and_then(|time| s.candles.iter().find(|c| c.candle.close_time_utc == time));
    Ok(AutomationPerformanceReport {
        schema_version: "1.0".into(), session: s.session.clone(), snapshot_digest: prepared.digest.clone(),
        snapshot_at_utc: snapshot_time(s), decision_count: count(s.decisions.iter().filter(|d| !is_warmup(d)).count())?,
        warmup_record_count: count(s.decisions.iter().filter(|d| is_warmup(d)).count())?,
        buy_signal_count: count(s.decisions.iter().filter(|d| d.action==AutomationReviewAction::Buy).count())?,
        sell_signal_count: count(s.decisions.iter().filter(|d| d.action==AutomationReviewAction::Sell).count())?,
        hold_signal_count: count(s.decisions.iter().filter(|d| d.action==AutomationReviewAction::Hold && !is_warmup(d)).count())?,
        rejected_intent_count: count(s.decisions.iter().filter(|d| d.state=="REJECTED").count())?,
        order_count: count(s.orders.len())?, fill_count: count(s.fills.len())?,
        buy_funds_krw: QuoteAmount::new(result.buys)?, sell_funds_krw: QuoteAmount::new(result.sells)?,
        paid_fees_krw: QuoteAmount::new(result.fees)?, net_quote_cashflow_krw: SignedAmount::new(result.cashflow)?,
        realized_pnl_krw: metric(result.realized,"KRW",&result.reason)?,
        unrealized_pnl_krw: metric(result.unrealized,"KRW",&result.mark_reason)?,
        total_pnl_krw: metric(result.total,"KRW",&result.mark_reason)?,
        return_ratio: metric(None,"RATIO","NO_ATTRIBUTABLE_SESSION_CAPITAL_BASIS")?,
        max_drawdown_ratio: metric(None,"RATIO","NO_ATTRIBUTABLE_SESSION_EQUITY_SERIES")?,
        remaining_volume: result.volume.map(backcraft_contracts::AssetQuantity::new).transpose()?,
        remaining_cost_krw: result.cost.map(QuoteAmount::new).transpose()?,
        mark_price_krw: result.mark_price.map(backcraft_contracts::PriceKrw::new).transpose()?,
        mark_at_utc: result.mark_time,
        mark_observation_id: mark.map(|c|c.id.clone()),
        mark_content_digest: mark.map(|c|c.content_digest.clone()),
        opening_inventory: s.opening_inventory.clone(),
        position_releases: s.position_releases.clone(),
        methodology: "Session-owned fills; P&L attribution requires a verified zero opening-base reference before the first owned order; weighted-average buy cost including allocated order fees; sell proceeds net of allocated fees. Equal stored trade times use local receipt sequence, not exchange execution priority. Fees allocated by observed fill funds with final-fill residual. Net quote cashflow is not profit. Marks are saved completed candles strictly after the last stored fill time, not current quotes; equal timestamps are ambiguous. Shared account capital, external positions and account returns are not attributed to this session. Stored trade times retain their original receipt/provenance semantics.".into(),
        warnings: result.warnings,
        episode_summary,
    })
}

#[cfg(test)]
mod tests;
