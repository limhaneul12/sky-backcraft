//! Engine-independent linkage, input-hash, and exact accounting verification.
//!
//! This module must not import strategy, execution, or accounting code. Its
//! calculations intentionally reconstruct cash, quantity, moving-average basis,
//! fees, equity, and drawdown from portable ledger facts alone.

use crate::contracts::{
    ModelLedger, RunBundle, ValidationReport, ValidationStatus, strategy_binding,
};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

mod accounting;
mod digest;
mod fills;
mod inputs;
mod orders;
mod signals;

#[cfg(test)]
pub(super) use digest::semantic_digest_from_full_clone;
pub use digest::{input_digest, semantic_digest};
#[cfg(test)]
pub(super) use inputs::ready_grid_finding;

/// Independently verify input identities, links, exact accounting, and sampled MDD.
/// The report is returned as `FAIL` with bounded findings rather than hiding the
/// first corruption behind an early error.
#[must_use]
pub fn verify_run(bundle: &RunBundle) -> ValidationReport {
    let expected_models = bundle
        .plan
        .admissions
        .iter()
        .map(|admission| admission.model_id.as_str().to_owned())
        .collect();
    verify_run_with_models(bundle, &expected_models, true)
}

pub(super) fn verify_run_subset(
    bundle: &RunBundle,
    expected_models: &BTreeSet<String>,
) -> ValidationReport {
    verify_run_with_models(bundle, expected_models, false)
}

fn verify_run_with_models(
    bundle: &RunBundle,
    expected_models: &BTreeSet<String>,
    require_complete_sequence: bool,
) -> ValidationReport {
    let mut verifier = Verifier::new(bundle);
    verifier.verify_inputs();
    verifier.verify_models(expected_models, require_complete_sequence);
    verifier.finish()
}

