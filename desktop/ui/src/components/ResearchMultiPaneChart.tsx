import { useMemo, type ReactNode } from 'react';
import type { CandleRecord, ChartOverlayPoint, EquityChartPoint } from '@/lib/contracts';
import { parseDecimal } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import {
  barsOfCandles,
  dedupByTime,
  parseCandle,
  parseEquityPoints,
  parseOverlaySeries,
  placeFills,
  realizedSum,
  type ChartFillMarker,
  type ParsedCandle,
} from './researchChart/chartMath';
import { outsideCounts } from './researchChart/chartFormat';
import { ChartLegend } from './researchChart/ChartLegend';
import { ChartAttribution, DrawdownPane, EquityPane, PricePane } from './researchChart/ChartPanes';
import { useResearchCharts } from './researchChart/useResearchCharts';

export { barsOfCandles, placeFills } from './researchChart/chartMath';
export { outsideCounts } from './researchChart/chartFormat';
export { ChartAttribution } from './researchChart/ChartPanes';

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
  const lastPriceNumber = useMemo(() => (lastPrice ? (parseDecimal(lastPrice)?.toNumber() ?? null) : null), [lastPrice]);

  const dedupedCandles = useMemo(
    () => dedupByTime(candles.map(parseCandle).filter((c): c is ParsedCandle => c !== null)),
    [candles],
  );
  // The forming bar is drawn only when it is newer than every completed one. The chart is rebuilt
  // when a new bar starts forming; its moving prices are applied in place (see useResearchCharts).
  const formingBar = useMemo(() => {
    const parsed = formingCandle ? parseCandle(formingCandle) : null;
    const last = dedupedCandles[dedupedCandles.length - 1];
    return parsed && (!last || Number(parsed.time) > Number(last.time)) ? { ...parsed, completed: false } : null;
  }, [formingCandle, dedupedCandles]);
  const formingKey = formingBar ? Number(formingBar.time) : null;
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

  const equity = useMemo(() => parseEquityPoints(equityPoints), [equityPoints]);

  // Fills outside the drawn bars would pile onto the edge bar; they are counted instead.
  const placement = useMemo(() => placeFills(markers, bars), [bars, markers]);
  const outside = showMarkers && dedupedCandles.length > 0
    ? { earlier: placement.earlier.length, later: placement.later.length, gap: placement.gap.length }
    : { earlier: 0, later: 0, gap: 0 };
  const hiddenMarkerCount = outside.earlier + outside.later + outside.gap;
  const hasPnlLabel = showMarkers && [...placement.byBar.values()].some((fills) => realizedSum(fills) !== null);

  const memoEma20 = useMemo(() => parseOverlaySeries(ema20), [ema20]);
  const memoEma60 = useMemo(() => parseOverlaySeries(ema60), [ema60]);

  const { priceContainerRef, equityContainerRef, ddContainerRef, tipRef } = useResearchCharts({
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
  });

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
      <ChartLegend
        hasCandles={dedupedCandles.length > 0}
        showMarkers={showMarkers}
        hasPnlLabel={hasPnlLabel}
        hasIncomplete={hasIncomplete}
        positionNote={positionNote}
        position={position}
        entryPrice={entryPrice}
        stopPrice={stopPrice}
        balanceMasked={balanceMasked}
        quantityUnit={quantityUnit}
        showEma={showEma}
        lastPrice={lastPrice}
        lastPriceNumber={lastPriceNumber}
        lastPriceAtMs={lastPriceAtMs}
        priceOnly={priceOnly}
      />
      {hasPricePane ? (
        <PricePane
          priceOnly={priceOnly}
          paneTitle={paneTitle}
          candleCount={candles.length}
          markCount={equityPoints.length}
          lastClose={lastClose}
          containerRef={priceContainerRef}
          tipRef={tipRef}
        />
      ) : null}

      {priceOnly ? null : (
        <>
          <EquityPane lastEquity={lastEquity} markCount={equityPoints.length} balanceMasked={balanceMasked} containerRef={equityContainerRef} />
          <DrawdownPane containerRef={ddContainerRef} />
        </>
      )}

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
