import { useEffect, useRef } from 'react';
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
import { parseDecimal } from '@/lib/decimal';

export type ChartFillMarker = ChartMarkerDto;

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
  markers: ChartMarkerDto[];
  showEma: boolean;
  showMarkers: boolean;
  theme: 'dark' | 'light';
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
  markers: ChartMarkerDto[],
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
}: ResearchMultiPaneChartProps) {
  const priceContainerRef = useRef<HTMLDivElement>(null);
  const equityContainerRef = useRef<HTMLDivElement>(null);
  const ddContainerRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const priceEl = priceContainerRef.current;
    const eqEl = equityContainerRef.current;
    const ddEl = ddContainerRef.current;
    if (!eqEl || !ddEl) return;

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

    const commonLayout = {
      background: { type: ColorType.Solid, color: bg },
      textColor: text,
      fontSize: 12,
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace',
    };
    const commonGrid = { vertLines: { visible: false }, horzLines: { color: grid } };
    const priceLocalization = { priceFormatter: formatKrwTick, timeFormatter: formatKstCrosshair };
    const percentLocalization = { priceFormatter: formatPercentTick, timeFormatter: formatKstCrosshair };
    const commonTimeScale = {
      borderColor: border,
      timeVisible: true,
      secondsVisible: false,
      tickMarkFormatter: formatKstTick,
    };

    const charts: IChartApi[] = [];
    const parsedEma20 = showEma ? parseOverlaySeries(ema20) : [];
    const parsedEma60 = showEma ? parseOverlaySeries(ema60) : [];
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
    if (priceEl && candles.length > 0) {
      priceChart = createChart(priceEl, {
        layout: commonLayout,
        localization: priceLocalization,
        width: priceEl.clientWidth || 640,
        height: 220,
        grid: commonGrid,
        crosshair: { mode: CrosshairMode.Normal },
        rightPriceScale: { borderColor: border },
        timeScale: commonTimeScale,
      });

      const candleSeries = priceChart.addSeries(CandlestickSeries, {
        upColor,
        downColor,
        borderUpColor: upColor,
        borderDownColor: downColor,
        wickUpColor: upColor,
        wickDownColor: downColor,
      });

      const parsedCandles: Array<{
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
          parsedCandles.push({ time: t, open: o, high: h, low: l, close: cl });
        }
      }
      candleSeries.setData(dedupByTime(parsedCandles));
      attachEmaOverlays(priceChart);

      if (preparedMarkers.length > 0) {
        createSeriesMarkers(candleSeries, preparedMarkers);
      }

      priceChart.timeScale().fitContent();
      charts.push(priceChart);
    }

    // 2. Equity Curve Pane
    const eqChart = createChart(eqEl, {
      layout: commonLayout,
      localization: priceLocalization,
      width: eqEl.clientWidth || 640,
      height: 150,
      grid: commonGrid,
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: border },
      timeScale: commonTimeScale,
    });
    const eqSeries = eqChart.addSeries(AreaSeries, {
      lineColor: primary,
      topColor: isDark ? 'rgba(79, 143, 247, 0.20)' : 'rgba(37, 99, 235, 0.14)',
      bottomColor: 'rgba(79, 143, 247, 0.0)',
      lineWidth: 2,
      priceLineVisible: false,
    });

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
    const uniqueEq = dedupByTime(parsedEq);
    const uniqueDd = dedupByTime(parsedDd);
    const uniqueMarks = dedupByTime(parsedMarkPrice);

    // Fallback price/EMA pane from AccountMark.mark_price when OHLC candles are not bundled
    if (!priceChart && priceEl && uniqueMarks.length > 0) {
      priceChart = createChart(priceEl, {
        layout: commonLayout,
        localization: priceLocalization,
        width: priceEl.clientWidth || 640,
        height: 200,
        grid: commonGrid,
        crosshair: { mode: CrosshairMode.Normal },
        rightPriceScale: { borderColor: border },
        timeScale: commonTimeScale,
      });
      const markSeries = priceChart.addSeries(LineSeries, {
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
    }

    eqSeries.setData(uniqueEq);

    if (!priceChart && preparedMarkers.length > 0 && uniqueEq.length > 0) {
      createSeriesMarkers(eqSeries, preparedMarkers);
    }

    eqChart.timeScale().fitContent();
    charts.push(eqChart);

    // 3. Drawdown (%) Pane
    const ddChart = createChart(ddEl, {
      layout: commonLayout,
      localization: percentLocalization,
      width: ddEl.clientWidth || 640,
      height: 110,
      grid: commonGrid,
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: border },
      timeScale: commonTimeScale,
    });
    const ddSeries = ddChart.addSeries(AreaSeries, {
      // A drawdown is a fall: the down colour, not the error colour.
      lineColor: downColor,
      topColor: 'rgba(110, 168, 255, 0.0)',
      bottomColor: isDark ? 'rgba(110, 168, 255, 0.22)' : 'rgba(29, 78, 216, 0.14)',
      lineWidth: 1,
    });
    ddSeries.setData(uniqueDd);
    ddChart.timeScale().fitContent();
    charts.push(ddChart);

    // Synchronize visible time range across all panes
    let syncing = false;
    charts.forEach((source) => {
      source.timeScale().subscribeVisibleLogicalRangeChange((range) => {
        if (syncing || !range) return;
        syncing = true;
        for (const target of charts) {
          if (target !== source) {
            target.timeScale().setVisibleLogicalRange(range);
          }
        }
        syncing = false;
      });
    });

    const resizeObserver = new ResizeObserver(() => {
      if (priceChart && priceEl) {
        priceChart.applyOptions({ width: priceEl.clientWidth || 640 });
      }
      eqChart.applyOptions({ width: eqEl.clientWidth || 640 });
      ddChart.applyOptions({ width: ddEl.clientWidth || 640 });
    });

    if (priceEl) resizeObserver.observe(priceEl);
    resizeObserver.observe(eqEl);
    resizeObserver.observe(ddEl);

    return () => {
      resizeObserver.disconnect();
      for (const c of charts) {
        c.remove();
      }
    };
  }, [candles, ema20, ema60, equityPoints, markers, showEma, showMarkers, theme]);

  const hasPricePane = candles.length > 0 || equityPoints.some((pt) => Boolean(pt.mark_price));

  return (
    <div className="space-y-2" data-testid="research-chart">
      {/* Legend: what each colour on the price pane means, drawn once. */}
      <ul aria-label="차트 범례" className="flex flex-wrap items-center gap-x-4 gap-y-1 px-1 text-caption text-[var(--muted-foreground)]">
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
        <div className="rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
          <div className="px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between">
            <span>
              {candles.length > 0
                ? '가격 (원) · 캔들 · 지표 오버레이 · 확정 체결/차단 마커'
                : '마크 가격 (원) · EMA 오버레이 · 확정 체결/차단 마커'}
            </span>
            <span className="num">{candles.length > 0 ? `${candles.length} bars` : `${equityPoints.length} marks`}</span>
          </div>
          <div ref={priceContainerRef} className="w-full h-[210px]" />
        </div>
      ) : null}

      <div className="rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
        <div className="px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between">
          <span>자산 곡선 (원) — 단일 불변 실행/모델 전용 (타 기간·타 마켓 병합 없음)</span>
          <span className="num">{equityPoints.length} marks</span>
        </div>
        <div ref={equityContainerRef} className="w-full h-[150px]" />
      </div>

      <div className="rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
        <div className="px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-caption text-[var(--meta)] flex justify-between">
          <span>낙폭 (%)</span>
          <span className="num">시간축 동기화</span>
        </div>
        <div ref={ddContainerRef} className="w-full h-[110px]" />
      </div>
    </div>
  );
}
