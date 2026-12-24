import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import { WorkbenchProvider } from '@/state/workbench';
import { CleanupSection } from './CleanupSection';

const json = (body: unknown) =>
  new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } });

describe('정리: 모의 전체 정지', () => {
  it('asks first, names the count, and sends only after the confirm button', async () => {
    const posts: string[] = [];
    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49999',
      token: 'a'.repeat(64),
      fetchFn: async (input, init) => {
        const url = String(input);
        if (init?.method === 'POST') posts.push(url);
        if (url.endsWith('/desktop/ui/paper-overview')) {
          return json({
            sessions: [],
            active_count: 2,
            stopped_count: 0,
            recent_reconnects: [],
            ws_banner: { state: 'IDLE', is_recovering: false, events_last_60s: 0, last_received_at_utc: null, recovery_pages_scanned: null, recovery_page_limit: null },
          });
        }
        if (url.endsWith('/desktop/ui/paper-stop-all')) return json({ stopped_count: 2 });
        return new Response('{}', { status: 500 });
      },
    });
    vi.spyOn(client, 'historyQueryRuns').mockResolvedValue({ items: [], total_count: 0 });
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" disableAutoBootstrap>
          <CleanupSection onError={() => {}} />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    const open = await screen.findByRole('button', { name: '모의 전체 정지 (2건)' });
    await waitFor(() => expect(open).toBeEnabled());
    fireEvent.click(open);
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText('2건')).toBeInTheDocument();
    expect(posts.filter((url) => url.includes('paper-stop-all'))).toEqual([]);
    fireEvent.click(within(dialog).getByRole('button', { name: '세션 2건 종료' }));
    await waitFor(() => expect(posts.filter((url) => url.includes('paper-stop-all'))).toHaveLength(1));
  });
});
