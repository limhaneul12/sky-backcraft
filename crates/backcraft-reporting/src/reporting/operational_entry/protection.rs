//! Snapshot of LIVE stop-loss prerequisites. The actual sell must still pass
//! the exchange rule refresh, admission and send checks at decision time.

use backcraft_contracts::{
    AssetQuantity, AutomationAccountRiskProjection, AutomationDataSource, AutomationFreshness,
    AutomationProtectionAvailability, AutomationProtectionBlocker as Blocker,
    AutomationProtectionStatus as Status, AutomationSessionMode, AutomationSessionState,
    AutomationSessionView, PriceKrw, UtcTimestamp,
};
use backcraft_engine::automation::VerifiedMarketRules;
use rust_decimal::{Decimal, RoundingStrategy};

#[cfg(test)]
mod tests;

/// Storage's account-flow fence reason (`protective_exit`).
const ACCOUNT_FLOW_FENCE: &str = "LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Open,
    Blocked,
    Emergency,
}

pub struct Controls {
    pub admission: Admission,
    pub live_send_enabled: bool,
    pub market_ready: bool,
    pub private_ready: bool,
}

/// An owned position is derived from session fills minus releases, never
/// from total exchange inventory or the availability of the review report.
#[must_use]
pub fn project(
    session: &AutomationSessionView,
    controls: &Controls,
    observed_at: UtcTimestamp,
    mark: Option<PriceKrw>,
    rules: Option<&VerifiedMarketRules>,
    loss_waiver: bool,
) -> Option<AutomationProtectionAvailability> {
    if session.mode != AutomationSessionMode::Live {
        return None;
    }
    let mut projection = AutomationProtectionAvailability {
        status: Status::Unknown,
        strategy_quantity: session.releasable_quantity,
        hard_stop_configured: matches!(session.risk.hard_stop_loss_bps, Some(1..=10_000)),
        blockers: Vec::new(),
    };
    let blockers = &mut projection.blockers;
    let Some(quantity) = session.releasable_quantity else {
        blockers.push(Blocker::PositionUnknown);
        return Some(projection);
    };
    if quantity.get().is_zero() && session.unresolved_order_count == 0 {
        projection.status = Status::NoPosition;
        return Some(projection);
    }
    if session.unresolved_order_count > 0
        || session.account_risk.as_ref().is_some_and(|account| {
            account
                .admission_block_reasons
                .iter()
                .any(|reason| reason == "UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED")
        })
    {
        blockers.push(Blocker::UnresolvedOrders);
    }
    if quantity.get().is_zero() {
        // A pending order may already have filled at the venue.
        return Some(projection);
    }
    let held = stop_runs_while_held(session);
    if session.state != AutomationSessionState::Running && !held {
        blockers.push(Blocker::SessionNotRunning);
    }
    let unexplained = session
        .account_risk
        .as_ref()
        .and_then(|account| account.external_account_flow.as_ref())
        .and_then(|flow| flow.unexplained.as_ref());
    let reconciliation_required = if held {
        // A held stop sells only while the venue holds at least the ledger's
        // base coins; with no flow evidence under the fence, that is unknown.
        unexplained.map_or(session.recovery_reason.is_some(), |flow| {
            flow.asset_deltas.iter().any(|asset| {
                asset.currency == session.market.base.code() && asset.delta.get() < Decimal::ZERO
            })
        })
    } else {
        session.state == AutomationSessionState::NeedsReconciliation
            || session.recovery_reason.is_some()
            || unexplained.is_some()
    };
    if reconciliation_required {
        blockers.push(Blocker::ReconciliationRequired);
    }
    if !projection.hard_stop_configured {
        blockers.push(Blocker::HardStopNotConfigured);
    } else if let Some(trigger) = session
        .protection
        .filter(|stop| stop.protection_active && stop.strategy_reference_price.is_some())
        .and_then(|stop| stop.stop_loss_trigger_price)
    {
        if let Some(reason) = order_blocker(session, quantity, trigger, mark, rules, observed_at) {
            blockers.push(reason);
        }
    } else if session.state == AutomationSessionState::Running || held {
        blockers.push(Blocker::TriggerUnavailable);
    }
    check_controls(session, controls, blockers);
    if let Some(account) = &session.account_risk {
        check_account(
            account,
            quantity,
            observed_at,
            session,
            loss_waiver,
            blockers,
        );
    } else {
        blockers.push(Blocker::AccountUnavailable);
    }
    projection.status = if blockers.is_empty() {
        Status::Ready
    } else if blockers.iter().all(|blocker| {
        matches!(
            blocker,
            Blocker::AccountUnavailable | Blocker::OrderRulesUnknown | Blocker::AdmissionUnknown
        )
    }) {
        Status::Unknown
    } else {
        Status::Blocked
    };
    Some(projection)
}

