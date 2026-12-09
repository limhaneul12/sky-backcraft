import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import type { PaperOverviewResponse, PaperSessionView } from '@/lib/contracts';
import { accountFeedView } from '@/lib/connection';
import { WorkbenchProvider } from '@/state/workbench';
import { TelemetryFooterAndWsDrawer } from '@/components/TelemetryFooterAndWsDrawer';
import { DailyReviewTab } from './liveops/DailyReviewTab';
import { PaperArenaWorkspace } from './PaperArenaWorkspace';
import { SystemGuardStorageWorkspace } from './SystemGuardStorageWorkspace';

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

function withClient(
  client: unknown,
  workspace: 'paper' | 'system' | 'live',
  node: React.ReactNode,
  queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
) {
  return render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider
        initialClient={client as McpDesktopClient}
        initialTransportMode="TAURI_CONNECTED"
        initialWorkspace={workspace}
        disableAutoBootstrap
      >
        {node}
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const failingFetch = async () => json({ error: 'sqlite busy' }, 500);
const failingClient = () =>
  new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn: failingFetch });

describe('paper session stop is behind the confirmation dialog', () => {
  const session = {
    session_id: 'paper-0001',
    origin_request_id: 'req',
    state: 'RUNNING',
    sequence: 3,
    policy_ref: { policy_id: 'pol', revision_id: 'rev1', definition_digest: 'd' },
    decision_interval: 'MIN_1',
    execution_resolution: 'MIN_1',
    mode: 'SIMULATED',
    created_at: '2026-12-09T15:00:00Z',
    started_at: '2026-12-09T15:00:00Z',
    paused_at: null,
    stopped_at: null,
    last_evaluated_at: null,
    event_count: 0,
    markets: [],
  } as unknown as PaperSessionView;
  const overview = (): PaperOverviewResponse => ({
    active_count: 1,
    stopped_count: 0,
    ws_banner: {
      tone: 'ok',
      pulse: false,
      headline_ko: '시세 수신 중',
      events_last_60s: 12,
      last_received_at_utc: '2026-12-09T15:00:00Z',
      recovery_pages_scanned: null,
      recovery_page_limit: null,
    },
    recent_reconnects: [],
    sessions: [
      {
        session,
        strategy_name: '눌림목',
        rules_summary: '',
        interval_label_ko: '1분',
        state_label_ko: '실행 중',
        state_tone: 'ok',
        market_views: [],
      },
    ],
  });

  it('one click on 종료 asks first, names the outcome and sends nothing until confirmed', async () => {
    const write = vi.fn(async () => ({}));
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:1',
      getToken: () => 'a'.repeat(64),
      fetchPaperOverview: async () => overview(),
      paperSessionWrite: write,
    };
    withClient(client, 'paper', <PaperArenaWorkspace />);
    const stop = await screen.findByRole('button', { name: '종료' });
    fireEvent.click(stop);
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByText('모의투자 세션 종료')).toBeInTheDocument();
    expect(within(dialog).getByRole('button', { name: '세션 1건 종료' })).toBeInTheDocument();
    expect(dialog).toHaveTextContent('다시 시작할 수 없습니다');
    expect(write).not.toHaveBeenCalled();
    // Cancel is focused first, and closing returns focus to the button that opened it.
    expect(within(dialog).getByRole('button', { name: '취소' })).toHaveFocus();
    fireEvent.click(within(dialog).getByRole('button', { name: '취소' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(write).not.toHaveBeenCalled();
    await waitFor(() => expect(screen.getByRole('button', { name: '종료' })).toHaveFocus());

    fireEvent.click(screen.getByRole('button', { name: '종료' }));
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '세션 1건 종료' }));
    await waitFor(() => expect(write).toHaveBeenCalledTimes(1));
  });

  it('a dialog opened from the ⋯ menu returns focus to that menu button when it closes', async () => {
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:1',
      getToken: () => 'a'.repeat(64),
      fetchPaperOverview: async () => overview(),
    };
    withClient(client, 'paper', <PaperArenaWorkspace />);
    await screen.findByRole('button', { name: '종료' });
    const menuButton = screen.getByRole('button', { name: '세션 관리' });
    fireEvent.click(menuButton);
    fireEvent.click(screen.getByRole('menuitem', { name: /세션 삭제/ }));
    const dialog = screen.getByRole('dialog');
    fireEvent.click(within(dialog).getByRole('button', { name: '취소' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    await waitFor(() => expect(menuButton).toHaveFocus());
  });

  it('a failed overview refresh labels the banner as the last value and drops the green receive text', async () => {
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:1',
      getToken: () => 'a'.repeat(64),
      fetchPaperOverview: async () => {
        throw new Error('sqlite busy');
      },
    };
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    queryClient.setQueryData(['paper-sessions', 'http://127.0.0.1:1'], overview());
    withClient(client, 'paper', <PaperArenaWorkspace />, queryClient);
    const feed = await screen.findByTestId('paper-feed-line');
    await waitFor(() => expect(feed).toHaveTextContent('새로 불러오지 못했습니다'));
    expect(feed).toHaveTextContent('마지막 값');
    expect(feed).toHaveTextContent('시세 수신 중');
    expect(feed).not.toHaveTextContent('마지막 수신');
  });
});

