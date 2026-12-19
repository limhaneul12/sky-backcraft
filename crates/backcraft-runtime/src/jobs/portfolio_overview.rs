//! Cross-session `PortfolioOverview` builder over LIVE and PAPER sessions, kept as separate books.
//!
//! The async method only gathers per-session facts; `build_overview` folds them. Trade
//! statistics fold raw totals and derive every ratio once (`TradeStatsFold`); P&L is a sum only
//! when every contributing session has the value, otherwise null with the reasons. Load control
//! (single-flight, TTL, scan budget, stopped-session memo) lives in `cache`. The LIVE pass
//! also carries each session's per-sale realized steps, so the LIVE P&L waveform reads the same
//! cached reviews and never runs its own.

mod cache;

use super::JobService;
use crate::contracts::{
    AutomationReviewMetric, LabError, MAX_PNL_WAVEFORM_DAYS, MAX_PNL_WAVEFORM_FILLS, ModeOverview,
    ModePnl, PaperSessionState, PaperSessionView, PortfolioOverview, SignedAmount, UtcTimestamp,
};
use backcraft_reporting::reporting::automation_review::{
    SESSION_SUMMARY_CORRUPT, SessionRealizedSteps, TradeStatsFold, build_realized_steps,
};
use backcraft_storage::storage::{PaperOverviewRoster, SessionStateCounts};
use cache::{PaperMemo, PaperStep};
use rust_decimal::Decimal;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Instant;

/// The LIVE roster bound, the same as the live-ops roster's.
pub(super) const LIVE_ROSTER_LIMIT: usize = 100;
const PAPER_ROSTER_LIMIT: usize = 50;
const MAX_PAPER_SCANNED_EVENTS: u64 = 50_000;
const MAX_PAPER_CLOSED_EPISODES: usize = 10_000;

const LIVE_ROSTER_TRUNCATED: &str = "LIVE_ROSTER_TRUNCATED";
const PAPER_ROSTER_TRUNCATED: &str = "PAPER_ROSTER_TRUNCATED";
const PAPER_SCAN_BUDGET_EXHAUSTED: &str = "PAPER_SCAN_BUDGET_EXHAUSTED";
/// Transient: the shared saved-review capacity was full; a later call retries.
pub(super) const REVIEW_CAPACITY_BUSY: &str = "REVIEW_CAPACITY_BUSY";
/// Permanent: the session's review exceeds the fact or byte cap.
const REVIEW_SNAPSHOT_TOO_LARGE: &str = "REVIEW_SNAPSHOT_TOO_LARGE";
const REVIEW_RESOURCE_LIMIT: &str = "REVIEW_RESOURCE_LIMIT";
const REVIEW_FAILED: &str = "REVIEW_FAILED";
/// The message `bounded_saved_review` refuses with when every review permit is held.
const REVIEW_BUDGET_FULL_MESSAGE: &str = crate::contracts::SAVED_REVIEW_CAPACITY_FULL_MESSAGE;
const PAPER_MARK_UNAVAILABLE: &str = "PAPER_MARK_UNAVAILABLE";
const PAPER_FEES_NOT_SPLIT: &str = "PAPER_FEES_NOT_ALLOCATED_TO_OPEN_POSITION";

const BASIS_NOTE: &str = "All amounts are KRW and net of fees. LIVE and PAPER are separate books \
    and are never summed. Win rate, profit factor (winning net total / losing net absolute total), \
    payoff ratio (average net win / average absolute net loss) and expectancy (net total / closed) \
    are derived from totals folded across sessions, never averaged per session. A win is a closed \
    trade with net > 0, a loss net < 0, breakeven net = 0.";
const REALIZED_NOTE: &str = "pnl.realized_krw includes partial exits of still-open positions; \
    trades.net_realized_krw covers closed round trips only, so the two can differ.";
const LIVE_TRADES_NOTE: &str = "LIVE trades are the sessions' 0 -> >0 -> 0 episodes; episodes \
    touched by an external position release are excluded.";
const PAPER_TRADES_NOTE: &str = "PAPER trades are the closed episode records in each session's \
    saved ledger (net of entry and exit fees). PAPER realized and unrealized are reported only \
    when every market is flat, because paper fees are not allocated to open positions.";

