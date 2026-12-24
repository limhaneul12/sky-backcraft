import type { MutableRefObject } from 'react';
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
  type SeriesMarker,
  type Time,
  type UTCTimestamp,
} from 'lightweight-charts';
import type { ChartFillMarker, FillPlacement, ParsedCandle, parseEquityPoints, parseOverlaySeries } from './chartMath';
import { fillLines, formatKrwTick, formatKstCrosshair, formatKstTick, formatPercentTick } from './chartFormat';

/** A colour token from the document, with a fallback for environments without styles. */
export function token(name: string, fallback: string): string {
  if (typeof document === 'undefined') return fallback;
  const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return value || fallback;
}

/** Create, move or remove the "현재가" line. 2 is the library's dashed line style. */
export function syncLastPriceLine(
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

/** The theme's colours and the options every pane shares. */
export function chartStyle(theme: 'dark' | 'light', balanceMasked: boolean) {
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
  return {
    isDark,
    bg,
    upColor,
    downColor,
    primary,
    secondary,
    markerNeutral,
    commonLayout,
    commonPriceScale,
    commonGrid,
    priceLocalization,
    equityLocalization,
    percentLocalization,
    commonTimeScale,
  };
}

type ChartStyle = ReturnType<typeof chartStyle>;
type OverlayPoints = ReturnType<typeof parseOverlaySeries>;
type EquitySeries = ReturnType<typeof parseEquityPoints>;

/** What every pane adds itself to: all charts, the panes holding points, and every plotted timestamp. */
export interface PaneSet {
  charts: IChartApi[];
  ranged: IChartApi[];
  allTimes: number[];
}

/** A bar that has not closed is drawn hollow: outline in its direction colour, body the background. */
export function hollowBarStyle({ bg, upColor, downColor }: ChartStyle) {
  return (bar: ParsedCandle): CandlestickData<Time> => {
    const { completed, ...data } = bar;
    if (completed) return data;
    const tone = bar.close >= bar.open ? upColor : downColor;
    return { ...data, color: bg, borderColor: tone, wickColor: tone };
  };
}

/** Draws the EMA lines on a price pane. */
export function attachEmaOverlays(
  chart: IChartApi,
  style: ChartStyle,
  showEma: boolean,
  parsedEma20: OverlayPoints,
  parsedEma60: OverlayPoints,
) {
  const { primary, secondary } = style;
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
}

/** The candle pane: candles, the "현재가", entry and stop lines, EMAs, fill markers and their tooltip. */
export function buildCandlePane(input: {
  priceEl: HTMLDivElement;
  tip: HTMLDivElement | null;
  style: ChartStyle;
  panes: PaneSet;
  drawn: ParsedCandle[];
  styleBar: (bar: ParsedCandle) => CandlestickData<Time>;
  entryPrice: number | null;
  stopPrice: number | null;
  positionQty: string | null;
  candleSeriesRef: MutableRefObject<ISeriesApi<'Candlestick'> | null>;
  priceLineRef: MutableRefObject<IPriceLine | null>;
  lastPrice: number | null;
  attachEma: (chart: IChartApi) => void;
  preparedMarkers: SeriesMarker<Time>[];
  showMarkers: boolean;
  placement: FillPlacement<ChartFillMarker>;
  quantityUnit: string;
  balanceMasked: boolean;
}): IChartApi {
  const { priceEl, tip, style, panes, drawn, styleBar, entryPrice, stopPrice, positionQty } = input;
  const { placement, preparedMarkers, showMarkers, quantityUnit, balanceMasked } = input;
  const { upColor, downColor, primary, markerNeutral, commonLayout, priceLocalization, commonGrid } = style;
  const priceChart = createChart(priceEl, {
    layout: commonLayout,
    localization: priceLocalization,
    width: priceEl.clientWidth || 640,
    height: priceEl.clientHeight || 220,
    grid: commonGrid,
    crosshair: { mode: CrosshairMode.Normal },
    rightPriceScale: style.commonPriceScale,
    timeScale: style.commonTimeScale,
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

  candleSeries.setData(drawn.map(styleBar));
  input.candleSeriesRef.current = candleSeries;
  input.priceLineRef.current = null;
  syncLastPriceLine(candleSeries, input.priceLineRef, input.lastPrice);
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
  for (const point of drawn) panes.allTimes.push(Number(point.time));
  input.attachEma(priceChart);

  if (preparedMarkers.length > 0) {
    createSeriesMarkers(candleSeries, preparedMarkers);
  }

  // Hover tooltip: every fill of the bar under the crosshair, looked up by the bar it was placed on.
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
  panes.charts.push(priceChart);
  panes.ranged.push(priceChart);
  return priceChart;
}

/**
 * The run's panes: equity, the mark-price fallback for the price pane when no candles came, and
 * drawdown. Returns the price chart (the candle one, or the fallback) and the two run charts.
 */
export function buildRunPanes(input: {
  priceEl: HTMLDivElement | null;
  eqEl: HTMLDivElement | null;
  ddEl: HTMLDivElement | null;
  style: ChartStyle;
  panes: PaneSet;
  candleChart: IChartApi | null;
  series: EquitySeries;
  attachEma: (chart: IChartApi) => void;
  preparedMarkers: SeriesMarker<Time>[];
}): { priceChart: IChartApi | null; eqChart: IChartApi | null; ddChart: IChartApi | null } {
  const { priceEl, eqEl, ddEl, style, panes, preparedMarkers } = input;
  const { uniqueEq, uniqueDd, uniqueMarks } = input.series;
  const { isDark, downColor, primary, commonLayout, commonPriceScale, commonGrid, commonTimeScale } = style;
  let priceChart = input.candleChart;

  // 2. Equity Curve Pane (absent in price-only mode)
  const eqChart = eqEl
    ? createChart(eqEl, {
        layout: commonLayout,
        localization: style.equityLocalization,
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
      localization: style.priceLocalization,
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
    input.attachEma(priceChart);
    if (preparedMarkers.length > 0) {
      createSeriesMarkers(markSeries, preparedMarkers);
    }
    priceChart.timeScale().fitContent();
    panes.charts.push(priceChart);
    panes.ranged.push(priceChart);
  }

  for (const point of [...uniqueEq, ...uniqueDd, ...uniqueMarks]) panes.allTimes.push(Number(point.time));
  if (eqChart && eqSeries) {
    eqSeries.setData(uniqueEq);
    if (!priceChart && preparedMarkers.length > 0 && uniqueEq.length > 0) {
      createSeriesMarkers(eqSeries, preparedMarkers);
    }
    eqChart.timeScale().fitContent();
    panes.charts.push(eqChart);
    if (uniqueEq.length > 0) panes.ranged.push(eqChart);
  }

  // 3. Drawdown (%) Pane (absent in price-only mode)
  const ddChart = ddEl
    ? createChart(ddEl, {
        layout: commonLayout,
        localization: style.percentLocalization,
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
    panes.charts.push(ddChart);
    if (uniqueDd.length > 0) panes.ranged.push(ddChart);
  }
  return { priceChart, eqChart, ddChart };
}

/**
 * One shared window by timestamp (not by bar index, which differs between panes), padded a
 * little at both ends so the first and last time labels are not cut by the pane edge.
 */
export function shareTimeWindow(
  { ranged, allTimes }: PaneSet,
  priceOnly: boolean,
  priceChart: IChartApi | null,
  candleCount: number,
) {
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
      priceChart.applyOptions({ timeScale: { rightOffset: Math.max(4, Math.round(candleCount * 0.04)) } });
      priceChart.timeScale().fitContent();
    }
  }
}

/** Synchronize the visible time range across all panes. */
export function syncVisibleRanges(ranged: IChartApi[]) {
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
}

/** Keeps each chart the width (and, once laid out, the height) of its pane. */
export function observePaneResize(pairs: Array<[IChartApi | null, HTMLDivElement | null]>): ResizeObserver {
  const resizeObserver = new ResizeObserver(() => {
    for (const [chart, el] of pairs) {
      if (chart && el) {
        chart.applyOptions({
          width: el.clientWidth || 640,
          ...(el.clientHeight ? { height: el.clientHeight } : {}),
        });
      }
    }
  });
  for (const [, el] of pairs) if (el) resizeObserver.observe(el);
  return resizeObserver;
}
