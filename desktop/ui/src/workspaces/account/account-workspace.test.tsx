import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import type React from 'react';
import { describe, expect, it } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import type {
  AutomationAccountCapitalSummaryView,
  AutomationRejectedAdoptionRequestItem,
  AutomationSessionView,
} from '@/lib/contracts';
import { liveStatus } from '@/fixtures/liveStatus';
import { heldSession } from '@/test/positionManagement.fixture';
import { WorkbenchProvider } from '@/state/workbench';
import { AccountWorkspace } from './AccountWorkspace';
import { FlowTotals, HoldingsPanel } from './AccountPanels';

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

function mount(
  active: AutomationSessionView | null,
  roster: AutomationSessionView[] = [],
  options?: {
    liveAccountIdentity?: string | null;
    accountCapitalSummary?: AutomationAccountCapitalSummaryView | null;
    pendingApprovals?: AutomationRejectedAdoptionRequestItem[];
    onToolCall?: (name: string, args: Record<string, unknown>) => unknown;
  },
) {
  const bundle = {
    server_kst_date: '2026-12-08',
    server_utc_date: '2026-12-08',
    live_send_enabled: false,
    emergency_latched: false,
    trading_control: null,
    live_order_control: null,
    roster: roster.map((session) => ({
      session,
      strategy_name: 'S',
      sort_rank: 2,
      status_view: { stop_only: false, has_row_warning: false, has_error: false },
      holding: 'held',
      hard_stop_runs: 'runs',
    })),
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
    live_account_identity: options?.liveAccountIdentity ?? active?.account_identity ?? null,
    account_capital_summary: options?.accountCapitalSummary ?? null,
    rejected_adoption_requests: options?.pendingApprovals
      ? {
          items: options.pendingApprovals,
          returned_count: options.pendingApprovals.length,
          total_count: options.pendingApprovals.length,
          next_cursor: null,
        }
      : undefined,
  };
  const json = (value: unknown) => new Response(JSON.stringify(value), { status: 200, headers: { 'Content-Type': 'application/json' } });
  const fetchFn: typeof fetch = async (input, init) => {
    if (String(input).endsWith('/desktop/ui/live-ops-bundle')) return json(bundle);
    const body = init?.body
      ? (JSON.parse(String(init.body)) as {
          id?: number;
          method?: string;
          params?: { name?: string; arguments?: Record<string, unknown> };
        })
      : {};
    if (body.method === 'initialize') {
      return new Response(JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { protocolVersion: '2025-03-26' } }), {
        status: 200,
        headers: { 'Content-Type': 'application/json', 'Mcp-Session-Id': 's' },
      });
    }
    if (body.method === 'notifications/initialized') return new Response('', { status: 202 });
    if (body.method === 'tools/call' && body.params?.name && options?.onToolCall) {
      const result = options.onToolCall(body.params.name, body.params.arguments ?? {});
      return json({
        jsonrpc: '2.0',
        id: body.id,
        result: { content: [{ type: 'text', text: JSON.stringify(result) }], structuredContent: result },
      });
    }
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

describe('holdings and acknowledged flows are shown as the server sent them', () => {
  const shell = (node: React.ReactNode) =>
    render(
      <QueryClientProvider client={new QueryClient()}>
        <WorkbenchProvider disableAutoBootstrap>{node}</WorkbenchProvider>
      </QueryClientProvider>,
    );

  it('prints both holding numbers side by side with the real symbol, never one minus the other', () => {
    shell(<HoldingsPanel holdings={{ symbol: 'ETH', account_total_quantity: '0.123456', strategy_bought_quantity: '0.1', unavailable_reason: null }} />);
    expect(screen.getByText('계좌 보유 수량').parentElement).toHaveTextContent('0.123456ETH');
    expect(screen.getByText('전략이 산 수량').parentElement).toHaveTextContent('0.1ETH');
  });

  it('reads an unknown holding as unknown with the server reason, never as zero', () => {
    shell(<HoldingsPanel holdings={{ symbol: 'BTC', account_total_quantity: null, strategy_bought_quantity: '0.004', unavailable_reason: '잔고를 최근에 읽지 못했습니다' }} />);
    const account = screen.getByText('계좌 보유 수량').parentElement!;
    expect(account).toHaveTextContent('확인 중');
    expect(account).not.toHaveTextContent(/\b0 BTC/);
    expect(screen.getByText('잔고를 최근에 읽지 못했습니다')).toBeInTheDocument();
  });

  it('says the holdings were not read when the server sent none', () => {
    shell(<HoldingsPanel holdings={null} />);
    expect(screen.getByText('보유 수량을 읽지 못했습니다')).toBeInTheDocument();
  });

  it('shows acknowledged deposits and withdrawals as two separate figures', () => {
    shell(
      <FlowTotals
        flow={{
          acknowledged_flow_krw: '300000',
          acknowledged_deposits_krw: '500000',
          acknowledged_withdrawals_krw: '200000',
          acknowledgement_count: 3,
          adjusted_reference_equity_krw: null,
        }}
      />,
    );
    expect(screen.getByText('인정한 입금').parentElement).toHaveTextContent('₩500,000');
    expect(screen.getByText('인정한 출금').parentElement).toHaveTextContent('₩200,000');
    expect(screen.getByText('순 인정 변동').parentElement).toHaveTextContent('₩300,000');
    expect(screen.getByText('인정 횟수').parentElement).toHaveTextContent('3건');
  });
});

