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
): SeriesMarker<Time>[] {
  const out: SeriesMarker<Time>[] = [];
  for (const m of markers) {
    const t = toUtcTimestamp(m.time_utc);
    if (t === null) continue;
    out.push({
      time: t,
      position: m.side === 'BUY' ? 'belowBar' : 'aboveBar',
      shape: m.side === 'BUY' ? 'arrowUp' : m.side === 'SELL' ? 'arrowDown' : 'circle',
      color: m.side === 'BUY' ? upColor : m.side === 'SELL' ? downColor : '#e5a93c',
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
    const bg = isDark ? '#141517' : '#ffffff';
    const text = isDark ? '#969da8' : '#4f5664';
    const grid = isDark ? '#232730' : '#e5e8ef';
    const border = isDark ? '#2c313a' : '#d8dce3';
    const upColor = isDark ? '#4cc38a' : '#146e42';
    const downColor = isDark ? '#ef6b6b' : '#b32417';
    const primary = isDark ? '#4f8ff7' : '#2563eb';
    const secondary = isDark ? '#a87ffb' : '#7c3aed';

    const commonLayout = {
      background: { type: ColorType.Solid, color: bg },
      textColor: text,
      fontSize: 11,
      fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace',
    };

    const charts: IChartApi[] = [];
    const parsedEma20 = showEma ? parseOverlaySeries(ema20) : [];
    const parsedEma60 = showEma ? parseOverlaySeries(ema60) : [];
    const preparedMarkers =
      showMarkers && markers.length > 0 ? buildSeriesMarkers(markers, upColor, downColor) : [];

    const attachEmaOverlays = (chart: IChartApi) => {
      if (!showEma) return;
      if (parsedEma20.length > 0) {
        const emaFast = chart.addSeries(LineSeries, {
          color: primary,
          lineWidth: 1,
          priceLineVisible: false,
        });
        emaFast.setData(parsedEma20);
      }
      if (parsedEma60.length > 0) {
        const emaSlow = chart.addSeries(LineSeries, {
          color: secondary,
          lineWidth: 1,
          priceLineVisible: false,
        });
        emaSlow.setData(parsedEma60);
      }
    };

    // 1. Price + EMA + Markers Pane (when candles are available)
    let priceChart: IChartApi | null = null;
    if (priceEl && candles.length > 0) {
      priceChart = createChart(priceEl, {
        layout: commonLayout,
        width: priceEl.clientWidth || 640,
        height: 220,
        grid: { vertLines: { color: grid }, horzLines: { color: grid } },
        crosshair: { mode: CrosshairMode.Normal },
        rightPriceScale: { borderColor: border },
        timeScale: { borderColor: border, timeVisible: true, secondsVisible: false },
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
      width: eqEl.clientWidth || 640,
      height: 150,
      grid: { vertLines: { color: grid }, horzLines: { color: grid } },
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: border },
      timeScale: { borderColor: border, timeVisible: true, secondsVisible: false },
    });
    const eqSeries = eqChart.addSeries(AreaSeries, {
      lineColor: primary,
      topColor: isDark ? 'rgba(79, 143, 247, 0.24)' : 'rgba(37, 99, 235, 0.18)',
      bottomColor: 'rgba(79, 143, 247, 0.0)',
      lineWidth: 2,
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
        width: priceEl.clientWidth || 640,
        height: 200,
        grid: { vertLines: { color: grid }, horzLines: { color: grid } },
        crosshair: { mode: CrosshairMode.Normal },
        rightPriceScale: { borderColor: border },
        timeScale: { borderColor: border, timeVisible: true, secondsVisible: false },
      });
      const markSeries = priceChart.addSeries(LineSeries, {
        color: isDark ? '#ebedf0' : '#17191d',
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
      width: ddEl.clientWidth || 640,
      height: 110,
      grid: { vertLines: { color: grid }, horzLines: { color: grid } },
      crosshair: { mode: CrosshairMode.Normal },
      rightPriceScale: { borderColor: border },
      timeScale: { borderColor: border, timeVisible: true, secondsVisible: false },
    });
    const ddSeries = ddChart.addSeries(AreaSeries, {
      lineColor: downColor,
      topColor: 'rgba(239, 107, 107, 0.0)',
      bottomColor: isDark ? 'rgba(239, 107, 107, 0.25)' : 'rgba(179, 36, 23, 0.18)',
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
    <div className="space-y-2">
      {hasPricePane ? (
        <div className="rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
          <div className="px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-[11px] text-[var(--muted-foreground)] flex justify-between">
            <span>
              {candles.length > 0
                ? '캔들 · 지표 오버레이 · 확정 체결/차단 마커'
                : '마크 가격 · EMA 오버레이 · 확정 체결/차단 마커'}
            </span>
            <span className="num">{candles.length > 0 ? `${candles.length} bars` : `${equityPoints.length} marks`}</span>
          </div>
          <div ref={priceContainerRef} className="w-full h-[210px]" />
        </div>
      ) : null}

      <div className="rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
        <div className="px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-[11px] text-[var(--muted-foreground)] flex justify-between">
          <span>자산 곡선 (Equity · KRW) — 단일 불변 실행/모델 전용 (타 기간·타 마켓 병합 없음)</span>
          <span className="num">{equityPoints.length} marks</span>
        </div>
        <div ref={equityContainerRef} className="w-full h-[150px]" />
      </div>

      <div className="rounded border border-[var(--border)] overflow-hidden bg-[var(--background)]">
        <div className="px-2.5 py-1 border-b border-[var(--border)] bg-[var(--content)] text-[11px] text-[var(--muted-foreground)] flex justify-between">
          <span>낙폭 (Drawdown %)</span>
          <span className="num">시간축 동기화</span>
        </div>
        <div ref={ddContainerRef} className="w-full h-[110px]" />
      </div>
    </div>
  );
}
