//! Cross-session closed-trade fold: raw totals are summed and every ratio is derived once from
//! the folded totals with the same rules as one session's episode summary, never averaged.

use super::episodes::{EpisodeTally, expectancy, payoff_ratio, profit_factor, win_rate};
use super::{metric, overflow};
use backcraft_contracts::{
    AutomationStrategyEpisodeSummary, LabError, QuoteAmount, SignedAmount, TradeStats,
};

/// Every folded source was unavailable, so there is no total to report.
pub const NO_SESSION_TRADE_RESULTS: &str = "NO_SESSION_TRADE_RESULTS_AVAILABLE";
/// The session's review carries no episode summary or no closed totals.
pub const EPISODE_SUMMARY_MISSING: &str = "EPISODE_SUMMARY_MISSING";
/// The session's summary counts do not reconcile; it is excluded, the rest still fold.
pub const SESSION_SUMMARY_CORRUPT: &str = "SESSION_SUMMARY_CORRUPT";

/// Net-of-fee closed results folded across sessions of one mode.
#[derive(Default)]
pub struct TradeStatsFold {
    tally: EpisodeTally,
    folded: u64,
    unavailable: u64,
}

impl TradeStatsFold {
    /// Fold one LIVE session's episode summary. A missing, unavailable or unreconciled summary
    /// adds nothing, is counted as unavailable, and its reason is returned; `None` means folded.
    ///
    /// # Errors
    /// Rejects decimal overflow.
    pub fn add_summary(
        &mut self,
        summary: Option<&AutomationStrategyEpisodeSummary>,
    ) -> Result<Option<String>, LabError> {
        let excluded = |fold: &mut Self, reason: &str| {
            fold.mark_unavailable();
            Ok(Some(reason.to_owned()))
        };
        let Some(s) = summary else {
            return excluded(self, EPISODE_SUMMARY_MISSING);
        };
        if let Some(reason) = &s.unavailable_reason {
            return excluded(self, reason);
        }
        let (Some(net), Some(wins), Some(losses)) = (
            s.closed_net_realized_pnl_krw,
            s.winning_net_total_krw,
            s.losing_net_abs_total_krw,
        ) else {
            return excluded(self, EPISODE_SUMMARY_MISSING);
        };
        let outcomes = s
            .winning_episode_count
            .checked_add(s.losing_episode_count)
            .and_then(|n| n.checked_add(s.breakeven_episode_count));
        if outcomes != Some(s.closed_episode_count) {
            return excluded(self, SESSION_SUMMARY_CORRUPT);
        }
        let t = &mut self.tally;
        t.closed_count = t
            .closed_count
            .checked_add(s.closed_episode_count)
            .ok_or_else(overflow)?;
        t.winning_count = t
            .winning_count
            .checked_add(s.winning_episode_count)
            .ok_or_else(overflow)?;
        t.losing_count = t
            .losing_count
            .checked_add(s.losing_episode_count)
            .ok_or_else(overflow)?;
        t.breakeven_count = t
            .breakeven_count
            .checked_add(s.breakeven_episode_count)
            .ok_or_else(overflow)?;
        t.closed_net_total = t
            .closed_net_total
            .checked_add(net.get())
            .ok_or_else(overflow)?;
        t.winning_net_total = t
            .winning_net_total
            .checked_add(wins.get())
            .ok_or_else(overflow)?;
        t.losing_net_abs_total = t
            .losing_net_abs_total
            .checked_add(losses.get())
            .ok_or_else(overflow)?;
        self.folded = self.folded.checked_add(1).ok_or_else(overflow)?;
        Ok(None)
    }

    /// Fold one session's closed net-of-fee results, classified by sign like a LIVE episode.
    ///
    /// # Errors
    /// Rejects decimal overflow.
    pub fn add_closed_nets(&mut self, nets: &[SignedAmount]) -> Result<(), LabError> {
        for net in nets {
            self.tally.add_closed_net(net.get())?;
        }
        self.folded = self.folded.checked_add(1).ok_or_else(overflow)?;
        Ok(())
    }

    /// Count one session that contributes nothing.
    pub fn mark_unavailable(&mut self) {
        self.unavailable = self.unavailable.saturating_add(1);
    }

    /// Sessions that contributed nothing.
    #[must_use]
    pub const fn unavailable(&self) -> u64 {
        self.unavailable
    }

