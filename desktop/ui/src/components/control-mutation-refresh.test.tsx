import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type React from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import type { AutomationSessionView } from '@/lib/contracts';
import { heldSession } from '@/lib/liveops/positionManagement.fixture';
import {
  LIVE_OPS_BUNDLE_QUERY_PREFIX,
  LIVE_ORDER_CONTROL_STATUS_QUERY_PREFIX,
  SESSION_LIST_QUERY_PREFIX,
  TRADING_CONTROL_STATUS_QUERY_PREFIX,
} from '@/lib/liveops/queries';
import { WorkbenchProvider, type WorkbenchContextValue } from '@/state/workbench';
import { EmergencyStopModal } from './EmergencyStopModal';
import { LiveOpsWorkspace } from '@/workspaces/LiveOpsWorkspace';
import { LiveSendModal } from './LiveSendModal';

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));

vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

beforeEach(() => {
  overrides.current = {};
});

/**
 * A change to the send switch or to trading control moves what the control reads, the session list
 * and the live-ops bundle say. All four are re-read together, so the bundle (15 s poll) never keeps
 * the older answer while the control read has already moved.
 */
const EVERY_READ = [
  LIVE_OPS_BUNDLE_QUERY_PREFIX,
  SESSION_LIST_QUERY_PREFIX,
  TRADING_CONTROL_STATUS_QUERY_PREFIX,
  LIVE_ORDER_CONTROL_STATUS_QUERY_PREFIX,
];

const now = () => new Date().toISOString();

function mount(node: React.ReactNode, client: McpDesktopClient, context: Partial<WorkbenchContextValue>) {
  overrides.current = { client, ...context };
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const spy = vi.spyOn(queryClient, 'invalidateQueries');
  render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider disableAutoBootstrap>{node}</WorkbenchProvider>
    </QueryClientProvider>,
  );
  const invalidated = () => spy.mock.calls.map(([filter]) => JSON.stringify(filter?.queryKey));
  return { invalidated };
}

const expectEveryRead = (invalidated: () => string[]) => {
  for (const key of EVERY_READ) expect(invalidated()).toContain(JSON.stringify(key));
};

const switchStatus = (enabled: boolean) => ({
  live_trading_enabled: enabled,
  live_order_control_available: true,
  sequence: 4,
  boot_epoch: 'epoch-1',
  observed_at_utc: now(),
  emergency_latched: false,
  order_admission_blocked: false,
});

describe('after the send switch changes', () => {
  it('re-reads the live-ops bundle as well as the control status', async () => {
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:11',
      liveOrderControl: vi.fn((args: { action: string }) => Promise.resolve(switchStatus(args.action === 'enable'))),
    } as unknown as McpDesktopClient;
    const { invalidated } = mount(<LiveSendModal />, client, { liveSendModalOpen: true });
    await screen.findByText('LIVE ORDER SENDING: OFF');
    fireEvent.change(screen.getByPlaceholderText('ENABLE_LIVE_ORDER_SENDING'), { target: { value: 'ENABLE_LIVE_ORDER_SENDING' } });
    fireEvent.click(screen.getByRole('button', { name: /실주문 전송 스위치 ON 활성화/ }));
    await waitFor(() => expectEveryRead(invalidated));
  });

  it('re-reads everything when the outcome is unknown, so no screen keeps the older answer', async () => {
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:12',
      liveOrderControl: vi.fn((args: { action: string }) =>
        args.action === 'status' ? Promise.resolve(switchStatus(false)) : Promise.reject(new Error('connection lost')),
      ),
    } as unknown as McpDesktopClient;
    const { invalidated } = mount(<LiveSendModal />, client, { liveSendModalOpen: true });
    await screen.findByText('LIVE ORDER SENDING: OFF');
    fireEvent.change(screen.getByPlaceholderText('ENABLE_LIVE_ORDER_SENDING'), { target: { value: 'ENABLE_LIVE_ORDER_SENDING' } });
    fireEvent.click(screen.getByRole('button', { name: /실주문 전송 스위치 ON 활성화/ }));
    await screen.findByText('미확인 응답 영수증 재조회 필요');
    expectEveryRead(invalidated);
  });

  it('re-reads everything after a receipt read-back too', async () => {
    let failEnable = true;
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:13',
      liveOrderControl: vi.fn((args: { action: string }) => {
        if (args.action === 'status') return Promise.resolve(switchStatus(false));
        if (args.action === 'enable' && failEnable) return Promise.reject(new Error('connection lost'));
        return Promise.resolve(switchStatus(true));
      }),
    } as unknown as McpDesktopClient;
    const { invalidated } = mount(<LiveSendModal />, client, { liveSendModalOpen: true });
    await screen.findByText('LIVE ORDER SENDING: OFF');
    fireEvent.change(screen.getByPlaceholderText('ENABLE_LIVE_ORDER_SENDING'), { target: { value: 'ENABLE_LIVE_ORDER_SENDING' } });
    fireEvent.click(screen.getByRole('button', { name: /실주문 전송 스위치 ON 활성화/ }));
    await screen.findByText('미확인 응답 영수증 재조회 필요');
    failEnable = false;
    fireEvent.click(screen.getByRole('button', { name: '영수증 상태 서버 재조회' }));
    await waitFor(() => expect(screen.queryByText('미확인 응답 영수증 재조회 필요')).toBeNull());
    expectEveryRead(invalidated);
  });
});

