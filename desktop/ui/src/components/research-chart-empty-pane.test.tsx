import { render, screen } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { expect, it, vi } from 'vitest';

// The real library throws "Value is null" when a visible time range is set on a chart that
// holds no points; this stand-in keeps that rule so the component cannot regress on it.
vi.mock('lightweight-charts', () => {
  const makeChart = () => {
    let points = 0;
    return {
      addSeries: () => ({
        setData: (data: unknown[]) => {
          points += data.length;
        },
      }),
      timeScale: () => ({
        fitContent: () => {},
        subscribeVisibleTimeRangeChange: () => {},
        setVisibleRange: () => {
          if (points === 0) throw new Error('Value is null');
        },
      }),
      applyOptions: () => {},
      remove: () => {},
    };
  };
  return {
    AreaSeries: 'AreaSeries',
    CandlestickSeries: 'CandlestickSeries',
    LineSeries: 'LineSeries',
    ColorType: { Solid: 'solid' },
    CrosshairMode: { Normal: 0 },
    createChart: makeChart,
    createSeriesMarkers: () => {},
  };
});

import { WorkbenchProvider } from '@/state/workbench';
import type { CandleRecord } from '@/lib/contracts';
import { ResearchMultiPaneChart } from './ResearchMultiPaneChart';

const candle = (open: string, close: string): CandleRecord => ({
  market: 'KRW-BTC', interval: 'h4', open_time_utc: open, close_time_utc: close,
  open: '100', high: '110', low: '90', close: '105', volume: '1', quote_turnover: '100', completed: true,
});

it('draws candles when the equity and drawdown panes have no points', () => {
  render(
    <QueryClientProvider client={new QueryClient()}>
    <WorkbenchProvider disableAutoBootstrap>
      <ResearchMultiPaneChart
        candles={[candle('2026-12-19T04:00:00Z', '2026-12-19T08:00:00Z'), candle('2026-12-19T08:00:00Z', '2026-12-19T12:00:00Z')]}
        equityPoints={[]}
        markers={[]}
        showEma={false}
        showMarkers
        theme="dark"
      />
    </WorkbenchProvider>
    </QueryClientProvider>,
  );
  expect(screen.getByTestId('research-chart')).toBeInTheDocument();
});
