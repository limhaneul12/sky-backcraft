import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type React from 'react';
import { act } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from '@/App';
import type { McpDesktopClient } from '@/lib/api';
import {
  liveOrderControlStatusQueryKey,
  tradingControlStatusQueryKey,
} from '@/lib/liveops/queries';
import { WorkbenchProvider, type WorkbenchContextValue } from '@/state/workbench';
import { EmergencyStopModal } from './EmergencyStopModal';
import { EvidenceInspector } from './EvidenceInspector';
import { GlobalAuthorityBanner, LIVE_STRIP_WINDOW_MS, liveStripVisible } from './GlobalAuthorityBanner';
import { LeftActivityBar } from './LeftActivityBar';
import { TelemetryFooter } from './TelemetryFooter';
import { WebsocketWorkspace } from '@/workspaces/websocket/WebsocketWorkspace';
import type { RealtimeStatus } from '@/lib/contracts';
import { TopAuthorityRail } from './TopAuthorityRail';

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));

vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

type Reply = () => Promise<unknown>;
const never: Reply = () => new Promise(() => {});
const failing: Reply = () => Promise.reject(new Error('offline'));
const replying =
  (value: unknown): Reply =>
  () =>
    Promise.resolve(value);

const control = (liveEnabled: boolean, latched = false) => ({
  live_trading_enabled: liveEnabled,
  emergency_latched: latched,
  state: latched ? 'EMERGENCY_STOP_ACTIVE' : 'STANDBY',
  sequence: 3,
  boot_epoch: 'epoch-1',
  live_order_control_available: true,
  order_admission_blocked: latched,
  observed_at_utc: new Date().toISOString(),
});

function fakeClient(live: Reply, trading: Reply = live): McpDesktopClient {
  return {
    getBaseUrl: () => 'http://127.0.0.1:1',
    liveOrderControl: live,
    tradingControl: trading,
  } as unknown as McpDesktopClient;
}

function renderShell(
  node: React.ReactNode,
  context: Partial<WorkbenchContextValue>,
  queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
) {
  overrides.current = context;
  return render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider disableAutoBootstrap>{node}</WorkbenchProvider>
    </QueryClientProvider>,
  );
}

/** Client whose control reads were last successful `ageMs` ago. */
function seeded(client: McpDesktopClient, value: unknown, ageMs: number) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const updatedAt = Date.now() - ageMs;
  queryClient.setQueryData(liveOrderControlStatusQueryKey(client), value as never, { updatedAt });
  queryClient.setQueryData(tradingControlStatusQueryKey(client), value as never, { updatedAt });
  return queryClient;
}

