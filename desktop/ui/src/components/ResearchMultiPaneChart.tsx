import { formatAge, useNow } from '@/components/ui/RelativeTime';
import { useEffect, useMemo, useRef, type MutableRefObject, type ReactNode } from 'react';
import type Decimal from 'decimal.js';
import {
  AreaSeries,
  CandlestickSeries,
  ColorType,
  CrosshairMode,
  LineSeries,
  createChart,
  createSeriesMarkers,
  type AutoscaleInfo,
  type CandlestickData,
  type IChartApi,
  type IPriceLine,
  type ISeriesApi,
  type LogicalRange,
  type SeriesMarker,
  type Time,
  type UTCTimestamp,
} from 'lightweight-charts';
import type {
  CandleRecord,
  ChartMarkerDto,
  ChartOverlayPoint,
  EquityChartPoint,
} from '@/lib/contracts';
import { formatClock, formatKrw, formatPrice, formatQty, parseDecimal } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';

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

const KST = 'Asia/Seoul';

/** A colour token from the document, with a fallback for environments without styles. */
function token(name: string, fallback: string): string {
  if (typeof document === 'undefined') return fallback;
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return value || fallback;
}

function kstParts(unixSeconds: number): Record<string, string> {
  const parts = new Intl.DateTimeFormat('en-GB', {
    timeZone: KST,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
  }).formatToParts(new Date(unixSeconds * 1000));
  const out: Record<string, string> = {};
  for (const part of parts) out[part.type] = part.value;
  return out;
}

/**
 * Axis tick, always KST. The library marks which ticks are day, month or year boundaries
 * (type 0 to 2); those print the KST date and the rest print the KST clock, so a run of
 * "09:00" ticks across several days is never ambiguous.
 */
/**
 * The notice the library ships in its own header (v5.3.0), word for word, with the year it states.
 * The licence also asks for a link to the creator; the URL is printed as selectable text so it
 * does not depend on a link opening inside the desktop webview.
 */
export const TRADINGVIEW_NOTICE = 'TradingView Lightweight Charts™ Copyright (c) 2026 TradingView, Inc.';
export const TRADINGVIEW_URL = 'https://www.tradingview.com/';

export function ChartAttribution() {
  return (
    <p data-testid="chart-attribution" className="shrink-0 text-right text-caption text-[var(--meta)] select-text">
      {TRADINGVIEW_NOTICE} ·{' '}
      <a
        href={TRADINGVIEW_URL}
        target="_blank"
        rel="noopener noreferrer"
        className="underline hover:text-[var(--foreground)] select-text"
      >
        {TRADINGVIEW_URL}
      </a>
    </p>
  );
}

export function formatKstTick(time: unknown, tickMarkType?: number): string {
  const seconds = typeof time === 'number' ? time : NaN;
  if (!Number.isFinite(seconds)) return '';
  const p = kstParts(seconds);
  const boundary = tickMarkType !== undefined ? tickMarkType <= 2 : p.hour === '00' && p.minute === '00';
  return boundary ? `${p.month}-${p.day}` : `${p.hour}:${p.minute}`;
}

