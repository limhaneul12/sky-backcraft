import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import type { ModelResultSummary } from '@/lib/contracts';
import { RunLedgerSectionPanel } from './RunLedgerSectionPanel';

const fill = (n: number) => ({ fill_id: `fill-${n}`, side: 'BUY', market: 'KRW-BTC', quantity: '0.001', price: '50000000' });

function mount(answer: unknown) {
  mountWith(() => Promise.resolve(answer));
}

function mountWith(ask: (p: { cursor?: unknown }) => Promise<unknown>) {
  const client = {
    getBaseUrl: () => 'http://x',
    resultQueryLedger: ask,
  } as unknown as McpDesktopClient;
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <RunLedgerSectionPanel
        client={client}
        activeRunId="run-1"
        activeModel={{ model_id: 'm1', market: 'KRW-BTC', status: 'COMPLETED' } as ModelResultSummary}
        onSectionChange={() => undefined}
        onInspectEvidence={() => undefined}
      />
    </QueryClientProvider>,
  );
}

describe('ledger read shape', () => {
  it('shows rows from the server answer { section, page: { items } }', async () => {
    mount({ section: 'fills', page: { items: [fill(1), fill(2)], returned_count: 2, total_count: 2, next_cursor: null, truncated_reason: null } });
    await waitFor(() => expect(screen.getByText(/^2건/)).toBeTruthy());
    expect(screen.queryByText('이 탭에 기록된 내역이 없습니다.')).toBeNull();
  });

  it('a flat answer is a failed read, not an empty table', async () => {
    mount({ items: [fill(1)], total_count: 1 });
    await waitFor(() => expect(screen.getByTestId('query-error')).toBeTruthy());
    expect(screen.queryByText('이 탭에 기록된 내역이 없습니다.')).toBeNull();
  });

  it('"더 보기" asks for the server cursor and appends the next page', async () => {
    const page = (items: unknown[], next: { model_id: string; offset: number } | null) => ({
      section: 'fills',
      page: { items, returned_count: items.length, total_count: 3, next_cursor: next, truncated_reason: next ? 'BYTE_BUDGET' : null },
    });
    const ask = vi.fn().mockResolvedValueOnce(page([fill(1), fill(2)], { model_id: 'm1', offset: 2 })).mockResolvedValueOnce(page([fill(3)], null));
    mountWith(ask);
    await waitFor(() => expect(screen.getByText(/2\/3건/)).toBeTruthy());
    expect(screen.getByText(/응답 크기 한도/)).toBeTruthy();
    fireEvent.click(screen.getByRole('button', { name: '다음 1건 더 보기' }));
    await waitFor(() => expect(screen.getByText(/^3건/)).toBeTruthy());
    expect(ask.mock.calls[1]![0].cursor).toEqual({ model_id: 'm1', offset: 2 });
    expect(screen.queryByRole('button', { name: /더 보기/ })).toBeNull();
  });
});
