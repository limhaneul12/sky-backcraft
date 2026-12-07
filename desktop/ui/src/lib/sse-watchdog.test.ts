import React from 'react';
import { act, render, screen } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { DesktopBootstrapDto, RealtimeStatus } from './contracts';
import {
  DesktopRealtimeSseClient,
  SSE_ABORT_AFTER_MS,
  SSE_STALE_AFTER_MS,
  type SseConnectionPhase,
} from './sse';
import {
  RAIL_MODE_STORAGE_KEY,
  REALTIME_FALLBACK_POLL_MS,
  WorkbenchProvider,
  isRealtimeChannelDisconnected,
  isRealtimeStatusDisconnected,
  useWorkbench,
} from '@/state/workbench';

function makeStatus(
  marketState: RealtimeStatus['market']['state'] = 'READY',
  privateState: RealtimeStatus['private']['state'] = 'READY',
): RealtimeStatus {
  const now = '2026-12-07T10:00:00Z';
  return {
    observed_at_utc: now,
    market: {
      state: marketState,
      connection_count: 1,
      subscription_count: marketState === 'IDLE' ? 0 : 1,
      last_received_at_utc: now,
      last_reconciled_at_utc: now,
      reconnect_count: 0,
      dropped_messages: 0,
      ready_for_decisions: marketState === 'READY',
      events_last_60s: 12,
    },
    private: {
      state: privateState,
      connection_count: 1,
      subscription_count: 1,
      last_received_at_utc: now,
      last_reconciled_at_utc: now,
      reconnect_count: 0,
      dropped_messages: 0,
      ready_for_decisions: privateState === 'READY',
      events_last_60s: 1,
    },
  };
}

