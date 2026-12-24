import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider, focusManager } from '@tanstack/react-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AutomationProtectionAvailability, AutomationSessionView } from '@/lib/contracts';
import type { LiveStatusProjection } from '@/lib/contracts/live-status';
import type { McpDesktopClient } from '@/lib/api';
import { liveStatus } from '@/fixtures/liveStatus';
import { heldSession, NOW_ISO, NOW_MS } from '@/test/positionManagement.fixture';
import { WorkbenchProvider } from '@/state/workbench';
import { ActivityWorkspace } from './ActivityWorkspace';

// 실거래 is the live owner of the status band and the stop-readiness card; the chart, timeline,
// orders and details have their own tests.
vi.mock('./SessionChartPanel', () => ({ SessionChartPanel: () => null }));
vi.mock('./ActivityTimeline', () => ({ ActivityTimeline: () => null }));
vi.mock('../liveops/OrdersTab', () => ({ OrdersTab: () => null }));
vi.mock('../liveops/LiveDetailsDisclosure', () => ({ LiveDetailsDisclosure: () => null }));

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));
vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

const READY: AutomationProtectionAvailability = { status: 'READY', strategy_quantity: '0.01', hard_stop_configured: true, blockers: [] };

beforeEach(() => {
  overrides.current = {};
  vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval'] });
  vi.setSystemTime(NOW_MS);
});
afterEach(() => {
  vi.useRealTimers();
  focusManager.setFocused(undefined);
});

function renderLive(opts: {
  availability?: AutomationProtectionAvailability | null;
  /** The shell's own control read reports the latch; the bundle's status does not. */
  shellLatched?: boolean;
  /** Reads after the first one fail. */
  refetchFails?: boolean;
  /** Reads after the first one never answer. */
  refetchHangs?: boolean;
  status?: Partial<LiveStatusProjection>;
  /** The bundle's `live_send_state.state`. */
  send?: string;
  /** The shell's own live-send read fails. */
  shellSendFails?: boolean;
  /** The session as every read after the first one reports it. */
  later?: Partial<AutomationSessionView>;
} = {}) {
  let session = heldSession();
  let reads = 0;
  const bundle = () => ({
    server_kst_date: '2026-12-08',
    roster: [
      {
        session,
        strategy_name: 'S3 RSI 눌림목',
        sort_rank: 2,
        status_view: { stop_only: false, has_row_warning: false, has_error: false },
        holding: 'held',
        hard_stop_runs: 'unknown',
      },
    ],
    active_session: session,
    active_strategy_name: 'S3 RSI 눌림목',
    live_status: liveStatus({ session_id: session.session_id, ...opts.status }),
    position_management: {
      status: session.state === 'RUNNING' ? 'managed' : 'unmanaged',
      position: 'held',
      reasons: [],
      stop_loss: session.protection?.protection_active ? 'armed' : 'unknown',
      protective_stop: false,
      max_feed_age_seconds: 120,
      last_finalized_age_seconds: 60,
      last_finalized_candle_at: NOW_ISO,
      recovery_reason: session.recovery_reason,
      session_state: session.state,
      can_resume: false,
      order_control_available: true,
    },
    live_send_state: { state: opts.send ?? 'ON', source: 'LIVE_ORDER_CONTROL', observed_at_utc: NOW_ISO },
    live_send_enabled: true,
    emergency_latched: false,
    trading_control: { state: 'RUNNING', live_trading_enabled: true, order_admission_blocked: false, emergency_latched: false },
    live_order_control: { live_order_control_available: true, live_trading_enabled: true, order_admission_blocked: false, emergency_latched: false },
    dashboard: opts.availability === undefined
      ? null
      : {
          session,
          observed_at_utc: NOW_ISO,
          feed_observed_at_utc: NOW_ISO,
          market_readiness: null,
          protection_availability: opts.availability,
          review: null,
          review_limit_reached: false,
        },
    gate_model: null,
    decisions: [],
    orders: [],
    fills: [],
  });
  const latched = opts.shellLatched === true;
  const client = {
    getBaseUrl: () => 'http://127.0.0.1:1',
    getToken: () => 'a'.repeat(64),
    automationSessionList: async () => ({ items: [session], returned_count: 1, total_count: 1 }),
    fetchLiveOpsBundle: vi.fn(async () => {
      reads += 1;
      if (reads > 1) session = { ...session, ...opts.later };
      if (opts.refetchFails && reads > 1) throw new Error('offline');
      if (opts.refetchHangs && reads > 1) return new Promise(() => {});
      return bundle();
    }),
    automationSessionWrite: vi.fn(async () => ({ session: { ...session, state: 'STOPPED' } })),
    tradingControl: async () => ({ state: latched ? 'EMERGENCY_STOP_ACTIVE' : 'RUNNING', live_trading_enabled: true, order_admission_blocked: latched, emergency_latched: latched, observed_at_utc: NOW_ISO }),
    liveOrderControl: async () => {
      if (opts.shellSendFails) throw new Error('offline');
      return { live_order_control_available: true, live_trading_enabled: true, order_admission_blocked: latched, emergency_latched: latched, sequence: 1, boot_epoch: 'e', observed_at_utc: NOW_ISO };
    },
  } as unknown as McpDesktopClient;
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="activity" disableAutoBootstrap>
        <ActivityWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  return { queryClient, client };
}

