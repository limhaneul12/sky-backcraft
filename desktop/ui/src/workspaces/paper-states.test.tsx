import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import { useWorkbench, WorkbenchProvider } from '@/state/workbench';
import type { PaperSessionView } from '@/lib/contracts';
import { PaperArenaWorkspace } from './PaperArenaWorkspace';
import { StrategyBacktestWorkspace } from './StrategyBacktestWorkspace';
import { SettingsWorkspace } from './settings/SettingsWorkspace';

function PaperNotices() {
  const { toasts } = useWorkbench();
  return <>{toasts.map((toast) => <output key={toast.id}>{toast.message}</output>)}</>;
}

function renderPaper(fetchFn: typeof fetch) {
  const client = new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
  return render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="research" disableAutoBootstrap>
        <PaperArenaWorkspace />
        <PaperNotices />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

function renderRecovery(cause: PaperSessionView['recovery_cause']) {
  const requests: string[] = [];
  const session = {
    session_id: 'paper-gap-1', sequence: 8, state: 'RECOVERY_REQUIRED', mode: 'SIMULATED', recovery_cause: cause,
    policy_ref: { policy_id: 'p', revision_id: 'v1' }, started_at: '2026-12-12T01:00:00Z',
    markets: [], last_evaluated_at: null,
  };
  renderPaper(async (url, init) => {
    requests.push(`${init?.method ?? 'GET'} ${String(url)}`);
    if (String(url).endsWith('/desktop/ui/paper-overview')) {
      return json({
        sessions: [{ session, market_views: [], strategy_name: '모의 전략', rules_summary: '' }],
        active_count: 1, stopped_count: 0, recent_reconnects: [],
        ws_banner: { state: 'IDLE', is_recovering: false, events_last_60s: 0, last_received_at_utc: null, recovery_pages_scanned: null, recovery_page_limit: null },
      });
    }
    return json({}, 404);
  });
  return requests;
}

describe('Paper session recovery', () => {
  it.each([
    ['FEED_GAP', /지난 구간에 모의 주문을 만들지 않습니다/, true],
    ['PROVIDER_GAP', /직접 재개할 수 없습니다/, false],
    [null, /직접 재개할 수 없습니다/, false],
  ] as const)('explains %s and offers resume only where the server takes it', async (cause, hint, resumable) => {
    const requests = renderRecovery(cause);
    expect(await screen.findByText(hint)).toBeInTheDocument();
    const resume = screen.getByRole<HTMLButtonElement>('button', { name: '세션 재개…' });
    expect(resume.disabled).toBe(!resumable);
    expect(screen.getByRole('button', { name: '세션 종료…' })).toBeEnabled();
    await waitFor(() => expect(requests.some((r) => r.includes('/desktop/ui/session-chart'))).toBe(true));
    expect(requests.filter((r) => r.startsWith('POST') && !r.includes('/desktop/ui/'))).toEqual([]);
  });
});

describe('Paper session chart', () => {
  const overview = {
    sessions: [{
      session: { session_id: 'paper-1', sequence: 1, state: 'STOPPED', mode: 'SIMULATED', policy_ref: { policy_id: 'p', revision_id: 'v1' }, started_at: '2026-12-12T01:00:00Z', markets: [], last_evaluated_at: null },
      market_views: [], strategy_name: '모의 전략', rules_summary: '',
    }],
    active_count: 0, stopped_count: 1, recent_reconnects: [],
    ws_banner: { state: 'IDLE', is_recovering: false, events_last_60s: 0, last_received_at_utc: null, recovery_pages_scanned: null, recovery_page_limit: null },
  };
  const chartBody = { kind: 'PAPER', session_id: 'paper-1', market: 'KRW-BTC', interval: 'MIN_1', candles: [], markers: [], candles_note_ko: '이 세션의 캔들 기록이 없습니다.', as_of_utc: '2026-12-12T02:00:00Z' };

  it.each([
    ['a server note', () => json(chartBody), /이 세션의 캔들 기록이 없습니다/],
    ['a missing read', () => json({ error: 'not found' }, 404), /차트 데이터를 불러오지 못했습니다/],
  ])('shows an empty state for %s, never a blank chart', async (_name, reply, text) => {
    renderPaper(async (url) => {
      if (String(url).endsWith('/desktop/ui/paper-overview')) return json(overview);
      return String(url).endsWith('/desktop/ui/session-chart') ? reply() : json({}, 404);
    });
    expect(await screen.findByText(text)).toBeInTheDocument();
  });
});

describe('Paper session handed over from 홈', () => {
  function Handover() {
    const { setFocusedSessionId } = useWorkbench();
    return <button type="button" onClick={() => setFocusedSessionId('paper-2')}>handover</button>;
  }

  it('opens the chart of the session it was given, not the first one', async () => {
    const charted: string[] = [];
    const session = (id: string) => ({
      session: { session_id: id, sequence: 1, state: 'STOPPED', mode: 'SIMULATED', policy_ref: { policy_id: 'p', revision_id: 'v1' }, started_at: '2026-12-12T01:00:00Z', markets: [], last_evaluated_at: null },
      market_views: [], strategy_name: '모의 전략', rules_summary: '',
    });
    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64),
      fetchFn: async (url, init) => {
        if (String(url).endsWith('/desktop/ui/paper-overview')) {
          return json({
            sessions: [session('paper-1'), session('paper-2')], active_count: 0, stopped_count: 2, recent_reconnects: [],
            ws_banner: { state: 'IDLE', is_recovering: false, events_last_60s: 0, last_received_at_utc: null, recovery_pages_scanned: null, recovery_page_limit: null },
          });
        }
        if (String(url).endsWith('/desktop/ui/session-chart')) {
          const id = (JSON.parse(String(init?.body)) as { session_id: string }).session_id;
          charted.push(id);
          return json({ kind: 'PAPER', session_id: id, market: 'KRW-BTC', interval: 'MIN_1', candles: [], markers: [], candles_note_ko: null, as_of_utc: '2026-12-12T02:00:00Z' });
        }
        return json({}, 404);
      },
    });
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="research" disableAutoBootstrap>
          <Handover />
          <PaperArenaWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(charted).toContain('paper-1'));
    fireEvent.click(screen.getByText('handover'));
    await waitFor(() => expect(charted).toContain('paper-2'));
  });
});