impl JobService {
    /// Fold every LIVE and every PAPER session into one overview per mode.
    ///
    /// Concurrent callers share one computation, and a result younger than `CACHE_TTL` is
    /// returned as-is with its original `as_of_utc`.
    ///
    /// # Errors
    /// Propagates roster/count storage failures and cancellation. A session whose review fails
    /// contributes nothing and makes the overview partial. Errors are never cached.
    pub async fn portfolio_overview(&self) -> Result<PortfolioOverview, LabError> {
        Ok(self.cached_overview().await?.0)
    }

    /// The LIVE reviews behind the latest overview, under the same single flight and TTL.
    ///
    /// # Errors
    /// As [`Self::portfolio_overview`].
    pub(super) async fn live_review_pass(&self) -> Result<Arc<LiveReviewPass>, LabError> {
        Ok(self.cached_overview().await?.1)
    }

    async fn cached_overview(&self) -> Result<(PortfolioOverview, Arc<LiveReviewPass>), LabError> {
        let slot = cache::slot(&self.inner)?;
        let mut cache = slot.lock().await;
        let started = Instant::now();
        if let Some((computed_at, overview, live)) = &cache.last
            && cache::fresh(*computed_at, started)
        {
            return Ok((overview.clone(), Arc::clone(live)));
        }
        let (overview, live) = self
            .compute_portfolio_overview(&mut cache.paper_memo)
            .await?;
        let live = Arc::new(live);
        cache.last = Some((started, overview.clone(), Arc::clone(&live)));
        Ok((overview, live))
    }

    /// One sequential pass: at most one review permit is held at a time, and the task yields
    /// between sessions so queued owner commands interleave.
    async fn compute_portfolio_overview(
        &self,
        paper_memo: &mut PaperMemo,
    ) -> Result<(PortfolioOverview, LiveReviewPass), LabError> {
        let as_of_utc = UtcTimestamp::now();
        let pass = self.live_review_pass_at(as_of_utc).await?;
        let (live_counts, roster) = self
            .inner
            .database
            .call("portfolio_overview_roster", |store| {
                Ok((
                    store.portfolio_live_session_counts()?,
                    store.portfolio_paper_roster(PAPER_ROSTER_LIMIT)?,
                ))
            })
            .await?;
        let steps = cache::plan_paper_scans(
            &roster.views,
            paper_memo,
            MAX_PAPER_SCANNED_EVENTS,
            cache::PAPER_SCAN_EVENT_BUDGET,
        );
        // One owner call per session so queued writes interleave with the scans.
        let mut paper = Vec::with_capacity(roster.views.len());
        for (view, step) in roster.views.iter().zip(steps) {
            let trades = match step {
                PaperStep::Memoized(trades) => trades,
                PaperStep::BudgetExhausted => Err(PAPER_SCAN_BUDGET_EXHAUSTED),
                PaperStep::Scan => {
                    let scanned = view.clone();
                    let trades = self
                        .inner
                        .database
                        .call("portfolio_overview_paper_episodes", move |store| {
                            store.portfolio_paper_closed_episode_nets(
                                &scanned,
                                MAX_PAPER_SCANNED_EVENTS,
                                MAX_PAPER_CLOSED_EPISODES,
                            )
                        })
                        .await?;
                    if view.state == PaperSessionState::Stopped {
                        paper_memo.insert((view.session_id.clone(), view.sequence), trades.clone());
                    }
                    tokio::task::yield_now().await;
                    trades
                }
            };
            paper.push(trades);
        }
        cache::prune_memo(paper_memo, &roster.views);
        let overview = build_overview(
            as_of_utc,
            live_counts,
            &pass.sessions,
            pass.truncated,
            &roster,
            &paper,
        )?;
        Ok((overview, pass))
    }