pub(super) struct ModelVerifyIndexes<'a> {
    pub(super) orders: BTreeMap<&'a str, &'a crate::contracts::OrderRecord>,
    pub(super) signals: BTreeMap<&'a str, &'a crate::contracts::SignalRecord>,
    pub(super) signal_time_sequences: BTreeSet<(crate::contracts::UtcTimestamp, u64, &'a str)>,
    pub(super) episode_links: BTreeMap<&'a str, (BTreeSet<&'a str>, BTreeSet<&'a str>)>,
    pub(super) order_events_by_order: BTreeMap<&'a str, Vec<&'a crate::contracts::OrderRecord>>,
    pub(super) fill_count_by_order: BTreeMap<&'a str, usize>,
    pub(super) first_after_fill_by_seq: BTreeMap<u64, &'a crate::contracts::AccountMark>,
    pub(super) first_exec_close_mark:
        BTreeMap<(u64, &'a str, crate::contracts::UtcTimestamp), &'a crate::contracts::AccountMark>,
    pub(super) min_signal_seq_by_time: BTreeMap<crate::contracts::UtcTimestamp, u64>,
    pub(super) min_completed_exec_close_by_open:
        BTreeMap<crate::contracts::UtcTimestamp, crate::contracts::UtcTimestamp>,
}

impl<'a> ModelVerifyIndexes<'a> {
    fn build(
        model: &'a ModelLedger,
        orders: BTreeMap<&'a str, &'a crate::contracts::OrderRecord>,
        signals: BTreeMap<&'a str, &'a crate::contracts::SignalRecord>,
        observations: &BTreeMap<&'a str, &'a crate::contracts::CandleObservation>,
        execution_resolution: crate::contracts::CandleInterval,
    ) -> Self {
        let signal_time_sequences = model
            .signals
            .iter()
            .map(|signal| {
                (
                    signal.context.accounting_event_time,
                    signal.context.event_seq,
                    signal.signal_id.as_str(),
                )
            })
            .collect();
        let episode_links = model
            .episodes
            .iter()
            .map(|episode| {
                (
                    episode.episode_id.as_str(),
                    (
                        episode
                            .fill_ids
                            .iter()
                            .map(crate::contracts::FillId::as_str)
                            .collect(),
                        episode
                            .order_ids
                            .iter()
                            .map(crate::contracts::OrderId::as_str)
                            .collect(),
                    ),
                )
            })
            .collect();
        let mut order_events_by_order: BTreeMap<&'a str, Vec<&'a crate::contracts::OrderRecord>> =
            BTreeMap::new();
        for event in &model.order_events {
            order_events_by_order
                .entry(event.order_id.as_str())
                .or_default()
                .push(event);
        }
        let mut fill_count_by_order: BTreeMap<&'a str, usize> = BTreeMap::new();
        for fill in &model.fills {
            *fill_count_by_order
                .entry(fill.order_id.as_str())
                .or_insert(0) += 1;
        }
        let mut first_after_fill_by_seq: BTreeMap<u64, &'a crate::contracts::AccountMark> =
            BTreeMap::new();
        let mut first_exec_close_mark: BTreeMap<
            (u64, &'a str, crate::contracts::UtcTimestamp),
            &'a crate::contracts::AccountMark,
        > = BTreeMap::new();
        for mark in &model.account_marks {
            match mark.kind {
                crate::contracts::MarkKind::AfterFill => {
                    first_after_fill_by_seq
                        .entry(mark.context.event_seq)
                        .or_insert(mark);
                }
                crate::contracts::MarkKind::ExecutionClose => {
                    first_exec_close_mark
                        .entry((
                            mark.context.event_seq,
                            mark.source_bar_id.as_str(),
                            mark.context.accounting_event_time,
                        ))
                        .or_insert(mark);
                }
                _ => {}
            }
        }
        let mut min_signal_seq_by_time: BTreeMap<crate::contracts::UtcTimestamp, u64> =
            BTreeMap::new();
        for signal in &model.signals {
            min_signal_seq_by_time
                .entry(signal.context.accounting_event_time)
                .and_modify(|min_seq| *min_seq = (*min_seq).min(signal.context.event_seq))
                .or_insert(signal.context.event_seq);
        }
        let min_completed_exec_close_by_open = Self::index_completed_exec_closes(
            &model.market.code(),
            observations,
            execution_resolution,
        );
        Self {
            orders,
            signals,
            signal_time_sequences,
            episode_links,
            order_events_by_order,
            fill_count_by_order,
            first_after_fill_by_seq,
            first_exec_close_mark,
            min_signal_seq_by_time,
            min_completed_exec_close_by_open,
        }
    }

    fn index_completed_exec_closes(
        market_code: &str,
        observations: &BTreeMap<&'a str, &'a crate::contracts::CandleObservation>,
        execution_resolution: crate::contracts::CandleInterval,
    ) -> BTreeMap<crate::contracts::UtcTimestamp, crate::contracts::UtcTimestamp> {
        let mut by_open: BTreeMap<crate::contracts::UtcTimestamp, crate::contracts::UtcTimestamp> =
            BTreeMap::new();
        for candidate in observations.values().copied() {
            if candidate.candle.market == market_code
                && candidate.candle.interval == execution_resolution
                && candidate.candle.completed
            {
                by_open
                    .entry(candidate.candle.open_time_utc)
                    .and_modify(|min_close| {
                        *min_close = (*min_close).min(candidate.candle.close_time_utc);
                    })
                    .or_insert(candidate.candle.close_time_utc);
            }
        }
        by_open
    }
}

struct Verifier<'a> {
    bundle: &'a RunBundle,
    findings: Vec<String>,
    checked_fills: u64,
    checked_marks: u64,
}

impl<'a> Verifier<'a> {
    fn new(bundle: &'a RunBundle) -> Self {
        Self {
            bundle,
            findings: Vec::new(),
            checked_fills: 0,
            checked_marks: 0,
        }
    }

    fn finding(&mut self, finding: impl Into<String>) {
        const MAX_FINDINGS: usize = 256;
        if self.findings.len() < MAX_FINDINGS {
            self.findings.push(finding.into());
        }
    }

    fn verify_models(
        &mut self,
        expected_models: &BTreeSet<String>,
        require_complete_sequence: bool,
    ) {
        let observations: BTreeMap<_, _> = self
            .bundle
            .datasets
            .iter()
            .flat_map(|dataset| {
                dataset
                    .observations
                    .iter()
                    .map(|observation| (observation.id.as_str(), observation))
            })
            .collect();
        let observation_count: usize =
            self.bundle.datasets.iter().fold(0_usize, |total, dataset| {
                total.saturating_add(dataset.observations.len())
            });
        if observations.len() != observation_count {
            self.finding("duplicate observation IDs across bundled datasets");
        }
        let mut model_ids = BTreeSet::new();
        let mut global_event_sequences = BTreeSet::new();
        for model in &self.bundle.models {
            if !model_ids.insert(model.model_id.as_str()) {
                self.finding(format!("duplicate model ID {}", model.model_id));
            }
            let admission = self
                .bundle
                .plan
                .admissions
                .iter()
                .find(|admission| admission.model_id == model.model_id)
                .cloned();
            match admission {
                Some(admission) => self.verify_model_binding(model, &admission),
                None => self.finding(format!(
                    "{} ledger has no frozen model admission",
                    model.model_id
                )),
            }
            self.verify_model(
                model,
                &observations,
                &mut global_event_sequences,
                require_complete_sequence,
            );
        }
        let actual_models: BTreeSet<_> = model_ids.into_iter().map(str::to_owned).collect();
        if &actual_models != expected_models {
            self.finding("model ledgers do not exactly cover the required admission scope");
        }
    }

    fn verify_model_binding(
        &mut self,
        model: &ModelLedger,
        admission: &crate::contracts::ModelAdmission,
    ) {
        let binding_valid = admission.market == model.market
            && admission.strategy == model.strategy.kind()
            && admission.policy_ref.as_ref() == model.strategy.policy_ref()
            && admission_status_matches(admission.status, model.status);
        let frozen_valid = strategy_binding(&self.bundle.plan, admission).is_ok()
            && model.strategy.program(&self.bundle.plan).is_ok();
        if !binding_valid || !frozen_valid {
            self.finding(format!(
                "{} ledger does not match its exact frozen model admission",
                model.model_id
            ));
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one audit boundary checks all cross-record links before exact accounting"
    )]
    fn verify_model(
        &mut self,
        model: &ModelLedger,
        observations: &BTreeMap<&str, &crate::contracts::CandleObservation>,
        global_event_sequences: &mut BTreeSet<u64>,
        require_complete_sequence: bool,
    ) {
        let previous_model_last = global_event_sequences.last().copied().unwrap_or(0);
        let signals: BTreeMap<_, _> = model
            .signals
            .iter()
            .map(|record| (record.signal_id.as_str(), record))
            .collect();
        let orders: BTreeMap<_, _> = model
            .orders
            .iter()
            .map(|record| (record.order_id.as_str(), record))
            .collect();
        let fills: BTreeMap<_, _> = model
            .fills
            .iter()
            .map(|record| (record.fill_id.as_str(), record))
            .collect();
        let episodes: BTreeMap<_, _> = model
            .episodes
            .iter()
            .map(|record| (record.episode_id.as_str(), record))
            .collect();
        if signals.len() != model.signals.len() {
            self.finding(format!("{} has duplicate signal IDs", model.model_id));
        }
        if orders.len() != model.orders.len() {
            self.finding(format!("{} has duplicate order IDs", model.model_id));
        }
        if fills.len() != model.fills.len() {
            self.finding(format!("{} has duplicate fill IDs", model.model_id));
        }
        if episodes.len() != model.episodes.len() {
            self.finding(format!("{} has duplicate episode IDs", model.model_id));
        }
        let mut event_contexts: Vec<_> = model
            .signals
            .iter()
            .map(|record| &record.context)
            .chain(model.order_events.iter().map(|record| &record.context))
            .chain(model.fills.iter().map(|record| &record.context))
            .chain(model.account_marks.iter().map(|record| &record.context))
            .collect();
        event_contexts.sort_by_key(|context| context.event_seq);
        let sequence_shape_valid = if event_contexts.is_empty() {
            !require_complete_sequence || model.last_event_seq == previous_model_last
        } else {
            (!require_complete_sequence
                || event_contexts.first().is_some_and(|context| {
                    previous_model_last
                        .checked_add(1)
                        .is_some_and(|expected| context.event_seq == expected)
                }))
                && event_contexts.windows(2).all(|pair| {
                    pair[0]
                        .event_seq
                        .checked_add(1)
                        .is_some_and(|expected| pair[1].event_seq == expected)
                })
                && event_contexts
                    .last()
                    .is_some_and(|context| context.event_seq == model.last_event_seq)
        };
        if !sequence_shape_valid {
            self.finding(format!(
                "{} event sequence has gaps or last_event_seq mismatch",
                model.model_id
            ));
        }
        if event_contexts
            .windows(2)
            .any(|pair| pair[0].accounting_event_time > pair[1].accounting_event_time)
        {
            self.finding(format!(
                "{} accounting times regress in event order",
                model.model_id
            ));
        }
        if model.status == crate::contracts::ModelStatus::Completed
            && model.account_marks.is_empty()
        {
            self.finding(format!(
                "{} completed without account marks",
                model.model_id
            ));
        }
        let blocked_or_skipped = matches!(
            model.status,
            crate::contracts::ModelStatus::BlockedData | crate::contracts::ModelStatus::Skipped
        );
        if blocked_or_skipped {
            let has_facts = !model.signals.is_empty()
                || !model.orders.is_empty()
                || !model.order_events.is_empty()
                || !model.fills.is_empty()
                || !model.episodes.is_empty()
                || !model.account_marks.is_empty();
            if has_facts
                || model
                    .status_reason
                    .as_deref()
                    .is_none_or(|reason| reason.is_empty() || reason.len() > 2_048)
            {
                self.finding(format!(
                    "{} blocked/skipped ledger must contain only a bounded status reason",
                    model.model_id
                ));
            }
        }

        let mut previous_policy_state: Option<&[crate::contracts::NamedPolicyValue]> = None;
        for signal in &model.signals {
            self.verify_context(model, &signal.context, global_event_sequences);
            if signal.source_bar_ids.is_empty()
                || signal
                    .source_bar_ids
                    .iter()
                    .any(|id| !observations.contains_key(id.as_str()))
            {
                self.finding(format!(
                    "{} signal {} has a missing source observation",
                    model.model_id, signal.signal_id
                ));
            }
            self.verify_signal_source(model, signal, observations);
            self.verify_policy_signal(model, signal, previous_policy_state);
            previous_policy_state = signal
                .policy_trace
                .as_ref()
                .map(|trace| trace.state_after.as_slice());
        }
        self.verify_order_history(model, &signals, &orders, &episodes, global_event_sequences);
        let mut filled_by_order: BTreeMap<&str, Option<Decimal>> = BTreeMap::new();
        for fill in &model.fills {
            filled_by_order
                .entry(fill.order_id.as_str())
                .and_modify(|sum| {
                    *sum = sum.and_then(|current| current.checked_add(fill.qty.get()));
                })
                .or_insert_with(|| Some(fill.qty.get()));
        }
        for order in &model.orders {
            self.verify_context_identity(model, &order.context);
            if !signals.contains_key(order.parent_signal_id.as_str()) {
                self.finding(format!(
                    "{} order {} has missing parent signal",
                    model.model_id, order.order_id
                ));
            }
            if order
                .episode_id
                .as_ref()
                .is_some_and(|id| !episodes.contains_key(id.as_str()))
            {
                self.finding(format!(
                    "{} order {} has a missing episode link",
                    model.model_id, order.order_id
                ));
            }
            if order.rule_snapshot_id != self.bundle.plan.spec.market_rules.id
                && !self
                    .bundle
                    .plan
                    .spec
                    .market_rules_history
                    .iter()
                    .any(|segment| segment.id == order.rule_snapshot_id)
            {
                self.finding(format!(
                    "{} order {} references an unfrozen rule snapshot",
                    model.model_id, order.order_id
                ));
            }
            if order.created_at > order.effective_at
                || order.effective_at > order.expires_at
                || order.expires_at > self.bundle.plan.spec.range.end()
                || !valid_order_status_quantity(order)
            {
                self.finding(format!(
                    "{} order {} has invalid lifecycle time or status quantity",
                    model.model_id, order.order_id
                ));
            }
            let filled = filled_by_order
                .get(order.order_id.as_str())
                .copied()
                .unwrap_or(Some(Decimal::ZERO));
            if filled.is_none_or(|value| {
                value != order.cumulative_filled_qty.get() || value > order.requested_qty.get()
            }) {
                self.finding(format!(
                    "{} order {} cumulative fill quantity mismatch",
                    model.model_id, order.order_id
                ));
            }
        }
        let indexes = ModelVerifyIndexes::build(
            model,
            orders,
            signals,
            observations,
            self.bundle.plan.spec.execution_resolution,
        );
        for fill in &model.fills {
            self.verify_context(model, &fill.context, global_event_sequences);
            self.checked_fills = self.checked_fills.saturating_add(1);
            if !indexes.orders.contains_key(fill.order_id.as_str())
                || !episodes.contains_key(fill.episode_id.as_str())
            {
                self.finding(format!(
                    "{} fill {} has an orphan order or episode link",
                    model.model_id, fill.fill_id
                ));
            }
            if !observations.contains_key(fill.source_bar_id.as_str()) {
                self.finding(format!(
                    "{} fill {} has a missing source observation",
                    model.model_id, fill.fill_id
                ));
            }
            self.verify_fill_causality(model, fill, &indexes, observations);
            if fill.price.get().checked_mul(fill.qty.get()) != Some(fill.notional.get()) {
                self.finding(format!(
                    "{} fill {} notional is not price times quantity",
                    model.model_id, fill.fill_id
                ));
            }
            let expected_fee = fill
                .notional
                .get()
                .checked_mul(fill.fee_bps.get())
                .and_then(|value| value.checked_div(Decimal::from(10_000_u32)));
            if expected_fee != Some(fill.fee.get()) {
                self.finding(format!(
                    "{} fill {} fee does not match notional and fee rate",
                    model.model_id, fill.fill_id
                ));
            }
            if fill.fill_observed || fill.execution_origin != "SIMULATED_ONLY" {
                self.finding(format!(
                    "{} fill {} falsely claims observed execution",
                    model.model_id, fill.fill_id
                ));
            }
            if fill.accounting_mark_seq <= fill.context.event_seq {
                self.finding(format!(
                    "{} fill {} has a non-causal accounting mark sequence",
                    model.model_id, fill.fill_id
                ));
            }
            if let Some((episode_fills, episode_orders)) =
                indexes.episode_links.get(fill.episode_id.as_str())
                && (!episode_fills.contains(fill.fill_id.as_str())
                    || !episode_orders.contains(fill.order_id.as_str()))
            {
                self.finding(format!(
                    "{} fill {} is absent from its episode links",
                    model.model_id, fill.fill_id
                ));
            }
        }
        let orders = &indexes.orders;
        let signals = &indexes.signals;
        for episode in &model.episodes {
            if episode.run_id != self.bundle.manifest.run_id
                || episode.model_id != model.model_id
                || episode.market != model.market
            {
                self.finding(format!(
                    "{} episode {} context mismatch",
                    model.model_id, episode.episode_id
                ));
            }
            if episode
                .fill_ids
                .iter()
                .any(|id| !fills.contains_key(id.as_str()))
                || episode
                    .order_ids
                    .iter()
                    .any(|id| !orders.contains_key(id.as_str()))
            {
                self.finding(format!(
                    "{} episode {} has orphan fact links",
                    model.model_id, episode.episode_id
                ));
            }
            if episode
                .realized_price_pnl
                .get()
                .checked_sub(episode.fees.get())
                .is_none_or(|net| !within_numeric_tolerance(episode.net_realized.get(), net))
            {
                self.finding(format!(
                    "{} episode {} net realized incorrectly accounts for fees",
                    model.model_id, episode.episode_id
                ));
            }
            let closing = if episode.status == crate::contracts::EpisodeStatus::Closed {
                episode
                    .fill_ids
                    .last()
                    .and_then(|id| fills.get(id.as_str()))
                    .copied()
                    .and_then(|fill| {
                        orders
                            .get(fill.order_id.as_str())
                            .copied()
                            .map(|order| (fill, order))
                    })
                    .and_then(|(fill, order)| {
                        signals
                            .get(order.parent_signal_id.as_str())
                            .copied()
                            .map(|signal| (fill, order, signal))
                    })
            } else {
                None
            };
            if let Err(error) = crate::reporting::episode_exit_details(episode, closing) {
                self.finding(format!(
                    "{} episode {} closing provenance mismatch: {error}",
                    model.model_id, episode.episode_id
                ));
            }
            self.verify_episode_accounting(model, episode, &fills);
        }
        for mark in &model.account_marks {
            self.verify_context(model, &mark.context, global_event_sequences);
            self.checked_marks = self.checked_marks.saturating_add(1);
            if !observations.contains_key(mark.source_bar_id.as_str()) {
                self.finding(format!(
                    "{} mark {} has a missing source observation",
                    model.model_id, mark.context.event_seq
                ));
            }
        }
        if model.status == crate::contracts::ModelStatus::Completed {
            self.verify_execution_close_marks(model, observations);
            self.verify_accounting(model);
        } else if !blocked_or_skipped {
            self.verify_accounting(model);
        }
    }

    fn verify_context(
        &mut self,
        model: &ModelLedger,
        context: &crate::contracts::EventContext,
        sequences: &mut BTreeSet<u64>,
    ) {
        self.verify_context_identity(model, context);
        if context.event_seq == 0
            || context.event_seq > model.last_event_seq
            || !sequences.insert(context.event_seq)
        {
            self.finding(format!(
                "{} event sequence {} is invalid or duplicated",
                model.model_id, context.event_seq
            ));
        }
    }

    fn verify_context_identity(
        &mut self,
        model: &ModelLedger,
        context: &crate::contracts::EventContext,
    ) {
        if context.run_id != self.bundle.manifest.run_id
            || context.model_id != model.model_id
            || context.market != model.market
        {
            self.finding(format!(
                "{} event {} context mismatch",
                model.model_id, context.event_seq
            ));
        }
    }

    fn finish(self) -> ValidationReport {
        ValidationReport {
            check_id: "F08_INDEPENDENT_LEDGER_V1".into(),
            status: if self.findings.is_empty() {
                ValidationStatus::Pass
            } else {
                ValidationStatus::Fail
            },
            run_id: Some(self.bundle.manifest.run_id.clone()),
            input_digest: self.bundle.plan.input_digest.clone(),
            checked_models: u64::try_from(self.bundle.models.len()).unwrap_or(u64::MAX),
            checked_fills: self.checked_fills,
            checked_marks: self.checked_marks,
            findings: self.findings,
        }
    }
}

fn is_protection_signal(signal: &crate::contracts::SignalRecord) -> bool {
    signal.reasons.iter().any(|reason| {
        matches!(
            reason,
            crate::contracts::ReasonCode::ProtectionStopLoss
                | crate::contracts::ReasonCode::ProtectionTakeProfit
                | crate::contracts::ReasonCode::ProtectionTrailingStop
        )
    })
}

fn within_numeric_tolerance(left: Decimal, right: Decimal) -> bool {
    left.checked_sub(right)
        .is_some_and(|residual| residual.abs() <= crate::contracts::NUMERIC_TOLERANCE)
}

fn valid_order_status_quantity(order: &crate::contracts::OrderRecord) -> bool {
    use crate::contracts::OrderStatus::{
        Cancelled, Created, Expired, Filled, PartiallyFilled, Rejected,
    };
    let cumulative = order.cumulative_filled_qty.get();
    let requested = order.requested_qty.get();
    match order.status {
        Created | Rejected => cumulative == Decimal::ZERO,
        PartiallyFilled => cumulative > Decimal::ZERO && cumulative < requested,
        Filled => cumulative == requested,
        Cancelled | Expired => cumulative <= requested,
    }
}

fn admission_status_matches(
    admission: crate::contracts::AdmissionStatus,
    model: crate::contracts::ModelStatus,
) -> bool {
    use crate::contracts::{AdmissionStatus, ModelStatus};
    match admission {
        AdmissionStatus::Eligible => matches!(
            model,
            ModelStatus::Completed | ModelStatus::Failed | ModelStatus::Skipped
        ),
        AdmissionStatus::BlockedData => model == ModelStatus::BlockedData,
    }
}

#[cfg(test)]
mod tests {
    use super::within_numeric_tolerance;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    #[test]
    fn aggregate_tolerance_accepts_boundary_and_rejects_larger_corruption() {
        let zero = Decimal::ZERO;
        let boundary = crate::contracts::NUMERIC_TOLERANCE;
        assert!(within_numeric_tolerance(zero, boundary));
        assert!(within_numeric_tolerance(
            zero,
            Decimal::from_str("0.0000000000000000000005").expect("measured residual")
        ));
        assert!(!within_numeric_tolerance(
            zero,
            Decimal::from_str("0.00000002").expect("corrupt residual")
        ));
    }
}
