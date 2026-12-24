import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import type { PaperOverviewResponse, PaperSessionView, RealtimeStatus } from '@/lib/contracts';
import { accountFeedView } from '@/lib/connection';
import { WorkbenchProvider } from '@/state/workbench';
import { TelemetryFooter } from '@/components/TelemetryFooter';
import { DailyReviewTab } from './liveops/DailyReviewTab';
import { PaperArenaWorkspace } from './PaperArenaWorkspace';
import { SettingsWorkspace } from './settings/SettingsWorkspace';

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

function withClient(
  client: unknown,
  workspace: 'research' | 'settings' | 'activity',
  node: React.ReactNode,
  queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
  realtimeStatus: RealtimeStatus | null = null,
) {
  return render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider
        initialClient={client as McpDesktopClient}
        initialTransportMode="TAURI_CONNECTED"
        initialWorkspace={workspace}
        initialRealtimeStatus={realtimeStatus}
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

describe('paper overview read states', () => {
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
      state: 'READY',
      is_recovering: false,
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
        market_views: [],
      },
    ],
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
    withClient(client, 'research', <PaperArenaWorkspace />, queryClient);
    const feed = await screen.findByTestId('paper-feed-line');
    await waitFor(() => expect(feed).toHaveTextContent('새로 불러오지 못했습니다'));
    expect(feed).toHaveTextContent(/갱신 \d+초 전/);
    expect(feed).toHaveTextContent('실시간 Upbit WebSocket 수신 중');
    expect(feed).not.toHaveTextContent('마지막 수신');
  });

  it('takes the receive age and count from the realtime status, not the older overview read', async () => {
    // The status stream omits a zero count.
    const market = { state: 'READY', last_received_at_utc: new Date(Date.now() - 4_000).toISOString() };
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    withClient(
      { getBaseUrl: () => 'http://127.0.0.1:1', getToken: () => 'a'.repeat(64), fetchPaperOverview: async () => overview() },
      'research',
      <PaperArenaWorkspace />,
      queryClient,
      { market, private: market } as unknown as RealtimeStatus,
    );
    const feed = await screen.findByTestId('paper-feed-line');
    await waitFor(() => expect(feed).toHaveTextContent(/마지막 수신 [45]\.\d초 전 · 최근 1분 0건/));
  });
});

describe('failed reads on the system and footer surfaces', () => {
  it('a failed trading-control read is never reported as "Upbit API 미연결"', async () => {
    withClient(failingClient(), 'settings', <SettingsWorkspace />);
    await waitFor(() => expect(screen.getByText(/Upbit API 상태를 확인하지 못했습니다/)).toBeInTheDocument());
    expect(screen.queryByText(/Upbit API 미연결/)).not.toBeInTheDocument();
  });

  it('a failed backup list says so with retry', async () => {
    withClient(failingClient(), 'settings', <SettingsWorkspace />);
    await waitFor(() => expect(screen.getByText(/관리 백업 목록 · 불러오지 못했습니다/)).toBeInTheDocument());
  });

  it('the footer says a failed storage or jobs read failed, instead of a dash that looks like no data', async () => {
    withClient(failingClient(), 'activity', <TelemetryFooter />);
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
      'activity',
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