/// The hard stop still runs while the LIVE session is held: paused with no
/// recovery reason, or under (or paused under) the account-flow fence.
/// Mirrors storage's `protective_exit` scope; entries stay refused there.
fn stop_runs_while_held(session: &AutomationSessionView) -> bool {
    matches!(
        (session.state, session.recovery_reason.as_deref()),
        (
            AutomationSessionState::NeedsReconciliation | AutomationSessionState::Paused,
            Some(ACCOUNT_FLOW_FENCE)
        ) | (AutomationSessionState::Paused, None)
    )
}

fn check_controls(
    session: &AutomationSessionView,
    controls: &Controls,
    blockers: &mut Vec<Blocker>,
) {
    let account = session.account_risk.as_ref();
    if !controls.market_ready && !blockers.contains(&Blocker::MarketNotReady) {
        blockers.push(Blocker::MarketNotReady);
    }
    if !controls.private_ready {
        blockers.push(Blocker::PrivateNotReady);
    }
    if controls.admission == Admission::Emergency
        || account.is_some_and(|account| account.risk.emergency_latched)
    {
        blockers.push(Blocker::EmergencyStop);
    }
    if controls.admission == Admission::Blocked
        || account.is_some_and(|account| {
            !account.risk.live_grant_active
                || account
                    .admission_block_reasons
                    .iter()
                    .any(|reason| reason == "ORDER_ADMISSION_BLOCKED")
        })
    {
        blockers.push(Blocker::AdmissionBlocked);
    }
    if !controls.live_send_enabled
        || account.is_some_and(|account| !account.capabilities.live_effects_enabled)
    {
        blockers.push(Blocker::LiveSendDisabled);
    }
}

