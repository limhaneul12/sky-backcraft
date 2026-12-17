import type { DecimalString, UtcTimestamp } from './common';

/** Mirrors `AutomationReviewMetric`: a value, or null with the reason it is unavailable. */
export interface AutomationReviewMetric {
  value: DecimalString | null;
  unit: string;
  unavailable_reason: string | null;
}

/**
 * Mirrors `AutomationStrategyEpisodeSummary`. Every KRW total is optional: a payload from before a
 * field existed omits it, and an omitted total is unknown, never zero.
 */
export interface AutomationStrategyEpisodeSummary {
  total_episode_count: number;
  closed_episode_count: number;
  winning_episode_count: number;
  losing_episode_count: number;
  breakeven_episode_count: number;
  open_episode_count: number;
  excluded_external_release_count: number;
  closed_gross_realized_pnl_krw?: DecimalString | null;
  closed_paid_fees_krw?: DecimalString | null;
  closed_net_realized_pnl_krw?: DecimalString | null;
  /** Sum of winning closed episodes' net results. */
  winning_net_total_krw?: DecimalString | null;
  /** Absolute sum of losing closed episodes' net results. */
  losing_net_abs_total_krw?: DecimalString | null;
  period_return_ratio: AutomationReviewMetric;
  max_drawdown_ratio: AutomationReviewMetric;
  win_rate_ratio: AutomationReviewMetric;
  payoff_ratio: AutomationReviewMetric;
  expectancy_krw: AutomationReviewMetric;
  /** `winning_net_total / losing_net_abs_total`; an older server omits it. */
  profit_factor?: AutomationReviewMetric;
  return_denominator_krw?: DecimalString | null;
  return_denominator_basis: string;
  capital_flow_adjustment_method: string;
  unavailable_reason?: string | null;
}

/** `automation_session_query` action `performance`: only the part this screen reads. */
export interface AutomationPerformanceReport {
  snapshot_at_utc: UtcTimestamp;
  /** Omitted by a server from before the episode statistics. */
  episode_summary?: AutomationStrategyEpisodeSummary | null;
}
