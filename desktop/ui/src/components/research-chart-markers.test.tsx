import { render, screen } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { expect, it, vi } from 'vitest';

const created = { view: { from: 0, to: 10 }, markers: [] as unknown[][], charts: 0, priceLine: { applyOptions: vi.fn() }, createPriceLine: vi.fn(), removePriceLine: vi.fn() };

// The real library throws "Value is null" when a visible time range is set on a chart that
// holds no points; this stand-in keeps that rule so the component cannot regress on it.
vi.mock('lightweight-charts', () => ({
  AreaSeries: 'AreaSeries',
  CandlestickSeries: 'CandlestickSeries',
  LineSeries: 'LineSeries',
  ColorType: { Solid: 'solid' },
  CrosshairMode: { Normal: 0 },
  createChart: () => {
    created.charts += 1;
    let points = 0;
    return {
      addSeries: () => ({
        setData: (data: unknown[]) => {
          points += data.length;
        },
        createPriceLine: (options: unknown) => {
          created.createPriceLine(options);
          return created.priceLine;
        },
        removePriceLine: created.removePriceLine,
      }),
      timeScale: () => ({
        fitContent: () => {
          created.view = { from: 0, to: 10 };
        },
        getVisibleLogicalRange: () => ({ ...created.view }),
        setVisibleLogicalRange: (range: { from: number; to: number }) => {
          created.view = { ...range };
        },
        subscribeVisibleTimeRangeChange: () => {},
        setVisibleRange: () => {
          if (points === 0) throw new Error('Value is null');
        },
      }),
      subscribeCrosshairMove: () => {},
      applyOptions: () => {},
      remove: () => {},
    };
  },
  createSeriesMarkers: (_series: unknown, markers: unknown[]) => {
    created.markers.push(markers);
  },
}));

import { WorkbenchProvider } from '@/state/workbench';
import type { CandleRecord } from '@/lib/contracts';
import { ResearchMultiPaneChart, barsOfCandles, placeFills } from './ResearchMultiPaneChart';
import { barMarkers } from './researchChart/chartFormat';

const candle = (close: string): CandleRecord => ({
  market: 'KRW-BTC', interval: 'm1', open_time_utc: new Date(Date.parse(close) - 60_000).toISOString(), close_time_utc: close,
  open: '100', high: '110', low: '90', close: '105', volume: '1', quote_turnover: '100', completed: true,
});
const CANDLES = [candle('2026-12-19T10:01:00Z'), candle('2026-12-19T10:02:00Z'), candle('2026-12-19T10:03:00Z')];
const fill = (time_utc: string, side: 'BUY' | 'SELL') => ({ time_utc, side, text: '체결' });

const NONE: never[] = [];

function chart(props: Partial<React.ComponentProps<typeof ResearchMultiPaneChart>>) {
  return (
    <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider disableAutoBootstrap>
        <ResearchMultiPaneChart priceOnly candles={CANDLES} equityPoints={NONE} markers={NONE} showEma={false} showMarkers theme="dark" {...props} />
      </WorkbenchProvider>
    </QueryClientProvider>
  );
}

it('draws candles when the equity and drawdown panes have no points', () => {
  render(chart({ priceOnly: false }));
  expect(screen.getByTestId('research-chart')).toBeInTheDocument();
});

it('draws only fills inside the bars and says how many were left out', () => {
  created.markers.length = 0;
  render(
    chart({
      markers: [fill('2026-12-14T01:00:00Z', 'BUY'), fill('2026-12-15T01:00:00Z', 'SELL'), fill('2026-12-19T10:02:30Z', 'SELL')],
      outOfRangeWhere: '아래 표에 있습니다',
    }),
  );
  const drawn = created.markers.at(-1) as Array<{ shape: string; text?: string }>;
  expect(drawn).toHaveLength(1);
  expect(drawn[0]?.shape).toBe('arrowDown');
  expect(screen.getByTestId('chart-markers-outside')).toHaveTextContent('이전 체결 2건');
});

it('moves the current-price line without rebuilding the chart, and removes it when the price is unknown', () => {
  created.charts = 0;
  created.createPriceLine.mockClear();
  created.priceLine.applyOptions.mockClear();
  created.removePriceLine.mockClear();
  const { rerender } = render(chart({ lastPrice: '105' }));
  expect(created.createPriceLine).toHaveBeenCalledTimes(1);
  expect(created.createPriceLine.mock.calls[0]?.[0]).toMatchObject({ price: 105, lineStyle: 2 });
  const built = created.charts;
  rerender(chart({ lastPrice: '106' }));
  expect(created.priceLine.applyOptions).toHaveBeenCalledWith({ price: 106 });
  expect(created.charts).toBe(built);
  rerender(chart({ lastPrice: null }));
  expect(created.removePriceLine).toHaveBeenCalledTimes(1);
});