beforeEach(() => {
  overrides.current = {};
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe('transmission chip', () => {
  const chip = () => screen.getByTestId('transmission-chip');

  it('never reads as off while loading or after a failed read', async () => {
    const loading = renderShell(<TopAuthorityRail />, { client: fakeClient(never) });
    expect(chip()).toHaveTextContent('전송 상태 확인 중');
    expect(chip()).not.toHaveTextContent('꺼짐');
    loading.unmount();

    renderShell(<TopAuthorityRail />, { client: fakeClient(failing) });
    await waitFor(() => expect(chip()).toHaveTextContent('제어 조회 실패'));
    expect(chip()).not.toHaveTextContent('꺼짐');
  });

  it('a never-read switch reads as unverified, never off, and never as on', async () => {
    renderShell(<TopAuthorityRail />, { client: fakeClient(failing) });
    await waitFor(() => expect(chip()).toHaveTextContent('전송 상태 미확인'));
    expect(chip()).not.toHaveTextContent('꺼짐');
    expect(chip()).not.toHaveTextContent('켜짐');
  });

  it('keeps the ON identity with its age when a read fails after sending was last known on', async () => {
    const client = fakeClient(failing);
    renderShell(<TopAuthorityRail />, { client }, seeded(client, control(true), 30_000));
    await waitFor(() => expect(chip()).toHaveTextContent('조회 실패'));
    expect(chip()).toHaveTextContent('실주문 전송 켜짐');
    expect(chip()).toHaveTextContent(/마지막 확인 \d+초 전/);
    expect(chip().className).toContain('authority-chip-live');
  });

  it('keeps last-known OFF as a last-known value, not as a confirmed OFF, when a read fails', async () => {
    const client = fakeClient(failing);
    renderShell(<TopAuthorityRail />, { client }, seeded(client, control(false), 30_000));
    await waitFor(() => expect(chip()).toHaveTextContent('조회 실패'));
    expect(chip()).toHaveTextContent('전송 상태 미확인');
    expect(chip()).toHaveTextContent('마지막 확인 꺼짐');
    expect(chip()).not.toHaveTextContent('켜짐');
    expect(chip().className).not.toContain('authority-chip-live');
  });

  it.each([
    [control(false), '○실주문 전송 꺼짐'],
    [control(true), '▶실주문 전송 켜짐'],
    [control(true, true), '■긴급 정지 걸림'],
  ])('reports the confirmed state', async (value, text) => {
    renderShell(<TopAuthorityRail />, { client: fakeClient(replying(value)) });
    await waitFor(() => expect(chip()).toHaveTextContent(text));
  });

  it('locks the emergency stop and the chip when authentication has expired', () => {
    renderShell(<TopAuthorityRail />, { client: fakeClient(never), authExpired: true });
    expect(screen.getByRole('button', { name: '긴급 정지 · 잠김' })).toBeDisabled();
    expect(chip()).toBeDisabled();
  });
});

describe('global strip priority', () => {
  const strip = (container: HTMLElement) => container.querySelector('[data-strip]');

  it('shows auth expiry over emergency stop over live sending, and nothing when sending is off', async () => {
    const latched = fakeClient(replying(control(true, true)));
    const expired = renderShell(<GlobalAuthorityBanner />, { client: latched, authExpired: true });
    expect(screen.getByRole('alert')).toHaveTextContent('백엔드 인증 만료');
    expired.unmount();

    const stopped = renderShell(<GlobalAuthorityBanner />, { client: latched });
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('긴급 정지 걸림'));
    expect(strip(stopped.container)).toHaveTextContent('청산·손절을 포함해 어떤 주문도 보내지 않습니다');
    expect(strip(stopped.container)).toHaveTextContent('긴급 정지 창에서 해제할 수 있습니다');
    expect(strip(stopped.container)).toHaveTextContent('미체결 주문은 취소되지 않습니다');
    expect(strip(stopped.container)).toHaveTextContent('업비트에서 직접 처리해야 합니다');
    stopped.unmount();

    const sending = renderShell(<GlobalAuthorityBanner />, { client: fakeClient(replying(control(true))) });
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('실주문 전송 켜짐'));
    sending.unmount();

    const off = fakeClient(replying(control(false)));
    const quiet = renderShell(<GlobalAuthorityBanner />, { client: off });
    await waitFor(() => expect(strip(quiet.container)).toBeNull());
  });

  it('shows the live-sending strip for the first minute only; the rail chip keeps carrying the state', async () => {
    expect(liveStripVisible(null, 0)).toBe(true);
    expect(liveStripVisible(1_000, 1_000 + LIVE_STRIP_WINDOW_MS - 1)).toBe(true);
    expect(liveStripVisible(1_000, 1_000 + LIVE_STRIP_WINDOW_MS)).toBe(false);

    vi.useFakeTimers({ shouldAdvanceTime: true, toFake: ['Date', 'setInterval', 'clearInterval'] });
    const client = fakeClient(replying(control(true)));
    const { container } = renderShell(
      <>
        <GlobalAuthorityBanner />
        <TopAuthorityRail />
      </>,
      { client },
    );
    await waitFor(() => expect(container.querySelector('[data-strip="live"]')).not.toBeNull());
    expect(screen.getByTestId('transmission-chip')).toHaveTextContent('실주문 전송 켜짐');

    // Jump the fake clock past the window and let the 1 s tick run, with no dependence on real time.
    vi.setSystemTime(Date.now() + LIVE_STRIP_WINDOW_MS + 1_000);
    await act(async () => {
      vi.advanceTimersByTime(1_500);
    });
    expect(container.querySelector('[data-strip="live"]')).toBeNull();
    expect(screen.getByTestId('transmission-chip')).toHaveTextContent('실주문 전송 켜짐');
  });

  it('raises a Fault strip saying the state is unverified and was last known ON', async () => {
    const client = fakeClient(failing);
    const { container } = renderShell(<GlobalAuthorityBanner />, { client }, seeded(client, control(true), 30_000));
    await waitFor(() => expect(container.querySelector('[data-strip="fault"]')).not.toBeNull());
    expect(screen.getByRole('alert')).toHaveTextContent('실주문 전송 상태 미확인');
    expect(screen.getByRole('alert')).toHaveTextContent('마지막으로 확인된 상태는 켜짐');
  });

  it('does not raise the ON fault strip for a last-known OFF or a never-read switch', async () => {
    const off = fakeClient(failing);
    const first = renderShell(<GlobalAuthorityBanner />, { client: off }, seeded(off, control(false), 30_000));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('제어 상태 미갱신'));
    expect(first.container.querySelector('[data-strip="fault"]')).toBeNull();
    first.unmount();

    const { container } = renderShell(<GlobalAuthorityBanner />, { client: fakeClient(failing) });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(container.querySelector('[data-strip="fault"]')).toBeNull();
  });

  it('raises the stale strip only when revalidation has stopped without success', async () => {
    const pending = fakeClient(never);
    const revalidating = renderShell(<GlobalAuthorityBanner />, { client: pending }, seeded(pending, control(false), 60_000));
    expect(strip(revalidating.container)).toBeNull();
    revalidating.unmount();

    const broken = fakeClient(failing);
    renderShell(<GlobalAuthorityBanner />, { client: broken }, seeded(broken, control(false), 60_000));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('제어 상태 미갱신'));
    expect(screen.getByRole('button', { name: '지금 재조회' })).toBeInTheDocument();
  });
});