describe('after the emergency stop', () => {
  const trading = (state: string, latched: boolean) => ({
    live_trading_enabled: true,
    emergency_latched: latched,
    state,
    sequence: 7,
    order_admission_blocked: latched,
    observed_at_utc: now(),
  });
  const sessions = { items: [], total_count: 0, returned_count: 0 };

  it('re-reads the live-ops bundle as well as the control status', async () => {
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:21',
      tradingControl: vi.fn((args: { action: string }) =>
        Promise.resolve(args.action === 'emergency_stop' ? trading('EMERGENCY_STOP_ACTIVE', true) : trading('RUNNING', false)),
      ),
      automationSessionList: () => Promise.resolve(sessions),
    } as unknown as McpDesktopClient;
    const { invalidated } = mount(<EmergencyStopModal />, client, { estopModalOpen: true });
    const confirm = await screen.findByRole('button', { name: /긴급 정지 실행/ });
    await waitFor(() => expect(confirm).toHaveProperty('disabled', false));
    fireEvent.click(confirm);
    await waitFor(() => expectEveryRead(invalidated));
  });

  it('re-reads everything when the request fails, whatever the server did', async () => {
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:22',
      tradingControl: vi.fn((args: { action: string }) =>
        args.action === 'emergency_stop' ? Promise.reject(new Error('connection lost')) : Promise.resolve(trading('RUNNING', false)),
      ),
      automationSessionList: () => Promise.resolve(sessions),
    } as unknown as McpDesktopClient;
    const { invalidated } = mount(<EmergencyStopModal />, client, { estopModalOpen: true });
    const confirm = await screen.findByRole('button', { name: /긴급 정지 실행/ });
    await waitFor(() => expect(confirm).toHaveProperty('disabled', false));
    fireEvent.click(confirm);
    await waitFor(() => expectEveryRead(invalidated));
  });
});

describe('after a failed or unknown-outcome mutation from the LIVE screen', () => {
  const SESSION = { ...heldSession({ state: 'RUNNING' as never }), session_id: 'sess-live-1', mode: 'LIVE' } as AutomationSessionView;
  const bundle = {
    server_kst_date: '2026-12-10',
    server_utc_date: '2026-12-10',
    live_send_enabled: true,
    live_send_state: { state: 'ON', source: 'LIVE_ORDER_CONTROL', observed_at_utc: now() },
    roster_truncated: false,
    emergency_latched: false,
    trading_control: null,
    live_order_control: null,
    roster: [
      {
        session: SESSION,
        strategy_name: 'S3 RSI',
        sort_rank: 2,
        status_view: { glyph: 'ok', state_label: '실행 중', mode_glyph: 'live', mode_label: 'LIVE · 전송 ON', combined_label: 'LIVE · 전송 ON · 실행 중', stop_only: false, has_row_warning: false, has_error: false },
      },
    ],
    active_session: SESSION,
    active_strategy_name: 'S3 RSI',
    dashboard: null,
    gate_model: null,
    orders: [],
    fills: [],
    baseline: null,
    decision_totals: null,
    decisions: [],
    selected_decision: null,
  };
  const tradingStatus = {
    live_trading_enabled: true,
    emergency_latched: false,
    state: 'STANDBY',
    sequence: 12,
    order_admission_blocked: true,
    observed_at_utc: now(),
    exchange_read_mode: 'LIVE_READ',
  };
  const clientOf = (over: Record<string, unknown>) =>
    ({
      getBaseUrl: () => 'http://127.0.0.1:31',
      fetchLiveOpsBundle: () => Promise.resolve(bundle),
      liveOrderControl: () => Promise.resolve(switchStatus(true)),
      tradingControl: () => Promise.resolve({ ...tradingStatus, observed_at_utc: now() }),
      automationSessionList: () => Promise.resolve({ items: [SESSION], total_count: 1, returned_count: 1 }),
      ...over,
    }) as unknown as McpDesktopClient;

  it('re-reads everything when the trading-control request fails', async () => {
    const tradingControl = vi.fn((args: { action: string }) =>
      args.action === 'status' ? Promise.resolve({ ...tradingStatus, observed_at_utc: now() }) : Promise.reject(new Error('connection lost')),
    );
    const { invalidated } = mount(<LiveOpsWorkspace />, clientOf({ tradingControl }), { workspace: 'activity' });
    fireEvent.click(await screen.findByTestId('live-details-toggle'));
    const start = () => within(screen.getByTestId('control-row-start')).getByRole('button');
    await waitFor(() => expect(start()).toHaveProperty('disabled', false));
    fireEvent.click(start());
    await screen.findByTestId('control-dialog');
    const before = invalidated().length;
    fireEvent.click(screen.getByRole('button', { name: '거래 제어 시작' }));
    await waitFor(() => expect(tradingControl.mock.calls.some(([a]) => (a as { action: string }).action === 'start')).toBe(true));
    await waitFor(() => expect(invalidated().length).toBeGreaterThan(before));
    expectEveryRead(invalidated);
  });

  it('re-reads everything when a session pause fails', async () => {
    const automationSessionWrite = vi.fn(() => Promise.reject(new Error('connection lost')));
    const { invalidated } = mount(<LiveOpsWorkspace />, clientOf({ automationSessionWrite }), { workspace: 'activity' });
    const header = await waitFor(() => {
      const el = document.querySelector('header');
      expect(el).not.toBeNull();
      return el as HTMLElement;
    });
    const pause = await waitFor(() => {
      const button = within(header).getByRole('button', { name: '일시정지' });
      expect(button).toHaveProperty('disabled', false);
      return button;
    });
    const before = invalidated().length;
    fireEvent.click(pause);
    await waitFor(() => expect(automationSessionWrite).toHaveBeenCalled());
    await waitFor(() => expect(invalidated().length).toBeGreaterThan(before));
    expectEveryRead(invalidated);
  });
});