describe('failed reads on the system and footer surfaces', () => {
  it('a failed trading-control read is never reported as "Upbit API 미연결"', async () => {
    withClient(failingClient(), 'system', <SystemGuardStorageWorkspace />);
    await waitFor(() => expect(screen.getByText(/Upbit API 상태를 확인하지 못했습니다/)).toBeInTheDocument());
    expect(screen.queryByText(/Upbit API 미연결/)).not.toBeInTheDocument();
  });

  it('a failed backup list says so with retry', async () => {
    withClient(failingClient(), 'system', <SystemGuardStorageWorkspace />);
    await waitFor(() => expect(screen.getByText(/관리 백업 목록 · 불러오지 못했습니다/)).toBeInTheDocument());
  });

  it('the footer says a failed storage or jobs read failed, instead of a dash that looks like no data', async () => {
    withClient(failingClient(), 'live', <TelemetryFooterAndWsDrawer />);
    await waitFor(() => expect(screen.getByTestId('footer-storage-read')).toHaveTextContent('DB 조회 실패'));
    expect(screen.getByTestId('footer-jobs-read')).toHaveTextContent('작업 조회 실패');
  });
});

describe('account feed with no realtime status', () => {
  it('reads unknown as 미확인, not as an idle feed waiting', () => {
    expect(accountFeedView(undefined)).toEqual({ glyph: 'unknown', label: '계좌 상태 미확인' });
    expect(accountFeedView('IDLE').label).toBe('계좌 대기');
  });
});

describe('daily loss baseline read', () => {
  const tab = (over: Partial<React.ComponentProps<typeof DailyReviewTab>>) =>
    withClient(
      failingClient(),
      'live',
      <DailyReviewTab
        mode="LIVE"
        kstDate="2026-12-10"
        onKstDateChange={() => {}}
        baseline={null}
        debrief={null}
        receipt={null}
        {...over}
      />,
    );

  it('a failed baseline read is an error card with retry, not a plain sentence', () => {
    const retry = vi.fn();
    tab({ baselineFailed: true, baselineError: new Error('sqlite busy'), onRetryBaseline: retry });
    expect(screen.getByText(/일일 손실 기준 · 불러오지 못했습니다/)).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: '재조회' }));
    expect(retry).toHaveBeenCalledTimes(1);
  });

  it('a pending baseline read shows the loading state', () => {
    tab({ baselineLoading: true });
    expect(screen.getByRole('status', { name: '일일 손실 기준 조회 중' })).toBeInTheDocument();
  });
});