describe('emergency stop dialog and shortcuts', () => {
  it('opens with the consequence first, focus on cancel, no typed input, and a re-read of the server state', async () => {
    // The countdown is driven by a fake clock that still advances, so the wait never depends on load.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const trading = vi.fn(replying(control(false)));
    renderShell(<EmergencyStopModal />, {
      client: fakeClient(never, trading),
      estopModalOpen: true,
    });
    const dialog = screen.getByRole('dialog', { name: '긴급 정지' });
    // Focus starts on the safe button, never on the destructive one.
    expect(screen.getByRole('button', { name: '취소' })).toHaveFocus();
    expect(dialog.querySelector('input, textarea, select')).toBeNull();
    const consequences = screen.getByTestId('estop-consequences');
    expect(consequences).toHaveTextContent('되돌릴 수 없습니다');
    expect(consequences).toHaveTextContent('이 창에서 사유를 적어야만 해제할 수 있습니다');
    expect(consequences).toHaveTextContent('모든 LIVE 거래가 멈춘 채로 남습니다');
    expect(consequences).toHaveTextContent('청산·손절을 포함해 어떤 주문도 나가지 않습니다');
    expect(consequences).toHaveTextContent('포지션은 업비트에서 직접 처리해야 합니다');
    expect(consequences).toHaveTextContent('미체결 주문도 취소되지 않습니다');
    // The consequence is read before the snapshot and before any control.
    const text = dialog.textContent ?? '';
    expect(text.indexOf('되돌릴 수 없습니다')).toBeLessThan(text.indexOf('서버 스냅샷'));
    expect(trading).toHaveBeenCalled();
    const run = screen.getByRole('button', { name: /긴급 정지 실행/ });
    await waitFor(() => expect(screen.getByText(/유효 \d+초 남음/)).toBeInTheDocument(), { timeout: 5_000 });
    // One explicit confirm: enabled by the fresh snapshot alone.
    expect(run).toBeEnabled();
  });

  it('lists the LIVE positions the session list shows, quantity as given and masked when privacy is on', async () => {
    const session = (market: string, base: string | null, state = 'RUNNING') => ({
      session_id: `s-${market}`,
      account_identity: `acct-${market}`,
      mode: 'LIVE',
      market,
      state,
      account_risk: { balance: { base_total: base, freshness: 'FRESH' }, risk: {} },
    });
    const list = {
      items: [session('KRW-BTC', '0.12340000'), session('KRW-XRP', '0', 'PAUSED'), session('KRW-ETH', null, 'PAUSED')],
      returned_count: 3,
      total_count: 3,
    };
    const client = fakeClient(never, vi.fn(replying(control(false))));
    (client as unknown as { automationSessionList: unknown }).automationSessionList = vi.fn(async () => list);
    renderShell(<EmergencyStopModal />, { client, estopModalOpen: true, balanceMasked: false });
    const box = await screen.findByTestId('estop-positions');
    await waitFor(() => expect(box).toHaveTextContent('KRW-BTC'));
    expect(box).toHaveTextContent('보유 0.1234');
    expect(box).not.toHaveTextContent('KRW-XRP');
    // No readable balance: listed as unknown, never as flat.
    expect(box).toHaveTextContent('KRW-ETH · 일시정지');
    expect(box).toHaveTextContent('보유 여부 미확인');
  });

  it('says the position list could not be read instead of showing none', async () => {
    const client = fakeClient(never, vi.fn(replying(control(false))));
    (client as unknown as { automationSessionList: unknown }).automationSessionList = vi.fn(async () => {
      throw new Error('down');
    });
    renderShell(<EmergencyStopModal />, { client, estopModalOpen: true });
    await waitFor(() => expect(screen.getByTestId('estop-positions')).toHaveTextContent('세션 목록을 읽지 못했습니다'));
    expect(screen.getByTestId('estop-positions')).not.toHaveTextContent('보유된 포지션이 없습니다');
  });

  it('opens on ⇧⌘. even from a text field, and ignores key repeat', () => {
    overrides.current = {};
    render(<App queryClient={new QueryClient()} workbenchProps={{ disableAutoBootstrap: true }} />);
    const input = document.body.appendChild(document.createElement('input'));
    input.focus();
    const shortcut = { key: '>', code: 'Period', metaKey: true, shiftKey: true };

    fireEvent.keyDown(input, { ...shortcut, repeat: true });
    expect(screen.queryByRole('dialog', { name: '긴급 정지' })).not.toBeInTheDocument();
    fireEvent.keyDown(input, shortcut);
    expect(screen.getByRole('dialog', { name: '긴급 정지' })).toBeInTheDocument();
    fireEvent.keyDown(input, { key: 'Escape' });
    expect(screen.queryByRole('dialog', { name: '긴급 정지' })).not.toBeInTheDocument();
    expect(input).toHaveFocus();
    input.remove();
  });
});

