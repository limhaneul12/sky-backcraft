import { describe, expect, it } from 'vitest';
import {
  formatKrwTick,
  formatKstTick,
  formatPercentTick,
} from './researchChart/chartFormat';

// 2026-12-09T15:00:00Z is 2026-12-10 00:00 in KST.
const midnightKst = Date.UTC(2026, 11, 9, 15, 0, 0) / 1000;

describe('chart axis formatting', () => {
  it('prints time ticks in KST: the date at midnight and the clock inside a day', () => {
    expect(formatKstTick(midnightKst)).toBe('12-10');
    expect(formatKstTick(midnightKst + 9 * 3600)).toBe('09:00');
    // The library's boundary marks win: a day tick at 09:00 KST names the date, not the clock.
    expect(formatKstTick(midnightKst + 9 * 3600, 2)).toBe('12-10');
    expect(formatKstTick(midnightKst + 9 * 3600, 3)).toBe('09:00');
  });

  it('draws drawdown ticks as percent and rejects non-finite input', () => {
    expect(formatPercentTick(-12.34)).toBe('-12.3%');
    expect(formatKstTick(undefined)).toBe('');
    expect(formatKrwTick(Number.NaN)).toBe('');
  });
});
