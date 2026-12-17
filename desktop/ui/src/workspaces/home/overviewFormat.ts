import type Decimal from 'decimal.js';
import type { AutomationStrategyEpisodeSummary, PortfolioTradeStats } from '@/lib/contracts';
import { parseDecimal } from '@/lib/decimal';

/** A ratio metric to two decimals, or null when the server left it unavailable. Never 0 for missing. */
export function ratioText(value: string | null | undefined): string | null {
  const parsed = parseDecimal(value);
  return parsed === null ? null : parsed.toFixed(2);
}

/** Below this many closed trades a ratio is only a hint. */
export const SMALL_SAMPLE = 30;

export type ProfitFactorBand = 'losing' | 'even' | 'thin' | 'solid';

export interface ProfitFactorCue {
  band: ProfitFactorBand;
  /** Marker position on the 0..3 scale, in percent (the value is clipped at 3.0). */
  markerPercent: number;
  /** Text that carries the reading; the bar only repeats it. */
  label: string;
}

/** The bullet bar's scale: 0 to 3.0, with the 1.0 break-even line a third of the way. */
export const PROFIT_FACTOR_SCALE_MAX = 3;
export const PROFIT_FACTOR_BANDS = [
  { key: 'losing', name: '손실', range: '1.0 미만', percent: 100 / 3 },
  { key: 'thin', name: '얇음', range: '1.0–1.5', percent: 100 / 6 },
  { key: 'solid', name: '견고', range: '1.5 초과', percent: 50 },
] as const;

/** Where a profit factor sits against 1.0 (gross profit equals gross loss). */
export function profitFactorCue(value: string | null | undefined): ProfitFactorCue | null {
  const parsed = parseDecimal(value);
  if (parsed === null) return null;
  const markerPercent = Math.min(100, Math.max(0, parsed.div(PROFIT_FACTOR_SCALE_MAX).mul(100).toNumber()));
  if (parsed.lt(1)) return { band: 'losing', markerPercent, label: '1.0 미만 · 잃은 돈이 번 돈보다 많음' };
  if (parsed.eq(1)) return { band: 'even', markerPercent, label: '1.0 · 번 돈과 잃은 돈이 같음' };
  if (parsed.lte(1.5)) return { band: 'thin', markerPercent, label: '1.0–1.5 · 번 돈이 조금 더 많음' };
  return { band: 'solid', markerPercent, label: '1.5 초과 · 번 돈이 잃은 돈보다 훨씬 많음' };
}

/** `part / total` as a percent text with one decimal; a real non-zero share never prints as 0.0% or 100.0%. */
export function shareText(part: Decimal, total: Decimal): string {
  const pct = part.div(total).mul(100);
  if (pct.gt(0) && pct.lt(0.1)) return '<0.1%';
  if (pct.lt(100) && pct.gt(99.9)) return '>99.9%';
  return `${pct.toFixed(1)}%`;
}

function widthPct(part: Decimal, total: Decimal): string {
  return part.div(total).mul(100).toFixed(4);
}

export interface CountShare {
  key: 'wins' | 'losses' | 'breakeven';
  count: number;
  shareText: string;
  widthPct: string;
}

/**
 * Wins, losses and breakeven by count. Null when there are no closed trades or the three
 * counts do not add up to `closed` (a bar that disagrees with its sample size is not drawn).
 */
export function countShares(trades: Pick<PortfolioTradeStats, 'closed' | 'wins' | 'losses' | 'breakeven'>): CountShare[] | null {
  const sum = trades.wins + trades.losses + trades.breakeven;
  if (trades.closed <= 0 || sum !== trades.closed) return null;
  const total = parseDecimal(trades.closed);
  if (total === null) return null;
  const part = (key: CountShare['key'], count: number): CountShare => {
    const d = parseDecimal(count) as Decimal;
    return { key, count, shareText: shareText(d, total), widthPct: widthPct(d, total) };
  };
  return [part('wins', trades.wins), part('losses', trades.losses), part('breakeven', trades.breakeven)];
}

export interface MoneyShare {
  profit: string;
  loss: string;
  profitShareText: string;
  lossShareText: string;
  profitWidthPct: string;
  lossWidthPct: string;
}

/**
 * Gross profit against gross loss by amount. Null when either amount is missing; 'none' when
 * both are known and zero (no money moved, so there is nothing to split).
 */
export function moneyShare(trades: Pick<PortfolioTradeStats, 'gross_profit_krw' | 'gross_loss_krw'>): MoneyShare | 'none' | null {
  const profit = parseDecimal(trades.gross_profit_krw);
  const loss = parseDecimal(trades.gross_loss_krw);
  if (profit === null || loss === null || profit.isNeg() || loss.isNeg()) return null;
  const total = profit.add(loss);
  if (total.isZero()) return 'none';
  return {
    profit: profit.toFixed(),
    loss: loss.toFixed(),
    profitShareText: shareText(profit, total),
    lossShareText: shareText(loss, total),
    profitWidthPct: widthPct(profit, total),
    lossWidthPct: widthPct(loss, total),
  };
}

/** One plain sentence reading the count bar against the money bar; null when it cannot be derived. */
export function takeaway(trades: PortfolioTradeStats): string | null {
  const profit = parseDecimal(trades.gross_profit_krw);
  const loss = parseDecimal(trades.gross_loss_krw);
  if (profit === null || loss === null || trades.wins + trades.losses === 0) return null;
  const total = profit.add(loss);
  if (total.isZero()) return null;
  if (profit.sub(loss).abs().div(total).lt(0.05)) return '번 금액과 잃은 금액이 비슷합니다.';
  const moneyGood = profit.gt(loss);
  const money = moneyGood ? '번 금액이 잃은 금액보다 큽니다.' : '잃은 금액이 번 금액보다 큽니다.';
  if (trades.wins === trades.losses) return `이긴 횟수와 진 횟수는 같고 ${money}`;
  const countGood = trades.wins > trades.losses;
  const count = countGood ? '이긴 횟수는 많' : '이긴 횟수는 적';
  return `${count}${countGood === moneyGood ? '고' : '지만'} ${money}`;
}

/**
 * One session's episode summary in the shape the Home book already draws. A summary from before
 * `profit_factor` existed reads as unavailable with the server's own "not reported" code.
 */
export function episodeSummaryToTradeStats(summary: AutomationStrategyEpisodeSummary): PortfolioTradeStats {
  return {
    closed: summary.closed_episode_count,
    wins: summary.winning_episode_count,
    losses: summary.losing_episode_count,
    breakeven: summary.breakeven_episode_count,
    win_rate_ratio: summary.win_rate_ratio,
    gross_profit_krw: summary.winning_net_total_krw,
    gross_loss_krw: summary.losing_net_abs_total_krw,
    net_realized_krw: summary.closed_net_realized_pnl_krw,
    profit_factor: summary.profit_factor ?? { value: null, unit: 'RATIO', unavailable_reason: 'PROFIT_FACTOR_NOT_REPORTED' },
    payoff_ratio: summary.payoff_ratio,
    expectancy_krw: summary.expectancy_krw,
    unavailable_reason: summary.unavailable_reason,
  };
}