describe('4-tab observer shell & inspector defaults', () => {
  it('defaults inspectorOpen to false even on wide viewports and toggles via Cmd+I', () => {
    const prevWidth = window.innerWidth;
    Object.defineProperty(window, 'innerWidth', { configurable: true, value: 1920 });
    try {
      overrides.current = {};
      render(
        <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
          <WorkbenchProvider disableAutoBootstrap>
            <EvidenceInspector />
          </WorkbenchProvider>
        </QueryClientProvider>,
      );
      expect(screen.queryByRole('complementary', { name: '상세 원문 보기' })).not.toBeInTheDocument();

      fireEvent.keyDown(window, { key: 'i', metaKey: true });
      expect(screen.getByRole('complementary', { name: '상세 원문 보기' })).toBeInTheDocument();
      expect(screen.getByText('상세 원문 보기 (⌘I)')).toBeInTheDocument();
    } finally {
      Object.defineProperty(window, 'innerWidth', { configurable: true, value: prevWidth });
    }
  });

  it('renders 5 clean observer tabs and counts LIVE-only sessions in LeftActivityBar', async () => {
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:1',
      automationSessionList: () =>
        Promise.resolve({
          items: [
            { session_id: 'live-1', mode: 'LIVE', state: 'RUNNING' },
            { session_id: 'mock-1', mode: 'MOCK', state: 'RUNNING' },
          ],
          returned_count: 2,
          total_count: 2,
        }),
      paperSessionQuery: () =>
        Promise.resolve({
          items: [
            { session_id: 'paper-1', state: 'RUNNING' },
            { session_id: 'paper-2', state: 'RUNNING' },
          ],
          total_count: 2,
        }),
      storageMaintenanceUsage: () =>
        Promise.resolve({
          sqlite: { effective_db_bytes: 1024, limit_bytes: 8 * 1024 * 1024 * 1024 },
        }),
    } as unknown as McpDesktopClient;

    renderShell(<LeftActivityBar />, { client, railMode: 'expanded' });

    const nav = screen.getByRole('navigation', { name: '워크스페이스 탐색' });
    const navButtons = nav.querySelectorAll('button');
    expect(navButtons).toHaveLength(6);
    expect(navButtons[0]).toHaveTextContent('홈');
    expect(navButtons[1]).toHaveTextContent('전략 · 백테스트');
    expect(navButtons[4]).toHaveTextContent('서버 · 시스템');
    expect(navButtons[5]).toHaveTextContent('웹소켓');
    expect(screen.getByText('전략 · 백테스트')).toBeInTheDocument();
    expect(screen.getAllByText('모의투자').length).toBeGreaterThan(0);
    expect(screen.getByText('실투자')).toBeInTheDocument();
    expect(screen.getByText('서버 · 시스템')).toBeInTheDocument();

    await waitFor(() => expect(screen.getByText('1 활성')).toBeInTheDocument());
    expect(screen.getByText('2 활성')).toBeInTheDocument();
    expect(screen.getByText('실투자 (LIVE)')).toBeInTheDocument();
    expect(screen.queryByText('모의 자동화')).not.toBeInTheDocument();
  });
});

