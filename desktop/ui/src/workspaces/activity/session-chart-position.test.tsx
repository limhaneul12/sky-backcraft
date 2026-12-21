import { render, screen } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';

const createPriceLine = vi.fn(() => ({ applyOptions: () => {} }));
vi.mock('lightweight-charts', () => ({
  CandlestickSeries: 'CandlestickSeries',
  LineSeries: 'LineSeries',
  AreaSeries: 'AreaSeries',
  ColorType: { Solid: 'solid' },
  CrosshairMode: { Normal: 0 },
  createChart: () => ({
    addSeries: () => ({ setData: () => {}, update: () => {}, createPriceLine, removePriceLine: () => {} }),
    timeScale: () => ({ fitContent: () => {}, getVisibleLogicalRange: () => null, subscribeVisibleTimeRangeChange: () => {}, setVisibleRange: () => {} }),
    subscribeCrosshairMove: () => {},
    applyOptions: () => {},
    remove: () => {},
  }),
  createSeriesMarkers: () => {},
}));
vi.mock('@/state/workbench', () => ({ useWorkbench: () => ({ theme: 'dark', balanceMasked: false }) }));

import { SessionChartPanel } from './SessionChartPanel';

const NOTE = '이 세션 기록상 0.5 SOL을 보유 중이나 계좌 기록과 일치하지 않아 진입 평균가와 손절 기준을 그리지 않았습니다.';

it('shows the server note where the entry and stop legend would be, and draws neither line', async () => {
  const candle = { market: 'KRW-SOL', interval: 'm5', open_time_utc: '2026-12-20T00:00:00Z', close_time_utc: '2026-12-20T00:05:00Z', open: '1', high: '2', low: '1', close: '2', volume: '1', quote_turnover: '1', completed: true };
  const client = {
    getBaseUrl: () => 'http://x',
    fetchSessionChart: vi.fn(async () => ({
      kind: 'LIVE', session_id: 's13', market: 'KRW-SOL', markets: ['KRW-SOL'], interval: 'm5', span: 'RECENT', candle_interval: 'm5',
      candles: [candle], has_older: false, markers: [], candles_note_ko: null, open_position: null, position_note_ko: NOTE, forming_candle: null, as_of_utc: '2026-12-20T00:05:00Z',
    })),
    fetchMarketMicrostructure: vi.fn(async () => {
      throw new Error('no price in this test');
    }),
  } as unknown as McpDesktopClient;
  render(
    <QueryClientProvider client={new QueryClient()}>
      <SessionChartPanel client={client} sessionId="s13" live />
    </QueryClientProvider>,
  );
  expect(await screen.findByTestId('chart-position-note')).toHaveTextContent(NOTE);
  expect(screen.queryByText(/진입 평균가 ₩/)).toBeNull();
  expect(createPriceLine).not.toHaveBeenCalled();
});
