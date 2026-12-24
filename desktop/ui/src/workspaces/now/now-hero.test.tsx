import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { focusManager, QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import type { AutomationSessionView, PortfolioModeOverview, PortfolioOverview } from '@/lib/contracts';
import { WorkbenchProvider, useWorkbench } from '@/state/workbench';
import { NowHero, type LiveHeroData } from './NowHero';
import { NowWorkspace } from './NowWorkspace';

const metric = { value: null, unit: 'RATIO', unavailable_reason: 'NO_CLOSED_EPISODES' };
const book = (over: Partial<PortfolioModeOverview> = {}): PortfolioModeOverview => ({
  sessions_total: 0,
  sessions_running: 0,
  sessions_paused: 0,
  sessions_needing_attention: 0,
  pnl: { realized_krw: null, unrealized_krw: null, total_krw: null, unavailable_reason: null },
  trades: {
    closed: 0,
    wins: 0,
    losses: 0,
    breakeven: 0,
    win_rate_ratio: metric,
    profit_factor: metric,
    payoff_ratio: metric,
    expectancy_krw: metric,
  },
  ...over,
});

function renderHero(live: PortfolioModeOverview, data: LiveHeroData, waveform?: (body: { book?: string }) => Promise<unknown>) {
  const overview: PortfolioOverview = {
    as_of_utc: '2026-12-16T06:00:00Z',
    live,
    paper: book(),
    partial: false,
    roster_truncated: false,
    notes: [],
  };
  const client = {
    getBaseUrl: () => 'http://127.0.0.1:1',
    getToken: () => 'a'.repeat(64),
    portfolioOverview: async () => overview,
    fetchPnlWaveform: waveform ?? (async () => ({ book: 'PAPER', bucket_minutes: 5, days: [], session_count: 0, latest_equity_krw: null, note_ko: null, as_of_utc: overview.as_of_utc })),
  } as unknown as McpDesktopClient;
  const Where = () => <output data-testid="where">{useWorkbench().workspace}</output>;
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="now" disableAutoBootstrap>
        <NowHero live={data} />
        <Where />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const noLive: LiveHeroData = { sessions: [], fills: [], fillsOf: null };

const live = (id: string, state: AutomationSessionView['state'], market: string, created: string, fills = 0) =>
  ({ session_id: id, state, market, decision_interval: 'm1', created_at_utc: created, fill_count: fills, mode: 'LIVE' }) as unknown as AutomationSessionView;

describe('홈 money area: one section per mode', () => {
  it('says plainly that no live session exists and names each mode with its own link', async () => {
    renderHero(book(), noLive);
    const section = await screen.findByRole('region', { name: '실거래 현황' });
    expect(within(section).getByText('LIVE · 실계좌')).toBeInTheDocument();
    expect(section).toHaveTextContent('실거래 세션이 없습니다');
    expect(within(section).queryByRole('table')).toBeNull();
    // The live section comes first, then the paper one.
    const paper = screen.getByRole('region', { name: '모의투자 손익' });
    expect(section.compareDocumentPosition(paper) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    fireEvent.click(screen.getByRole('button', { name: '실거래에서 보기' }));
    await waitFor(() => expect(screen.getByTestId('where')).toHaveTextContent('activity'));
    fireEvent.click(screen.getByRole('button', { name: '모의투자에서 보기' }));
    await waitFor(() => expect(screen.getByTestId('where')).toHaveTextContent('paper'));
  });

  it('does not call an unread roster empty', async () => {
    renderHero(book(), { ...noLive, sessions: null });
    const section = await screen.findByRole('region', { name: '실거래 현황' });
    expect(within(section).getByRole('status', { name: '실거래 세션 목록 조회 중' })).toBeInTheDocument();
    expect(section).not.toHaveTextContent('실거래 세션이 없습니다');
  });

  it('lists sessions that need a look first, then running ones, and only counts the ended', async () => {
    const ended = ['a', 'b', 'c'].map((n, i) => live(`old-${n}`, 'STOPPED', `KRW-E${n}`, `2026-12-1${i + 1}T00:00:00Z`));
    renderHero(book({ sessions_total: 6, sessions_running: 1 }), {
      ...noLive,
      sessions: [
        ...ended,
        live('run-1', 'RUNNING', 'KRW-BTC', '2026-12-10T00:00:00Z', 2),
        live('bad-1', 'FAULTED', 'KRW-ADA', '2026-12-09T00:00:00Z'),
        live('odd-1', 'X7_NEW_STATE' as AutomationSessionView['state'], 'KRW-DOGE', '2026-12-08T00:00:00Z'),
      ],
      strategyNames: new Map([['run-1', 'S3 RSI 눌림목']]),
    });
    const table = await screen.findByRole('table', { name: '실거래 세션' });
    const names = within(table).getAllByRole('button').map((button) => button.textContent);
    // Faulted and unrecognised first (newest first), then the running one; the ended are not rows.
    expect(names.map((n) => n?.split(' ')[0])).toEqual(['KRW-ADA', 'KRW-DOGE', 'KRW-BTC']);
    expect(within(table).queryByText(/KRW-Ea/)).toBeNull();
    expect(within(table).getByRole('rowgroup', { name: '확인 필요' })).toHaveTextContent('장애로 멈췄습니다');
    expect(within(table).getByText('S3 RSI 눌림목')).toBeInTheDocument();

    const section = screen.getByRole('region', { name: '실거래 현황' });
    expect(section).toHaveTextContent('종료된 세션 3개는 실거래에서 봅니다');
    expect(section).not.toHaveTextContent('서버가 아직 제공하지 않습니다');
    expect(section).not.toHaveTextContent('오늘 손익');
    expect(section).not.toHaveTextContent('₩0');

    fireEvent.click(within(table).getByRole('button', { name: /KRW-BTC/ }));
    await waitFor(() => expect(screen.getByTestId('where')).toHaveTextContent('activity'));
  });

  it('shows a failed waveform read as failed, never as an empty record', async () => {
    renderHero(book(), noLive, async () => {
      throw new Error('Desktop API /desktop/ui/pnl failed (503)');
    });
    const paper = await screen.findByRole('region', { name: '모의투자 손익' });
    await waitFor(() => expect(within(paper).getByTestId('query-error')).toHaveTextContent('모의 손익 곡선 · 불러오지 못했습니다'));
    for (const empty of ['오늘 기록이 아직 없습니다', '체결이 없습니다', '아직 손익 기록이 없습니다', '모의 기록이 아직 없습니다']) {
      expect(paper).not.toHaveTextContent(empty);
    }
  });

  it('shows an unavailable live curve as unconfirmed, with the server reason: no chart and no zero', async () => {
    const note = '체결 원장 일부가 아직 정산되지 않았습니다';
    renderHero(
      book(),
      { ...noLive, sessions: [live('run-1', 'RUNNING', 'KRW-BTC', '2026-12-10T00:00:00Z')] },
      async ({ book: which }) =>
        which === 'LIVE'
          ? { book: 'LIVE', bucket_minutes: 5, days: [], session_count: 0, latest_equity_krw: null, note_ko: note, unavailable: true, as_of_utc: '2026-12-16T06:00:00Z' }
          : { book: 'PAPER', bucket_minutes: 5, days: [], session_count: 0, latest_equity_krw: null, note_ko: null, as_of_utc: '2026-12-16T06:00:00Z' },
    );
    const curve = await screen.findByTestId('live-curve-unavailable');
    expect(curve).toHaveTextContent('확인하지 못했습니다');
    expect(curve).toHaveTextContent(note);
    const panel = screen.getByTestId('live-curve');
    expect(panel).toHaveTextContent('실현 손익만 · 보유 중 평가 변동 제외');
    expect(within(panel).queryByTestId('pnl-waveform')).toBeNull();
    expect(panel).not.toHaveTextContent('₩0');
    expect(panel).not.toHaveTextContent('기록이 아직 없습니다');
  });

  afterEach(() => vi.useRealTimers());

  it('does not call yesterday 오늘 when a refetch fails after KST midnight', async () => {
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-12-16T14:00:00Z')); // 23:00 KST, 12-16
    let calls = 0;
    renderHero(book(), noLive, async () => {
      calls += 1;
      if (calls > 1) throw new Error('Desktop API failed (503)');
      return {
        book: 'PAPER', bucket_minutes: 5, session_count: 1, latest_equity_krw: null, note_ko: null, as_of_utc: '2026-12-16T14:00:00Z',
        days: [{ day_kst: '2026-12-16', pnl_krw: '86', points: [{ minute: 0, pnl_krw: '86' }], fills: [] }],
      };
    });
    await waitFor(() => expect(screen.getByTestId('now-figure')).toHaveTextContent('86'));
    vi.setSystemTime(new Date('2026-12-16T16:00:00Z')); // 01:00 KST, 12-17
    focusManager.setFocused(false);
    focusManager.setFocused(true);
    await waitFor(() => expect(screen.getByText(/새로 읽지 못했습니다 · 갱신한 지/)).toBeInTheDocument(), { timeout: 4000 });
    // The held answer has no entry for the real today: no figure, and no claim about today either way.
    await waitFor(() => expect(screen.getByTestId('now-figure')).toHaveTextContent('—'), { timeout: 4000 });
    expect(screen.getByTestId('now-figure')).not.toHaveTextContent('86');
    expect(screen.getByRole('region', { name: '모의투자 손익' })).not.toHaveTextContent('오늘 기록이 아직 없습니다');
  });
});

describe('홈: stale account sources', () => {
  it('names the price feed and quotes its age when only it is stale', async () => {
    const at = (secondsAgo: number) => new Date(Date.now() - secondsAgo * 1000).toISOString();
    const session = live('run-1', 'RUNNING', 'KRW-BTC', at(3600));
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:1',
      getToken: () => 'a'.repeat(64),
      automationSessionList: async () => ({ items: [session], returned_count: 1, total_count: 1 }),
      fetchLiveOpsBundle: async () => ({
        roster: [],
        fills: [],
        live_status: null,
        active_session: {
          session_id: 'run-1',
          account_risk: {
            balance: { freshness: 'FRESH', received_at_utc: at(2) },
            feed: { freshness: 'STALE', received_at_utc: at(630) },
          },
        },
      }),
    } as unknown as McpDesktopClient;
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="now" disableAutoBootstrap>
          <NowWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    await waitFor(() => expect(screen.getByTestId('now-mode')).toHaveTextContent('시세를 갱신한 지 10분'));
    expect(screen.getByTestId('now-mode')).not.toHaveTextContent('계좌 잔고를');
  });
});