    /// Derive the statistics from the folded totals.
    ///
    /// # Errors
    /// Rejects decimal overflow.
    pub fn finish(&self) -> Result<TradeStats, LabError> {
        let t = &self.tally;
        if self.folded == 0 && self.unavailable > 0 {
            let none = |unit: &str| metric(None, unit, NO_SESSION_TRADE_RESULTS);
            return Ok(TradeStats {
                closed: 0,
                wins: 0,
                losses: 0,
                breakeven: 0,
                win_rate_ratio: none("RATIO")?,
                gross_profit_krw: None,
                gross_loss_krw: None,
                net_realized_krw: None,
                profit_factor: none("RATIO")?,
                payoff_ratio: none("RATIO")?,
                expectancy_krw: none("KRW")?,
                unavailable_reason: Some(NO_SESSION_TRADE_RESULTS.into()),
            });
        }
        Ok(TradeStats {
            closed: t.closed_count,
            wins: t.winning_count,
            losses: t.losing_count,
            breakeven: t.breakeven_count,
            win_rate_ratio: win_rate(t)?,
            gross_profit_krw: Some(QuoteAmount::new(t.winning_net_total)?),
            gross_loss_krw: Some(QuoteAmount::new(t.losing_net_abs_total)?),
            net_realized_krw: Some(SignedAmount::new(t.closed_net_total)?),
            profit_factor: profit_factor(t)?,
            payoff_ratio: payoff_ratio(t)?,
            expectancy_krw: expectancy(t)?,
            unavailable_reason: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn d(text: &str) -> Decimal {
        Decimal::from_str(text).unwrap_or_else(|_| unreachable!("test literal"))
    }

    fn nets(values: &[&str]) -> Result<Vec<SignedAmount>, LabError> {
        values.iter().map(|v| SignedAmount::new(d(v))).collect()
    }

    fn value(m: &backcraft_contracts::AutomationReviewMetric) -> Option<Decimal> {
        m.value.map(SignedAmount::get)
    }

    #[test]
    fn one_large_win_outweighs_many_small_losses() -> Result<(), LabError> {
        let mut values = vec!["5000000"];
        values.extend(std::iter::repeat_n("-30000", 100));
        let mut fold = TradeStatsFold::default();
        fold.add_closed_nets(&nets(&values)?)?;
        let stats = fold.finish()?;
        assert_eq!((stats.closed, stats.wins, stats.losses), (101, 1, 100));
        assert_eq!(
            value(&stats.win_rate_ratio).map(|v| v.round_dp(4)),
            Some(d("0.0099"))
        );
        assert_eq!(
            value(&stats.profit_factor).map(|v| v.round_dp(4)),
            Some(d("1.6667"))
        );
        assert_eq!(
            value(&stats.payoff_ratio).map(|v| v.round_dp(2)),
            Some(d("166.67"))
        );
        assert_eq!(
            stats.net_realized_krw.map(SignedAmount::get),
            Some(d("2000000"))
        );
        Ok(())
    }

    /// A session summary with one win and one loss, carrying its own per-session ratios.
    fn summary(win: &str, loss_abs: &str) -> Result<AutomationStrategyEpisodeSummary, LabError> {
        let ratio = |v: Decimal| metric(Some(v), "RATIO", "");
        Ok(AutomationStrategyEpisodeSummary {
            total_episode_count: 2,
            closed_episode_count: 2,
            winning_episode_count: 1,
            losing_episode_count: 1,
            breakeven_episode_count: 0,
            open_episode_count: 0,
            excluded_external_release_count: 0,
            closed_gross_realized_pnl_krw: None,
            closed_paid_fees_krw: None,
            closed_net_realized_pnl_krw: Some(SignedAmount::new(d(win) - d(loss_abs))?),
            winning_net_total_krw: Some(QuoteAmount::new(d(win))?),
            losing_net_abs_total_krw: Some(QuoteAmount::new(d(loss_abs))?),
            period_return_ratio: metric(None, "RATIO", "X")?,
            max_drawdown_ratio: metric(None, "RATIO", "X")?,
            win_rate_ratio: ratio(d("0.5"))?,
            payoff_ratio: ratio(d(win) / d(loss_abs))?,
            expectancy_krw: metric(Some((d(win) - d(loss_abs)) / d("2")), "KRW", "")?,
            profit_factor: ratio(d(win) / d(loss_abs))?,
            return_denominator_krw: None,
            return_denominator_basis: String::new(),
            capital_flow_adjustment_method: String::new(),
            unavailable_reason: None,
        })
    }

    #[test]
    fn ratios_come_from_folded_totals_not_session_averages() -> Result<(), LabError> {
        // Session A: PF 100/50 = 2; session B: PF 10/100 = 0.1; their average 1.05 is wrong.
        let mut fold = TradeStatsFold::default();
        fold.add_summary(Some(&summary("100", "50")?))?;
        fold.add_summary(Some(&summary("10", "100")?))?;
        let stats = fold.finish()?;
        assert_eq!((stats.closed, stats.wins, stats.losses), (4, 2, 2));
        assert_eq!(value(&stats.profit_factor), Some(d("110") / d("150")));
        assert_eq!(
            value(&stats.payoff_ratio),
            Some((d("110") / d("2")) / (d("150") / d("2")))
        );
        assert_eq!(value(&stats.expectancy_krw), Some(d("-40") / d("4")));
        Ok(())
    }

    #[test]
    fn unavailable_summary_adds_nothing_and_is_counted() -> Result<(), LabError> {
        let mut fold = TradeStatsFold::default();
        fold.add_summary(Some(&summary("100", "50")?))?;
        let mut released = summary("999", "1")?;
        released.unavailable_reason = Some("RELEASED_UNPRICED".into());
        assert_eq!(
            fold.add_summary(Some(&released))?.as_deref(),
            Some("RELEASED_UNPRICED")
        );
        assert_eq!(
            fold.add_summary(None)?.as_deref(),
            Some(EPISODE_SUMMARY_MISSING)
        );
        // Counts that do not reconcile exclude only that session; the rest still fold.
        let mut corrupt = summary("777", "1")?;
        corrupt.winning_episode_count = 5;
        assert_eq!(
            fold.add_summary(Some(&corrupt))?.as_deref(),
            Some(SESSION_SUMMARY_CORRUPT)
        );
        let stats = fold.finish()?;
        assert_eq!(fold.unavailable(), 3);
        assert_eq!((stats.closed, stats.wins, stats.losses), (2, 1, 1));
        assert_eq!(value(&stats.profit_factor), Some(d("2")));
        Ok(())
    }

    #[test]
    fn zero_losing_total_leaves_profit_factor_null_with_reason() -> Result<(), LabError> {
        let mut fold = TradeStatsFold::default();
        fold.add_closed_nets(&nets(&["100", "0"])?)?;
        let stats = fold.finish()?;
        assert_eq!(stats.profit_factor.value, None);
        assert_eq!(
            stats.profit_factor.unavailable_reason.as_deref(),
            Some("NO_LOSING_EPISODES")
        );
        Ok(())
    }
}
