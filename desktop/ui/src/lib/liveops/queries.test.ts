import { QueryClient } from '@tanstack/react-query';
import { afterEach, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import { CONTROL_STALE_MS } from './controlFreshness';
import { liveOpsBundleQuery } from './queries';

afterEach(() => {
  vi.useRealTimers();
});

it('fails a bundle read that hangs past the stale bound, and leaves no timer after a normal read', async () => {
  vi.useFakeTimers();
  // No gc timer, so the only timer left would be the query's own.
  const queryClient = new QueryClient({ defaultOptions: { queries: { gcTime: Infinity } } });
  let seen: AbortSignal | null = null;
  const hanging = {
    getBaseUrl: () => 'http://127.0.0.1:1',
    fetchLiveOpsBundle: (_params: unknown, signal: AbortSignal) =>
      new Promise((_resolve, reject) => {
        seen = signal;
        signal.addEventListener('abort', () => reject(new Error('aborted')));
      }),
  } as unknown as McpDesktopClient;

  const read = queryClient.fetchQuery(liveOpsBundleQuery(hanging));
  const settled = expect(read).rejects.toThrow('aborted');
  await vi.advanceTimersByTimeAsync(CONTROL_STALE_MS - 1);
  expect(seen!.aborted).toBe(false);
  await vi.advanceTimersByTimeAsync(1);
  await settled;
  expect(queryClient.getQueryState(liveOpsBundleQuery(hanging).queryKey)?.status).toBe('error');

  const answering = {
    getBaseUrl: () => 'http://127.0.0.1:2',
    fetchLiveOpsBundle: () => Promise.resolve({}),
  } as unknown as McpDesktopClient;
  await queryClient.fetchQuery(liveOpsBundleQuery(answering));
  expect(vi.getTimerCount()).toBe(0);
});
