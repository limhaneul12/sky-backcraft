import type { DecimalString, UtcTimestamp } from './common';

/** Mirrors `AutomationReviewMetric`: a value, or null with the reason it is unavailable. */
export interface PortfolioOverviewMetric {
  value: DecimalString | null;
  unit: string;
  unavailable_reason: string | null;
}

export interface PortfolioModePnl {
  realized_krw?: DecimalString | null;
  unrealized_krw?: DecimalString | null;
  total_krw?: DecimalString | null;
  unavailable_reason?: string | null;
}

/** Closed-trade statistics over net-of-fee episode results. */
export interface PortfolioTradeStats {
  closed: number;
  wins: number;
  losses: number;
  breakeven: number;
  win_rate_ratio: PortfolioOverviewMetric;
  /** Sum of winning net results. */
  gross_profit_krw?: DecimalString | null;
  /** Absolute sum of losing net results. */
  gross_loss_krw?: DecimalString | null;
  net_realized_krw?: DecimalString | null;
  /** `gross_profit / gross_loss`; null with a reason when there is no loss. */
  profit_factor: PortfolioOverviewMetric;
  payoff_ratio: PortfolioOverviewMetric;
  expectancy_krw: PortfolioOverviewMetric;
  unavailable_reason?: string | null;
}

export interface PortfolioModeOverview {
  sessions_total: number;
  sessions_running: number;
  sessions_paused: number;
  sessions_needing_attention: number;
  pnl: PortfolioModePnl;
  trades: PortfolioTradeStats;
}

/** `GET /desktop/ui/portfolio-overview`. LIVE and PAPER are separate books and are never summed. */
export interface PortfolioOverview {
  as_of_utc: UtcTimestamp;
  live: PortfolioModeOverview;
  paper: PortfolioModeOverview;
  /** At least one session could not be folded in; totals cover the rest only. */
  partial: boolean;
  /** More sessions exist than the bounded roster read. */
  roster_truncated: boolean;
  notes: string[];
}
