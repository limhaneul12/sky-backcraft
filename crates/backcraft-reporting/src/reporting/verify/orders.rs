//! Order lifecycle history checks.

use super::Verifier;
use super::{is_protection_signal, valid_order_status_quantity};
use crate::contracts::{ContentHash, ModelLedger};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};

impl Verifier<'_> {
    pub(super) fn verify_order_history(
        &mut self,
        model: &ModelLedger,
        signals: &BTreeMap<&str, &crate::contracts::SignalRecord>,
        orders: &BTreeMap<&str, &crate::contracts::OrderRecord>,
        episodes: &BTreeMap<&str, &crate::contracts::EpisodeRecord>,
        global_event_sequences: &mut BTreeSet<u64>,
    ) {
        if model
            .order_events
            .windows(2)
            .any(|pair| pair[0].context.event_seq >= pair[1].context.event_seq)
        {
            self.finding(format!(
                "{} order_events are not append-only event-sequence order",
                model.model_id
            ));
        }
        let mut histories: BTreeMap<&str, Vec<&crate::contracts::OrderRecord>> = BTreeMap::new();
        for event in &model.order_events {
            self.verify_context(model, &event.context, global_event_sequences);
            histories
                .entry(event.order_id.as_str())
                .or_default()
                .push(event);
            if !orders.contains_key(event.order_id.as_str()) {
                self.finding(format!(
                    "{} order event {} has no final projection",
                    model.model_id, event.order_id
                ));
            }
            if !valid_order_status_quantity(event) {
                self.finding(format!(
                    "{} order event {} has invalid status quantity",
                    model.model_id, event.order_id
                ));
            }
            if !signals.contains_key(event.parent_signal_id.as_str()) {
                self.finding(format!(
                    "{} order event {} has missing parent signal",
                    model.model_id, event.order_id
                ));
            }
            if event
                .episode_id
                .as_ref()
                .is_some_and(|id| !episodes.contains_key(id.as_str()))
            {
                self.finding(format!(
                    "{} order event {} has a missing episode link",
                    model.model_id, event.order_id
                ));
            }
        }
        for order in &model.orders {
            let Some(history) = histories.get(order.order_id.as_str()) else {
                self.finding(format!(
                    "{} order {} has no lifecycle events",
                    model.model_id, order.order_id
                ));
                continue;
            };
            self.verify_one_order_history(
                model,
                order,
                history,
                signals.get(order.parent_signal_id.as_str()).copied(),
            );
        }
    }

    fn verify_one_order_history(
        &mut self,
        model: &ModelLedger,
        projection: &crate::contracts::OrderRecord,
        history: &[&crate::contracts::OrderRecord],
        parent_signal: Option<&crate::contracts::SignalRecord>,
    ) {
        let Some(first) = history.first() else {
            return;
        };
        let Some(last) = history.last() else {
            return;
        };
        if first.status != crate::contracts::OrderStatus::Created
            || first.cumulative_filled_qty.get() != Decimal::ZERO
        {
            self.finding(format!(
                "{} order {} lifecycle does not start at CREATED with zero fills",
                model.model_id, projection.order_id
            ));
        }
        let expected_effective = if parent_signal.is_some_and(is_protection_signal) {
            Some(first.created_at)
        } else {
            i64::try_from(self.bundle.plan.spec.latency_ms)
                .ok()
                .and_then(|latency_ms| {
                    first
                        .created_at
                        .0
                        .checked_add_signed(chrono::Duration::milliseconds(latency_ms))
                        .map(crate::contracts::UtcTimestamp)
                })
        };
        if first.context.accounting_event_time != first.created_at
            || expected_effective != Some(first.effective_at)
            || parent_signal.is_none_or(|signal| {
                first.created_at != signal.decision_available_at
                    || first.context.event_seq <= signal.context.event_seq
            })
        {
            self.finding(format!(
                "{} order {} creation/latency does not follow its parent decision",
                model.model_id, projection.order_id
            ));
        }
        for pair in history.windows(2) {
            let before = pair[0];
            let after = pair[1];
            if !legal_order_transition(before.status, after.status)
                || after.cumulative_filled_qty < before.cumulative_filled_qty
                || (before.status == crate::contracts::OrderStatus::PartiallyFilled
                    && after.status == crate::contracts::OrderStatus::PartiallyFilled
                    && after.cumulative_filled_qty == before.cumulative_filled_qty)
                || after.cumulative_filled_qty > after.requested_qty
                || !same_order_identity(before, after)
                || (before.episode_id.is_some() && before.episode_id != after.episode_id)
            {
                self.finding(format!(
                    "{} order {} has an illegal or inconsistent lifecycle transition",
                    model.model_id, projection.order_id
                ));
            }
        }
        match (
            ContentHash::of_value(projection),
            ContentHash::of_value(*last),
        ) {
            (Ok(projected), Ok(final_event)) if projected == final_event => {}
            _ => {
                self.finding(format!(
                    "{} order {} final projection does not match its last lifecycle event",
                    model.model_id, projection.order_id
                ));
            }
        }
    }
}

fn legal_order_transition(
    before: crate::contracts::OrderStatus,
    after: crate::contracts::OrderStatus,
) -> bool {
    use crate::contracts::OrderStatus::{
        Cancelled, Created, Expired, Filled, PartiallyFilled, Rejected,
    };
    matches!(
        (before, after),
        (
            Created,
            PartiallyFilled | Filled | Cancelled | Rejected | Expired
        ) | (
            PartiallyFilled,
            PartiallyFilled | Filled | Cancelled | Expired
        )
    )
}

fn same_order_identity(
    before: &crate::contracts::OrderRecord,
    after: &crate::contracts::OrderRecord,
) -> bool {
    before.order_id == after.order_id
        && before.parent_signal_id == after.parent_signal_id
        && before.side == after.side
        && before.order_type == after.order_type
        && before.requested_price == after.requested_price
        && before.requested_qty == after.requested_qty
        && before.created_at == after.created_at
        && before.effective_at == after.effective_at
        && before.expires_at == after.expires_at
        && before.rule_snapshot_id == after.rule_snapshot_id
        && before.policy_version == after.policy_version
        && before.order_origin == after.order_origin
}