const band = () => screen.getByTestId('live-status-band');

describe('실거래: stop readiness of a held LIVE position', () => {
  it('READY: the server says the stop can be sent, with the stop price', async () => {
    renderLive({ availability: READY });
    const card = await screen.findByTestId('position-protection');
    expect(card).toHaveTextContent('손절 주문 전송 조건 충족');
    expect(screen.getByTestId('protection-stop')).toHaveTextContent('₩99,000,000');
    expect(band()).toHaveAttribute('data-kind', 'RUNNING');
  });

  it('BLOCKED: names every blocker, the sellable shortfall included', async () => {
    renderLive({ availability: { ...READY, status: 'BLOCKED', blockers: ['INSUFFICIENT_FREE_BALANCE', 'UNRESOLVED_ORDERS'] } });
    const card = await screen.findByTestId('position-protection');
    expect(card).toHaveTextContent('손절 주문 전송 차단');
    expect(card).toHaveTextContent('매도 가능 수량 부족 · 처리 결과가 불분명한 주문 있음');
  });

  it('absent assessment: unknown, never ready, off or zero', async () => {
    renderLive();
    const card = await screen.findByTestId('position-protection');
    expect(card).toHaveTextContent('손절 주문 전송 가능 여부 미확인');
    expect(card).toHaveTextContent('손절 설정 미확인');
    expect(card).toHaveTextContent('전략 보유량 —');
    expect(card).not.toHaveTextContent('조건 충족');
  });
});

describe('실거래: the band says what this screen knows better than the server sentence', () => {
  it('a failed refetch replaces the calm sentence, and the card stops claiming READY', async () => {
    const { queryClient } = renderLive({ availability: READY, refetchFails: true });
    expect(await screen.findByText('손절 주문 전송 조건 충족')).toBeInTheDocument();
    await act(() => queryClient.refetchQueries());
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', 'overlay:failed'));
    expect(band()).toHaveTextContent('마지막 읽기가 실패했습니다');
    expect(band()).not.toHaveTextContent('정상 운용 중입니다');
    expect(screen.getByTestId('position-protection')).toHaveTextContent('마지막 관측값');
    expect(screen.queryByText('손절 주문 전송 조건 충족')).toBeNull();
  });

  it('a read that stopped refreshing turns stale in the band', async () => {
    renderLive({ availability: READY });
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', 'RUNNING'));
    focusManager.setFocused(false); // polling pauses, as when the window is in the background
    act(() => vi.advanceTimersByTime(25_000));
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', 'overlay:stale'));
    expect(band()).toHaveTextContent('상태를 갱신한 지 25초 지났습니다');
  });

  it('an expired sign-in reads as unknown, not as the last calm sentence', async () => {
    overrides.current = { authExpired: true };
    renderLive({ availability: READY });
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', 'overlay:auth'));
    expect(band()).toHaveTextContent('백엔드 인증이 만료되어');
  });

  it('a read in flight past the stale bound no longer keeps the band calm, and refresh restarts it', async () => {
    const { client } = renderLive({ availability: READY, refetchHangs: true });
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', 'RUNNING'));
    act(() => vi.advanceTimersByTime(25_000)); // the 15 s poll starts a read that never answers
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', 'overlay:stale'));
    const refresh = within(band()).getByTestId('band-primary');
    expect(refresh).toBeEnabled();
    const reads = vi.mocked(client.fetchLiveOpsBundle).mock.calls.length;
    fireEvent.click(refresh);
    await waitFor(() => expect(vi.mocked(client.fetchLiveOpsBundle).mock.calls.length).toBeGreaterThan(reads));
  });

  it.each([
    ['an alert status keeps its alert', { state: 'FAULTED', alert: true }, false, 'overlay:failed', '상태를 확인하지 못했습니다'],
    ['a fresh shell latch is shown over an emergency status', { state: 'EMERGENCY_STOPPED', alert: true }, true, 'overlay:emergency', '긴급 정지가 걸려 있습니다'],
  ] as const)('a failed read is never calmer than the last status: %s', async (_name, status, shellLatched, kind, title) => {
    const { queryClient } = renderLive({ availability: READY, refetchFails: true, shellLatched, status });
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', status.state));
    await act(() => queryClient.refetchQueries());
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', kind));
    expect(band()).toHaveAttribute('data-tone', 'err');
    expect(within(band()).getByRole('alert')).toHaveTextContent(title);
  });

  it.each([
    ['the two send reads disagree', { send: 'OFF' }],
    ['the server cannot say and the shell read failed', { send: 'UNKNOWN', shellSendFails: true }],
  ])('a RUNNING sentence is withheld when %s', async (_name, over) => {
    renderLive({ availability: READY, ...over });
    await waitFor(() => expect(band()).toHaveAttribute('data-kind', 'overlay:send'));
    expect(band()).not.toHaveTextContent('정상 운용 중입니다');
  });
});

