import { render, screen, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type React from 'react';
import { useEffect } from 'react';
import { describe, expect, it, vi } from 'vitest';
import type {
  AutomationCapabilities,
  AutomationDailyDebrief,
  AutomationOrderView,
} from '@/lib/contracts';
import { useWorkbench, WorkbenchProvider } from '@/state/workbench';
import { DailyReviewTab } from './DailyReviewTab';
import { OrdersTab } from './OrdersTab';

/** Privacy masking is on by default; a test that reads amounts turns it off once. */
function Unmask() {
  const { toggleBalanceMasked } = useWorkbench();
  useEffect(() => {
    toggleBalanceMasked();
  }, [toggleBalanceMasked]);
  return null;
}

function shell(node: React.ReactNode, { unmasked = false }: { unmasked?: boolean } = {}) {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider initialBalanceMasked disableAutoBootstrap>
        {unmasked ? <Unmask /> : null}
        {node}
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const order = (overrides: Partial<AutomationOrderView> = {}): AutomationOrderView => ({
  client_identifier: 'sess-live-1-intent-0001-bid',
  intent_id: 'intent-1',
  market: 'KRW-BTC',
  side: 'BID',
  state: 'OPEN',
  venue_order_uuid: null,
  requested_notional_krw: '100000',
  reserved_fee_krw: '50',
  executed_volume: '0.001',
  paid_fee_krw: '24.75',
  locked_quote_krw: null,
  locked_base: null,
  trade_count: 2,
  created_at_utc: '2026-12-07T00:00:00Z',
  updated_at_utc: '2026-12-07T00:00:00Z',
  ...overrides,
});

const capabilities = (canCancel: boolean) => ({ can_cancel_order: canCancel }) as AutomationCapabilities;

/** Representative wire literals that must never reach the operator-facing body. */
const RAW_LITERALS =
  /ENTRY|EXIT|HOLD|NO_ORDER|COMPARISON|NOT_EVALUATED|SHORT_CIRCUIT|PARTIALLY_FILLED|NEEDS_RECONCILIATION|ast_path|rule:|builtin:|intent-/;

describe('OrdersTab', () => {
  it('prints amounts and fees exactly, the id as copyable text, and the time in KST', () => {
    shell(
      <OrdersTab mode="LIVE" orders={[order()]} capabilities={capabilities(false)} realtimeStatus={null} onCancel={vi.fn()} />,
      { unmasked: true },
    );
    const row = screen.getAllByRole('row')[1]!;
    expect(within(row).getByText('₩100,000')).toBeInTheDocument();
    // A fee of 24.75 won is not rounded to 25.
    expect(within(row).getByText('₩24.75')).toBeInTheDocument();
    expect(within(row).getByText('12-07 09:00:00')).toBeInTheDocument();
    expect(within(row).getByTitle('업비트 주문 UUID 미수신')).toHaveTextContent('sess-live-1-in…');
  });

  it('says once, above the table and in body size, that a LIVE order cannot be cancelled here', () => {
    const { container } = shell(
      <OrdersTab
        mode="LIVE"
        orders={[order(), order({ client_identifier: 'second', state: 'PARTIALLY_FILLED' })]}
        capabilities={capabilities(false)}
        realtimeStatus={null}
        onCancel={vi.fn()}
      />,
    );
    const note = screen.getByTestId('cancel-explanation');
    expect(note).toHaveTextContent('앱에서 취소 불가');
    expect(note).toHaveTextContent('업비트 앱에서 확인');
    expect(note.className).toContain('text-body');
    expect(screen.getAllByText('앱에서 취소 불가')).toHaveLength(1);
    expect(container.textContent).not.toMatch(RAW_LITERALS);
  });

  it('shows a failed read with retry, not an empty list', () => {
    const onRetry = vi.fn();
    shell(
      <OrdersTab
        mode="LIVE"
        orders={[]}
        capabilities={capabilities(false)}
        realtimeStatus={null}
        onCancel={vi.fn()}
        failed
        onRetry={onRetry}
      />,
    );
    expect(screen.getByRole('alert')).toHaveTextContent('불러오지 못했습니다');
    expect(screen.queryByText('이 세션에 기록된 주문이 없습니다.')).not.toBeInTheDocument();
  });
});

const debrief = (overrides: Partial<AutomationDailyDebrief> = {}): AutomationDailyDebrief =>
  ({
    completeness: 'PARTIAL_CUTOFF',
    intraday_net_pnl_krw: null,
    intraday_realized_pnl_krw: null,
    intraday_fees_krw: null,
    cumulative_session_net_pnl_krw: null,
    opening_equity_krw: null,
    observed_equity_krw: null,
    account_equity_change_krw: null,
    executed_fill_count: 0,
    late_received_fill_count: 0,
    balance_reconciled: null,
    balance_reconciliation_delta_krw: null,
    unavailable_reasons: ['SESSION_ATTRIBUTION_HAS_INHERITED_INVENTORY', 'NEW_FROM_RUST'],
    ...overrides,
  }) as AutomationDailyDebrief;

describe('DailyReviewTab', () => {
  it('names every figure it could not compute, with the raw code as secondary text', () => {
    shell(
      <DailyReviewTab
        mode="LIVE"
        kstDate="2026-12-10"
        onKstDateChange={vi.fn()}
        baseline={null}
        debrief={debrief()}
        receipt={null}
      />,
    );
    const section = screen.getByTestId('debrief-unavailable');
    expect(section).toHaveTextContent('산출하지 못한 항목 2건');
    expect(within(section).getByText(/세션 시작 전부터 보유한 수량/)).toBeInTheDocument();
    expect(within(section).getByText('SESSION_ATTRIBUTION_HAS_INHERITED_INVENTORY', { selector: 'code' })).toBeInTheDocument();
    // The unknown code is the label itself and is flagged.
    expect(within(section).getByText('NEW_FROM_RUST')).toBeInTheDocument();
    expect(within(section).getByText('이 앱이 알지 못하는 코드')).toBeInTheDocument();
  });
});