describe('PaperArenaWorkspace read states', () => {
  it('a failed overview says so with retry; it never sits on "조회 중" and never says no sessions', async () => {
    let calls = 0;
    renderPaper(async () => {
      calls += 1;
      return json({ error: 'sqlite busy' }, 500);
    });
    await waitFor(() => expect(screen.getAllByRole('alert').length).toBeGreaterThan(0));
    expect(screen.queryByText(/조회 중/)).not.toBeInTheDocument();
    expect(screen.getByTestId('paper-feed-line')).toHaveTextContent('시세 연결 상태를 확인하지 못했습니다');
    expect(screen.queryByText('실행 중인 실시간 모의투자가 없습니다')).not.toBeInTheDocument();
    expect(screen.queryByText('모의투자 세션 없음')).not.toBeInTheDocument();
    const before = calls;
    fireEvent.click(screen.getAllByRole('button', { name: '재조회' })[0]!);
    await waitFor(() => expect(calls).toBeGreaterThan(before));
  });

  it('shows skeletons while the first read is pending, and no destructive menu without data', () => {
    const hang = new Promise<Response>(() => {});
    renderPaper(() => hang);
    expect(screen.getAllByRole('status', { name: /조회 중/ }).length).toBeGreaterThan(0);
    // PAPER is always marked as simulated, never confusable with LIVE.
    expect(screen.getByText(/VIRTUAL \/ SIMULATED · 실주문 없음/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: '세션 목록 정리' })).not.toBeInTheDocument();
  });
});

describe('StrategyBacktestWorkspace read states', () => {
  it('failed policy and run reads say so with retry and never read as an empty registry', async () => {
    const client = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49999',
      token: 'a'.repeat(64),
      fetchFn: async () => json({ error: 'sqlite busy' }, 500),
    });
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="research" disableAutoBootstrap>
          <StrategyBacktestWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(screen.getAllByTestId('query-error').length).toBe(2));
    expect(screen.getByText(/전략 목록 · 불러오지 못했습니다/)).toBeInTheDocument();
    expect(screen.getByText(/백테스트 목록 · 불러오지 못했습니다/)).toBeInTheDocument();
    expect(screen.queryByText(/등록된 전략이 없습니다/)).not.toBeInTheDocument();
    expect(screen.queryByText(/완료된 백테스트 결과가 아직 없습니다/)).not.toBeInTheDocument();
    // Counts are unknown, not zero: the header claims neither 0건 nor 기록 없음.
    expect(screen.queryByText(/0건/)).not.toBeInTheDocument();
    expect(screen.queryByText('백테스트 기록 없음')).not.toBeInTheDocument();
    expect(screen.getByText('백테스트 건수 확인 못 함')).toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: '재조회' }).length).toBe(2);
  });
});

describe('SettingsWorkspace read states and confirmations', () => {
  function renderSystem(fetchFn: typeof fetch) {
    const client = new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
    return render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="settings" disableAutoBootstrap>
          <SettingsWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
  }

  it('a failed datasets read says so with retry and never claims counts are zero', async () => {
    renderSystem(async () => json({ error: 'sqlite busy' }, 500));
    await waitFor(() => expect(screen.getByText(/데이터셋 목록 · 불러오지 못했습니다/)).toBeInTheDocument());
    expect(screen.queryByText(/깨끗함/)).not.toBeInTheDocument();
    // Counts are unknown, not zero.
    expect(screen.getByText('전체 — · 미참조 —')).toBeInTheDocument();
    expect(screen.getByText(/정기 수집 스케줄 \(—\)/)).toBeInTheDocument();
  });

  it('every irreversible action asks first, naming the outcome, and does not send until confirmed', async () => {
    const writes: string[] = [];
    renderSystem(async (input, init) => {
      const url = String(input);
      if (init?.method === 'POST' && /storage-prune|resource-delete/.test(url)) writes.push(url);
      return json({ error: 'unavailable' }, 500);
    });
    fireEvent.click(screen.getByRole('button', { name: /SQLite 일괄 정리/ }));
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText('SQLite 일괄 정리와 물리 압축(VACUUM)')).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: '일괄 정리 + VACUUM 실행' })).toBeInTheDocument();
    expect(within(dialog).getByText(/개수를 확인하지 못했습니다|—/)).toBeInTheDocument();
    fireEvent.click(within(dialog).getByRole('button', { name: '취소' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(writes).toEqual([]);
  });
});
