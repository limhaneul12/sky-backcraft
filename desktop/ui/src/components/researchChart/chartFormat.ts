import type Decimal from 'decimal.js';
import type { SeriesMarker, Time, UTCTimestamp } from 'lightweight-charts';
import { formatClock, formatKrw, formatPrice, formatQty, kstFields, parseDecimal } from '@/lib/decimal';
import { realizedSum, toUtcTimestamp, type ChartFillMarker } from './chartMath';

/** What the chart prints: axis ticks, fill markers and their labels, tooltip lines, and the off-chart fill count. */

/**
 * Axis tick, always KST. The library marks which ticks are day, month or year boundaries
 * (type 0 to 2); those print the KST date and the rest print the KST clock, so a run of
 * "09:00" ticks across several days is never ambiguous.
 */
export function formatKstTick(time: unknown, tickMarkType?: number): string {
  const seconds = typeof time === 'number' ? time : NaN;
  if (!Number.isFinite(seconds)) return '';
  const p = kstFields(new Date(seconds * 1000));
  const boundary = tickMarkType !== undefined ? tickMarkType <= 2 : p.hour === '00' && p.minute === '00';
  return boundary ? `${p.month}-${p.day}` : `${p.hour}:${p.minute}`;
}

/** Crosshair label: the full KST instant. */
export function formatKstCrosshair(time: unknown): string {
  const seconds = typeof time === 'number' ? time : NaN;
  if (!Number.isFinite(seconds)) return '';
  const p = kstFields(new Date(seconds * 1000));
  return `${p.year}-${p.month}-${p.day} ${p.hour}:${p.minute} KST`;
}

/**
 * Price tick with thousands separators and the digits the magnitude needs: whole won above
 * 1,000, up to four decimals below. Formatting only; the plotted values are untouched.
 */
export function formatKrwTick(price: number): string {
  if (!Number.isFinite(price)) return '';
  const abs = Math.abs(price);
  const decimals = abs >= 1000 ? 0 : abs >= 100 ? 1 : abs >= 1 ? 2 : 4;
  return price.toLocaleString('en-US', { minimumFractionDigits: 0, maximumFractionDigits: decimals });
}

export function formatPercentTick(value: number): string {
  if (!Number.isFinite(value)) return '';
  return `${value.toFixed(1)}%`;
}

const SIDE_LABEL = { BUY: '매수', SELL: '매도', BLOCKED: '차단' } as const;

/** "이전 체결 2건 · 이후 체결 1건": the fills left off the bars, by direction. */
export function outsideCounts({ earlier, later, gap }: { earlier: number; later: number; gap: number }): string {
  return [
    earlier > 0 ? `이전 체결 ${earlier}건` : '',
    later > 0 ? `이후 체결 ${later}건` : '',
    gap > 0 ? `봉이 없는 구간의 체결 ${gap}건` : '',
  ].filter(Boolean).join(' · ');
}

/** Short signed amount for an exit label: "+₩1,234" / "−₩56". */
function shortPnl(value: Decimal, masked: boolean): string {
  return formatKrw(value.toString(), { decimals: 0, signed: true, masked });
}

/** Library marker for fills drawn without bars (the mark-price fallback): one per fill, as before. */
export function rawSeriesMarkers(markers: ChartFillMarker[], colors: MarkerColors): SeriesMarker<Time>[] {
  const out: SeriesMarker<Time>[] = [];
  for (const m of markers) {
    const t = toUtcTimestamp(m.time_utc);
    if (t === null) continue;
    out.push({
      time: t,
      position: m.side === 'BUY' ? 'belowBar' : 'aboveBar',
      shape: m.side === 'BUY' ? 'arrowUp' : m.side === 'SELL' ? 'arrowDown' : 'circle',
      color: m.side === 'BUY' ? colors.up : m.side === 'SELL' ? colors.down : colors.neutral,
      text: m.side === 'BLOCKED' ? m.text : SIDE_LABEL[m.side],
    });
  }
  out.sort((a, b) => Number(a.time) - Number(b.time));
  return out;
}

interface MarkerColors {
  up: string;
  down: string;
  neutral: string;
}

/**
 * One marker per side per bar. The arrow carries the side (buy up below the bar, sell down above
 * it); text is only a count when fills merged. A round trip's net realized P&L (entry to exit, fees
 * included) rides on its last fill; it is drawn as a separate shapeless label in the direction tone,
 * because the library paints a marker's text in its colour.
 */
export function barMarkers(byBar: ReadonlyMap<number, readonly ChartFillMarker[]>, colors: MarkerColors, masked: boolean): SeriesMarker<Time>[] {
  const out: SeriesMarker<Time>[] = [];
  for (const [bar, fills] of [...byBar.entries()].sort((a, b) => a[0] - b[0])) {
    const time = bar as UTCTimestamp;
    for (const side of ['BUY', 'SELL', 'BLOCKED'] as const) {
      const group = fills.filter((f) => f.side === side);
      if (group.length === 0) continue;
      const position = side === 'BUY' ? 'belowBar' : 'aboveBar';
      const count = group.length > 1 ? `${group.length}건` : undefined;
      out.push({
        time,
        position,
        shape: side === 'BUY' ? 'arrowUp' : side === 'SELL' ? 'arrowDown' : 'circle',
        color: side === 'BUY' ? colors.up : side === 'SELL' ? colors.down : colors.neutral,
        // A blocked entry keeps the server's own short text.
        text: side === 'BLOCKED' ? `${group[0]!.text}${count ? ` ${count}` : ''}` : count,
      });
      const pnl = realizedSum(group);
      if (pnl !== null) {
        out.push({
          time,
          position,
          shape: 'circle',
          size: 0,
          color: pnl.isNeg() ? colors.down : pnl.isZero() ? colors.neutral : colors.up,
          text: shortPnl(pnl, masked),
        });
      }
    }
  }
  return out;
}

/** Tooltip lines: every fill of the bar with its exact time, side, quantity, price, fee and P&L. */
export function fillLines(fills: readonly ChartFillMarker[], unit: string, masked: boolean): string[] {
  return fills.map((m) => {
    const parts = [formatClock(m.time_utc), SIDE_LABEL[m.side]];
    if (m.side === 'BLOCKED') return [...parts, m.text].join(' · ');
    if (m.quantity != null) parts.push(`${formatQty(m.quantity, { masked })}${unit ? ` ${unit}` : ''}`);
    if (m.price != null) parts.push(formatPrice(m.price));
    if (m.fee_krw !== undefined) parts.push(`수수료 ${m.fee_krw === null ? '기록 없음' : formatKrw(m.fee_krw, { decimals: 2, masked })}`);
    const pnl = parseDecimal(m.realized_pnl_krw);
    if (pnl !== null) parts.push(`한 거래(진입~청산) 전체의 실현 손익, 수수료 반영 ${formatKrw(pnl.toString(), { decimals: 0, signed: true, masked })}`);
    return parts.join(' · ');
  });
}