    /// The LIVE half of the pass, at most one review permit at a time.
    async fn live_review_pass_at(
        &self,
        as_of_utc: UtcTimestamp,
    ) -> Result<LiveReviewPass, LabError> {
        // The widest waveform window; the steps are checked against the whole review first.
        let window_start = super::pnl_waveform::kst_window_start(as_of_utc, MAX_PNL_WAVEFORM_DAYS)?;
        let (views, live_truncated) = self.automation_live_sessions(LIVE_ROSTER_LIMIT).await?;
        let mut live = Vec::with_capacity(views.len());
        let mut beyond_kept_fills = None;
        for view in views {
            let session_id = view.session_id;
            let review_id = session_id.clone();
            let report = self
                .bounded_saved_review(
                    "portfolio_overview_live_review",
                    move |store| store.automation_review_snapshot(&review_id),
                    move |snapshot| {
                        let mut steps = build_realized_steps(&snapshot)?;
                        steps.steps.retain(|step| step.at_utc >= window_start);
                        steps.steps.shrink_to_fit();
                        steps
                            .fills
                            .retain(|row| row.stored_trade_time_utc >= window_start);
                        Ok(steps)
                    },
                )
                .await;
            live.push(match report {
                Ok(report) => Ok(report),
                Err(error @ LabError::Cancelled(_)) => return Err(error),
                Err(error) => {
                    tracing::warn!(
                        target: crate::log_target::JOBS,
                        event = "portfolio_overview_live_review_unavailable",
                        %session_id,
                        %error,
                    );
                    Err(review_failure(&error))
                }
            });
            // Hold only the fills a waveform can show, never every session's whole window.
            beyond_kept_fills = backcraft_storage::storage::keep_newest_live_fills(
                &mut live,
                MAX_PNL_WAVEFORM_FILLS,
                beyond_kept_fills,
            );
            tokio::task::yield_now().await;
        }
        Ok(LiveReviewPass {
            as_of_utc,
            truncated: live_truncated,
            sessions: live,
            beyond_kept_fills,
        })
    }
}

/// Why a LIVE review failed: busy is retried by a later call; too large is permanent.
fn review_failure(error: &LabError) -> &'static str {
    match error {
        LabError::ResourceLimit(message) if message == REVIEW_BUDGET_FULL_MESSAGE => {
            REVIEW_CAPACITY_BUSY
        }
        LabError::ResourceLimit(message)
            if message.starts_with("automation review snapshot is ")
                || message.starts_with("automation review has ")
                || message.starts_with("automation review snapshot exceeds ") =>
        {
            REVIEW_SNAPSHOT_TOO_LARGE
        }
        LabError::ResourceLimit(_) => REVIEW_RESOURCE_LIMIT,
        _ => REVIEW_FAILED,
    }
}

pub(super) type LiveReview = Result<SessionRealizedSteps, &'static str>;

/// One overview's LIVE reviews: the cumulative realized P&L and the LIVE waveform both read it.
/// Steps are kept from the widest waveform window's start; fills only those a waveform can show.
pub(super) struct LiveReviewPass {
    pub(super) as_of_utc: UtcTimestamp,
    /// More LIVE sessions exist than were read; no LIVE P&L total is trustworthy.
    pub(super) truncated: bool,
    pub(super) sessions: Vec<LiveReview>,
    /// From `keep_newest_live_fills`: keeps the waveform's `fills_capped` exact.
    pub(super) beyond_kept_fills: Option<UtcTimestamp>,
}
type PaperTrades = Result<Vec<SignedAmount>, &'static str>;

fn build_overview(
    as_of_utc: UtcTimestamp,
    live_counts: SessionStateCounts,
    live: &[LiveReview],
    live_truncated: bool,
    paper: &PaperOverviewRoster,
    paper_trades_by_session: &[PaperTrades],
) -> Result<PortfolioOverview, LabError> {
    if paper.views.len() != paper_trades_by_session.len() {
        return Err(LabError::Internal(
            "paper overview trades do not match the roster".into(),
        ));
    }
    let mut notes = vec![
        BASIS_NOTE.to_owned(),
        REALIZED_NOTE.to_owned(),
        LIVE_TRADES_NOTE.to_owned(),
        PAPER_TRADES_NOTE.to_owned(),
    ];

    let live_fold = fold_live(live, live_truncated)?;
    let paper_fold = fold_paper(paper, paper_trades_by_session)?;

    for (mode, truncated, limit) in [
        ("LIVE", live_truncated, LIVE_ROSTER_LIMIT),
        ("PAPER", paper.truncated, PAPER_ROSTER_LIMIT),
    ] {
        if truncated {
            notes.push(format!(
                "{mode} roster truncated at {limit} sessions (non-terminal first, then newest): \
                 P&L totals are null and trade statistics cover the read sessions only."
            ));
        }
    }
    for (mode, fold) in [("LIVE", &live_fold), ("PAPER", &paper_fold)] {
        for (reason, count) in &fold.gaps {
            notes.push(format!(
                "{mode} sessions excluded from trade statistics: {reason}:{count}."
            ));
        }
    }

    let not_read = |counts: SessionStateCounts, read: usize| {
        counts
            .total
            .saturating_sub(u64::try_from(read).unwrap_or(u64::MAX))
    };
    let live_excluded = live_fold
        .trades
        .unavailable()
        .saturating_add(not_read(live_counts, live.len()));
    let paper_excluded = paper_fold
        .trades
        .unavailable()
        .saturating_add(not_read(paper.counts, paper.views.len()));
    let partial = live_truncated || paper.truncated || live_excluded > 0 || paper_excluded > 0;
    if partial {
        notes.insert(
            0,
            format!(
                "PARTIAL: {} session(s) excluded from trade statistics (LIVE {live_excluded}, \
                 PAPER {paper_excluded}); totals and ratios cover the remaining sessions only.",
                live_excluded.saturating_add(paper_excluded)
            ),
        );
    }
    Ok(PortfolioOverview {
        as_of_utc,
        live: mode_overview(live_counts, live_fold)?,
        paper: mode_overview(paper.counts, paper_fold)?,
        partial,
        roster_truncated: live_truncated || paper.truncated,
        notes,
    })
}

