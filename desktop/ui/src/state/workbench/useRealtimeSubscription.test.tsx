import { renderHook, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { createElement, type ReactNode } from 'react';
import { expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import { useRealtimeSubscription } from './useRealtimeSubscription';

const feed = {
  state: 'READY',
  connection_count: 1,
  subscription_count: 1,
  last_received_at_utc: '2026-12-22T00:00:00Z',
  last_reconciled_at_utc: null,
  reconnect_count: 0,
  dropped_messages: 0,
  ready_for_decisions: true,
  received_event_count: 1,
};
const status = { observed_at_utc: '2026-12-22T00:00:00Z', market: feed, private: feed };

it('refetches session reads on (re)connect and feed-health change, not on the heartbeat', async () => {
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const fetchFn = vi.fn<typeof fetch>(async () =>
    new Response(new ReadableStream<Uint8Array>({ start: (controller) => void (stream = controller) })),
  );
  const queryClient = new QueryClient();
  const invalidate = vi.spyOn(queryClient, 'invalidateQueries');
  const count = (key: string) => invalidate.mock.calls.filter(([f]) => f?.queryKey?.[0] === key).length;
  const client = { getBaseUrl: () => 'http://127.0.0.1:1', getToken: () => 't' } as unknown as McpDesktopClient;
  const record = vi.fn();
  const noop = vi.fn();
  const refresh = vi.fn(async () => {});

  const { unmount } = renderHook(
    () =>
      useRealtimeSubscription({
        client,
        enabled: true,
        sseFetchFn: fetchFn,
        ssePhase: 'OPEN',
        authExpired: false,
        recordRealtimeObservation: record,
        refreshBootstrap: refresh,
        pushToast: noop,
        setLastStreamEventAtMs: noop,
        setSsePhase: noop,
        setSseDetail: noop,
        setAuthExpired: noop,
      }),
    {
      wrapper: ({ children }: { children: ReactNode }) =>
        createElement(QueryClientProvider, { client: queryClient }, children),
    },
  );
  await waitFor(() => expect(fetchFn).toHaveBeenCalled());

  let events = 0;
  const send = async (event: 'snapshot' | 'status', payload: unknown) => {
    stream.enqueue(new TextEncoder().encode(`event: ${event}\ndata: ${JSON.stringify(payload)}\n\n`));
    events += 1;
    await waitFor(() => expect(record).toHaveBeenCalledTimes(events));
  };
  const sessionReads = () => [count('paper-sessions'), count('live-ops-bundle')];

  await send('snapshot', status);
  expect(sessionReads()).toEqual([1, 1]);

  const later = { ...feed, last_received_at_utc: '2026-12-22T00:00:05Z', received_event_count: 9 };
  await send('status', { observed_at_utc: '2026-12-22T00:00:05Z', market: later, private: later });
  expect(sessionReads()).toEqual([1, 1]);
  expect(count('realtime-status')).toBe(1);

  const stale = { ...status, market: { ...feed, state: 'STALE', ready_for_decisions: false } };
  await send('status', stale);
  expect(sessionReads()).toEqual([2, 2]);

  // A reconnect opens with a snapshot, even when health is unchanged.
  await send('snapshot', stale);
  expect(sessionReads()).toEqual([3, 3]);
  unmount();
});
