import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, within } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';
import type { AutomationStrategyEpisodeSummary } from '@/lib/contracts';
import { WorkbenchProvider } from '@/state/workbench';
import { AutoAckCard } from './AutoAckCard';
import { EpisodeResults } from './EpisodeResults';

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));
vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

const metric = (value: string | null, reason: string | null = null) => ({ value, unit: 'RATIO', unavailable_reason: reason });
const summary = (over: Partial<AutomationStrategyEpisodeSummary> = {}): AutomationStrategyEpisodeSummary => ({
  total_episode_count: 5,
  closed_episode_count: 4,
  winning_episode_count: 1,
  losing_episode_count: 3,
  breakeven_episode_count: 0,
  open_episode_count: 1,
  excluded_external_release_count: 0,
  closed_net_realized_pnl_krw: '2000000',
  winning_net_total_krw: '5000000',
  losing_net_abs_total_krw: '3000000',
  period_return_ratio: metric(null, 'NO_CLOSED_EPISODES'),
  max_drawdown_ratio: metric(null, 'NO_CLOSED_EPISODES'),
  win_rate_ratio: metric('0.25'),
  payoff_ratio: metric('3'),
  expectancy_krw: metric('500000'),
  profit_factor: metric('1.66666667'),
  return_denominator_basis: 'X',
  capital_flow_adjustment_method: 'Y',
  ...over,
});

function wrap(ui: ReactNode, masked = false) {
  overrides.current = { balanceMasked: masked };
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider disableAutoBootstrap>{ui}</WorkbenchProvider>
    </QueryClientProvider>,
  );
}
const ready = (s: AutomationStrategyEpisodeSummary | null | undefined) => ({ summary: s, loading: false, failed: false });

describe('입금 자동 확인 card', () => {
  const ack = { amount_krw: '1500000', observed_at_utc: '2026-12-16T01:02:03Z' };
  it('prints the signed amount with an up arrow and what the server did and did not do', () => {
    wrap(<AutoAckCard ack={ack} />);
    const card = screen.getByTestId('auto-ack-card');
    expect(card).toHaveTextContent('↑');
    expect(card).toHaveTextContent('+');
    expect(card).toHaveTextContent('1,500,000');
    expect(card).toHaveTextContent('손실 기준이 같은 금액만큼 올라갔습니다 · 세션은 멈추지 않았습니다');
  });
  it('masks the amount with the balance mask', () => {
    wrap(<AutoAckCard ack={ack} />, true);
    expect(screen.getByTestId('auto-ack-card')).not.toHaveTextContent('1,500,000');
  });
});

describe('세션 거래 결과', () => {
  it('draws the money bar and the profit-factor bullet from the episode summary', () => {
    wrap(<EpisodeResults state={ready(summary())} />);
    const box = screen.getByTestId('episode-results');
    expect(within(box).getByRole('img', { name: /금액 기준. 총이익 ₩5,000,000 62\.5%, 총손실 ₩3,000,000 37\.5%/ })).toBeInTheDocument();
    expect(within(box).getByRole('img', { name: /손익비 1\.67, 1\.5 초과/ })).toBeInTheDocument();
  });

  it('reads an omitted profit factor and omitted money totals as unavailable, never zero', () => {
    wrap(<EpisodeResults state={ready(summary({ profit_factor: undefined, winning_net_total_krw: undefined, losing_net_abs_total_krw: undefined }))} />);
    const box = screen.getByTestId('episode-results');
    expect(box).toHaveTextContent('이 기록에는 손익비가 저장되어 있지 않습니다');
    expect(within(box).queryByTestId('money-bar')).toBeNull();
    expect(within(box).queryByTestId('profit-factor-bullet')).toBeNull();
    expect(box).toHaveTextContent('산출 불가');
  });

  it('says so when the server sent no summary, and when nothing has closed', () => {
    const view = wrap(<EpisodeResults state={ready(null)} />);
    expect(screen.getByTestId('episodes-not-sent')).toHaveTextContent('산출 불가');
    view.unmount();
    wrap(<EpisodeResults state={ready(summary({ closed_episode_count: 0, winning_episode_count: 0, losing_episode_count: 0 }))} />);
    expect(screen.getByTestId('episodes-empty')).toBeInTheDocument();
  });
});
