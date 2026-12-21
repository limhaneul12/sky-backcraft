//! Load control for the overview: one computation per service at a time (single-flight), a
//! short TTL on the finished result, a per-call paper scan budget, and a memo of STOPPED paper
//! sessions' closed-episode results, which never change once stopped.

use super::super::Inner;
use super::PaperTrades;
use crate::contracts::{
    LabError, PaperSessionId, PaperSessionState, PaperSessionView, PortfolioOverview,
};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// How long a finished overview is served as-is; it carries its own `as_of_utc`.
pub(super) const CACHE_TTL: Duration = Duration::from_secs(30);
/// Event rows one overview call may scan across paper sessions. Not below the per-session cap,
/// so an oversized session reports its permanent reason, never the budget.
pub(super) const PAPER_SCAN_EVENT_BUDGET: u64 = 200_000;

/// One paper session's closed-episode result for a STOPPED `(session_id, sequence)`.
pub(super) type PaperMemo = BTreeMap<(PaperSessionId, u64), PaperTrades>;

#[derive(Default)]
pub(super) struct OverviewCache {
    pub(super) last: Option<(Instant, PortfolioOverview, Arc<super::LiveReviewPass>)>,
    pub(super) paper_memo: PaperMemo,
}

pub(super) type CacheSlot = Arc<tokio::sync::Mutex<OverviewCache>>;

/// Per-service slots; the `Weak` keeps the service's allocation, so a live address is never
/// reused by another service while its entry exists.
static SLOTS: Mutex<Vec<(Weak<Inner>, CacheSlot)>> = Mutex::new(Vec::new());

/// The cache slot of this service, created on first use; dropped services are pruned.
pub(super) fn slot(inner: &Arc<Inner>) -> Result<CacheSlot, LabError> {
    let mut slots = SLOTS
        .lock()
        .map_err(|_| LabError::Internal("portfolio overview cache lock poisoned".into()))?;
    slots.retain(|(owner, _)| owner.strong_count() > 0);
    if let Some((_, slot)) = slots
        .iter()
        .find(|(owner, _)| std::ptr::eq(owner.as_ptr(), Arc::as_ptr(inner)))
    {
        return Ok(Arc::clone(slot));
    }
    let slot = CacheSlot::default();
    slots.push((Arc::downgrade(inner), Arc::clone(&slot)));
    Ok(slot)
}

pub(super) fn fresh(computed_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(computed_at) < CACHE_TTL
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PaperStep {
    Memoized(PaperTrades),
    Scan,
    BudgetExhausted,
}

/// What to do for each roster session, in roster order. Memoized sessions cost nothing; the
/// budget goes to unmemoized STOPPED sessions first (a debt paid once), then to the rest.
/// A session above the per-session cap costs nothing: storage refuses it without scanning.
pub(super) fn plan_paper_scans(
    views: &[PaperSessionView],
    memo: &PaperMemo,
    per_session_cap: u64,
    budget: u64,
) -> Vec<PaperStep> {
    let mut steps: Vec<Option<PaperStep>> = views
        .iter()
        .map(|view| {
            memo.get(&(view.session_id.clone(), view.sequence))
                .cloned()
                .map(PaperStep::Memoized)
        })
        .collect();
    let stopped = |view: &PaperSessionView| view.state == PaperSessionState::Stopped;
    let order = (0..views.len())
        .filter(|&i| stopped(&views[i]))
        .chain((0..views.len()).filter(|&i| !stopped(&views[i])));
    let mut remaining = budget;
    for index in order {
        if steps[index].is_some() {
            continue;
        }
        let events = views[index].event_count;
        let cost = if events > per_session_cap { 0 } else { events };
        steps[index] = Some(if cost <= remaining {
            remaining -= cost;
            PaperStep::Scan
        } else {
            PaperStep::BudgetExhausted
        });
    }
    steps
        .into_iter()
        .map(|step| step.unwrap_or(PaperStep::BudgetExhausted))
        .collect()
}

/// Keep only memo entries for sessions still in the roster at the same sequence.
pub(super) fn prune_memo(memo: &mut PaperMemo, views: &[PaperSessionView]) {
    memo.retain(|(id, sequence), _| {
        views
            .iter()
            .any(|view| &view.session_id == id && view.sequence == *sequence)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(id: &str, state: &str, events: u64) -> Result<PaperSessionView, LabError> {
        Ok(serde_json::from_value(serde_json::json!({
            "session_id": id, "origin_request_id": "req-1", "state": state,
            "sequence": events,
            "policy_ref": {
                "policy_id": crate::contracts::PolicyId::from_seed("p"),
                "revision_id": crate::contracts::PolicyRevisionId::from_seed("r"),
                "definition_digest": crate::contracts::ContentHash::of_bytes(b"d")
            },
            "decision_interval": "h1", "execution_resolution": "h1", "mode": "SIMULATED",
            "created_at": "2026-01-01T00:00:00Z", "started_at": "2026-01-01T00:00:00Z",
            "paused_at": null, "stopped_at": null, "last_evaluated_at": null,
            "event_count": events, "markets": []
        }))?)
    }

    #[test]
    fn scan_budget_pays_stopped_debt_first_and_memo_costs_nothing()
    -> Result<(), Box<dyn std::error::Error>> {
        let views = [
            view("running-1", "RUNNING", 60)?,
            view("stopped-1", "STOPPED", 50)?,
            view("stopped-2", "STOPPED", 40)?,
            view("huge", "RUNNING", 10_000)?,
        ];
        let mut memo = PaperMemo::new();
        memo.insert((views[2].session_id.clone(), 40), Ok(Vec::new()));
        let steps = plan_paper_scans(&views, &memo, 1_000, 100);
        assert_eq!(
            steps,
            [
                PaperStep::BudgetExhausted,
                PaperStep::Scan,
                PaperStep::Memoized(Ok(Vec::new())),
                PaperStep::Scan,
            ]
        );
        prune_memo(&mut memo, &views[..2]);
        assert!(memo.is_empty());
        Ok(())
    }

    #[test]
    fn a_result_is_fresh_only_within_the_ttl() {
        let at = Instant::now();
        let just_inside = CACHE_TTL.saturating_sub(Duration::from_millis(1));
        assert!(fresh(at, at + just_inside));
        assert!(!fresh(at, at + CACHE_TTL));
    }
}
