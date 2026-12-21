import { fireEvent, render, screen } from '@testing-library/react';
import { useState } from 'react';
import { describe, expect, it } from 'vitest';
import type { AutomationSessionView } from '@/lib/contracts';
import { SessionPicker } from './SessionPicker';

const session = (id: string, state: AutomationSessionView['state'], market: string) =>
  ({ session_id: id, state, market, decision_interval: 'm1', created_at_utc: '2026-12-17T00:00:00Z', fill_count: 3, unresolved_order_count: 0 }) as unknown as AutomationSessionView;

function Harness({ initial }: { initial: string }) {
  const [selected, setSelected] = useState(initial);
  return (
    <SessionPicker
      sessions={[session('r1', 'RUNNING', 'KRW-BTC'), session('r2', 'FAULTED', 'KRW-ETH'), session('e1', 'STOPPED', 'KRW-XRP')]}
      selectedId={selected}
      strategyNames={new Map([['r1', 'S3 RSI 눌림목']])}
      onSelect={setSelected}
    />
  );
}

describe('session list', () => {
  it('keeps every running or faulted session in view while ended ones are folded away', () => {
    render(<Harness initial="r1" />);
    expect(screen.getByRole('button', { name: /KRW-BTC/ })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: /KRW-ETH/ })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /KRW-XRP/ })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: /종료 1/ }));
    expect(screen.getByRole('button', { name: /KRW-XRP/ })).toBeInTheDocument();
  });

  it('opens the folded group when the selection lies inside it, and says when a name is missing', () => {
    render(<Harness initial="e1" />);
    expect(screen.getByRole('button', { name: /KRW-XRP/ })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getAllByText('전략 이름을 받지 못했습니다').length).toBeGreaterThan(0);
  });

  it('lists the faulted session first under 확인 필요 with its reason, and moves the selection with the arrow and J/K keys', () => {
    render(<Harness initial="r1" />);
    const rows = screen.getAllByRole('button', { pressed: undefined }).filter((b) => b.hasAttribute('data-session-id'));
    expect(rows.map((b) => b.getAttribute('data-session-id'))).toEqual(['r2', 'r1']);
    expect(screen.getByText('장애로 멈췄습니다')).toBeInTheDocument();
    const running = screen.getByRole('button', { name: /KRW-BTC/ });
    running.focus();
    fireEvent.keyDown(running, { key: 'k' });
    expect(screen.getByRole('button', { name: /KRW-ETH/ })).toHaveAttribute('aria-pressed', 'true');
    fireEvent.keyDown(screen.getByRole('button', { name: /KRW-ETH/ }), { key: 'ArrowDown' });
    expect(screen.getByRole('button', { name: /KRW-BTC/ })).toHaveAttribute('aria-pressed', 'true');
  });
});
