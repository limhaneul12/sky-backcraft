import { fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import type { SessionChartResponse } from '@/lib/contracts';

const workbench = { client: null as McpDesktopClient | null, theme: 'dark' as const };
vi.mock('@/state/workbench', () => ({ useWorkbench: () => workbench }));
vi.mock('@/components/ResearchMultiPaneChart', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/components/ResearchMultiPaneChart')>()),
  ResearchMultiPaneChart: () => <div data-testid="chart" />,
  ChartAttribution: () => null,
}));

import { defaultSpan, PaperSessionChart } from './PaperSessionChart';
import { useLastTradePrice } from './liveChartFeed';

// Ten minutes old: the current price is still the last trade, however old.
const trades = { recent_trades: [{ sequential_id: 1, trade_at_utc: new Date(Date.now() - 600_000).toISOString(), trade_price: '100' }] };

describe('useLastTradePrice', () => {
  it('draws no price for a session that is not running, even when the order book already cached one', () => {
    const queryClient = new QueryClient();
    queryClient.setQueryData(['market-microstructure', 'http://x', 'KRW-BTC', 15, null], trades);
    workbench.client = { getBaseUrl: () => 'http://x', fetchMarketMicrostructure: vi.fn() } as unknown as McpDesktopClient;
    const wrapper = ({ children }: { children: React.ReactNode }) => <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>;
    expect(renderHook(() => useLastTradePrice('KRW-BTC', false), { wrapper }).result.current.price).toBeNull();
    expect(renderHook(() => useLastTradePrice('KRW-BTC', true), { wrapper }).result.current.price).toBe('100');
  });

  it('draws no price after a failed refetch, though TanStack keeps the earlier snapshot', async () => {
    const fetchMarketMicrostructure = vi.fn().mockRejectedValue(new Error('down'));
    workbench.client = { getBaseUrl: () => 'http://y', fetchMarketMicrostructure } as unknown as McpDesktopClient;
    const queryClient = new QueryClient();
    queryClient.setQueryData(['market-microstructure', 'http://y', 'KRW-BTC', 15, null], trades);
    const wrapper = ({ children }: { children: React.ReactNode }) => <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>;
    const { result } = renderHook(() => useLastTradePrice('KRW-BTC', true, 60_000), { wrapper });
    await waitFor(() => expect(result.current.price).toBe('100'));
    await queryClient.refetchQueries().catch(() => undefined);
    await waitFor(() => expect(result.current.price).toBeNull());
    expect(result.current.note).toContain('현재가를 받지 못해');
  });
});

describe('PaperSessionChart market selector', () => {
  const candle = { market: 'KRW-BTC', interval: 'm15', open_time_utc: '2026-12-20T00:00:00Z', close_time_utc: '2026-12-20T00:15:00Z', open: '1', high: '2', low: '1', close: '2', volume: '1', quote_turnover: '1', completed: true };
  const response = (market: string): SessionChartResponse =>
    ({ kind: 'PAPER', session_id: 's1', market, markets: ['KRW-BTC', 'KRW-ETH'], interval: 'm15', candles: [candle], markers: [], candles_note_ko: null, as_of_utc: '2026-12-20T00:15:00Z' }) as unknown as SessionChartResponse;

  it('reads one request per selected market and keeps the choice', async () => {
    const fetchSessionChart = vi.fn(async (body: { market?: string | null }) => response(body.market ?? 'KRW-BTC'));
    const client = { getBaseUrl: () => 'http://x', fetchSessionChart, fetchMarketMicrostructure: vi.fn() } as unknown as McpDesktopClient;
    workbench.client = client;
    render(
      <QueryClientProvider client={new QueryClient()}>
        <PaperSessionChart client={client} sessionId="s1" running={false} />
      </QueryClientProvider>,
    );
    await screen.findByTestId('chart');
    expect(fetchSessionChart.mock.calls[0]?.[0]).toMatchObject({ session_id: 's1', market: null });
    fireEvent.click(screen.getByRole('button', { name: 'KRW-ETH' }));
    await waitFor(() => expect(fetchSessionChart.mock.calls.at(-1)?.[0]).toMatchObject({ market: 'KRW-ETH' }));
    await waitFor(() => expect(screen.getByRole('button', { name: 'KRW-ETH' })).toHaveAttribute('aria-pressed', 'true'));
    expect(screen.getByRole('button', { name: 'KRW-BTC' })).toHaveAttribute('aria-pressed', 'false');
  });
});

describe('defaultSpan', () => {
  const bar = (closeMin: number) => ({
    market: 'KRW-BTC', interval: 'm1', open_time_utc: new Date((closeMin - 1) * 60_000).toISOString(),
    close_time_utc: new Date(closeMin * 60_000).toISOString(), open: '1', high: '1', low: '1', close: '1', volume: '1', quote_turnover: '1', completed: true,
  }) as SessionChartResponse['candles'][number];
  const fill = (min: number) => ({ time_utc: new Date(min * 60_000).toISOString(), side: 'BUY' as const, price: '1', quantity: '1', fee_krw: null, order_id: null, text: '' });
  const recent = { candles: [bar(100), bar(101), bar(102)], forming_candle: null };

  it('opens the whole session when fills sit before the newest bars and older bars exist', () => {
    expect(defaultSpan({ ...recent, has_older: true, markers: [fill(10), fill(101)] })).toBe('SESSION');
  });
  it('stays on the newest bars when they hold every fill, or when nothing older exists', () => {
    expect(defaultSpan({ ...recent, has_older: true, markers: [fill(101)] })).toBe('RECENT');
    expect(defaultSpan({ ...recent, has_older: false, markers: [fill(10)] })).toBe('RECENT');
  });
});