fn check_account(
    account: &AutomationAccountRiskProjection,
    quantity: AssetQuantity,
    now: UtcTimestamp,
    session: &AutomationSessionView,
    loss_waiver: bool,
    blockers: &mut Vec<Blocker>,
) {
    let balance = &account.balance;
    if balance.source != AutomationDataSource::UpbitLiveRead
        || balance.freshness != AutomationFreshness::Fresh
        || !fresh(
            balance.observed_at_utc,
            now,
            session.risk.max_balance_age_seconds,
        )
    {
        blockers.push(Blocker::BalanceNotFresh);
    }
    let feed_age = session.risk.max_feed_age_seconds;
    if !blockers.contains(&Blocker::FeedNotFresh)
        && (account.feed.source != AutomationDataSource::UpbitPublicFeed
            || account.feed.freshness != AutomationFreshness::Fresh
            || account.feed.observation_close_at_utc != session.last_finalized_candle_at
            || !fresh(account.feed.received_at_utc, now, feed_age)
            || !fresh(session.last_finalized_candle_at, now, feed_age))
    {
        blockers.push(Blocker::FeedNotFresh);
    }
    let free = balance
        .base_free
        .filter(|free| balance.base_total.is_some_and(|total| *free <= total))
        .zip(balance.base_local_reserved)
        .and_then(|(free, reserved)| free.get().checked_sub(reserved.get()));
    match free {
        None => blockers.push(Blocker::AccountUnavailable),
        Some(amount) if amount < quantity.get() => blockers.push(Blocker::InsufficientFreeBalance),
        Some(_) => {}
    }
    let usage = &account.risk;
    if usage.open_order_count >= usage.open_order_limit
        || usage
            .orders_in_interval
            .is_some_and(|used| used >= usage.orders_per_interval_limit)
    {
        blockers.push(Blocker::OrderLimit);
    }
    // Entry budgets are not exit gates. Storage owns the exact list of loss
    // reasons waived only for a reducing sell with sufficient free balance.
    let loss_only = account.effective_loss.admission_blocked && loss_waiver;
    // A held stop is not refused by the hold itself (judged above).
    let held = stop_runs_while_held(session);
    let held_reason = |reason: &String| {
        held && (reason == "SESSION_NOT_RUNNING"
            || reason.strip_prefix("RECOVERY:") == Some(ACCOUNT_FLOW_FENCE))
    };
    // An entry-only reason refuses a buy, never the stop's sell.
    let entry_only = |reason: &String| super::ENTRY_ONLY_REASONS.contains(&reason.as_str());
    let not_a_stop_gate = |reason: &String| held_reason(reason) || entry_only(reason);
    let reasons = &account.admission_block_reasons;
    let unclassified = reasons
        .iter()
        .filter(|reason| !not_a_stop_gate(reason))
        .any(|reason| !loss_only || !account.effective_loss.block_reasons.contains(reason));
    // Storage clears `can_submit_orders` for an entry-only reason too; then it says nothing
    // about the stop.
    let entry_only_cleared = reasons.iter().any(entry_only) && reasons.iter().all(not_a_stop_gate);
    if account.effective_loss.admission_blocked
        && !loss_waiver
        && !blockers.contains(&Blocker::AdmissionBlocked)
    {
        blockers.push(Blocker::AdmissionBlocked);
    } else if usage.orders_in_interval.is_none()
        || (blockers
            .iter()
            .all(|reason| *reason == Blocker::OrderRulesUnknown)
            && (unclassified
                || (!account.capabilities.can_submit_orders
                    && !loss_only
                    && !held
                    && !entry_only_cleared)))
    {
        blockers.push(Blocker::AdmissionUnknown);
    }
}

fn fresh(at: Option<UtcTimestamp>, now: UtcTimestamp, limit: u32) -> bool {
    at.is_some_and(|at| at <= now && (now.0 - at.0).num_seconds() <= i64::from(limit))
}

fn order_blocker(
    session: &AutomationSessionView,
    quantity: AssetQuantity,
    trigger: PriceKrw,
    mark: Option<PriceKrw>,
    rules: Option<&VerifiedMarketRules>,
    now: UtcTimestamp,
) -> Option<Blocker> {
    let volume = quantity
        .get()
        .round_dp_with_strategy(8, RoundingStrategy::ToZero);
    if volume.is_zero() {
        return Some(Blocker::OrderBounds);
    }
    let Some(rules) = rules.filter(|rules| {
        rules.market == session.market.code()
            && rules.source_mode == session.mode
            && fresh(
                Some(rules.observed_at_utc),
                now,
                session.risk.max_balance_age_seconds,
            )
            && rules.ask_min_total > Decimal::ZERO
            && rules.max_total >= rules.ask_min_total
            && (Decimal::ZERO..=Decimal::new(1, 1)).contains(&rules.ask_fee)
    }) else {
        return Some(Blocker::OrderRulesUnknown);
    };
    if rules.state != "active" || !rules.ask_types.iter().any(|kind| kind == "market") {
        return Some(Blocker::MarketNotReady);
    }
    let Some(mark) = mark else {
        return Some(Blocker::FeedNotFresh);
    };
    for price in [mark, trigger] {
        let Some(amount) = volume.checked_mul(price.get()) else {
            return Some(Blocker::OrderRulesUnknown);
        };
        if amount < rules.ask_min_total || amount > rules.max_total {
            return Some(Blocker::OrderBounds);
        }
    }
    None
}