/// One mode's P&L sums, trade fold and excluded-session reasons.
struct ModeFold {
    pnl: PnlFold,
    trades: TradeStatsFold,
    gaps: BTreeMap<String, u64>,
}

impl ModeFold {
    fn new(truncated: Option<&str>) -> Self {
        Self {
            pnl: PnlFold::new(truncated),
            trades: TradeStatsFold::default(),
            gaps: BTreeMap::new(),
        }
    }

    fn exclude(&mut self, reason: String) {
        *self.gaps.entry(reason).or_default() += 1;
    }
}

fn fold_live(live: &[LiveReview], truncated: bool) -> Result<ModeFold, LabError> {
    let mut fold = ModeFold::new(truncated.then_some(LIVE_ROSTER_TRUNCATED));
    for review in live {
        match review {
            Ok(steps) => {
                let r = &steps.report;
                let excluded = fold.trades.add_summary(r.episode_summary.as_ref())?;
                // A summary that does not reconcile is not trusted for P&L either.
                if excluded.as_deref() == Some(SESSION_SUMMARY_CORRUPT) {
                    let missing = Err(SESSION_SUMMARY_CORRUPT.to_owned());
                    fold.pnl.add(missing.clone(), missing.clone(), missing)?;
                } else {
                    fold.pnl.add(
                        metric_value(&r.realized_pnl_krw),
                        metric_value(&r.unrealized_pnl_krw),
                        metric_value(&r.total_pnl_krw),
                    )?;
                }
                if let Some(reason) = excluded {
                    fold.exclude(reason);
                }
            }
            Err(reason) => {
                let missing = Err((*reason).to_owned());
                fold.pnl.add(missing.clone(), missing.clone(), missing)?;
                fold.trades.mark_unavailable();
                fold.exclude((*reason).to_owned());
            }
        }
    }
    Ok(fold)
}

fn fold_paper(paper: &PaperOverviewRoster, trades: &[PaperTrades]) -> Result<ModeFold, LabError> {
    let mut fold = ModeFold::new(paper.truncated.then_some(PAPER_ROSTER_TRUNCATED));
    for (view, session_trades) in paper.views.iter().zip(trades) {
        add_paper_pnl(&mut fold.pnl, view)?;
        match session_trades {
            Ok(nets) => fold.trades.add_closed_nets(nets)?,
            Err(reason) => {
                fold.trades.mark_unavailable();
                fold.exclude((*reason).to_owned());
            }
        }
    }
    Ok(fold)
}

fn mode_overview(counts: SessionStateCounts, fold: ModeFold) -> Result<ModeOverview, LabError> {
    let ModeFold { pnl, trades, .. } = fold;
    Ok(ModeOverview {
        sessions_total: counts.total,
        sessions_running: counts.running,
        sessions_paused: counts.paused,
        sessions_needing_attention: counts.needing_attention,
        trades: trades.finish()?,
        pnl: pnl.finish()?,
    })
}

type Component = Result<Decimal, String>;