function sampleCapSummary(): AutomationAccountCapitalSummaryView {
  return {
    account_identity: 'live:upbit:test-account',
    mode: 'LIVE',
    account_cap: {
      account_identity: 'live:upbit:test-account',
      mode: 'LIVE',
      max_account_capital_krw: '200000',
      max_account_order_notional_krw: '100000',
      max_account_daily_notional_krw: '300000',
      max_account_asset_exposure_krw: '150000',
      max_account_daily_loss_krw: '15000',
      account_held_funds_krw: '10000',
      version: 2,
      updated_at_utc: '2026-12-23T00:00:00Z',
      request_id: 'cap-v2',
      operator_note: '기존 메모',
    },
    total_active_allocated_krw: '45000',
    total_active_strategy_held_funds_krw: '0',
    remaining_allocatable_cap_krw: '145000',
    account_local_reserved_quote_krw: '0',
    observed_at_utc: '2026-12-23T00:01:00Z',
  };
}

function samplePendingApproval(overrides?: Partial<AutomationRejectedAdoptionRequestItem>): AutomationRejectedAdoptionRequestItem {
  return {
    request_id: 'req-pending-1',
    approval_id: 'appr-btc-150k',
    account_identity: 'live:upbit:test-account',
    created_at_utc: '2026-12-23T00:00:00Z',
    reason: 'CONFLICT: DESKTOP_APPROVAL_REQUIRED: exceeds 100000 KRW',
    reason_code: 'DESKTOP_APPROVAL_REQUIRED',
    require_local_evidence: true,
    approval: {
      approval_id: 'appr-btc-150k',
      account_identity: 'live:upbit:test-account',
      mode: 'LIVE',
      policy_ref: { policy_id: 'pol-1', revision_id: 'rev-1', definition_digest: 'a'.repeat(64) },
      dataset_id: 'ds-btc-m15',
      dataset_semantic_digest: 'b'.repeat(64),
      market: 'KRW-BTC',
      decision_interval: 'm15',
      cost_assumptions_digest: 'c'.repeat(64),
      fee_bps: 5,
      slippage_bps: 5,
      approved_capital_krw: '150000',
      warmup_bars: 50,
      hard_stop_loss_bps: 200,
      approved_risk: {
        max_order_notional_krw: '150000',
        max_daily_notional_krw: '300000',
        max_asset_exposure_krw: '150000',
        max_daily_loss_krw: '15000',
        hard_stop_loss_bps: 200,
        max_open_orders: 1,
        max_orders_per_interval: 1,
        max_balance_age_seconds: 300,
        max_feed_age_seconds: 30,
      },
      acceptance_criteria_digest: 'd'.repeat(64),
      criteria_frozen_at_utc: '2026-12-22T00:00:00Z',
      evaluation_completed_at_utc: '2026-12-22T12:00:00Z',
      in_sample_run_id: 'run-is-1',
      valid_from_utc: '2026-12-23T00:00:00Z',
      valid_until_utc: '2026-12-30T00:00:00Z',
      review_note: '에이전트 제안 메모입니다.',
    },
    local_evidence: {
      policy_revision: 'VERIFIED_LOCAL',
      dataset: 'VERIFIED_LOCAL',
      in_sample_run: 'VERIFIED_LOCAL',
      out_of_sample_run: 'NOT_PROVIDED',
      research_suite: 'NOT_PROVIDED',
      paper_session: 'NOT_PROVIDED',
    },
    max_stop_loss_krw: '3000',
    ...overrides,
  };
}