describe('웹소켓 workspace realtime health', () => {
  const feed = (
    state: RealtimeStatus['market']['state'],
    history: Array<[number, boolean]>,
  ): RealtimeStatus['market'] => ({
    state,
    connection_count: 1,
    subscription_count: 1,
    last_received_at_utc: '2026-12-09T15:00:00Z',
    last_reconciled_at_utc: '2026-12-09T15:00:00Z',
    reconnect_count: 0,
    dropped_messages: 0,
    ready_for_decisions: state === 'READY',
    throughput_history: history.map(([events, disconnected], index) => ({
      at_utc: `2026-12-09T15:00:${String(index * 10).padStart(2, '0')}Z`,
      events_per_min: events,
      disconnected,
    })),
  });

  const status = (market: RealtimeStatus['market'], priv: RealtimeStatus['private']): RealtimeStatus => ({
    observed_at_utc: '2026-12-09T15:00:30Z',
    market,
    private: priv,
  });

  const barsOf = (lane: string) => {
    const label = screen.getByText(lane, { selector: 'span.font-semibold' });
    return Array.from(label.closest('div.space-y-1')!.querySelectorAll('[title*="건/분"]'));
  };

  it('explains an idle public market only when there are no subscriptions', () => {
    renderShell(<WebsocketWorkspace />, {
      client: null,
      realtimeStatus: status({ ...feed('IDLE', []), subscription_count: 0, connection_count: 0 }, feed('READY', [])),
    });
    expect(screen.getByText(/구독 중인 시세가 없어 정상 대기/)).toHaveTextContent('시세를 요청하면 자동으로 연결됩니다');
  });

  it.each([
    ['AUTHENTICATION_IP', '현재 공인 IP'],
    ['AUTHENTICATION_KEY', 'API 키 또는 서명'],
    ['AUTHENTICATION_EXPIRED', '키가 만료'],
    ['AUTHENTICATION_SCOPE', '권한이 부족'],
    ['AUTHENTICATION_TOKEN', '요청 인증을 거부'],
  ])('explains the reported account error %s and separates refresh from restart', (code, explanation) => {
    renderShell(<WebsocketWorkspace />, {
      client: null,
      realtimeStatus: status(feed('READY', []), { ...feed('ERROR', []), failure_code: code }),
    });
    const drawer = screen.getByRole('region', { name: '전역 WebSocket 실시간 헬스 모니터' });
    expect(drawer).toHaveTextContent(explanation);
    expect(drawer).toHaveTextContent('‘즉시 갱신’은 상태만 조회합니다');
    expect(drawer).not.toHaveTextContent(code);
    if (code === 'AUTHENTICATION_IP') expect(drawer).toHaveTextContent('허용한 뒤 ‘계좌 연결 재시작’');
  });

  function mountRestart(restart: Reply, read: Reply) {
    const client = Object.assign(fakeClient(never), {
      realtimePrivateRestart: restart,
      realtimeStatus: read,
      historyQueryJobs: never,
      storageMaintenanceUsage: never,
    });
    const pushToast = vi.fn();
    const view = renderShell(<WebsocketWorkspace />, {
      client,
      realtimeStatus: status(feed('READY', []), { ...feed('ERROR', []), failure_code: 'AUTHENTICATION' }),
      pushToast,
    });
    const button = screen.getByRole('button', { name: '계좌 연결 재시작' });
    return { button, pushToast, ...view };
  }

  it('disables duplicate restarts through acknowledgement and connecting, and reports a fresh failure', async () => {
    vi.useFakeTimers();
    const restart = vi.fn(replying({ accepted: true }));
    const read = vi.fn<Reply>()
      .mockResolvedValueOnce(status(feed('READY', []), feed('ERROR', [])))
      .mockResolvedValueOnce({ ...status(feed('READY', []), feed('CONNECTING', [])), observed_at_utc: '2026-12-09T15:00:31Z' })
      .mockResolvedValueOnce({ ...status(feed('READY', []), { ...feed('ERROR', []), failure_code: 'AUTHENTICATION_IP' }), observed_at_utc: '2026-12-09T15:00:32Z' });
    const { button, pushToast } = mountRestart(restart, read);
    await act(async () => { fireEvent.click(button); });
    expect(button).toBeDisabled();
    fireEvent.click(button);
    expect(restart).toHaveBeenCalledTimes(1);
    expect(screen.getByText(/재시작 요청 접수/)).toBeInTheDocument();
    expect(pushToast).not.toHaveBeenCalled();
    await act(async () => { await vi.advanceTimersByTimeAsync(1100); });
    expect(pushToast).toHaveBeenCalledWith('업비트 계좌 인증에 실패했습니다.', 'err');
    expect(screen.getByText(/현재 공인 IP/)).toBeInTheDocument();
    expect(button).toBeEnabled();
  });

  it('requires a fresh READY read before reporting success', async () => {
    const restart = vi.fn(replying({ accepted: true }));
    const read = vi.fn<Reply>()
      .mockResolvedValueOnce(status(feed('READY', []), feed('ERROR', [])))
      .mockResolvedValueOnce({ ...status(feed('READY', []), feed('READY', [])), observed_at_utc: '2026-12-09T15:00:31Z' });
    const { button, pushToast } = mountRestart(restart, read);
    await act(async () => { fireEvent.click(button); });
    expect(read).toHaveBeenCalledTimes(2);
    expect(pushToast).toHaveBeenCalledWith('계좌 연결이 정상입니다.', 'ok');
  });

  it('reports a rejected request without showing confirmation or starting status polling', async () => {
    const restart = vi.fn(replying({ accepted: false }));
    const read = vi.fn(never);
    const { button, pushToast } = mountRestart(restart, read);
    await act(async () => { fireEvent.click(button); });
    expect(pushToast).toHaveBeenCalledWith('계좌 연결 재시작이 거절됐습니다.', 'err');
    expect(button).toBeEnabled();
    expect(read).toHaveBeenCalledTimes(1); // initial workspace read only
  });

  it('aborts a pending connection check when the desktop client goes away', async () => {
    vi.useFakeTimers();
    const restart = vi.fn(replying({ accepted: true }));
    const read = vi.fn((_signal?: AbortSignal) => never());
    const { button, pushToast, unmount } = mountRestart(restart, read);
    await act(async () => { fireEvent.click(button); });
    expect(button).toBeDisabled();
    const signal = read.mock.calls[1]?.[0];
    unmount();
    await act(async () => { await vi.advanceTimersByTimeAsync(20_000); });
    expect(signal?.aborted).toBe(true);
    expect(pushToast).not.toHaveBeenCalled();
  });

  it('ends an unconfirmed restart after timeout without repeating the command or showing stale success', async () => {
    vi.useFakeTimers();
    const restart = vi.fn(replying({ accepted: true }));
    const read = vi.fn<Reply>().mockResolvedValue(status(feed('READY', []), feed('READY', [])));
    const { button, pushToast } = mountRestart(restart, read);
    await act(async () => { fireEvent.click(button); });
    await act(async () => { await vi.advanceTimersByTimeAsync(15_100); });
    expect(button).toBeEnabled();
    expect(restart).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledTimes(1);
    expect(pushToast).toHaveBeenCalledWith(expect.stringContaining('확인하지 못했습니다'), 'warn');
  });

  it('shows private authentication guidance without diagnosing a particular key, IP or permission', () => {
    renderShell(
      <>
        <WebsocketWorkspace />
        <TelemetryFooter />
      </>, {
      client: null,
      realtimeStatus: status(feed('READY', []), { ...feed('ERROR', []), failure_code: 'AUTHENTICATION' }),
    });
    const drawer = screen.getByRole('region', { name: '전역 WebSocket 실시간 헬스 모니터' });
    expect(drawer).toHaveTextContent('계좌 · 인증 실패');
    expect(drawer).toHaveTextContent('Access Key와 Secret Key가 한 쌍인지');
    expect(drawer).toHaveTextContent('허용 IP와 조회 권한');
    expect(drawer).not.toHaveTextContent('AUTHENTICATION');
    expect(screen.getByRole('contentinfo')).toHaveTextContent('계좌 인증 실패 · 주문 반영 지연 가능');
  });

  it.each([
    { state: 'READY', code: 'AUTHENTICATION' },
    { state: 'ERROR', code: 'UNRECOGNIZED_DETAIL' },
    { state: 'ERROR', code: undefined },
  ] as const)('does not infer private authentication failure from other status, history or unknown codes ($state, $code)', ({ state, code }) => {
    renderShell(<WebsocketWorkspace />, {
      client: null,
      realtimeStatus: status(
        { ...feed('ERROR', []), failure_code: 'AUTHENTICATION' },
        { ...feed(state, []), failure_code: code },
      ),
    });
    expect(document.body).not.toHaveTextContent('계좌 인증 실패');
    expect(document.body).not.toHaveTextContent('허용 IP');
    expect(document.body).not.toHaveTextContent('UNRECOGNIZED_DETAIL');
  });

  it('never paints healthy market throughput as a fault because the account feed is down', () => {
    renderShell(<WebsocketWorkspace />, {
      client: null,
      realtimeStatus: status(
        feed('READY', [[900, false], [880, false], [910, false]]),
        feed('RECOVERING', [[0, true], [0, true], [0, true]]),
      ),
    });
    const market = barsOf('시세');
    const account = barsOf('계좌');
    expect(market).toHaveLength(3);
    expect(market.every((bar) => !bar.className.includes('--error'))).toBe(true);
    expect(account).toHaveLength(3);
    expect(account.every((bar) => bar.className.includes('--error'))).toBe(true);
  });

  it('labels the account feed recovering as a connection, not as old candles', () => {
    renderShell(<WebsocketWorkspace />, {
      client: null,
      realtimeStatus: status(feed('READY', [[900, false]]), feed('RECOVERING', [[0, true]])),
    });
    const drawer = screen.getByRole('region', { name: '전역 WebSocket 실시간 헬스 모니터' });
    expect(drawer).toHaveTextContent('계좌 · 연결 복구 중');
    expect(drawer).not.toHaveTextContent('과거 봉');
    expect(drawer).not.toHaveTextContent('RECOVERING');
    expect(drawer).not.toHaveTextContent('READY');
  });

  it('labels the merged fallback as merged when neither feed reports a history', () => {
    renderShell(<WebsocketWorkspace />, {
      client: null,
      realtimeStatus: status(feed('READY', []), feed('READY', [])),
      throughputSeries: [{ atUtc: '2026-12-09T15:00:00Z', eventsPerMin: 5, disconnected: true }],
    });
    expect(screen.getByText('시세·계좌 합산 (연결별 구분 불가)')).toBeInTheDocument();
    const bar = document.querySelector('[title*="건/분"]')!;
    expect(bar.className).not.toContain('--error');
  });
});