/** Crosshair label: the full KST instant. */
export function formatKstCrosshair(time: unknown): string {
  const seconds = typeof time === 'number' ? time : NaN;
  if (!Number.isFinite(seconds)) return '';
  const p = kstParts(seconds);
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

interface ResearchMultiPaneChartProps {
  candles: CandleRecord[];
  equityPoints: EquityChartPoint[];
  ema20?: ChartOverlayPoint[];
  ema60?: ChartOverlayPoint[];
  markers: ChartFillMarker[];
  showEma: boolean;
  showMarkers: boolean;
  theme: 'dark' | 'light';
  /** Price pane only: no equity and drawdown panes (a session has candles and fills, not a run). */
  priceOnly?: boolean;
  /** Last traded price (decimal string) drawn as a "현재가" line; moves without rebuilding the chart. */
  lastPrice?: string | null;
  /** When the last trade behind `lastPrice` happened (epoch ms); its age is shown once it is over a minute. */
  lastPriceAtMs?: number | null;
  /**
   * Where fills outside the drawn bars can be read, for the note under the chart. A function gets
   * the counts by direction so the caller can name the control that brings them in.
   */
  outOfRangeWhere?: string | ((counts: { earlier: number; later: number; gap: number }) => ReactNode);
  /** False when the caller prints `ChartAttribution` itself, at the bottom edge of its own card. */
  attribution?: boolean;
  /** The bar still forming on the feed, drawn hollow after the completed ones. */
  formingCandle?: CandleRecord | null;
  /** An open position: a solid entry line and, when there is one, a stop line in the warning tone. */
  position?: { quantity: string; avgEntryPrice: string; stopPrice?: string | null } | null;
  /** Why a holding the session records shows has no entry or stop line; shown where their legend would be. */
  positionNote?: string | null;
  /** Unit of fill and position quantities ("BTC"), for the tooltip and legend. */
  quantityUnit?: string;
  /** Price-only title strip, left side; defaults to the bar count. */
  paneTitle?: string;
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

function LegendArrow({ up }: { up: boolean }) {
  return (
    <svg aria-hidden="true" width="10" height="10" viewBox="0 0 10 10" style={{ color: up ? 'var(--dir-up)' : 'var(--dir-down)' }}>
      <path d={up ? 'M5 1 L9 8 L1 8 Z' : 'M5 9 L9 2 L1 2 Z'} fill="currentColor" />
    </svg>
  );
}

/** Short signed amount for an exit label: "+₩1,234" / "−₩56". */
function shortPnl(value: Decimal, masked: boolean): string {
  return formatKrw(value.toString(), { decimals: 0, signed: true, masked });
}

/** Create, move or remove the "현재가" line. 2 is the library's dashed line style. */
function syncLastPriceLine(
  series: ISeriesApi<'Candlestick'> | null,
  lineRef: MutableRefObject<IPriceLine | null>,
  price: number | null,
) {
  if (!series) return;
  const line = lineRef.current;
  if (line && price === null) {
    series.removePriceLine(line);
    lineRef.current = null;
  } else if (line && price !== null) {
    line.applyOptions({ price });
  } else if (price !== null) {
    lineRef.current = series.createPriceLine({
      price,
      color: token('--foreground', '#ebedf0'),
      lineWidth: 1,
      lineStyle: 2,
      axisLabelVisible: true,
      // No title on the pane: it would sit on the newest bars. The legend names the line.
      title: '',
    });
  }
}

function toUtcTimestamp(iso: string | undefined): UTCTimestamp | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return null;
  return Math.floor(ms / 1000) as UTCTimestamp;
}

interface ParsedCandle {
  time: UTCTimestamp;
  open: number;
  high: number;
  low: number;
  close: number;
  completed: boolean;
}

/** Plot values for one candle, keyed by close time; null when any price is unreadable. */
function parseCandle(c: CandleRecord): ParsedCandle | null {
  const time = toUtcTimestamp(c.close_time_utc);
  const open = parseDecimal(c.open)?.toNumber();
  const high = parseDecimal(c.high)?.toNumber();
  const low = parseDecimal(c.low)?.toNumber();
  const close = parseDecimal(c.close)?.toNumber();
  if (time === null || open === undefined || high === undefined || low === undefined || close === undefined) return null;
  return { time, open, high, low, close, completed: c.completed !== false };
}

function dedupByTime<T extends { time: UTCTimestamp }>(arr: T[]): T[] {
  const map = new Map<number, T>();
  for (const item of arr) {
    map.set(Number(item.time), item);
  }
  return Array.from(map.values()).sort((a, b) => Number(a.time) - Number(b.time));
}

function parseOverlaySeries(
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

/** Library marker for fills drawn without bars (the mark-price fallback): one per fill, as before. */
function rawSeriesMarkers(markers: ChartFillMarker[], colors: MarkerColors): SeriesMarker<Time>[] {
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
function fillLines(fills: readonly ChartFillMarker[], unit: string, masked: boolean): string[] {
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

export function ResearchMultiPaneChart({
  candles,
  equityPoints,
  ema20,
  ema60,
  markers,
  showEma,
  showMarkers,
  theme,
  priceOnly = false,
  lastPrice = null,
  lastPriceAtMs = null,
  outOfRangeWhere = '이 차트에 표시되지 않습니다',
  attribution = true,
  formingCandle = null,
  position = null,
  positionNote = null,
  quantityUnit = '',
  paneTitle,
}: ResearchMultiPaneChartProps) {
  const { balanceMasked } = useWorkbench();
  const priceContainerRef = useRef<HTMLDivElement>(null);
  const equityContainerRef = useRef<HTMLDivElement>(null);
  const ddContainerRef = useRef<HTMLDivElement>(null);
  const tipRef = useRef<HTMLDivElement>(null);
  const candleSeriesRef = useRef<ISeriesApi<'Candlestick'> | null>(null);
  const priceLineRef = useRef<IPriceLine | null>(null);
  const lastPriceNumber = useMemo(() => (lastPrice ? (parseDecimal(lastPrice)?.toNumber() ?? null) : null), [lastPrice]);
  const lastPriceRef = useRef(lastPriceNumber);
  const hollowRef = useRef<(bar: ParsedCandle) => CandlestickData<Time>>((bar) => bar);
  // The price-only view the user zoomed or panned to, kept across rebuilds (a refresh, a new bar).
  const viewRef = useRef<{ series: string; anchorTime: number; anchorIndex: number; logical: LogicalRange } | null>(null);

  const dedupedCandles = useMemo(
    () => dedupByTime(candles.map(parseCandle).filter((c): c is ParsedCandle => c !== null)),
    [candles],
  );
  // The forming bar is drawn only when it is newer than every completed one. The chart is rebuilt
  // when a new bar starts forming; its moving prices are applied in place (see the effect below).
  const formingBar = useMemo(() => {
    const parsed = formingCandle ? parseCandle(formingCandle) : null;
    const last = dedupedCandles[dedupedCandles.length - 1];
    return parsed && (!last || Number(parsed.time) > Number(last.time)) ? { ...parsed, completed: false } : null;
  }, [formingCandle, dedupedCandles]);
  const formingKey = formingBar ? Number(formingBar.time) : null;
  const formingRef = useRef(formingBar);
  formingRef.current = formingBar;
  const formingOpenUtc = formingCandle?.open_time_utc ?? null;
  const bars = useMemo(
    () =>
      barsOfCandles([
        ...candles,
        ...(formingKey !== null && formingOpenUtc ? [{ open_time_utc: formingOpenUtc, close_time_utc: new Date(formingKey * 1000).toISOString() }] : []),
      ]),
    [candles, formingKey, formingOpenUtc],
  );
  const hasIncomplete = formingBar !== null || dedupedCandles.some((c) => !c.completed);
  const entryPrice = position ? (parseDecimal(position.avgEntryPrice)?.toNumber() ?? null) : null;
  // Primitives, so a position prop rebuilt on every render does not rebuild the chart.
  const positionQty = position?.quantity ?? null;
  const stopPrice = position?.stopPrice ? (parseDecimal(position.stopPrice)?.toNumber() ?? null) : null;

  const { uniqueEq, uniqueDd, uniqueMarks } = useMemo(() => {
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
  }, [equityPoints]);

  // Fills outside the drawn bars would pile onto the edge bar; they are counted instead.
  const placement = useMemo(() => placeFills(markers, bars), [bars, markers]);
  const outside = showMarkers && dedupedCandles.length > 0
    ? { earlier: placement.earlier.length, later: placement.later.length, gap: placement.gap.length }
    : { earlier: 0, later: 0, gap: 0 };
  const hiddenMarkerCount = outside.earlier + outside.later + outside.gap;
  const hasPnlLabel = showMarkers && [...placement.byBar.values()].some((fills) => realizedSum(fills) !== null);

  const memoEma20 = useMemo(() => parseOverlaySeries(ema20), [ema20]);
  const memoEma60 = useMemo(() => parseOverlaySeries(ema60), [ema60]);

  useEffect(() => {
    const priceEl = priceContainerRef.current;
    const eqEl = priceOnly ? null : equityContainerRef.current;
    const ddEl = priceOnly ? null : ddContainerRef.current;
    if (priceOnly ? !priceEl : !eqEl || !ddEl) return;

    const isDark = theme === 'dark';
    // Colours come from the design tokens so the chart follows the theme and the direction
    // pair (red up, blue down) is the same as everywhere else. Fallbacks keep tests stable.
    const bg = token('--background', isDark ? '#141517' : '#ffffff');
    const text = token('--muted-foreground', isDark ? '#969da8' : '#4f5664');
    // Restrained grid: horizontal hairlines only, near the background.
    const grid = token('--border', isDark ? '#232730' : '#e5e8ef');
    const border = token('--border-strong', isDark ? '#2c313a' : '#d8dce3');
    const upColor = token('--dir-up', isDark ? '#ff6b6b' : '#c62828');
    const downColor = token('--dir-down', isDark ? '#6ea8ff' : '#1d4ed8');
    const primary = token('--primary', isDark ? '#4f8ff7' : '#2563eb');
    const secondary = token('--unknown', isDark ? '#a87ffb' : '#7c3aed');
    const markerNeutral = token('--warn', '#e5a93c');

    // TradingView's licence requires an attribution notice and a link on the page. The library
    // would draw its mark inside every pane, so it is turned off here and one notice with the
    // link is drawn under the chart instead.
    const commonLayout = {
      attributionLogo: false,
      background: { type: ColorType.Solid, color: bg },
      textColor: text,
      fontSize: 12,
      fontFamily: 'Archivo, -apple-system, "Apple SD Gothic Neo", sans-serif',
    };
    // The same price-scale width on every pane keeps the shared time axis aligned.
    // Margins keep the extreme candles off the pane edges; a label that would be cut is left out.
    const commonPriceScale = {
      borderColor: border,
      minimumWidth: 96,
      scaleMargins: { top: 0.12, bottom: 0.12 },
      entireTextOnly: true,
    };
    const commonGrid = { vertLines: { visible: false }, horzLines: { color: grid } };
    const priceLocalization = { priceFormatter: formatKrwTick, timeFormatter: formatKstCrosshair };
    // Equity is a balance: under privacy the axis shows a mask. The curve keeps its shape.
    const equityLocalization = {
      priceFormatter: balanceMasked ? () => '••••••' : formatKrwTick,
      timeFormatter: formatKstCrosshair,
    };
    const percentLocalization = { priceFormatter: formatPercentTick, timeFormatter: formatKstCrosshair };
    const commonTimeScale = {
      borderColor: border,
      timeVisible: true,
      secondsVisible: false,
      tickMarkFormatter: formatKstTick,
    };

    const charts: IChartApi[] = [];
    // Panes that hold at least one point. The library throws ("Value is null") when a visible
    // time range is set on a pane without points, so only these share the time window.
    const ranged: IChartApi[] = [];
    // Every plotted timestamp, so all panes can share one padded time window.
    const allTimes: number[] = [];
    const parsedEma20 = showEma ? memoEma20 : [];
    const parsedEma60 = showEma ? memoEma60 : [];
    const hasCandles = dedupedCandles.length > 0;
    const markerColors = { up: upColor, down: downColor, neutral: markerNeutral };
    const preparedMarkers =
      showMarkers && markers.length > 0
        ? hasCandles
          ? barMarkers(placement.byBar, markerColors, balanceMasked)
          : rawSeriesMarkers(markers, markerColors)
        : [];
    // A bar that has not closed is drawn hollow: outline in its direction colour, body the background.
    const styleBar = (bar: ParsedCandle): CandlestickData<Time> => {
      const { completed, ...data } = bar;
      if (completed) return data;
      const tone = bar.close >= bar.open ? upColor : downColor;
      return { ...data, color: bg, borderColor: tone, wickColor: tone };
    };
    hollowRef.current = styleBar;

    const attachEmaOverlays = (chart: IChartApi) => {
      if (!showEma) return;
      if (parsedEma20.length > 0) {
        const emaFast = chart.addSeries(LineSeries, {
          color: primary,
          lineWidth: 1,
          priceLineVisible: false,
          lastValueVisible: false,
        });
        emaFast.setData(parsedEma20);
      }
      if (parsedEma60.length > 0) {
        const emaSlow = chart.addSeries(LineSeries, {
          color: secondary,
          lineWidth: 1,
          priceLineVisible: false,
          lastValueVisible: false,
        });
        emaSlow.setData(parsedEma60);
      }
    };

    // 1. Price + EMA + Markers Pane (when candles are available)
    let priceChart: IChartApi | null = null;
    if (priceEl && dedupedCandles.length > 0) {
      priceChart = createChart(priceEl, {
        layout: commonLayout,
        localization: priceLocalization,
        width: priceEl.clientWidth || 640,
        height: priceEl.clientHeight || 220,
        grid: commonGrid,
        crosshair: { mode: CrosshairMode.Normal },
        rightPriceScale: commonPriceScale,
        timeScale: commonTimeScale,
      });

      // Entry and stop lines stay on screen even when they sit outside the candles' own range.
      const levels = [entryPrice, stopPrice].filter((p): p is number => p !== null);
      const candleSeries = priceChart.addSeries(CandlestickSeries, {
        lastValueVisible: false,
        priceLineVisible: false,
        upColor,
        downColor,
        borderUpColor: upColor,
        borderDownColor: downColor,
        wickUpColor: upColor,
        wickDownColor: downColor,
        ...(levels.length > 0
          ? {
              autoscaleInfoProvider: (original: () => AutoscaleInfo | null) => {
                const base = original();
                if (!base?.priceRange) return base;
                return {
                  ...base,
                  priceRange: {
                    minValue: Math.min(base.priceRange.minValue, ...levels),
                    maxValue: Math.max(base.priceRange.maxValue, ...levels),
                  },
                };
              },
            }
          : {}),
      });

      const forming = formingRef.current;
      const drawn = forming ? [...dedupedCandles, forming] : dedupedCandles;
      candleSeries.setData(drawn.map(styleBar));
      candleSeriesRef.current = candleSeries;
      priceLineRef.current = null;
      syncLastPriceLine(candleSeries, priceLineRef, lastPriceRef.current);
      if (entryPrice !== null && positionQty !== null) {
        candleSeries.createPriceLine({
          price: entryPrice,
          color: primary,
          lineWidth: 1,
          lineStyle: 0,
          axisLabelVisible: true,
          title: '',
        });
      }
      if (stopPrice !== null) {
        candleSeries.createPriceLine({
          price: stopPrice,
          color: markerNeutral,
          lineWidth: 1,
          lineStyle: 0,
          axisLabelVisible: true,
          title: '',
        });
      }
      for (const point of drawn) allTimes.push(Number(point.time));
      attachEmaOverlays(priceChart);

      if (preparedMarkers.length > 0) {
        createSeriesMarkers(candleSeries, preparedMarkers);
      }

      // Hover tooltip: every fill of the bar under the crosshair, looked up by the bar it was placed on.
      const tip = tipRef.current;
      if (tip && showMarkers && placement.byBar.size > 0) {
        priceChart.subscribeCrosshairMove((param) => {
          const hits = param.time !== undefined && param.point ? placement.byBar.get(Number(param.time)) : undefined;
          if (!hits || !param.point) {
            tip.style.display = 'none';
            return;
          }
          tip.replaceChildren(
            ...fillLines(hits, quantityUnit, balanceMasked).map((text) => {
              const line = document.createElement('div');
              line.textContent = text;
              return line;
            }),
          );
          tip.style.display = 'block';
          const width = priceEl.clientWidth || 640;
          const height = priceEl.clientHeight || 220;
          tip.style.left = `${Math.max(0, Math.min(param.point.x + 12, width - tip.offsetWidth - 4))}px`;
          tip.style.top = `${Math.max(0, Math.min(param.point.y + 12, height - tip.offsetHeight - 4))}px`;
        });
      }

      priceChart.timeScale().fitContent();
      charts.push(priceChart);
      ranged.push(priceChart);
    }

    // 2. Equity Curve Pane (absent in price-only mode)
    const eqChart = eqEl
      ? createChart(eqEl, {
          layout: commonLayout,
          localization: equityLocalization,
          width: eqEl.clientWidth || 640,
          height: eqEl.clientHeight || 150,
          grid: commonGrid,
          crosshair: { mode: CrosshairMode.Normal },
          rightPriceScale: commonPriceScale,
          timeScale: commonTimeScale,
        })
      : null;
    const eqSeries =
      eqChart?.addSeries(AreaSeries, {
        lineColor: primary,
        topColor: isDark ? 'rgba(79, 143, 247, 0.20)' : 'rgba(37, 99, 235, 0.14)',
        bottomColor: 'rgba(79, 143, 247, 0.0)',
        lineWidth: 2,
        priceLineVisible: false,
        lastValueVisible: false,
      }) ?? null;

    // Fallback price/EMA pane from AccountMark.mark_price when OHLC candles are not bundled
    if (!priceChart && priceEl && uniqueMarks.length > 0) {
      priceChart = createChart(priceEl, {
        layout: commonLayout,
        localization: priceLocalization,
        width: priceEl.clientWidth || 640,
        height: priceEl.clientHeight || 200,
        grid: commonGrid,
        crosshair: { mode: CrosshairMode.Normal },
        rightPriceScale: commonPriceScale,
        timeScale: commonTimeScale,
      });
      const markSeries = priceChart.addSeries(LineSeries, {
        lastValueVisible: false,
        priceLineVisible: false,
        color: token('--foreground', isDark ? '#ebedf0' : '#17191d'),
        lineWidth: 2,
      });
      markSeries.setData(uniqueMarks.map((p) => ({ time: p.time, value: p.close })));
      attachEmaOverlays(priceChart);
      if (preparedMarkers.length > 0) {
        createSeriesMarkers(markSeries, preparedMarkers);
      }
      priceChart.timeScale().fitContent();
      charts.push(priceChart);
      ranged.push(priceChart);
    }

    for (const point of [...uniqueEq, ...uniqueDd, ...uniqueMarks]) allTimes.push(Number(point.time));
    if (eqChart && eqSeries) {
      eqSeries.setData(uniqueEq);
      if (!priceChart && preparedMarkers.length > 0 && uniqueEq.length > 0) {
        createSeriesMarkers(eqSeries, preparedMarkers);
      }
      eqChart.timeScale().fitContent();
      charts.push(eqChart);
      if (uniqueEq.length > 0) ranged.push(eqChart);
    }

    // 3. Drawdown (%) Pane (absent in price-only mode)
    const ddChart = ddEl
      ? createChart(ddEl, {
          layout: commonLayout,
          localization: percentLocalization,
          width: ddEl.clientWidth || 640,
          height: ddEl.clientHeight || 110,
          grid: commonGrid,
          crosshair: { mode: CrosshairMode.Normal },
          rightPriceScale: commonPriceScale,
          timeScale: commonTimeScale,
        })
      : null;
    if (ddChart) {
      const ddSeries = ddChart.addSeries(AreaSeries, {
        // A drawdown is a fall: the down colour, not the error colour.
        lineColor: downColor,
        topColor: 'rgba(110, 168, 255, 0.0)',
        bottomColor: isDark ? 'rgba(110, 168, 255, 0.22)' : 'rgba(29, 78, 216, 0.14)',
        lineWidth: 1,
        priceLineVisible: false,
        lastValueVisible: false,
      });
      ddSeries.setData(uniqueDd);
      ddChart.timeScale().fitContent();
      charts.push(ddChart);
      if (uniqueDd.length > 0) ranged.push(ddChart);
    }

    // One shared window by timestamp (not by bar index, which differs between panes), padded a
    // little at both ends so the first and last time labels are not cut by the pane edge.
    if (allTimes.length > 0) {
      const first = Math.min(...allTimes);
      const last = Math.max(...allTimes);
      const pad = Math.max((last - first) * 0.03, 60);
      // A label centred on a tick at the very edge is cut in half, so ticks inside the outer
      // 4% of the window print nothing.
      const windowFrom = first - pad;
      const windowTo = last + pad;
      const margin = (windowTo - windowFrom) * 0.04;
      const edgeSafeTick = (time: unknown, tickMarkType?: number) =>
        typeof time === 'number' && (time < windowFrom + margin || time > windowTo - margin)
          ? ''
          : formatKstTick(time, tickMarkType);
      for (const chart of ranged) {
        chart.applyOptions({ timeScale: { tickMarkFormatter: edgeSafeTick } });
        chart.timeScale().setVisibleRange?.({ from: (first - pad) as UTCTimestamp, to: windowTo as UTCTimestamp });
      }
      // A time range stops at the newest bar; empty bars to its right leave room for an exit label
      // on that bar, which is wider than the bar. Only the price-only chart has no pane to align.
      if (priceOnly && priceChart) {
        priceChart.applyOptions({ timeScale: { rightOffset: Math.max(4, Math.round(dedupedCandles.length * 0.04)) } });
        priceChart.timeScale().fitContent();
      }
    }

    // A rebuild keeps the user's view: the saved range is re-anchored on a bar it showed, so it holds
    // when the newest-bars window slides as well as when only the last bar changed.
    const viewSeries = `${candles[0]?.market ?? ''}|${candles[0]?.interval ?? ''}`;
    const defaultView = priceOnly ? (priceChart?.timeScale().getVisibleLogicalRange?.() ?? null) : null;
    const saved = viewRef.current;
    viewRef.current = null;
    if (priceChart && defaultView && saved && saved.series === viewSeries) {
      const index = dedupedCandles.findIndex((c) => Number(c.time) === saved.anchorTime);
      const shift = index - saved.anchorIndex;
      if (index >= 0) {
        priceChart.timeScale().setVisibleLogicalRange({ from: saved.logical.from + shift, to: saved.logical.to + shift });
      }
    }

    // Synchronize the visible time range across all panes
    let syncing = false;
    ranged.forEach((source) => {
      source.timeScale().subscribeVisibleTimeRangeChange?.((range) => {
        if (syncing || !range) return;
        syncing = true;
        for (const target of ranged) {
          if (target !== source) {
            target.timeScale().setVisibleRange?.(range);
          }
        }
        syncing = false;
      });
    });

    const resizeObserver = new ResizeObserver(() => {
      if (priceChart && priceEl) {
        priceChart.applyOptions({
          width: priceEl.clientWidth || 640,
          ...(priceEl.clientHeight ? { height: priceEl.clientHeight } : {}),
        });
      }
      if (eqChart && eqEl) {
        eqChart.applyOptions({
          width: eqEl.clientWidth || 640,
          ...(eqEl.clientHeight ? { height: eqEl.clientHeight } : {}),
        });
      }
      if (ddChart && ddEl) {
        ddChart.applyOptions({
          width: ddEl.clientWidth || 640,
          ...(ddEl.clientHeight ? { height: ddEl.clientHeight } : {}),
        });
      }
    });

    if (priceEl) resizeObserver.observe(priceEl);
    if (eqEl) resizeObserver.observe(eqEl);
    if (ddEl) resizeObserver.observe(ddEl);

    return () => {
      const view = priceChart?.timeScale().getVisibleLogicalRange?.() ?? null;
      const moved = view && defaultView && (Math.abs(view.from - defaultView.from) > 0.5 || Math.abs(view.to - defaultView.to) > 0.5);
      if (moved && dedupedCandles.length > 0) {
        const anchorIndex = Math.min(dedupedCandles.length - 1, Math.max(0, Math.round(view.from)));
        viewRef.current = { series: viewSeries, anchorTime: Number(dedupedCandles[anchorIndex]!.time), anchorIndex, logical: view };
      }
      resizeObserver.disconnect();
      candleSeriesRef.current = null;
      priceLineRef.current = null;
      for (const c of charts) {
        c.remove();
      }
    };
  }, [
    balanceMasked,
    dedupedCandles,
    entryPrice,
    formingKey,
    markers,
    placement,
    positionQty,
    quantityUnit,
    stopPrice,
    memoEma20,
    memoEma60,
    priceOnly,
    showEma,
    showMarkers,
    theme,
    uniqueDd,
    uniqueEq,
    uniqueMarks,
  ]);

  useEffect(() => {
    lastPriceRef.current = lastPriceNumber;
    syncLastPriceLine(candleSeriesRef.current, priceLineRef, lastPriceNumber);
  }, [lastPriceNumber]);

  // The forming bar's prices move every read; they are applied in place so zoom and hover survive.
  useEffect(() => {
    if (formingBar && candleSeriesRef.current) candleSeriesRef.current.update(hollowRef.current(formingBar));
  }, [formingBar]);

  const hasPricePane = candles.length > 0 || equityPoints.some((pt) => Boolean(pt.mark_price));
  // The last value is read from the decimal strings, not from the plotted floats.
  const lastClose = candles.length > 0 ? candles[candles.length - 1]?.close : undefined;
  const lastEquity = equityPoints.length > 0 ? equityPoints[equityPoints.length - 1]?.equity : undefined;

  return (
    <div
      data-testid="research-chart"
      className="flex flex-col gap-2"
      style={{ height: priceOnly ? 'clamp(300px, 46vh, 460px)' : 'clamp(440px, calc(100vh - 360px), 680px)' }}
    >
      {/* Legend: what each colour on the price pane means, drawn once. */}
      <ul aria-label="차트 범례" className="shrink-0 flex flex-wrap items-center gap-x-4 gap-y-1 px-1 text-caption text-[var(--muted-foreground)]">
        {dedupedCandles.length > 0 ? (
        <li className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className="inline-flex gap-px">
            <span className="inline-block w-1.5 h-3 rounded-[1px]" style={{ background: 'var(--dir-up)' }} />
            <span className="inline-block w-1.5 h-3 rounded-[1px]" style={{ background: 'var(--dir-down)' }} />
          </span>
          상승 · 하락 봉
        </li>
        ) : null}
        {showMarkers ? (
          <>
            <li className="inline-flex items-center gap-1.5">
              <LegendArrow up />
              매수 (봉 아래)
            </li>
            <li className="inline-flex items-center gap-1.5">
              <LegendArrow up={false} />
              매도 (봉 위)
            </li>
          </>
        ) : null}
        {hasPnlLabel ? <li>+/− 금액 = 한 거래(진입~청산) 전체의 실현 손익, 수수료 반영</li> : null}
        {hasIncomplete && dedupedCandles.length > 0 ? (
          <li className="inline-flex items-center gap-1.5">
            <span aria-hidden="true" className="inline-block w-2 h-3 rounded-[1px] border border-[var(--muted-foreground)]" />
            진행 중인 봉 (속이 빈 봉)
          </li>
        ) : null}
        {positionNote ? (
          <li className="inline-flex items-center gap-1.5 text-[var(--unknown)]" data-testid="chart-position-note">
            <span aria-hidden="true" className="font-semibold">?</span>
            {positionNote}
          </li>
        ) : null}
        {position && entryPrice !== null ? (
          <li className="inline-flex items-center gap-1.5">
            <span aria-hidden="true" className="inline-block w-4 border-t border-[var(--primary)]" />
            <span className="num">
              진입 평균가 {formatPrice(position.avgEntryPrice)} · {formatQty(position.quantity, { masked: balanceMasked })}
              {quantityUnit ? ` ${quantityUnit}` : ''}
            </span>
          </li>
        ) : null}
        {position?.stopPrice && stopPrice !== null ? (
          <li className="inline-flex items-center gap-1.5">
            <span aria-hidden="true" className="inline-block w-4 border-t border-[var(--warn)]" />
            <span className="num">손절 기준 {formatPrice(position.stopPrice)}</span>
          </li>
        ) : null}
        {showEma ? (
          <>
            <li className="inline-flex items-center gap-1.5">
              <span aria-hidden="true" className="inline-block w-4 h-0.5 bg-[var(--primary)]" />
              EMA 20
            </li>
            <li className="inline-flex items-center gap-1.5">
              <span aria-hidden="true" className="inline-block w-4 h-0.5 bg-[var(--unknown)]" />
              EMA 60
            </li>
          </>
        ) : null}
        {lastPriceNumber !== null ? (
          <li className="inline-flex items-center gap-1.5">
            <span aria-hidden="true" className="inline-block w-4 border-t border-dashed border-[var(--foreground)]" />
            현재가 {formatPrice(lastPrice)}
            {lastPriceAtMs !== null ? <TradeAge atMs={lastPriceAtMs} /> : null}
          </li>
        ) : null}
        {priceOnly ? null : <li className="ml-auto">시간축 KST · 가격 단위 원</li>}
      </ul>
      {hasPricePane ? (
        <div className="flex-[5] min-h-0 flex flex-col rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
          <div className="shrink-0 px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between gap-3">
            {priceOnly ? (
              <>
              <span className="num truncate">
                {paneTitle ?? `봉 ${candles.length}개`}
                {lastClose !== undefined ? ` · 마지막 완료 봉 종가 ${formatPrice(lastClose)}` : ''}
              </span>
              <span className="shrink-0">시간축 KST · 가격 원</span>
              </>
            ) : (
              <>
                <span className="truncate">
                  {candles.length > 0
                    ? '가격 (원) · 캔들 · 지표 오버레이 · 확정 체결/차단 마커'
                    : '마크 가격 (원) · EMA 오버레이 · 확정 체결/차단 마커'}
                </span>
                <span className="num shrink-0">
                  {lastClose !== undefined ? `마지막 종가 ${formatPrice(lastClose)} · ` : ''}
                  {candles.length > 0 ? `${candles.length} bars` : `${equityPoints.length} marks`}
                </span>
              </>
            )}
          </div>
          <div className="relative flex-1 min-h-[120px] flex">
            <div ref={priceContainerRef} className="w-full flex-1 min-h-[120px]" />
            <div
              ref={tipRef}
              role="status"
              style={{ display: 'none' }}
              className="pointer-events-none absolute z-10 num text-caption rounded border border-[var(--border-strong)] bg-[var(--elevated)] px-2 py-1 text-[var(--foreground)]"
            />
          </div>
        </div>
      ) : null}

      {priceOnly ? null : (<>
      <div className="flex-[3] min-h-0 flex flex-col rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
        <div className="shrink-0 px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between gap-3">
          <span className="truncate">자산 곡선 (원) — 단일 불변 실행/모델 전용 (타 기간·타 마켓 병합 없음)</span>
          <span className="num shrink-0">
            {lastEquity !== undefined ? `마지막 ${formatPrice(lastEquity, { masked: balanceMasked })} · ` : ''}
            {equityPoints.length} marks
          </span>
        </div>
        <div ref={equityContainerRef} className="w-full flex-1 min-h-[90px]" />
      </div>

      <div className="flex-[2] min-h-0 flex flex-col rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
        <div className="shrink-0 px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between">
          <span>낙폭 (%)</span>
          <span className="num">시간축 동기화</span>
        </div>
        <div ref={ddContainerRef} className="w-full flex-1 min-h-[70px]" />
      </div>
      </>)}

      {hiddenMarkerCount > 0 ? (
        <p data-testid="chart-markers-outside" className="shrink-0 px-1 text-caption text-[var(--muted-foreground)]">
          {typeof outOfRangeWhere === 'function'
            ? outOfRangeWhere(outside)
            : `차트 범위 밖 체결 ${hiddenMarkerCount}건 (${outsideCounts(outside)})은 ${outOfRangeWhere}`}
        </p>
      ) : null}
      {attribution ? <ChartAttribution /> : null}
    </div>
  );
}

/** "· 마지막 체결 N분 전", only once the last trade is over a minute old. */
function TradeAge({ atMs }: { atMs: number }) {
  const now = useNow(5_000);
  return now - atMs > 60_000 ? <span className="text-[var(--muted-foreground)]">· 마지막 체결 {formatAge(Math.floor((now - atMs) / 1000))}</span> : null;
}