describe('M1b desktop capital cap and strategy approval confirmation', () => {
  it('opens AccountCapDialog pre-filled and submits set_account_cap with fresh expected_version', async () => {
    const calls: Array<{ name: string; args: Record<string, unknown> }> = [];
    const capSummary = sampleCapSummary();
    mount(null, [], {
      liveAccountIdentity: capSummary.account_identity,
      accountCapitalSummary: capSummary,
      onToolCall: (name, args) => {
        calls.push({ name, args });
        if (name === 'automation_session_query' && args.action === 'account_capital_cap') {
          return capSummary;
        }
        return {
          receipt: {
            request_id: String(args.request_id),
            action: 'SET_ACCOUNT_CAP',
            outcome: 'APPLIED',
            version: 3,
            observed_at_utc: '2026-12-23T00:05:00Z',
          },
          account_cap: { ...capSummary.account_cap, max_account_capital_krw: '250000', version: 3 },
        };
      },
    });

    const openBtn = await screen.findByRole('button', { name: '계좌 자본 상한 설정…' });
    fireEvent.click(openBtn);
    const maxCapInput = screen.getByTestId('cap-input-max_account_capital_krw') as HTMLInputElement;
    expect(maxCapInput.value).toBe('200000');

    fireEvent.change(maxCapInput, { target: { value: '250000' } });
    fireEvent.click(screen.getByRole('button', { name: '계좌 자본 상한 저장' }));

    await waitFor(() => expect(screen.getByTestId('account-cap-done')).toBeInTheDocument());
    const writeCall = calls.find((c) => c.name === 'automation_capital_write');
    expect(writeCall).toBeDefined();
    expect(writeCall?.args.action).toBe('set_account_cap');
    expect(writeCall?.args.expected_version).toBe(2);
    expect(writeCall?.args.max_account_capital_krw).toBe('250000');
  });

  it('requires manual capital re-entry and shows all six facts plus agent note label before registering', async () => {
    const calls: Array<{ name: string; args: Record<string, unknown> }> = [];
    const pending = samplePendingApproval();
    mount(sessionWith(null), [], {
      liveAccountIdentity: pending.account_identity,
      accountCapitalSummary: sampleCapSummary(),
      pendingApprovals: [pending],
      onToolCall: (name, args) => {
        calls.push({ name, args });
        return {
          receipt: {
            request_id: String(args.request_id),
            action: 'REGISTER_APPROVAL',
            outcome: 'APPLIED',
            observed_at_utc: '2026-12-23T00:05:00Z',
          },
        };
      },
    });

    await waitFor(() => expect(screen.getByTestId('pending-approvals')).toBeInTheDocument());
    fireEvent.click(screen.getByRole('button', { name: '승인 검토…' }));

    expect(screen.getByTestId('approval-fact-capital')).toHaveTextContent('150,000');
    expect(screen.getByTestId('approval-fact-max-loss')).toHaveTextContent('3,000');
    expect(screen.getByTestId('approval-fact-market')).toHaveTextContent('KRW-BTC');
    expect(screen.getByTestId('approval-fact-evidence')).toHaveTextContent('이 서버 검증됨');
    expect(screen.getByTestId('approval-fact-remaining-cap')).toHaveTextContent('−₩5,000');
    expect(screen.getByTestId('agent-review-note')).toHaveTextContent('에이전트가 쓴 글');
    expect(screen.getByTestId('agent-review-note')).toHaveTextContent('에이전트 제안 메모입니다.');

    const submitBtn = screen.getByRole('button', { name: '승인 등록' });
    expect(submitBtn).toBeDisabled();

    fireEvent.change(screen.getByTestId('confirm-capital-input'), { target: { value: '149999' } });
    expect(submitBtn).toBeDisabled();

    fireEvent.change(screen.getByTestId('confirm-capital-input'), { target: { value: '150000' } });
    expect(submitBtn).not.toBeDisabled();

    fireEvent.click(submitBtn);
    await waitFor(() => expect(screen.getByTestId('approval-confirm-done')).toBeInTheDocument());
    const registerCall = calls.find((c) => c.name === 'automation_adoption_write');
    expect(registerCall?.args.action).toBe('register_approval');
    expect(registerCall?.args.require_local_evidence).toBe(true);
  });

  it('blocks registration when require_local_evidence is false', async () => {
    const blocked = samplePendingApproval({ require_local_evidence: false });
    mount(sessionWith(null), [], {
      liveAccountIdentity: blocked.account_identity,
      accountCapitalSummary: sampleCapSummary(),
      pendingApprovals: [blocked],
    });

    await waitFor(() => expect(screen.getByTestId('pending-approvals')).toBeInTheDocument());
    fireEvent.click(screen.getByRole('button', { name: '승인 검토…' }));
    expect(screen.getByTestId('approval-blocker')).toHaveTextContent('require_local_evidence');
    expect(screen.getByRole('button', { name: '승인 등록' })).toBeDisabled();
  });
});
