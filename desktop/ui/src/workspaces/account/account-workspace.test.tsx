import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import type { AutomationSessionView } from '@/lib/contracts';
import { liveStatus } from '@/lib/liveops/liveStatus.fixture';
import { heldSession } from '@/lib/liveops/positionManagement.fixture';
import { WorkbenchProvider } from '@/state/workbench';
import { AccountWorkspace } from './AccountWorkspace';

const unexplained = (delta_krw: string) => ({
  snapshot_sequence: 3,
  observed_at_utc: new Date().toISOString(),
  differing_currencies: ['KRW'],
  delta_krw,
  acknowledgeable: true,
  blocked_reasons: [],
});

function sessionWith(delta: string | null, over: Partial<AutomationSessionView> = {}): AutomationSessionView {
  const base = heldSession(over);
  base.account_risk!.external_account_flow = {
    acknowledged_flow_krw: '0',
    acknowledged_deposits_krw: '0',
    acknowledged_withdrawals_krw: '0',
    acknowledgement_count: 0,
    adjusted_reference_equity_krw: null,
    unexplained: delta === null ? null : unexplained(delta),
  };
  return base;
}

function mount(active: AutomationSessionView | null, roster: AutomationSessionView[] = []) {
  const bundle = {
    server_kst_date: '2026-12-08',
    server_utc_date: '2026-12-08',
    live_send_enabled: false,
    emergency_latched: false,
    trading_control: null,
    live_order_control: null,
    roster: roster.map((session) => ({ session, strategy_name: 'S', sort_rank: 2, status_view: {} })),
    active_session: active,
    active_strategy_name: null,
    dashboard: null,
    gate_model: null,
    orders: [],
    fills: [],
    baseline: null,
    decision_totals: null,
    decisions: [],
    selected_decision: null,
    live_status: liveStatus(),
  };
  const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200, headers: { 'Content-Type': 'application/json' } });
  const fetchFn: typeof fetch = async (input, init) => {
    if (String(input).endsWith('/desktop/ui/live-ops-bundle')) return json(bundle);
    const body = init?.body ? (JSON.parse(String(init.body)) as { id?: number; method?: string }) : {};
    if (body.method === 'initialize') {
      return new Response(JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { protocolVersion: '2025-03-26' } }), {
        status: 200,
        headers: { 'Content-Type': 'application/json', 'Mcp-Session-Id': 's' },
      });
    }
    if (body.method === 'notifications/initialized') return new Response('', { status: 202 });
    return new Response('offline', { status: 500 });
  };
  const client = new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <WorkbenchProvider initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="account" disableAutoBootstrap>
        <AccountWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

describe('the account screen keeps the owner to what only the owner does', () => {
  it('offers the withdrawal acknowledgement for an outflow', async () => {
    mount(sessionWith('-50000'));
    await waitFor(() => expect(screen.getByTestId('unexplained-flow')).toBeInTheDocument());
    expect(screen.getByRole('button', { name: '출금 인정…' })).toBeInTheDocument();
  });

  it('shows an inflow read-only: no acknowledge button', async () => {
    mount(sessionWith('50000'));
    await waitFor(() => expect(screen.getByTestId('unexplained-flow')).toBeInTheDocument());
    expect(screen.getByTestId('unexplained-flow')).toHaveTextContent('AI가 인정합니다');
    expect(screen.queryByRole('button', { name: /인정/ })).not.toBeInTheDocument();
  });

  it('shows the release section only while a stopped session holds a claim', async () => {
    const stopped = { ...heldSession({ state: 'STOPPED', session_id: 'sess-stopped' }), releasable_quantity: '0.004' };
    mount(sessionWith(null), [stopped]);
    await waitFor(() => expect(screen.getByRole('button', { name: /보유 기록 해제/ })).toBeInTheDocument());
    expect(screen.getByText('사람이 풀어줘야 하는 것')).toBeInTheDocument();
  });

  it('has no release section without a claim, and says an absent allocation is not zero', async () => {
    mount(sessionWith(null));
    await waitFor(() => expect(screen.getByText(/배정되지 않았다는 뜻/)).toBeInTheDocument());
    expect(screen.queryByText('사람이 풀어줘야 하는 것')).not.toBeInTheDocument();
  });
});
