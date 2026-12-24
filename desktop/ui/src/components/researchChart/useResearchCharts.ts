import { useEffect, useRef } from 'react';
import type { CandlestickData, IPriceLine, ISeriesApi, LogicalRange, Time } from 'lightweight-charts';
import type { CandleRecord } from '@/lib/contracts';
import type { ChartFillMarker, FillPlacement, ParsedCandle, parseEquityPoints, parseOverlaySeries } from './chartMath';
import { barMarkers, rawSeriesMarkers } from './chartFormat';
import {
  attachEmaOverlays,
  buildCandlePane,
  buildRunPanes,
  chartStyle,
  hollowBarStyle,
  observePaneResize,
  shareTimeWindow,
  syncLastPriceLine,
  syncVisibleRanges,
  type PaneSet,
} from './paneBuilders';

type OverlayPoints = ReturnType<typeof parseOverlaySeries>;

interface ResearchChartsInput {
  balanceMasked: boolean;
  theme: 'dark' | 'light';
  priceOnly: boolean;
  candles: CandleRecord[];
  dedupedCandles: ParsedCandle[];
  formingBar: ParsedCandle | null;
  formingKey: number | null;
  equity: ReturnType<typeof parseEquityPoints>;
  memoEma20: OverlayPoints;
  memoEma60: OverlayPoints;
  showEma: boolean;
  showMarkers: boolean;
  markers: ChartFillMarker[];
  placement: FillPlacement<ChartFillMarker>;
  entryPrice: number | null;
  stopPrice: number | null;
  positionQty: string | null;
  quantityUnit: string;
  lastPriceNumber: number | null;
}

/**
 * The lightweight-charts lifecycle of the research chart's panes: builds every pane in one effect
 * (so their time windows are shared and synced), tears them down together, and moves the "현재가"
 * line and the forming bar in place between rebuilds. Returns the refs the panes render into.
 */
export function useResearchCharts({
  balanceMasked,
  theme,
  priceOnly,
  candles,
  dedupedCandles,
  formingBar,
  formingKey,
  equity,
  memoEma20,
  memoEma60,
  showEma,
  showMarkers,
  markers,
  placement,
  entryPrice,
  stopPrice,
  positionQty,
  quantityUnit,
  lastPriceNumber,
}: ResearchChartsInput) {
  const priceContainerRef = useRef<HTMLDivElement>(null);
  const equityContainerRef = useRef<HTMLDivElement>(null);
  const ddContainerRef = useRef<HTMLDivElement>(null);
  const tipRef = useRef<HTMLDivElement>(null);
  const candleSeriesRef = useRef<ISeriesApi<'Candlestick'> | null>(null);
  const priceLineRef = useRef<IPriceLine | null>(null);
  const lastPriceRef = useRef(lastPriceNumber);
  const hollowRef = useRef<(bar: ParsedCandle) => CandlestickData<Time>>((bar) => bar);
  // The price-only view the user zoomed or panned to, kept across rebuilds (a refresh, a new bar).
  const viewRef = useRef<{ series: string; anchorTime: number; anchorIndex: number; logical: LogicalRange } | null>(null);
  const formingRef = useRef(formingBar);
  formingRef.current = formingBar;
  const { uniqueEq, uniqueDd, uniqueMarks } = equity;

  useEffect(() => {
    const priceEl = priceContainerRef.current;
    const eqEl = priceOnly ? null : equityContainerRef.current;
    const ddEl = priceOnly ? null : ddContainerRef.current;
    if (priceOnly ? !priceEl : !eqEl || !ddEl) return;

    const style = chartStyle(theme, balanceMasked);
    const { upColor, downColor, markerNeutral } = style;
    const panes: PaneSet = { charts: [], ranged: [], allTimes: [] };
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
    const styleBar = hollowBarStyle(style);
    hollowRef.current = styleBar;
    const attachEma = (chart: Parameters<typeof attachEmaOverlays>[0]) =>
      attachEmaOverlays(chart, style, showEma, parsedEma20, parsedEma60);

    // 1. Price + EMA + Markers Pane (when candles are available)
    const forming = formingRef.current;
    const candleChart =
      priceEl && dedupedCandles.length > 0
        ? buildCandlePane({
            priceEl,
            tip: tipRef.current,
            style,
            panes,
            drawn: forming ? [...dedupedCandles, forming] : dedupedCandles,
            styleBar,
            entryPrice,
            stopPrice,
            positionQty,
            candleSeriesRef,
            priceLineRef,
            lastPrice: lastPriceRef.current,
            attachEma,
            preparedMarkers,
            showMarkers,
            placement,
            quantityUnit,
            balanceMasked,
          })
        : null;
    const { priceChart, eqChart, ddChart } = buildRunPanes({
      priceEl,
      eqEl,
      ddEl,
      style,
      panes,
      candleChart,
      series: { uniqueEq, uniqueDd, uniqueMarks },
      attachEma,
      preparedMarkers,
    });

    shareTimeWindow(panes, priceOnly, priceChart, dedupedCandles.length);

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

    syncVisibleRanges(panes.ranged);
    const resizeObserver = observePaneResize([[priceChart, priceEl], [eqChart, eqEl], [ddChart, ddEl]]);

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
      for (const c of panes.charts) {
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

  return { priceContainerRef, equityContainerRef, ddContainerRef, tipRef };
}
