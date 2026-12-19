import { useEffect, useMemo, useRef } from 'react';
import {
  AreaSeries,
  CandlestickSeries,
  ColorType,
  CrosshairMode,
  LineSeries,
  createChart,
  createSeriesMarkers,
  type IChartApi,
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
import { formatPrice, formatQty, parseDecimal } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';

/** A marker may carry the fill's price and quantity (decimal strings); they show in the hover tooltip. */
export type ChartFillMarker = ChartMarkerDto & { price?: string | null; quantity?: string | null };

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
}

function toUtcTimestamp(iso: string | undefined): UTCTimestamp | null {
  if (!iso) return null;
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return null;
  return Math.floor(ms / 1000) as UTCTimestamp;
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

function buildSeriesMarkers(
  markers: ChartFillMarker[],
  upColor: string,
  downColor: string,
  neutralColor: string,
): SeriesMarker<Time>[] {
  const out: SeriesMarker<Time>[] = [];
  for (const m of markers) {
    const t = toUtcTimestamp(m.time_utc);
    if (t === null) continue;
    out.push({
      time: t,
      position: m.side === 'BUY' ? 'belowBar' : 'aboveBar',
      shape: m.side === 'BUY' ? 'arrowUp' : m.side === 'SELL' ? 'arrowDown' : 'circle',
      color: m.side === 'BUY' ? upColor : m.side === 'SELL' ? downColor : neutralColor,
      text: m.text,
    });
  }
  out.sort((a, b) => Number(a.time) - Number(b.time));
  return out;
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
}: ResearchMultiPaneChartProps) {
  const { balanceMasked } = useWorkbench();
  const priceContainerRef = useRef<HTMLDivElement>(null);
  const equityContainerRef = useRef<HTMLDivElement>(null);
  const ddContainerRef = useRef<HTMLDivElement>(null);
  const tipRef = useRef<HTMLDivElement>(null);

  const dedupedCandles = useMemo(() => {
    if (candles.length === 0) return [];
    const parsed: Array<{
      time: UTCTimestamp;
      open: number;
      high: number;
      low: number;
      close: number;
    }> = [];
    for (const c of candles) {
      const t = toUtcTimestamp(c.close_time_utc);
      const o = parseDecimal(c.open)?.toNumber();
      const h = parseDecimal(c.high)?.toNumber();
      const l = parseDecimal(c.low)?.toNumber();
      const cl = parseDecimal(c.close)?.toNumber();
      if (t !== null && o !== undefined && h !== undefined && l !== undefined && cl !== undefined) {
        parsed.push({ time: t, open: o, high: h, low: l, close: cl });
      }
    }
    return dedupByTime(parsed);
  }, [candles]);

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
    const commonPriceScale = { borderColor: border, minimumWidth: 96 };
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
    const preparedMarkers =
      showMarkers && markers.length > 0 ? buildSeriesMarkers(markers, upColor, downColor, markerNeutral) : [];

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

      const candleSeries = priceChart.addSeries(CandlestickSeries, {
        lastValueVisible: false,
        priceLineVisible: false,
        upColor,
        downColor,
        borderUpColor: upColor,
        borderDownColor: downColor,
        wickUpColor: upColor,
        wickDownColor: downColor,
      });

      candleSeries.setData(dedupedCandles);
      for (const point of dedupedCandles) allTimes.push(Number(point.time));
      attachEmaOverlays(priceChart);

      if (preparedMarkers.length > 0) {
        createSeriesMarkers(candleSeries, preparedMarkers);
      }

      // Hover tooltip for fills that carry a price or quantity. A marker sits on the last bar at or
      // before its time, so it is looked up by that bar.
      const tip = tipRef.current;
      const priced = showMarkers ? markers.filter((m) => m.price != null || m.quantity != null) : [];
      if (tip && priced.length > 0) {
        const barTimes = dedupedCandles.map((c) => Number(c.time));
        const byBar = new Map<number, ChartFillMarker[]>();
        for (const m of priced) {
          const t = toUtcTimestamp(m.time_utc);
          const bar = t === null ? undefined : barTimes.filter((b) => b <= Number(t)).pop();
          if (bar !== undefined) byBar.set(bar, [...(byBar.get(bar) ?? []), m]);
        }
        const sideLabel = { BUY: '매수', SELL: '매도', BLOCKED: '차단' } as const;
        priceChart.subscribeCrosshairMove((param) => {
          const hits = param.time !== undefined && param.point ? byBar.get(Number(param.time)) : undefined;
          if (!hits || !param.point) {
            tip.style.display = 'none';
            return;
          }
          tip.replaceChildren(
            ...hits.map((m) => {
              const line = document.createElement('div');
              line.textContent = `${sideLabel[m.side]} · ${formatPrice(m.price)} · 수량 ${formatQty(m.quantity, { masked: balanceMasked })}`;
              return line;
            }),
          );
          tip.style.display = 'block';
          tip.style.left = `${Math.max(0, Math.min(param.point.x + 12, (priceEl.clientWidth || 640) - 240))}px`;
          tip.style.top = `${param.point.y + 12}px`;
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
        chart.timeScale().setVisibleRange?.({ from: (first - pad) as UTCTimestamp, to: (last + pad) as UTCTimestamp });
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
      resizeObserver.disconnect();
      for (const c of charts) {
        c.remove();
      }
    };
  }, [
    balanceMasked,
    dedupedCandles,
    markers,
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
        <li className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className="inline-block w-3 h-3 rounded-sm" style={{ background: 'var(--dir-up)' }} />
          상승 · 매수 ↑
        </li>
        <li className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className="inline-block w-3 h-3 rounded-sm" style={{ background: 'var(--dir-down)' }} />
          하락 · 매도 ↓
        </li>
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
        <li className="ml-auto">시간축 KST · 가격 단위 원</li>
      </ul>
      {hasPricePane ? (
        <div className="flex-[5] min-h-0 flex flex-col rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
          <div className="shrink-0 px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between gap-3">
            <span className="truncate">
              {candles.length > 0
                ? '가격 (원) · 캔들 · 지표 오버레이 · 확정 체결/차단 마커'
                : '마크 가격 (원) · EMA 오버레이 · 확정 체결/차단 마커'}
            </span>
            <span className="num shrink-0">
              {lastClose !== undefined ? `마지막 종가 ${formatPrice(lastClose)} · ` : ''}
              {candles.length > 0 ? `${candles.length} bars` : `${equityPoints.length} marks`}
            </span>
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

      <ChartAttribution />
    </div>
  );
}
