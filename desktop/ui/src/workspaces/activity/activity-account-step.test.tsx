import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import { liveStatus, nextAction } from '@/fixtures/liveStatus';
import { WorkbenchProvider, useWorkbench } from '@/state/workbench';
import { ActivityWorkspace } from './ActivityWorkspace';

// The chart, timeline, orders and readiness table have their own tests; this one is about the band.
vi.mock('./SessionChartPanel', () => ({ SessionChartPanel: () => null }));
vi.mock('./ActivityTimeline', () => ({ ActivityTimeline: () => null }));
vi.mock('../liveops/OrdersTab', () => ({ OrdersTab: () => null }));
vi.mock('../liveops/LiveDetailsDisclosure', () => ({ LiveDetailsDisclosure: () => null }));

const session = {
  session_id: 'live-btc-h1-01',
  mode: 'LIVE',
  state: 'RUNNING',
  market: 'KRW-BTC',
  decision_interval: 'h1',
  created_at_utc: '2026-12-08T00:00:00Z',
  fill_count: 2,
  unresolved_order_count: 0,
  risk: {},
};

function renderActivity(next: ReturnType<typeof nextAction>, sessionList?: () => Promise<unknown>) {
  const fetchLiveOpsBundle = vi.fn(async () => ({
    server_kst_date: '2026-12-08',
    roster: [{ session, strategy_name: 'S3 RSI 눌림목' }],
    active_session: session,
    active_strategy_name: 'S3 RSI 눌림목',
    live_status: liveStatus({ state: 'NEEDS_ATTENTION', next_action: next }),
    gate_model: null,
    live_order_control: null,
    decisions: [],
    orders: [],
    fills: [],
  }));
  const client = {
    getBaseUrl: () => 'http://127.0.0.1:1',
    getToken: () => 'a'.repeat(64),
    automationSessionList: sessionList ?? (async () => ({ items: [session], returned_count: 1, total_count: 1 })),
    fetchLiveOpsBundle,
    realtimePrivateRestart,
  } as unknown as McpDesktopClient;
  const Where = () => <output data-testid="where">{useWorkbench().workspace}</output>;
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="activity" disableAutoBootstrap>
        <ActivityWorkspace />
        <Where />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  return fetchLiveOpsBundle;
}
const realtimePrivateRestart = vi.fn();

describe('실거래: steps that are done on 계좌', () => {
  it.each([
    ['ACK', '입금 인정…', '계좌에서 확인하고 인정'],
    ['RELEASE', '보유 기록 해제', '계좌에서 해제'],
    ['REFRESH', '새로 불러온 뒤 인정', '계좌에서 새로 불러온 뒤 인정'],
  ] as const)('%s opens 계좌 instead of a button that can never enable', async (id, serverLabel, shown) => {
    const fetchBundle = renderActivity(nextAction({ id, label_ko: serverLabel, enabled: true, who: 'OWNER_DESKTOP' }));
    const button = await screen.findByTestId('band-primary');
    expect(button).toHaveTextContent(shown);
    expect(button).toBeEnabled();
    expect(screen.getByTestId('band-primary-reason')).toHaveTextContent('계좌 화면에서 합니다');
    const reads = fetchBundle.mock.calls.length;

    fireEvent.click(button);
    await waitFor(() => expect(screen.getByTestId('where')).toHaveTextContent('account'));
    expect(fetchBundle.mock.calls.length).toBe(reads); // it moved on; it did not refetch this screen
  });

  it('keeps the step disabled with the server reason when the server has not opened it', async () => {
    renderActivity(nextAction({ id: 'ACK', label_ko: '입금 인정…', enabled: false, disabled_reason_ko: '지금은 인정할 수 없습니다', who: 'OWNER_DESKTOP' }));
    const button = await screen.findByTestId('band-primary');
    expect(button).toHaveTextContent('계좌에서 확인하고 인정');
    expect(button).toBeDisabled();
  });

  it('keeps a plain REFRESH as a refetch of this screen', async () => {
    const fetchBundle = renderActivity(nextAction({ id: 'REFRESH', label_ko: '새로고침', enabled: true, who: 'OWNER_DESKTOP' }));
    const button = await screen.findByTestId('band-primary');
    expect(button).toHaveTextContent('새로고침');
    const reads = fetchBundle.mock.calls.length;
    fireEvent.click(button);
    await waitFor(() => expect(fetchBundle.mock.calls.length).toBeGreaterThan(reads));
    expect(screen.getByTestId('where')).toHaveTextContent('activity');
  });
});

describe('실거래: the account feed restart step', () => {
  it('opens 웹소켓, where the restart lives, and sends nothing itself', async () => {
    renderActivity(nextAction({ id: 'RESTART_ACCOUNT_FEED', label_ko: '계좌 연결 다시 시작 (데스크톱)', enabled: true, who: 'OWNER_DESKTOP' }));
    fireEvent.click(await screen.findByRole('button', { name: '계좌 연결 다시 시작 (데스크톱)' }));
    await waitFor(() => expect(screen.getByTestId('where')).toHaveTextContent('connection'));
    expect(realtimePrivateRestart).not.toHaveBeenCalled();
  });
});

describe('실거래: a session list that was not read is not an empty one', () => {
  it('shows the failure with a retry, never "no sessions" beside it', async () => {
    renderActivity(nextAction({ who: 'AI' }), () => Promise.reject(new Error('sqlite busy')));
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent('불러오지 못했습니다'));
    expect(screen.queryByText('실거래 세션 없음')).toBeNull();
    expect(screen.getByRole('button', { name: '재조회' })).toBeInTheDocument();
  });

  it('shows the loading state while the first read is pending, not the empty copy', () => {
    renderActivity(nextAction({ who: 'AI' }), () => new Promise(() => {}));
    expect(screen.getByRole('status', { name: /조회 중/ })).toBeInTheDocument();
    expect(screen.queryByText('실거래 세션 없음')).toBeNull();
  });
});
