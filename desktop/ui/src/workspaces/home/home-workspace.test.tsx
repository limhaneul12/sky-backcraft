import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import type { McpDesktopClient } from '@/lib/api';
import type { PortfolioModeOverview, PortfolioOverview } from '@/lib/contracts';
import { WorkbenchProvider } from '@/state/workbench';
import { PortfolioBooks } from './PortfolioBooks';

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));
vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

const metric = (value: string | null, unit = 'RATIO', reason: string | null = null) => ({
  value,
  unit,
  unavailable_reason: reason,
});

/** 1 win of +5,000,000 and 100 losses of -30,000 each. */
const exampleMode: PortfolioModeOverview = {
  sessions_total: 3,
  sessions_running: 2,
  sessions_paused: 1,
  sessions_needing_attention: 0,
  pnl: { realized_krw: '2000000', unrealized_krw: '-15000', total_krw: '1985000', unavailable_reason: null },
  trades: {
    closed: 101,
    wins: 1,
    losses: 100,
    breakeven: 0,
    win_rate_ratio: metric('0.00990099'),
    gross_profit_krw: '5000000',
    gross_loss_krw: '3000000',
    net_realized_krw: '2000000',
    profit_factor: metric('1.66666667'),
    payoff_ratio: metric('166.66666667'),
    expectancy_krw: metric('19801.98', 'KRW'),
    unavailable_reason: null,
  },
};

/** Nothing closed yet, and P&L the server could not compute. */
const unknownMode: PortfolioModeOverview = {
  sessions_total: 1,
  sessions_running: 1,
  sessions_paused: 0,
  sessions_needing_attention: 1,
  pnl: {
    realized_krw: null,
    unrealized_krw: null,
    total_krw: null,
    unavailable_reason:
      'realized_krw: PAPER_FEES_NOT_ALLOCATED_TO_OPEN_POSITION; unrealized_krw: PAPER_FEES_NOT_ALLOCATED_TO_OPEN_POSITION; total_krw: PAPER_MARK_UNAVAILABLE',
  },
  trades: {
    closed: 0,
    wins: 0,
    losses: 0,
    breakeven: 0,
    win_rate_ratio: metric(null, 'RATIO', 'NO_CLOSED_EPISODES'),
    gross_profit_krw: null,
    gross_loss_krw: null,
    net_realized_krw: null,
    profit_factor: metric(null, 'RATIO', 'NO_CLOSED_EPISODES'),
    payoff_ratio: metric(null, 'RATIO', 'NO_CLOSED_EPISODES'),
    expectancy_krw: metric(null, 'KRW', 'NO_CLOSED_EPISODES'),
    unavailable_reason: null,
  },
};

/** Two closed trades, but the amounts and ratios did not come through. */
const partialTrades: PortfolioModeOverview = {
  ...unknownMode,
  pnl: { realized_krw: '100', unrealized_krw: '0', total_krw: '100', unavailable_reason: null },
  trades: {
    ...unknownMode.trades,
    closed: 2,
    wins: 1,
    losses: 1,
    win_rate_ratio: metric('0.5'),
    profit_factor: metric(null, 'RATIO', 'NO_LOSING_EPISODES'),
  },
};

const otherBook: PortfolioModeOverview = {
  ...exampleMode,
  pnl: { realized_krw: '700000', unrealized_krw: '0', total_krw: '700000', unavailable_reason: null },
};