describe('실거래: session pause, resume and stop', () => {
  it('sends nothing without the confirmation, and nothing the freshly read state would refuse', async () => {
    const { client } = renderLive({ later: { sequence: 41 } });
    fireEvent.click(await screen.findByRole('button', { name: '세션 종료…' }));
    const dialog = screen.getByRole('dialog', { name: '실거래 세션 종료' });
    expect(client.automationSessionWrite).not.toHaveBeenCalled();
    fireEvent.click(within(dialog).getByRole('button', { name: '세션 종료' }));
    await waitFor(() => expect(client.automationSessionWrite).toHaveBeenCalledTimes(1));
    // The sequence of the read taken at confirm, not the one on screen when the dialog opened.
    expect(client.automationSessionWrite).toHaveBeenCalledWith({ action: 'stop', request_id: expect.any(String), session_id: heldSession().session_id, expected_sequence: 41 });
    cleanup();

    const risk = heldSession().account_risk!;
    const moved = renderLive({
      later: { state: 'PAUSED', sequence: 42, account_risk: { ...risk, capabilities: { ...risk.capabilities, can_pause: false } } },
    });
    fireEvent.click(await screen.findByRole('button', { name: '세션 일시정지…' }));
    fireEvent.click(within(screen.getByRole('dialog', { name: '실거래 세션 일시정지' })).getByRole('button', { name: '세션 일시정지' }));
    expect(await screen.findByTestId('operator-command-notice')).toHaveAttribute('data-kind', 'not_sent');
    expect(moved.client.automationSessionWrite).not.toHaveBeenCalled();
  });

  it('a send that never answers becomes closable as unknown at 20 s, never as not sent', async () => {
    const { client } = renderLive();
    vi.mocked(client.automationSessionWrite).mockImplementationOnce(() => new Promise(() => {}));
    fireEvent.click(await screen.findByRole('button', { name: '세션 종료…' }));
    const dialog = screen.getByRole('dialog', { name: '실거래 세션 종료' });
    vi.useRealTimers();
    vi.useFakeTimers({ toFake: ['Date', 'setInterval', 'clearInterval', 'setTimeout', 'clearTimeout'] });
    vi.setSystemTime(NOW_MS);
    fireEvent.click(within(dialog).getByRole('button', { name: '세션 종료' }));
    // The fresh read runs first; the 20 s count starts when the write leaves.
    await act(() => vi.advanceTimersByTimeAsync(10));
    expect(client.automationSessionWrite).toHaveBeenCalledTimes(1);
    await act(() => vi.advanceTimersByTimeAsync(19_000));
    expect(screen.queryByTestId('operator-command-notice')).toBeNull();
    expect(within(dialog).getByRole('button', { name: '취소' })).toBeDisabled();
    await act(() => vi.advanceTimersByTimeAsync(1_000));
    expect(screen.getByTestId('operator-command-notice')).toHaveAttribute('data-kind', 'unknown');
    expect(dialog).not.toHaveTextContent('보내지 않았습니다');
    expect(within(dialog).getByRole('button', { name: '닫기 (결과 미확인)' })).toBeEnabled();
    expect(within(dialog).getByRole('button', { name: '같은 요청으로 다시 시도 · 세션 종료' })).toBeEnabled();
  });

  it('a lost reply is never offered as 취소, and closing leaves the unconfirmed notice', async () => {
    const pushToast = vi.fn();
    overrides.current = { pushToast };
    const { client } = renderLive();
    vi.mocked(client.automationSessionWrite).mockRejectedValueOnce(new Error('connection reset'));
    fireEvent.click(await screen.findByRole('button', { name: '세션 종료…' }));
    const dialog = screen.getByRole('dialog', { name: '실거래 세션 종료' });
    fireEvent.click(within(dialog).getByRole('button', { name: '세션 종료' }));
    expect(await screen.findByTestId('operator-command-notice')).toHaveAttribute('data-kind', 'unknown');
    expect(within(dialog).queryByRole('button', { name: '취소' })).toBeNull();
    fireEvent.click(within(dialog).getByRole('button', { name: '닫기 (결과 미확인)' }));
    expect(pushToast).toHaveBeenCalledWith(expect.stringContaining('결과를 확인하지 못한 채 닫았습니다'), 'warn');
    expect(screen.queryByRole('dialog')).toBeNull();
  });
});
