import { renderHook } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { StrictMode, type ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from 'vitest';
import type { ControlSnapshot } from '@/components/GlobalAuthorityBanner';
import type { LiveOpsBundleResponse } from '@/lib/contracts';
import { classifyControl } from '@/lib/liveops/controlFreshness';
import { LIVEOPS_SHARED_REFETCH_INTERVAL_MS, LIVE_OPS_BUNDLE_QUERY_PREFIX } from '@/lib/liveops/queries';
import { useSendBadge } from './useSendBadge';

/**
 * The timing of the send badge when the bundle and the shell's own read disagree: ambient while
 * both are read again (once), a disagreement only if it survives, bounded by one poll interval.
 * The reads are given to the hook as props, so every step is driven by hand under fake timers.
 */

const T0 = 1_800_000_000_000;

const bundleOf = (state: 'ON' | 'OFF') =>
  ({ emergency_latched: false, live_send_state: { state, source: 'LIVE_ORDER_CONTROL', observed_at_utc: new Date(T0).toISOString() } }) as unknown as LiveOpsBundleResponse;

const shellOf = (enabled: boolean, atMs: number, over: Partial<ControlSnapshot> = {}): ControlSnapshot =>
  ({
    emergencyLatched: false,
    liveSendEnabled: enabled,
    confirmedAtMs: atMs,
    sendFreshness: classifyControl({ isLoading: false, isError: false, isFetching: false, hasData: true, observedAtMs: atMs, nowMs: atMs }),
    sendConfirmedAtMs: atMs,
    sendObservedAtMs: atMs,
    sendUnverified: false,
    stale: false,
    refetch: () => {},
    ...over,
  }) as ControlSnapshot;

interface Props {
  bundle: LiveOpsBundleResponse | null;
  bundleReceivedAtMs: number;
  bundleFetching: boolean;
  bundleFailed: boolean;
  shell: ControlSnapshot;
  nowMs: number;
}

// Both reads were taken a millisecond before `nowMs`: the first sighting (at nowMs) is after them,
// a re-read taken at or after the sighting is not.
const propsAt = (nowMs: number, over: Partial<Props> = {}): Props => ({
  bundle: bundleOf('OFF'),
  bundleReceivedAtMs: nowMs - 1,
  bundleFetching: false,
  bundleFailed: false,
  shell: shellOf(true, nowMs - 1),
  nowMs,
  ...over,
});

let queryClient: QueryClient;
let invalidate: MockInstance<QueryClient['invalidateQueries']>;

const wrapper =
  (strict = false) =>
  ({ children }: { children: ReactNode }) => {
    const tree = <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>;
    return strict ? <StrictMode>{tree}</StrictMode> : tree;
  };

const mountHook = (props: Props, strict = false) =>
  renderHook(
    (p: Props) =>
      useSendBadge({
        bundle: p.bundle,
        bundleFreshness: classifyControl({ isLoading: false, isError: p.bundleFailed, isFetching: p.bundleFetching, hasData: p.bundle !== null, observedAtMs: p.bundleReceivedAtMs, nowMs: p.nowMs }),
        bundleReceivedAtMs: p.bundleReceivedAtMs,
        bundleFetching: p.bundleFetching,
        bundleFailed: p.bundleFailed,
        shell: p.shell,
        nowMs: p.nowMs,
      }),
    { initialProps: props, wrapper: wrapper(strict) },
  );

/** How many re-reads were asked for: each one invalidates the live-ops bundle exactly once. */
const rereads = () => invalidate.mock.calls.filter(([filter]) => JSON.stringify(filter?.queryKey) === JSON.stringify(LIVE_OPS_BUNDLE_QUERY_PREFIX)).length;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(T0);
  queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  invalidate = vi.spyOn(queryClient, 'invalidateQueries').mockResolvedValue(undefined);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('a bundle and a shell read that differ', () => {
  it('shows 확인 중 (ambient) and asks for exactly one re-read', () => {
    const { result } = mountHook(propsAt(T0));
    expect(result.current).toMatchObject({ kind: 'settling', send: 'settling', tone: 'unknown' });
    expect(rereads()).toBe(1);
  });

  it('becomes 불일치 when the difference survives a read taken after it was first seen', () => {
    const { result, rerender } = mountHook(propsAt(T0));
    vi.setSystemTime(T0 + 2_000);
    rerender(propsAt(T0 + 2_000));
    expect(result.current).toMatchObject({ kind: 'disagree', send: 'disagree', tone: 'warn' });
    expect(rereads()).toBe(1);
  });

  it('stays 확인 중 while the re-read is still in flight', () => {
    const { result, rerender } = mountHook(propsAt(T0));
    vi.setSystemTime(T0 + 2_000);
    rerender(propsAt(T0 + 2_000, { bundleFetching: true }));
    expect(result.current.kind).toBe('settling');
  });

  it('becomes 불일치 when the bundle read fails, and when the shell read fails', () => {
    const bundleFailed = mountHook(propsAt(T0));
    bundleFailed.rerender(propsAt(T0 + 1_000, { bundleReceivedAtMs: T0, bundleFailed: true }));
    expect(bundleFailed.result.current.kind).toBe('disagree');

    const shellFailed = mountHook(propsAt(T0));
    const failedShell = shellOf(true, T0, {
      sendFreshness: classifyControl({ isLoading: false, isError: true, isFetching: false, hasData: true, observedAtMs: T0, nowMs: T0 + 1_000 }),
      sendUnverified: true,
    });
    shellFailed.rerender(propsAt(T0 + 1_000, { bundleReceivedAtMs: T0, shell: failedShell }));
    expect(shellFailed.result.current.kind).toBe('disagree');
  });

  it('resolves to ON or OFF when the re-read agrees', () => {
    const toOn = mountHook(propsAt(T0));
    vi.setSystemTime(T0 + 2_000);
    toOn.rerender(propsAt(T0 + 2_000, { bundle: bundleOf('ON') }));
    expect(toOn.result.current).toMatchObject({ kind: 'on', send: 'on' });

    const toOff = mountHook(propsAt(T0));
    toOff.rerender(propsAt(T0 + 2_000, { shell: shellOf(false, T0 + 2_000) }));
    expect(toOff.result.current).toMatchObject({ kind: 'off', send: 'off' });
  });

  it('asks again for a later, separate difference, but not for the same one', () => {
    const { rerender } = mountHook(propsAt(T0));
    expect(rereads()).toBe(1);
    rerender(propsAt(T0 + 2_000, { bundle: bundleOf('ON') }));
    rerender(propsAt(T0 + 4_000));
    expect(rereads()).toBe(2);
  });

  it('is bounded by one poll interval: a re-read that never completes does not leave 확인 중 for good', () => {
    const { result, rerender } = mountHook(propsAt(T0));
    // Nothing is read again: the received times stay where they were.
    const stale = (nowMs: number) => propsAt(nowMs, { bundleReceivedAtMs: T0 - 1_000, shell: shellOf(true, T0 - 1_000) });
    vi.setSystemTime(T0 + LIVEOPS_SHARED_REFETCH_INTERVAL_MS - 1_000);
    rerender(stale(T0 + LIVEOPS_SHARED_REFETCH_INTERVAL_MS - 1_000));
    expect(result.current.kind).toBe('settling');
    vi.setSystemTime(T0 + LIVEOPS_SHARED_REFETCH_INTERVAL_MS + 1_000);
    rerender(stale(T0 + LIVEOPS_SHARED_REFETCH_INTERVAL_MS + 1_000));
    expect(result.current.kind).toBe('disagree');
  });

  it('does not restart an endless 확인 중 on a remount: the same bound applies and one re-read is asked per mount', () => {
    const first = mountHook(propsAt(T0));
    expect(rereads()).toBe(1);
    first.unmount();
    vi.setSystemTime(T0 + 5_000);
    const second = mountHook(propsAt(T0 + 5_000, { bundleReceivedAtMs: T0, shell: shellOf(true, T0) }));
    expect(second.result.current.kind).toBe('settling');
    expect(rereads()).toBe(2);
    vi.setSystemTime(T0 + 5_000 + LIVEOPS_SHARED_REFETCH_INTERVAL_MS + 1_000);
    second.rerender(propsAt(T0 + 5_000 + LIVEOPS_SHARED_REFETCH_INTERVAL_MS + 1_000, { bundleReceivedAtMs: T0, shell: shellOf(true, T0) }));
    expect(second.result.current.kind).toBe('disagree');
  });

  it('makes no refetch loop: many renders and ticks of the same difference ask once', () => {
    const { rerender } = mountHook(propsAt(T0));
    for (let i = 1; i <= 30; i += 1) {
      vi.setSystemTime(T0 + i * 1_000);
      rerender(propsAt(T0 + i * 1_000, { bundleReceivedAtMs: T0 + 1_000, shell: shellOf(true, T0 + 1_000) }));
    }
    expect(rereads()).toBe(1);
    expect(invalidate).toHaveBeenCalledTimes(4);
  });

  it('asks nothing when the two reads agree', () => {
    const { result } = mountHook(propsAt(T0, { bundle: bundleOf('ON') }));
    expect(result.current.kind).toBe('on');
    expect(rereads()).toBe(0);
  });
});

describe('under React StrictMode (effects run twice)', () => {
  it('does not double the re-read and does not stick on 확인 중', () => {
    const { result, rerender } = mountHook(propsAt(T0), true);
    expect(result.current.kind).toBe('settling');
    expect(rereads()).toBe(1);
    vi.setSystemTime(T0 + 2_000);
    rerender(propsAt(T0 + 2_000));
    expect(result.current.kind).toBe('disagree');
    expect(rereads()).toBe(1);
    rerender(propsAt(T0 + 4_000, { bundle: bundleOf('ON') }));
    expect(result.current.kind).toBe('on');
  });
});