function renderHome(overview: PortfolioOverview | Error) {
  const client = {
    getBaseUrl: () => 'http://127.0.0.1:1',
    portfolioOverview: () => (overview instanceof Error ? Promise.reject(overview) : Promise.resolve(overview)),
  } as unknown as McpDesktopClient;
  overrides.current = { client, balanceMasked: false };
  return render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkbenchProvider disableAutoBootstrap>
        <PortfolioBooks />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const overview = (live: PortfolioModeOverview, paper: PortfolioModeOverview, extra: Partial<PortfolioOverview> = {}) => ({
  as_of_utc: '2026-12-16T06:00:00Z',
  live,
  paper,
  partial: false,
  roster_truncated: false,
  notes: [],
  ...extra,
});

describe('홈 dashboard', () => {
  it('reads one win and 100 losses as a thin count share but a larger money share', async () => {
    renderHome(overview(exampleMode, unknownMode));
    const live = await screen.findByRole('region', { name: '실투자' });
    expect(within(live).getByRole('img', { name: /횟수 기준.*101건 중 이김 1건 1\.0%, 짐 100건 99\.0%, 본전 0건 0\.0%/ })).toBeInTheDocument();
    expect(within(live).getByRole('img', { name: /금액 기준. 총이익 ₩5,000,000 62\.5%, 총손실 ₩3,000,000 37\.5%/ })).toBeInTheDocument();
    expect(within(live).getByRole('img', { name: /손익비 1\.67, 1\.5 초과/ })).toBeInTheDocument();
    expect(within(live).getByTestId('takeaway')).toHaveTextContent('이긴 횟수는 적지만 번 금액이 잃은 금액보다 큽니다');
    expect(live).toHaveTextContent('0.99%');
    expect(live).toHaveTextContent('166.67');
    expect(live).toHaveTextContent('청산된 거래 101건');
    expect(live).toHaveTextContent('↑+₩2,000,000');
    expect(live).toHaveTextContent('↓−₩15,000');
    expect(within(live).queryByText('표본이 적어 참고용')).toBeNull();
    expect(screen.getByText(/1승 \+500만원, 100패 −300만원/)).toBeInTheDocument();
  });

  it('shows an empty book and unknown P&L as such, never as zero or an empty bar', async () => {
    renderHome(overview(exampleMode, unknownMode));
    const paper = await screen.findByRole('region', { name: '모의투자' });
    expect(within(paper).getByTestId('trades-empty')).toHaveTextContent('아직 청산된 거래가 없습니다');
    expect(within(paper).getAllByText('산출 불가')).toHaveLength(3);
    expect(paper).toHaveTextContent('열린 포지션에는 수수료를 나누지 않아');
    expect(paper).toHaveTextContent('열린 포지션의 현재가를 읽지 못해');
    expect(paper).not.toHaveTextContent('₩0');
    expect(paper).not.toHaveTextContent('0.0%');
    expect(paper).not.toHaveTextContent('PAPER_');
    expect(within(paper).queryByTestId('count-bar')).toBeNull();
    expect(within(paper).queryByTestId('money-bar')).toBeNull();
    expect(within(paper).queryByTestId('takeaway')).toBeNull();
  });

  it('draws what it has and marks the rest unavailable, with a small-sample caution', async () => {
    renderHome(overview(exampleMode, partialTrades));
    const paper = await screen.findByRole('region', { name: '모의투자' });
    expect(within(paper).getByTestId('count-bar')).toBeInTheDocument();
    expect(within(paper).queryByTestId('money-bar')).toBeNull();
    expect(within(paper).queryByTestId('takeaway')).toBeNull();
    expect(within(paper).queryByTestId('profit-factor-bullet')).toBeNull();
    expect(paper).toHaveTextContent('잃은 거래가 없어 나눌 수 없습니다');
    expect(within(paper).getByText('표본이 적어 참고용')).toBeInTheDocument();
    expect(paper).toHaveTextContent('청산 2건 기준');
  });

  it('does not call a failed trade fold empty', async () => {
    const failed: PortfolioModeOverview = {
      ...unknownMode,
      trades: { ...unknownMode.trades, unavailable_reason: 'NO_SESSION_TRADE_RESULTS_AVAILABLE' },
    };
    renderHome(overview(exampleMode, failed));
    const paper = await screen.findByRole('region', { name: '모의투자' });
    expect(within(paper).getByTestId('trades-unavailable')).toHaveTextContent('거래 통계를 계산하지 못했습니다');
    expect(within(paper).queryByTestId('trades-empty')).toBeNull();
    expect(paper).not.toHaveTextContent('청산된 거래 0건');
  });

  it('keeps LIVE and PAPER as separate books and never sums them', async () => {
    renderHome(overview(exampleMode, otherBook));
    const live = await screen.findByRole('region', { name: '실투자' });
    const paper = screen.getByRole('region', { name: '모의투자' });
    expect(live).toHaveTextContent('₩2,000,000');
    expect(paper).toHaveTextContent('₩700,000');
    expect(live).not.toHaveTextContent('₩700,000');
    expect(document.body).not.toHaveTextContent('₩2,700,000');
    expect(live).toHaveAttribute('data-testid', 'book-primary');
  });

  it('lists the notes in Korean and keeps the server English under 자세히', async () => {
    const english = 'PARTIAL: 3 session(s) excluded from trade statistics (LIVE 2, PAPER 1); totals and ratios cover the remaining sessions only.';
    const gap = 'LIVE sessions excluded from trade statistics: REVIEW_CAPACITY_BUSY:2.';
    const unknown = 'A brand new server remark';
    renderHome(overview(exampleMode, exampleMode, { partial: true, roster_truncated: true, notes: [english, gap, unknown] }));
    const notice = await screen.findByTestId('overview-partial-notice');
    expect(notice).toHaveTextContent('집계에서 빠진 것');
    expect(notice).toHaveTextContent('일부 세션 3개(실투자 2, 모의투자 1)가 거래 통계에서 빠졌습니다');
    expect(notice).toHaveTextContent('실투자 세션 2개가 거래 통계에서 빠졌습니다. 다른 계산이 진행 중이라');
    expect(notice).toHaveTextContent('세션이 많아 읽는 범위를 넘었습니다');
    expect(notice).toHaveTextContent('알 수 없는 안내');
    for (const raw of [english, gap, unknown, 'REVIEW_CAPACITY_BUSY']) expect(screen.queryByText(raw)).toBeNull();
    expect(notice).not.toHaveTextContent('session(s)');
    expect(notice).not.toHaveTextContent('brand new');

    fireEvent.click(screen.getByTestId('overview-raw-toggle'));
    expect(within(screen.getByTestId('overview-raw')).getByText(unknown)).toBeInTheDocument();
  });

  it('shows a failed read as an error, not as zeros', async () => {
    renderHome(new Error('boom'));
    await waitFor(() => expect(screen.getByTestId('query-error')).toBeInTheDocument());
    expect(screen.queryByRole('region', { name: '실투자' })).toBeNull();
  });
});
