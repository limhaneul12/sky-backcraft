import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { McpToolError, type McpDesktopClient } from '@/lib/api';
import type { RealtimeStatus } from '@/lib/contracts';
import { WorkbenchProvider, type WorkbenchContextValue } from '@/state/workbench';
import { ConnectionWorkspace } from './ConnectionWorkspace';
import { formatAgeFromUtc } from './format';
import { restartCooldownMs } from './useRestartPrivateFeed';

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));
vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

const NOW = Date.parse('2026-12-16T06:00:00Z');
const feed = (state: RealtimeStatus['market']['state'], extra: Partial<RealtimeStatus['market']> = {}): RealtimeStatus['market'] => ({
  state,
  connection_count: 1,
  subscription_count: 1,
  last_received_at_utc: '2026-12-16T05:59:50Z',
  last_reconciled_at_utc: null,
  reconnect_count: 0,
  dropped_messages: 0,
  ready_for_decisions: false,
  ...extra,
});
const statusOf = (market: RealtimeStatus['market'], priv: RealtimeStatus['private']): RealtimeStatus => ({
  observed_at_utc: '2026-12-16T06:00:00Z',
  market,
  private: priv,
});

function mount(status: RealtimeStatus, restart?: () => Promise<unknown>, extra: Record<string, unknown> = {}) {
  const client = {
    ...extra,
    getBaseUrl: () => 'http://127.0.0.1:1',
    realtimeStatus: () => Promise.resolve(status),
    realtimePrivateRestart: restart ?? (() => new Promise(() => {})),
  } as unknown as McpDesktopClient;
  const pushToast = vi.fn();
  overrides.current = { client, realtimeStatus: status, pushToast } satisfies Partial<WorkbenchContextValue>;
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkbenchProvider disableAutoBootstrap>
        <ConnectionWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  return { pushToast };
}

afterEach(() => vi.useRealTimers());

describe('automatic reconnect display', () => {
  it('counts down to the next attempt and never prints an attempt cap', async () => {
    vi.useFakeTimers({ now: NOW });
    mount(
      statusOf(
        feed('RECOVERING', { retry: { attempt: 7, backoff_ms: 8000, next_retry_at_utc: '2026-12-16T06:00:08Z' } }),
        feed('READY'),
      ),
    );
    expect(screen.getByText(/7번째 시도 · 약 8초 뒤/)).toHaveTextContent('자동으로 다시 연결하는 중');
    await act(async () => { await vi.advanceTimersByTimeAsync(3000); });
    expect(screen.getByText(/약 5초 뒤/)).toBeInTheDocument();
    expect(document.body.textContent).not.toMatch(/\d\s*\/\s*5/);
  });

  it('does not guess a cause for an errored account feed without a classified code', () => {
    mount(statusOf(feed('READY'), feed('ERROR')));
    expect(screen.getByText(/자동 재연결을 하지 않습니다/)).not.toHaveTextContent('허용 IP');
  });

  it('states that an errored account feed without retry is not reconnected automatically', () => {
    mount(statusOf(feed('READY'), { ...feed('ERROR'), failure_code: 'AUTHENTICATION_IP' }));
    expect(
      screen.getByText("자동 재연결을 하지 않습니다. 업비트 API 키와 허용 IP를 확인한 뒤 '계좌 연결 재시작'을 누르십시오"),
    ).toBeInTheDocument();
  });
});

describe('restart cooldown', () => {
  it('parses retry_after_ms from a tool error or HTTP 429 and ignores other errors', () => {
    const tool = new McpToolError('private account WebSocket restart cooldown; retry_after_ms:1500; no restart was started', { code: 'RATE_LIMITED' });
    expect(restartCooldownMs(tool)).toBe(1500);
    const http = new McpToolError('failed (429): RATE_LIMITED retry_after_ms:2000', { code: 'HTTP_ERROR', httpStatus: 429 });
    expect(restartCooldownMs(http)).toBe(2000);
    expect(restartCooldownMs(new McpToolError('nope', { code: 'TOOL_ERROR' }))).toBeNull();
  });

  it('disables the button with a countdown instead of a toast, then re-enables it', async () => {
    vi.useFakeTimers({ now: NOW });
    const restart = vi.fn(() =>
      Promise.reject(new McpToolError('restart cooldown; retry_after_ms:3000; no restart was started', { code: 'RATE_LIMITED' })),
    );
    const { pushToast } = mount(statusOf(feed('READY'), { ...feed('ERROR'), failure_code: 'AUTHENTICATION' }), restart);
    const button = screen.getByRole('button', { name: /계좌 연결 재시작/ });
    await act(async () => { fireEvent.click(button); });
    expect(restart).toHaveBeenCalledTimes(1);
    expect(button).toBeDisabled();
    expect(button).toHaveTextContent('3초 뒤 가능');
    expect(pushToast).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(3100); });
    expect(button).toBeEnabled();
    expect(restart).toHaveBeenCalledTimes(1);
  });
});

describe('account sync', () => {
  const sessions = (items: { mode: string; state: string }[]) => ({
    automationSessionList: () =>
      Promise.resolve({ items: items.map((item, i) => ({ session_id: `s${i}`, ...item })), returned_count: items.length, total_count: items.length }),
  });

  it('is disabled with a stated reason when no live session is open', async () => {
    mount(statusOf(feed('READY'), feed('READY')), undefined, sessions([{ mode: 'LIVE', state: 'STOPPED' }, { mode: 'MOCK', state: 'RUNNING' }]));
    expect(await screen.findByText(/진행 중인 실거래 세션이 없어/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: '계좌 동기화' })).toBeDisabled();
  });

  it('reads the account of the open live session only', async () => {
    const readAccount = vi.fn(() => Promise.resolve({ observed_at_utc: '2026-12-16T06:00:00Z' }));
    mount(statusOf(feed('READY'), feed('READY')), undefined, {
      ...sessions([{ mode: 'MOCK', state: 'RUNNING' }, { mode: 'LIVE', state: 'RUNNING' }]),
      readAccount,
    });
    const button = screen.getByRole('button', { name: '계좌 동기화' });
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await waitFor(() => expect(readAccount).toHaveBeenCalledWith({ session_id: 's1' }));
  });
});

it('carries 119.6 seconds into 2분 0초 instead of printing 1분 60초', () => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(NOW);
  try {
    expect(formatAgeFromUtc(new Date(NOW - 119_600).toISOString()).text).toBe('2분 0초 전');
  } finally {
    vi.useRealTimers();
  }
});