fn metric_value(metric: &AutomationReviewMetric) -> Component {
    metric.value.map(SignedAmount::get).ok_or_else(|| {
        metric
            .unavailable_reason
            .clone()
            .unwrap_or_else(|| "UNAVAILABLE".into())
    })
}

/// Gross paper amounts made net: a flat market's fees all belong to realized; an open
/// market's total is exact but its fees are not split between realized and unrealized.
fn add_paper_pnl(fold: &mut PnlFold, view: &PaperSessionView) -> Result<(), LabError> {
    for market in &view.markets {
        let [realized, unrealized, total] = paper_market_pnl(
            market.realized_pnl.get(),
            market.unrealized_pnl.map(SignedAmount::get),
            market.total_fees.get(),
            market.quantity.get().is_zero(),
        )?;
        fold.add(realized, unrealized, total)?;
    }
    Ok(())
}

/// Net realized, unrealized and total of one paper market from its gross amounts and fees.
fn paper_market_pnl(
    gross_realized: Decimal,
    gross_unrealized: Option<Decimal>,
    fees: Decimal,
    flat: bool,
) -> Result<[Component; 3], LabError> {
    let overflow = || LabError::AccountingInvariant("paper overview P&L overflow".into());
    let realized_net = gross_realized.checked_sub(fees).ok_or_else(overflow)?;
    if flat {
        return Ok([Ok(realized_net), Ok(Decimal::ZERO), Ok(realized_net)]);
    }
    let split = Err(PAPER_FEES_NOT_SPLIT.to_owned());
    let total = match gross_unrealized {
        Some(u) => Ok(realized_net.checked_add(u).ok_or_else(overflow)?),
        None => Err(PAPER_MARK_UNAVAILABLE.to_owned()),
    };
    Ok([split.clone(), split, total])
}

/// Sums of per-session P&L components; any missing value nulls that component.
struct PnlFold {
    sums: [Option<Decimal>; 3],
    reasons: [BTreeSet<String>; 3],
}

impl PnlFold {
    fn new(truncated: Option<&str>) -> Self {
        let mut fold = Self {
            sums: [Some(Decimal::ZERO); 3],
            reasons: Default::default(),
        };
        if let Some(reason) = truncated {
            for reasons in &mut fold.reasons {
                reasons.insert(reason.into());
            }
        }
        fold
    }