it('puts a fill on the bar whose (open, close] holds it and counts the rest by direction', () => {
  const at = (min: number, sec = 0) => new Date(Date.UTC(2026, 11, 19, 10, min, sec)).toISOString();
  // Bars 10:00-10:01, 10:01-10:02, then a missing bar, then 10:03-10:04.
  const bars = barsOfCandles([
    { open_time_utc: at(0), close_time_utc: at(1) },
    { open_time_utc: at(1), close_time_utc: at(2) },
    { open_time_utc: at(3), close_time_utc: at(4) },
  ]);
  const fills = [
    { time_utc: at(0), side: 'BUY' as const },        // on the first open: belongs to the bar before
    { time_utc: at(1), side: 'BUY' as const },        // at a close: that bar
    { time_utc: at(1, 30), side: 'SELL' as const },   // mid-bar: the bar that was forming
    { time_utc: at(2), side: 'SELL' as const },       // second fill on the 10:02 bar
    { time_utc: at(2, 30), side: 'BUY' as const },    // no bar there
    { time_utc: at(5), side: 'SELL' as const },       // after the last bar
  ];
  const placed = placeFills(fills, bars);
  const key = (min: number) => Date.parse(at(min)) / 1000;
  expect(placed.byBar.get(key(1))?.map((f) => f.time_utc)).toEqual([at(1)]);
  expect(placed.byBar.get(key(2))?.map((f) => f.time_utc)).toEqual([at(1, 30), at(2)]);
  expect([placed.earlier.length, placed.gap.length, placed.later.length]).toEqual([1, 1, 1]);
});

it('merges same-side fills of one bar into one counted marker and labels the exit with its signed P&L', () => {
  const colors = { up: 'red', down: 'blue', neutral: 'grey' };
  const fills = [
    { time_utc: 'a', side: 'SELL' as const, text: '', realized_pnl_krw: '120.5' },
    { time_utc: 'b', side: 'SELL' as const, text: '', realized_pnl_krw: '-20.4' },
    { time_utc: 'c', side: 'BUY' as const, text: '' },
  ];
  const drawn = barMarkers(new Map([[100, fills]]), colors, false);
  expect(drawn.map((m) => [m.shape, m.position, m.text, m.color])).toEqual([
    ['arrowUp', 'belowBar', undefined, 'red'],
    ['arrowDown', 'aboveBar', '2건', 'blue'],
    ['circle', 'aboveBar', '+₩100', 'red'],
  ]);
  expect(drawn[2]).toMatchObject({ size: 0 });
  const loss = barMarkers(new Map([[100, [{ time_utc: 'a', side: 'SELL' as const, text: '', realized_pnl_krw: '-56' }]]]), colors, false);
  expect(loss[1]).toMatchObject({ text: '−₩56', color: 'blue' });
});

it('labels only the closing fill when a closing and a non-closing sell share a bar', () => {
  const colors = { up: 'red', down: 'blue', neutral: 'grey' };
  const fills = [
    { time_utc: 'a', side: 'SELL' as const, text: '' },
    { time_utc: 'b', side: 'SELL' as const, text: '', realized_pnl_krw: '80' },
  ];
  expect(barMarkers(new Map([[100, fills]]), colors, false).map((m) => m.text)).toEqual(['2건', '+₩80']);
});

it('keeps the chart when the open position is passed again as a new object with the same values', () => {
  created.charts = 0;
  const position = () => ({ quantity: '0.01', avgEntryPrice: '100', stopPrice: '95' });
  const { rerender } = render(chart({ position: position() }));
  const built = created.charts;
  rerender(chart({ position: position() }));
  expect(created.charts).toBe(built);
});

it('keeps the zoomed view when a refresh slides the bars by one', () => {
  const { rerender } = render(chart({ candles: CANDLES }));
  created.view = { from: 1, to: 2 }; // the user zoomed onto the second bar
  rerender(chart({ candles: [...CANDLES.slice(1), candle('2026-12-19T10:04:00Z')] }));
  expect(created.view).toEqual({ from: 0, to: 1 });
});
