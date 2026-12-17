import { describe, expect, it } from 'vitest';
import type { PortfolioTradeStats } from '@/lib/contracts';
import { countShares, moneyShare, shareText, takeaway } from './overviewFormat';
import { parseDecimal } from '@/lib/decimal';

const trades = (wins: number, losses: number, profit: string | null, loss: string | null): PortfolioTradeStats => ({
  closed: wins + losses,
  wins,
  losses,
  breakeven: 0,
  win_rate_ratio: { value: null, unit: 'RATIO', unavailable_reason: null },
  gross_profit_krw: profit,
  gross_loss_krw: loss,
  net_realized_krw: null,
  profit_factor: { value: null, unit: 'RATIO', unavailable_reason: null },
  payoff_ratio: { value: null, unit: 'RATIO', unavailable_reason: null },
  expectancy_krw: { value: null, unit: 'KRW', unavailable_reason: null },
});

describe('win count against win money', () => {
  it('reads 1 win and 100 losses as 1% of the count but 62.5% of the money', () => {
    const t = trades(1, 100, '5000000', '3000000');
    expect(countShares(t)?.map((c) => c.shareText)).toEqual(['1.0%', '99.0%', '0.0%']);
    expect(moneyShare(t)).toMatchObject({ profitShareText: '62.5%', lossShareText: '37.5%' });
  });

  it('picks the sentence from both bars', () => {
    expect(takeaway(trades(1, 100, '5000000', '3000000'))).toBe('이긴 횟수는 적지만 번 금액이 잃은 금액보다 큽니다.');
    expect(takeaway(trades(100, 1, '3000000', '5000000'))).toBe('이긴 횟수는 많지만 잃은 금액이 번 금액보다 큽니다.');
    expect(takeaway(trades(5, 5, '1000000', '1020000'))).toBe('번 금액과 잃은 금액이 비슷합니다.');
  });

  it('gives no sentence and no bar when an amount is missing', () => {
    expect(takeaway(trades(1, 1, null, '10'))).toBeNull();
    expect(moneyShare(trades(1, 1, '10', null))).toBeNull();
    expect(moneyShare(trades(0, 0, '0', '0'))).toBe('none');
  });

  it('refuses counts that do not add up to the closed total', () => {
    expect(countShares({ ...trades(1, 1, '1', '1'), closed: 5 })).toBeNull();
  });

  it('never prints a real share as 0.0% or 100.0%', () => {
    expect(shareText(parseDecimal(1)!, parseDecimal(5000)!)).toBe('<0.1%');
    expect(shareText(parseDecimal(4999)!, parseDecimal(5000)!)).toBe('>99.9%');
  });
});