    fn add(
        &mut self,
        realized: Component,
        unrealized: Component,
        total: Component,
    ) -> Result<(), LabError> {
        for (index, value) in [realized, unrealized, total].into_iter().enumerate() {
            match value {
                Ok(value) => {
                    if let Some(sum) = self.sums[index] {
                        self.sums[index] = Some(sum.checked_add(value).ok_or_else(|| {
                            LabError::AccountingInvariant("overview P&L overflow".into())
                        })?);
                    }
                }
                Err(reason) => {
                    self.reasons[index].insert(reason);
                }
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<ModePnl, LabError> {
        let names = ["realized_krw", "unrealized_krw", "total_krw"];
        let mut values = [None; 3];
        let mut gaps = Vec::new();
        for index in 0..3 {
            if self.reasons[index].is_empty() {
                values[index] = self.sums[index].map(SignedAmount::new).transpose()?;
            } else {
                let reasons: Vec<&str> = self.reasons[index].iter().map(String::as_str).collect();
                gaps.push(format!("{}: {}", names[index], reasons.join(",")));
            }
        }
        let [realized_krw, unrealized_krw, total_krw] = values;
        Ok(ModePnl {
            realized_krw,
            unrealized_krw,
            total_krw,
            unavailable_reason: (!gaps.is_empty()).then(|| gaps.join("; ")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_paper(truncated: bool) -> PaperOverviewRoster {
        PaperOverviewRoster {
            counts: SessionStateCounts::default(),
            views: Vec::new(),
            truncated,
        }
    }

    #[test]
    fn paper_market_pnl_nets_fees_and_splits_only_when_flat() -> Result<(), LabError> {
        let d = Decimal::from;
        // Flat: every fee belongs to realized; the total equals equity - initial cash.
        let [realized, unrealized, total] = paper_market_pnl(d(100), None, d(7), true)?;
        assert_eq!(
            (realized, unrealized, total),
            (Ok(d(93)), Ok(d(0)), Ok(d(93)))
        );
        // Open: the total is exact, the split is not.
        let [realized, unrealized, total] = paper_market_pnl(d(100), Some(d(-40)), d(7), false)?;
        assert_eq!(realized, Err(PAPER_FEES_NOT_SPLIT.to_owned()));
        assert_eq!(unrealized, Err(PAPER_FEES_NOT_SPLIT.to_owned()));
        assert_eq!(total, Ok(d(53)));
        let [_, _, total] = paper_market_pnl(d(100), None, d(7), false)?;
        assert_eq!(total, Err(PAPER_MARK_UNAVAILABLE.to_owned()));
        Ok(())
    }

    #[test]
    fn unavailable_live_session_makes_overview_partial_and_nulls_pnl() -> Result<(), LabError> {
        let counts = SessionStateCounts {
            total: 1,
            running: 1,
            ..SessionStateCounts::default()
        };
        let overview = build_overview(
            UtcTimestamp::now(),
            counts,
            &[Err(REVIEW_FAILED)],
            false,
            &empty_paper(false),
            &[],
        )?;
        assert!(overview.partial);
        assert!(!overview.roster_truncated);
        assert!(overview.notes[0].starts_with("PARTIAL: 1 session(s)"));
        assert_eq!(overview.live.sessions_running, 1);
        assert_eq!(overview.live.pnl.total_krw, None);
        assert!(overview.live.pnl.unavailable_reason.is_some());
        assert_eq!(overview.live.trades.profit_factor.value, None);
        assert!(
            overview
                .notes
                .iter()
                .any(|n| n.contains(&format!("{REVIEW_FAILED}:1")))
        );
        // PAPER is a separate book: nothing from LIVE leaks into it.
        assert_eq!(
            overview.paper.pnl.total_krw.map(SignedAmount::get),
            Some(Decimal::ZERO)
        );
        Ok(())
    }

    #[test]
    fn truncated_roster_is_partial_and_never_reports_a_partial_sum() -> Result<(), LabError> {
        let overview = build_overview(
            UtcTimestamp::now(),
            SessionStateCounts::default(),
            &[],
            false,
            &empty_paper(true),
            &[],
        )?;
        assert!(overview.partial && overview.roster_truncated);
        assert_eq!(overview.paper.pnl.realized_krw, None);
        assert_eq!(overview.paper.pnl.total_krw, None);
        assert!(
            overview
                .paper
                .pnl
                .unavailable_reason
                .as_deref()
                .is_some_and(|r| r.contains(PAPER_ROSTER_TRUNCATED))
        );
        assert!(overview.live.pnl.unavailable_reason.is_none());
        Ok(())
    }

    #[test]
    fn overview_runs_on_a_real_store_and_concurrent_callers_share_one_result()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "backcraft-portfolio-overview-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.clone())?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(async {
            let jobs = super::super::JobRuntime::start(
                owner.handle(),
                backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:9")?,
                root.clone(),
                None,
            )
            .await?;
            let service = jobs.service();
            let (first, second) =
                tokio::join!(service.portfolio_overview(), service.portfolio_overview());
            let (first, second) = (first?, second?);
            assert_eq!(first, second);
            assert!(!first.partial && !first.roster_truncated);
            assert_eq!(first.live.sessions_total, 0);
            assert_eq!(first.paper.trades.closed, 0);
            assert_eq!(
                service.portfolio_overview().await?.as_of_utc,
                first.as_of_utc
            );
            // The LIVE waveform reads this cached pass instead of running its own reviews.
            let waveform = service
                .pnl_waveform(crate::contracts::PnlWaveformRequest {
                    days: None,
                    book: crate::contracts::PnlWaveformBook::Live,
                })
                .await?;
            assert_eq!(waveform.as_of_utc, first.as_of_utc);
            assert!(!waveform.unavailable && waveform.days.is_empty());

            // Pin the busy message this module classifies as transient.
            let permits = service
                .inner
                .automation_review_budget
                .clone()
                .acquire_many_owned(2)
                .await?;
            let busy = service
                .bounded_saved_review("portfolio_overview_busy_probe", |_| Ok(()), Ok)
                .await;
            drop(permits);
            assert!(matches!(&busy, Err(error) if review_failure(error) == REVIEW_CAPACITY_BUSY));
            jobs.shutdown().await?;
            Ok::<_, Box<dyn std::error::Error>>(())
        });
        let _ = std::fs::remove_dir_all(&root);
        result
    }
}
