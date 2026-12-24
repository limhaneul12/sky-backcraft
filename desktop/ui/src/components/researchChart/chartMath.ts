import type Decimal from 'decimal.js';
import type { UTCTimestamp } from 'lightweight-charts';
import type { CandleRecord, ChartMarkerDto, ChartOverlayPoint, EquityChartPoint } from '@/lib/contracts';
import { parseDecimal } from '@/lib/decimal';

/** Chart math: drawn bars, fill placement on them, and the plot values parsed from the decimal strings. */

/**
 * A marker may carry the fill's price, quantity, fee and (on the fill that closes a round trip) its
 * realized P&L, all decimal strings; they show in the hover tooltip and the exit label.
 */
export type ChartFillMarker = ChartMarkerDto & {
  price?: string | null;
  quantity?: string | null;
  fee_krw?: string | null;
  realized_pnl_krw?: string | null;
};

/** One drawn bar in epoch seconds: it holds the fills with `open < t <= close`. Bars are keyed by `close`. */
export interface BarSpan {
  open: number;
  close: number;
}

export interface FillPlacement<T> {
  /** Fills by the `close` key of the bar that holds them, in time order. */
  byBar: Map<number, T[]>;
  /** Before the first drawn bar. */
  earlier: T[];
  /** After the last drawn bar. */
  later: T[];
  /** Between two drawn bars where the source has no bar. */
  gap: T[];
}

const toSeconds = (iso: string | undefined | null): number | null => {
  if (!iso) return null;
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? Math.floor(ms / 1000) : null;
};

/**
 * The bars a set of candles draws, oldest first. A candle's own open time bounds it; when that is
 * missing or not before the close, the previous close (or one step back) stands in.
 */
export function barsOfCandles(candles: readonly Pick<CandleRecord, 'open_time_utc' | 'close_time_utc'>[]): BarSpan[] {
  const closes = candles
    .map((c) => ({ open: toSeconds(c.open_time_utc), close: toSeconds(c.close_time_utc) }))
    .filter((c): c is { open: number | null; close: number } => c.close !== null)
    .sort((a, b) => a.close - b.close);
  const out: BarSpan[] = [];
  for (const [i, c] of closes.entries()) {
    if (out.length > 0 && out[out.length - 1]!.close === c.close) continue;
    const prev = out[out.length - 1]?.close;
    const step = i + 1 < closes.length ? closes[i + 1]!.close - c.close : prev !== undefined ? c.close - prev : 60;
    out.push({ open: c.open !== null && c.open < c.close ? c.open : (prev ?? c.close - step), close: c.close });
  }
  return out;
}

/**
 * Puts each fill on the bar whose interval `(open, close]` holds its time, so a fill stamped at a
 * bar's close (the paper engine's accounting time) stays on that bar and a fill in the middle of a
 * bar lands on the bar that was forming. Fills outside the bars are returned by direction instead
 * of being handed to the library, which would pile them on the edge bar.
 */
export function placeFills<T extends { time_utc: string }>(fills: readonly T[], bars: readonly BarSpan[]): FillPlacement<T> {
  const out: FillPlacement<T> = { byBar: new Map(), earlier: [], later: [], gap: [] };
  const sorted = fills
    .map((fill) => ({ fill, t: toSeconds(fill.time_utc) }))
    .filter((x): x is { fill: T; t: number } => x.t !== null)
    .sort((a, b) => a.t - b.t);
  for (const { fill, t } of sorted) {
    const first = bars[0];
    const last = bars[bars.length - 1];
    if (!first || !last || t <= first.open) {
      out.earlier.push(fill);
      continue;
    }
    if (t > last.close) {
      out.later.push(fill);
      continue;
    }
    // First bar whose close is at or after t.
    let lo = 0;
    let hi = bars.length - 1;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (bars[mid]!.close >= t) hi = mid;
      else lo = mid + 1;
    }
    const bar = bars[lo]!;
    if (t > bar.open) out.byBar.set(bar.close, [...(out.byBar.get(bar.close) ?? []), fill]);
    else out.gap.push(fill);
  }
  return out;
}

/** Sum of the realized P&L the given fills carry, or null when none carries one. Decimal, not float. */
export function realizedSum(fills: readonly { realized_pnl_krw?: string | null }[]): Decimal | null {
  let sum: Decimal | null = null;
  for (const fill of fills) {
    const value = parseDecimal(fill.realized_pnl_krw);
    if (value !== null) sum = sum === null ? value : sum.plus(value);
  }
  return sum;
}

export function toUtcTimestamp(iso: string | undefined): UTCTimestamp | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return null;
  return Math.floor(ms / 1000) as UTCTimestamp;
}

export interface ParsedCandle {
  time: UTCTimestamp;
  open: number;
  high: number;
  low: number;
  close: number;
  completed: boolean;
}

/** Plot values for one candle, keyed by close time; null when any price is unreadable. */
export function parseCandle(c: CandleRecord): ParsedCandle | null {
  const time = toUtcTimestamp(c.close_time_utc);
  const open = parseDecimal(c.open)?.toNumber();
  const high = parseDecimal(c.high)?.toNumber();
  const low = parseDecimal(c.low)?.toNumber();
  const close = parseDecimal(c.close)?.toNumber();
  if (time === null || open === undefined || high === undefined || low === undefined || close === undefined) return null;
  return { time, open, high, low, close, completed: c.completed !== false };
}

export function dedupByTime<T extends { time: UTCTimestamp }>(arr: T[]): T[] {
  const map = new Map<number, T>();
  for (const item of arr) {
    map.set(Number(item.time), item);
  }
  return Array.from(map.values()).sort((a, b) => Number(a.time) - Number(b.time));
}

export function parseOverlaySeries(
  points: ChartOverlayPoint[] | undefined,
): Array<{ time: UTCTimestamp; value: number }> {
  if (!points || points.length === 0) return [];
  const parsed: Array<{ time: UTCTimestamp; value: number }> = [];
  for (const pt of points) {
    const t = toUtcTimestamp(pt.time_utc);
    if (t !== null && Number.isFinite(pt.value)) {
      parsed.push({ time: t, value: pt.value });
    }
  }
  return dedupByTime(parsed);
}

/** Equity, drawdown (%) and mark-price series by accounting time, each deduplicated by time. */
export function parseEquityPoints(equityPoints: EquityChartPoint[]) {
  const parsedEq: Array<{ time: UTCTimestamp; value: number }> = [];
  const parsedDd: Array<{ time: UTCTimestamp; value: number }> = [];
  const parsedMarkPrice: Array<{ time: UTCTimestamp; close: number }> = [];

  for (const pt of equityPoints) {
    const t = toUtcTimestamp(pt.context?.accounting_event_time ?? pt.timestamp ?? pt.mark_time);
    const eq = parseDecimal(pt.equity)?.toNumber();
    if (t !== null && eq !== undefined) {
      parsedEq.push({ time: t, value: eq });
      const rawDd = parseDecimal(pt.drawdown ?? pt.drawdown_ratio)?.toNumber();
      if (rawDd !== undefined) {
        parsedDd.push({ time: t, value: rawDd > 0 ? -rawDd * 100 : rawDd * 100 });
      }
      const mp = parseDecimal(pt.mark_price)?.toNumber();
      if (mp !== undefined) {
        parsedMarkPrice.push({ time: t, close: mp });
      }
    }
  }
  return {
    uniqueEq: dedupByTime(parsedEq),
    uniqueDd: dedupByTime(parsedDd),
    uniqueMarks: dedupByTime(parsedMarkPrice),
  };
}