function makeMcpJsonFetch(onToolCall: (toolName: string) => unknown) {
  return vi.fn<typeof fetch>(async (_input, init) => {
    const body = init?.body ? JSON.parse(String(init.body)) : {};
    if (body.method === 'initialize') {
      return new Response(
        JSON.stringify({
          jsonrpc: '2.0',
          id: body.id,
          result: { protocolVersion: '2025-03-26' },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    }
    if (body.method === 'notifications/initialized') {
      return new Response(null, { status: 202 });
    }
    if (body.method === 'tools/call') {
      const payload = onToolCall(body.params.name);
      return new Response(
        JSON.stringify({
          jsonrpc: '2.0',
          id: body.id,
          result: {
            content: [{ type: 'text', text: JSON.stringify(payload) }],
            isError: false,
          },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    }
    return new Response('{}', { status: 200 });
  });
}

describe('W1 SSE Watchdog (20s/35s boundaries, keepalive comments, 401/403 auth)', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-07T10:00:00Z'));
    window.localStorage.clear();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('holds OPEN through 20,000ms, enters STALE_STREAM at >20s, and aborts to RECONNECTING at >35s', async () => {
    expect(SSE_STALE_AFTER_MS).toBe(20_000);
    expect(SSE_ABORT_AFTER_MS).toBe(35_000);

    const phases: SseConnectionPhase[] = [];
    let watchdogTimeouts = 0;

    const mockFetch = vi.fn<typeof fetch>(async () => {
      // Stream opens and stays completely silent (simulating half-open TCP stall)
      const stream = new ReadableStream<Uint8Array>({
        start() {
          // Never enqueues bytes
        },
      });
      return new Response(stream, {
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
      });
    });

    const sse = new DesktopRealtimeSseClient({
      baseUrl: 'http://127.0.0.1:49200',
      token: 'tok-1',
      fetchFn: mockFetch,
      callbacks: {
        onStatus: () => {},
        onPhaseChange: (phase) => {
          phases.push(phase);
        },
        onWatchdogTimeout: () => {
          watchdogTimeouts += 1;
        },
      },
    });

    sse.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(phases).toEqual(['CONNECTING', 'OPEN']);

    // Exactly 20,000ms -> still OPEN
    await vi.advanceTimersByTimeAsync(20_000);
    expect(phases).toEqual(['CONNECTING', 'OPEN']);

    // 20,001ms -> STALE_STREAM
    await vi.advanceTimersByTimeAsync(1);
    expect(phases).toEqual(['CONNECTING', 'OPEN', 'STALE_STREAM']);
    expect(watchdogTimeouts).toBe(0);

    // 35,000ms -> still STALE_STREAM, not yet aborted
    await vi.advanceTimersByTimeAsync(14_999);
    expect(phases).toEqual(['CONNECTING', 'OPEN', 'STALE_STREAM']);
    expect(watchdogTimeouts).toBe(0);

    // 35,001ms -> force abort -> RECONNECTING + onWatchdogTimeout
    await vi.advanceTimersByTimeAsync(1);
    expect(phases).toEqual(['CONNECTING', 'OPEN', 'STALE_STREAM', 'RECONNECTING']);
    expect(watchdogTimeouts).toBe(1);

    sse.stop();
  });

  it('refreshes last-received timestamp and resets 20s/35s watchdog on ": keepalive" comment lines', async () => {
    const encoder = new TextEncoder();
    let controllerRef: ReadableStreamDefaultController<Uint8Array> | null = null;
    const phases: SseConnectionPhase[] = [];
    const activities: number[] = [];

    const mockFetch = vi.fn<typeof fetch>(async () => {
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          controllerRef = controller;
        },
      });
      return new Response(stream, { status: 200 });
    });

    const sse = new DesktopRealtimeSseClient({
      baseUrl: 'http://127.0.0.1:49200',
      token: 'tok-keepalive',
      fetchFn: mockFetch,
      callbacks: {
        onStatus: () => {},
        onPhaseChange: (p) => phases.push(p),
        onActivity: (ts) => activities.push(ts),
      },
    });

    sse.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(phases).toEqual(['CONNECTING', 'OPEN']);

    // At t = 15s (server keepalive cadence), send ": keepalive\n\n"
    await vi.advanceTimersByTimeAsync(15_000);
    controllerRef!.enqueue(encoder.encode(': keepalive\n\n'));
    await vi.advanceTimersByTimeAsync(0);
    expect(activities).toHaveLength(1);

    // Advance another 20,000ms (total 35,000ms since open, 20,000ms since keepalive) -> STILL OPEN!
    await vi.advanceTimersByTimeAsync(20_000);
    expect(phases).toEqual(['CONNECTING', 'OPEN']);

    // 1ms more (20,001ms since keepalive) -> enters STALE_STREAM
    await vi.advanceTimersByTimeAsync(1);
    expect(phases).toEqual(['CONNECTING', 'OPEN', 'STALE_STREAM']);

    // Sending another ": keepalive\n\n" immediately recovers back to OPEN!
    controllerRef!.enqueue(encoder.encode(': keepalive\r\n\r\n'));
    await vi.advanceTimersByTimeAsync(0);
    expect(phases).toEqual(['CONNECTING', 'OPEN', 'STALE_STREAM', 'OPEN']);
    expect(activities).toHaveLength(2);

    sse.stop();
  });

  it('merges HTTP 401 and HTTP 403 into AUTH_EXPIRED and stops reconnecting', async () => {
    for (const status of [401, 403]) {
      const phases: SseConnectionPhase[] = [];
      let expiredCalls = 0;
      const mockFetch = vi.fn<typeof fetch>(async () => new Response('denied', { status }));

      const sse = new DesktopRealtimeSseClient({
        baseUrl: 'http://127.0.0.1:49200',
        token: 'bad-tok',
        fetchFn: mockFetch,
        callbacks: {
          onStatus: () => {},
          onPhaseChange: (p) => phases.push(p),
          onAuthExpired: () => {
            expiredCalls += 1;
          },
        },
      });

      sse.start();
      await vi.advanceTimersByTimeAsync(0);
      expect(phases).toEqual(['CONNECTING', 'AUTH_EXPIRED']);
      expect(expiredCalls).toBe(1);

      // Advancing 30s must NOT trigger any reconnect attempts
      await vi.advanceTimersByTimeAsync(30_000);
      expect(mockFetch).toHaveBeenCalledTimes(1);
      sse.stop();
    }
  });
});

describe('W1 WorkbenchProvider lifecycle — fallback polling, 4-guard auth retry, disconnect predicate, railMode', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-12-07T10:00:00Z'));
    window.localStorage.clear();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('unifies disconnect detection on ERROR | STALE | RECOVERING and treats IDLE as NOT disconnected', () => {
    expect(isRealtimeChannelDisconnected('ERROR')).toBe(true);
    expect(isRealtimeChannelDisconnected('STALE')).toBe(true);
    expect(isRealtimeChannelDisconnected('RECOVERING')).toBe(true);
    expect(isRealtimeChannelDisconnected('IDLE')).toBe(false);
    expect(isRealtimeChannelDisconnected('READY')).toBe(false);
    expect(isRealtimeChannelDisconnected('CONNECTING')).toBe(false);

    expect(isRealtimeStatusDisconnected(makeStatus('IDLE', 'READY'))).toBe(false);
    expect(isRealtimeStatusDisconnected(makeStatus('READY', 'RECOVERING'))).toBe(true);
  });

  it('eliminates 3s polling while OPEN, runs 10s fallback when degraded, stops fallback on AUTH_EXPIRED, and limits bootstrap retry to 1 per token', async () => {
    expect(REALTIME_FALLBACK_POLL_MS).toBe(10_000);

    let realtimeToolCalls = 0;
    const clientFetch = makeMcpJsonFetch((toolName) => {
      if (toolName === 'realtime_status') {
        realtimeToolCalls += 1;
        return makeStatus('READY', 'READY');
      }
      return {};
    });

    let currentBootstrapToken = 'tok-expired-1';
    let bootstrapCalls = 0;
    const bootstrapLoader = vi.fn(async (): Promise<DesktopBootstrapDto> => {
      bootstrapCalls += 1;
      return {
        runtime: {
          state: 'READY',
          tunnelRunning: false,
          oauthOwnerCodeAvailable: false,
        },
        desktopBaseUrl: 'http://127.0.0.1:49200',
        desktopToken: currentBootstrapToken,
        publicPort: 49200,
        domain: 'localhost',
        authMode: 'LOCAL',
        tradingMcpEnabled: true,
        balancePrivacyMasked: true,
      };
    });

    // SSE mock: tok-expired-1 returns 401; tok-valid-2 opens stream; later stalls to test >35s probe
    let validStreamController: ReadableStreamDefaultController<Uint8Array> | null = null;
    const sseFetch = vi.fn<typeof fetch>(async (_url, init) => {
      const auth = ((init?.headers ?? {}) as Record<string, string>).Authorization ?? '';
      if (auth === 'Bearer tok-expired-1') {
        return new Response('unauthorized', { status: 401 });
      }
      const stream = new ReadableStream<Uint8Array>({
        start(controller) {
          validStreamController = controller;
        },
      });
      return new Response(stream, { status: 200 });
    });

    let renderCount = 0;
    function Probe() {
      renderCount += 1;
      const wb = useWorkbench();
      return React.createElement(
        'div',
        null,
        React.createElement('span', { 'data-testid': 'health' }, wb.streamHealth),
        React.createElement('span', { 'data-testid': 'expired' }, String(wb.authExpired)),
        React.createElement('span', { 'data-testid': 'last-ts' }, String(wb.lastStreamEventAtMs)),
        React.createElement('span', { 'data-testid': 'rail' }, wb.railMode),
        React.createElement(
          'button',
          { type: 'button', onClick: () => void wb.refreshBootstrap() },
          'manual-refresh',
        ),
        React.createElement('button', { type: 'button', onClick: wb.toggleRail }, 'toggle-rail'),
      );
    }

    const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      React.createElement(
        QueryClientProvider,
        { client: qc },
        React.createElement(WorkbenchProvider, {
          bootstrapLoader,
          sseFetchFn: sseFetch,
          clientFetchFn: clientFetch,
          children: React.createElement(Probe),
        }),
      ),
    );

    // Initial bootstrap (1) -> connects SSE with tok-expired-1 -> 401 -> AUTH_EXPIRED -> 1 auto retry (2)
    // Guard 3 (value equality): bootstrap returns same tok-expired-1, so client is NOT recreated and SSE does NOT loop!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByTestId('health').textContent).toBe('AUTH_EXPIRED');
    expect(screen.getByTestId('expired').textContent).toBe('true');
    expect(bootstrapCalls).toBe(2); // 1 initial + 1 automatic retry for tok-expired-1
    expect(sseFetch).toHaveBeenCalledTimes(1);

    // Advancing 30s during AUTH_EXPIRED must NOT run 10s fallback polling and must NOT retry bootstrap again!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(realtimeToolCalls).toBe(0);
    expect(bootstrapCalls).toBe(2);
    expect(sseFetch).toHaveBeenCalledTimes(1);

    // Rotate token in host and trigger manual refresh -> Guard 3 sees new token and creates fresh client
    currentBootstrapToken = 'tok-valid-2';
    await act(async () => {
      screen.getByText('manual-refresh').click();
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(screen.getByTestId('health').textContent).toBe('OPEN');
    expect(screen.getByTestId('expired').textContent).toBe('false');

    // While OPEN, no 3s or 10s polling occurs AND context does not re-render every second!
    const rendersWhenOpen = renderCount;
    const encoder = new TextEncoder();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15_000);
    });
    expect(realtimeToolCalls).toBe(0);
    expect(renderCount).toBe(rendersWhenOpen);

    // Send keepalive comment at t=15s -> updates lastStreamEventAtMs
    await act(async () => {
      validStreamController!.enqueue(encoder.encode(': keepalive\n\n'));
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(screen.getByTestId('last-ts').textContent).not.toBe('null');

    // Now let stream go silent for >35s -> watchdog aborts -> RECONNECTING + single realtimeStatus() probe!
    await act(async () => {
      await vi.advanceTimersByTimeAsync(35_001);
    });
    expect(realtimeToolCalls).toBe(1);
  });

  it('respects 1400px default railMode until user toggles, after which saved preference wins over resize', async () => {
    Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1280 });

    function RailProbe() {
      const { railMode, toggleRail } = useWorkbench();
      return React.createElement(
        'button',
        { type: 'button', onClick: toggleRail, 'data-testid': 'rail-btn' },
        railMode,
      );
    }

    const qc = new QueryClient();
    render(
      React.createElement(
        QueryClientProvider,
        { client: qc },
        React.createElement(WorkbenchProvider, {
          disableAutoBootstrap: true,
          children: React.createElement(RailProbe),
        }),
      ),
    );

    expect(screen.getByTestId('rail-btn').textContent).toBe('collapsed');

    // Before user toggles, resizing >= 1400 expands automatically
    await act(async () => {
      Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1440 });
      window.dispatchEvent(new Event('resize'));
    });
    expect(screen.getByTestId('rail-btn').textContent).toBe('expanded');

    // User manually toggles to collapsed -> persisted to localStorage
    await act(async () => {
      screen.getByTestId('rail-btn').click();
    });
    expect(screen.getByTestId('rail-btn').textContent).toBe('collapsed');
    expect(window.localStorage.getItem(RAIL_MODE_STORAGE_KEY)).toBe('collapsed');

    // Subsequent window resize to 1600px must NOT overwrite user's choice!
    await act(async () => {
      Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: 1600 });
      window.dispatchEvent(new Event('resize'));
    });
    expect(screen.getByTestId('rail-btn').textContent).toBe('collapsed');
  });

  it('coalesces concurrent refreshBootstrap calls (single-flight) and discards late responses superseded by sequence change', async () => {
    let resolveLoader: ((dto: DesktopBootstrapDto) => void) | null = null;
    const bootstrapLoader = vi.fn(
      () =>
        new Promise<DesktopBootstrapDto>((resolve) => {
          resolveLoader = resolve;
        }),
    );

    let wbRef: ReturnType<typeof useWorkbench> | null = null;
    function GuardProbe() {
      const wb = useWorkbench();
      wbRef = wb;
      return React.createElement(
        'span',
        { 'data-testid': 'tok' },
        wb.client?.getToken() ?? 'none',
      );
    }

    const qc = new QueryClient();
    render(
      React.createElement(
        QueryClientProvider,
        { client: qc },
        React.createElement(WorkbenchProvider, {
          disableAutoBootstrap: true,
          bootstrapLoader,
          children: React.createElement(GuardProbe),
        }),
      ),
    );

    // Guard 1: two concurrent refreshBootstrap() calls invoke loader only once
    let p1!: Promise<void>;
    let p2!: Promise<void>;
    await act(async () => {
      p1 = wbRef!.refreshBootstrap();
      p2 = wbRef!.refreshBootstrap();
    });
    expect(p1).toBe(p2);
    expect(bootstrapLoader).toHaveBeenCalledTimes(1);

    // Guard 2: connectStandalone bumps sequence while bootstrap is still in flight
    await act(async () => {
      wbRef!.connectStandalone('http://127.0.0.1:49200', 'tok-newer-standalone');
    });
    expect(screen.getByTestId('tok').textContent).toBe('tok-newer-standalone');

    // Late bootstrap response resolves -> must be discarded and NOT overwrite tok-newer-standalone!
    await act(async () => {
      resolveLoader!({
        runtime: {
          state: 'READY',
          tunnelRunning: false,
          oauthOwnerCodeAvailable: false,
        },
        desktopBaseUrl: 'http://127.0.0.1:49200',
        desktopToken: 'tok-stale-bootstrap',
        publicPort: 49200,
        domain: 'localhost',
        authMode: 'LOCAL',
        tradingMcpEnabled: true,
        balancePrivacyMasked: true,
      });
      await p1;
    });
    expect(screen.getByTestId('tok').textContent).toBe('tok-newer-standalone');
  });
});
