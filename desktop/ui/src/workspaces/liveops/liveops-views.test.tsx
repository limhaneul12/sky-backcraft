import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import type React from 'react';
import { useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import type {
  AlexandriaDebriefReceipt,
  AutomationCapabilities,
  AutomationDailyDebrief,
  AutomationOrderView,
  AutomationSessionView,
  DecisionAnalysisDecisionDetail,
  LiveOpsBundleResponse,
  PolicyConditionTraceRow,
  PolicyRevision,
  ResolvedConditionRowDto,
} from '@/lib/contracts';
import { selectMatchingDebriefReceipt } from '@/lib/liveops/debriefReceipt';
import { adaptResolvedConditions } from '@/lib/liveops/trace';
import { WorkbenchProvider, useWorkbench } from '@/state/workbench';
import { LiveOpsWorkspace } from '../LiveOpsWorkspace';
import { AccountReconcileTab } from './AccountReconcileTab';
import { BlotterTabs, type BlotterTabId } from './BlotterTabs';
import { DecisionDetail } from './DecisionDetail';
import { OrdersTab } from './OrdersTab';
import { liveStatus, nextAction } from '@/lib/liveops/liveStatus.fixture';

function renderInShell(node: React.ReactNode) {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider initialBalanceMasked disableAutoBootstrap>{node}</WorkbenchProvider>
    </QueryClientProvider>,
  );
}

/** Representative wire literals that must never reach the operator-facing body. */
const RAW_LITERALS =
  /ENTRY|EXIT|HOLD|NO_ORDER|COMPARISON|NOT_EVALUATED|SHORT_CIRCUIT|PARTIALLY_FILLED|NEEDS_RECONCILIATION|ast_path|rule:|builtin:|intent-/;

const TRACES: PolicyConditionTraceRow[] = [
  {
    scope: { kind: 'RULE_CONDITION', rule_id: 'r1' },
    ast_path: 'rule:r1:when:and:0',
    role: 'ENTRY',
    outcome: { status: 'FALSE' },
    evidence: { kind: 'COMPARISON', left: 71.2, comparison: 'LT', right: 68 },
  },
  {
    scope: { kind: 'RULE_CONDITION', rule_id: 'r1' },
    ast_path: 'rule:r1:when:and:1',
    role: 'FILTER',
    outcome: { status: 'NOT_EVALUATED', reason: 'AND_SHORT_CIRCUIT' },
    evidence: null,
  },
];

const TIER1_RESOLVED_DTOS: ResolvedConditionRowDto[] = [
  {
    ast_path: 'rule:r1:when:and:0',
    tier: 1,
    role: 'ENTRY',
    role_label: '진입',
    display_name: 'RSI(14) < 68',
    expression: 'RSI(14) < 68',
    outcome: {
      status: 'FALSE',
      reason: null,
      label: '미충족',
      detail_label: '미충족',
      tone: 'err',
      is_short_circuited: false,
    },
    evidence: {
      text: '71.2 ≮ 68.0',
      sr_text: '71.2, 68.0 미만 아님',
      kind_label: '값 비교',
    },
    raw_trace: TRACES[0]!,
  },
  {
    ast_path: 'rule:r1:when:and:1',
    tier: 1,
    role: 'FILTER',
    role_label: '필터',
    display_name: '보유 상태 = 현금',
    expression: '보유 상태 = 현금',
    outcome: {
      status: 'NOT_EVALUATED',
      reason: 'AND_SHORT_CIRCUIT',
      label: '평가 안 함',
      detail_label: '평가 안 함 (앞 조건에서 결정)',
      tone: 'muted',
      is_short_circuited: true,
    },
    evidence: null,
    raw_trace: TRACES[1]!,
  },
];

const TIER2_RESOLVED_DTOS: ResolvedConditionRowDto[] = [
  {
    ...TIER1_RESOLVED_DTOS[0]!,
    tier: 2,
    display_name: '진입 1 · 값 비교',
    expression: '',
  },
  {
    ...TIER1_RESOLVED_DTOS[1]!,
    tier: 2,
    display_name: '필터 1',
    expression: '',
  },
];

function detail(trace: PolicyConditionTraceRow[]): DecisionAnalysisDecisionDetail {
  return {
    row: {
      decision_id: { family: 'automation', intent_id: 'intent-1' },
      market: 'KRW-BTC',
      decision_time: '2026-12-08T00:00:00Z',
      period_placement: 'in_period',
      policy_ref: {
        policy_id: 'pol-1',
        revision_id: 'rev-1',
        definition_digest: 'a'.repeat(64),
      },
      saved_fact_digest: 'f'.repeat(64),
      strategy_action: 'HOLD',
      constrained_action: 'HOLD',
      execution_state: 'NO_ORDER',
      reasons: [{ stage: 'STRATEGY', code: 'RULE_NOT_MATCHED', label_ko: '진입 조건이 충족되지 않았습니다.' }],
    },
    explanation: {
      schema_version: '1.0',
      policy_ref: {
        policy_id: 'pol-1',
        revision_id: 'rev-1',
        definition_digest: 'a'.repeat(64),
      },
      decision_time: '2026-12-08T00:00:00Z',
      strategy_action: 'HOLD',
      constrained_action: 'HOLD',
      execution_state: 'NO_ORDER',
      matched_rule_id: null,
      condition_trace_capture: 'CAPTURED',
      condition_trace: trace,
      reasons: [{ stage: 'STRATEGY', code: 'RULE_NOT_MATCHED', label_ko: '진입 조건이 충족되지 않았습니다.' }],
      orders: [],
      fills: [],
    },
  };
}

describe('DecisionDetail fallback tiers (from backend ResolvedConditionRowDto)', () => {
  it('tier 1 renders backend-resolved condition rows and marks the deciding row', () => {
    const { container } = render(
      <DecisionDetail detail={detail(TRACES)} rows={adaptResolvedConditions(TIER1_RESOLVED_DTOS)} />,
    );
    const decisive = container.querySelector('tr[data-decisive]') as HTMLElement;
    expect(decisive).toHaveTextContent('RSI(14) < 68');
    expect(decisive).toHaveTextContent('· 결정 조건');
    expect(within(decisive).getByText('71.2 ≮ 68.0')).toHaveAttribute('aria-hidden', 'true');
    expect(within(decisive).getByText('71.2, 68.0 미만 아님')).toHaveClass('sr-only');
    expect(screen.getByText('평가 안 함 (앞 조건에서 결정)')).toBeInTheDocument();
    expect(container.textContent).not.toMatch(RAW_LITERALS);
  });

  it('tier 2 displays backend role-order fallback with an explanation when policy is unavailable', () => {
    const { container } = render(
      <DecisionDetail
        detail={detail(TRACES)}
        rows={adaptResolvedConditions(TIER2_RESOLVED_DTOS)}
        policyUnavailable
      />,
    );
    expect(screen.getByRole('cell', { name: /진입 1 · 값 비교/ })).toBeInTheDocument();
    expect(screen.getByText('정책 정의를 불러오지 못해 조건 이름 없이 표시합니다')).toBeInTheDocument();
    expect(container.textContent).not.toMatch(RAW_LITERALS);
  });

  it('tier 3 shows stored reasons and the 48h flow when no condition record exists', () => {
    const { container } = render(
      <DecisionDetail detail={detail([])} rows={[]} recentFlow={{ decisions: 12, orders: 3, fills: 2 }} />,
    );
    expect(screen.getAllByText(/진입 조건이 충족되지 않았습니다/).length).toBeGreaterThan(0);
    expect(screen.getByText('최근 48시간: 판단 12 → 주문 3 → 체결 2')).toBeInTheDocument();
    expect(screen.getByText('위 문장은 저장된 사유이며 조건별 수치는 없습니다')).toBeInTheDocument();
    expect(container.textContent).not.toMatch(RAW_LITERALS);
  });
});

const order = (state: AutomationOrderView['state'], id: string): AutomationOrderView =>
  ({
    client_identifier: id,
    intent_id: 'intent-1',
    side: 'BID',
    state,
    executed_volume: '0.001',
    created_at_utc: '2026-12-07T00:00:00Z',
  }) as AutomationOrderView;

const capabilities = (canCancel: boolean) => ({ can_cancel_order: canCancel }) as AutomationCapabilities;

describe('OrdersTab cancel column', () => {
  it('never offers a LIVE cancel button and says where to cancel', () => {
    const { container } = renderInShell(
      <OrdersTab
        mode="LIVE"
        orders={[order('OPEN', 'live-1')]}
        capabilities={capabilities(false)}
        realtimeStatus={null}
        onCancel={vi.fn()}
      />,
    );
    expect(screen.queryByRole('button', { name: '주문 취소' })).not.toBeInTheDocument();
    expect(screen.getByText('앱에서 취소 불가')).toBeInTheDocument();
    expect(container.textContent).toContain('업비트 앱에서 확인 (연결 복구 시 자동 반영)');
    expect(container.textContent).not.toMatch(RAW_LITERALS);
  });

  it('offers cancel button only on open rows and only while the server capability is true', () => {
    const onCancel = vi.fn();
    const orders = [order('PARTIALLY_FILLED', 'ord-open'), order('FILLED', 'ord-done')];
    const view = renderInShell(
      <OrdersTab mode="LIVE" orders={orders} capabilities={capabilities(true)} realtimeStatus={null} onCancel={onCancel} />,
    );
    const buttons = screen.getAllByRole('button', { name: '주문 취소' });
    expect(buttons).toHaveLength(1);
    fireEvent.click(buttons[0]!);
    expect(onCancel).toHaveBeenCalledWith('ord-open');
    view.unmount();

    renderInShell(
      <OrdersTab mode="LIVE" orders={orders} capabilities={capabilities(false)} realtimeStatus={null} onCancel={onCancel} />,
    );
    expect(screen.queryByRole('button', { name: '주문 취소' })).not.toBeInTheDocument();
  });
});

describe('account tab', () => {
  it('needs explicit activation and reads only on [지금 조회]', () => {
    const onQuery = vi.fn();
    function Harness() {
      const [tab, setTab] = useState<BlotterTabId>('review');
      return (
        <BlotterTabs activeTab={tab} onTabChange={setTab}>
          {tab === 'account' ? (
            <AccountReconcileTab
              onQuery={onQuery}
              querying={false}
              failed={false}
              balances={null}
              openOrders={null}
              closedOrders={null}
              onInspectOrder={vi.fn()}
              reconcileUuid=""
              onReconcileUuidChange={vi.fn()}
              onReconcile={vi.fn()}
              reconciling={false}
            />
          ) : null}
        </BlotterTabs>
      );
    }
    renderInShell(<Harness />);
    const review = screen.getByRole('tab', { name: '일일 복기' });
    review.focus();
    fireEvent.keyDown(review, { key: 'ArrowRight' });
    const account = screen.getByRole('tab', { name: '실계좌 조회·대조' });
    expect(account).toHaveFocus();
    expect(account).toHaveAttribute('aria-selected', 'false');

    fireEvent.click(account);
    expect(screen.getByText('버튼을 누를 때만 업비트 계좌를 조회합니다.')).toBeInTheDocument();
    expect(onQuery).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: '지금 조회' }));
    expect(onQuery).toHaveBeenCalledTimes(1);
  });
});

function makeMockClient(
  bundleHandler: (body: Record<string, unknown>) => LiveOpsBundleResponse,
  toolHandlers: Record<string, (args: Record<string, unknown>) => unknown> = {},
): McpDesktopClient {
  const fetchFn: typeof fetch = async (input, init) => {
    const url = String(input);
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : {};
    if (url.endsWith('/desktop/ui/live-ops-bundle')) {
      return new Response(JSON.stringify(bundleHandler(body)), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    if (body.method === 'initialize') {
      return new Response(
        JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { protocolVersion: '2025-03-26' } }),
        { status: 200, headers: { 'Content-Type': 'application/json', 'Mcp-Session-Id': 'test-sess' } },
      );
    }
    if (body.method === 'notifications/initialized') {
      return new Response('', { status: 202 });
    }
    const params = (body.params ?? {}) as { name?: string; arguments?: Record<string, unknown> };
    const toolName = String(params.name ?? '');
    const toolArgs = params.arguments ?? {};
    const handler = toolHandlers[toolName];
    const payload = handler ? handler(toolArgs) : {};
    return new Response(
      JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { structuredContent: payload } }),
      { status: 200, headers: { 'Content-Type': 'application/json' } },
    );
  };
  return new McpDesktopClient({
    baseUrl: 'http://127.0.0.1:49999',
    token: 'a'.repeat(64),
    fetchFn,
  });
}

function makeAutomationSession(overrides: Partial<AutomationSessionView> = {}): AutomationSessionView {
  const now = '2026-12-08T00:00:00Z';
  return {
    session_id: 'sess-live-1',
    account_identity: 'acct-upbit-1',
    mode: 'LIVE',
    state: 'RUNNING',
    sequence: 5,
    policy_ref: {
      policy_id: 'pol-1',
      revision_id: 'rev-1',
      definition_digest: 'a'.repeat(64),
    },
    market: 'KRW-BTC',
    decision_interval: 'h1',
    risk: {
      max_order_notional_krw: '100000',
      max_daily_notional_krw: '500000',
      max_asset_exposure_krw: '300000',
      max_daily_loss_krw: '50000',
      max_open_orders: 2,
      max_orders_per_interval: 1,
      max_balance_age_seconds: 60,
      max_feed_age_seconds: 120,
    },
    created_at_utc: now,
    updated_at_utc: now,
    last_finalized_candle_at: now,
    last_balance_observed_at: now,
    unresolved_order_count: 0,
    fill_count: 2,
    recovery_reason: null,
    account_risk: {
      balance: {
        source: 'UPBIT_LIVE_READ',
        observed_at_utc: now,
        received_at_utc: now,
        freshness: 'FRESH',
        quote_currency: 'KRW',
        quote_total: '4820450',
        quote_free: '4820450',
        quote_exchange_locked: '0',
        quote_local_reserved: '0',
        base_currency: 'BTC',
        base_total: '0',
        base_free: '0',
        base_exchange_locked: '0',
        base_local_reserved: '0',
      },
      risk: {
        daily_notional_used_krw: '100000',
        daily_notional_limit_krw: '500000',
        daily_loss_used_krw: '5000',
        daily_loss_limit_krw: '50000',
        asset_exposure_krw: '0',
        asset_exposure_limit_krw: '300000',
        open_order_count: 0,
        open_order_limit: 2,
        orders_in_interval: 0,
        orders_per_interval_limit: 1,
        emergency_latched: false,
        live_grant_active: false,
      },
      effective_loss: {
        basis: 'UTC_DAY_BASELINE',
        limit_krw: '50000',
        used_krw: '5000',
        admission_blocked: false,
        block_reasons: [],
      },
      feed: {
        source: 'UPBIT_PUBLIC_FEED',
        observation_close_at_utc: now,
        received_at_utc: now,
        freshness: 'FRESH',
      },
      capabilities: {
        can_pause: true,
        can_resume: false,
        can_stop: true,
        can_cancel_order: false,
        can_submit_orders: false,
        live_effects_enabled: false,
        explicit_approval_required: false,
      },
      mock_assumptions: null,
      admission_block_reasons: ['LIVE_TRADING_DISABLED'],
    },
    ...overrides,
  };
}

describe('LiveOpsWorkspace — 1-trip /desktop/ui/live-ops-bundle binding & lazy Upbit real account', () => {
  it('renders empty state + lazy Upbit real account panel when backend returns 0 LIVE roster rows', async () => {
    let bundleCalls = 0;
    let balanceCalls = 0;
    const now = '2026-12-08T00:00:00Z';

    const client = makeMockClient(
      () => {
        bundleCalls += 1;
        return {
          server_kst_date: '2026-12-08',
          server_utc_date: '2026-12-08',
          live_send_enabled: false,
          emergency_latched: false,
          trading_control: null,
          live_order_control: null,
          roster: [],
          active_session: null,
          active_strategy_name: null,
          dashboard: null,
          gate_model: null,
          orders: [],
          fills: [],
          baseline: null,
          decision_totals: null,
          decisions: [],
          selected_decision: null,
          live_status: liveStatus({
            state: 'NO_SESSION',
            session_id: null,
            market: null,
            headline_ko: '진행 중인 실투자 세션이 없습니다',
            cause_ko: '전략은 AI 에이전트가 시작합니다. 이 화면에서는 세션을 만들거나 시작하지 않습니다',
            next_action: nextAction({ who: 'AI' }),
            holdings: null,
          }),
        };
      },
      {
        upbit_account_balances: () => {
          balanceCalls += 1;
          return {
            venue: 'upbit',
            mode: 'LIVE_HTTP_READ',
            observed_at_utc: now,
            accounts_count: 1,
            balances: [{ currency: 'KRW', balance: '1250000', locked: '0', avg_buy_price: '0' }],
          };
        },
        upbit_orders_open: () => ({
          venue: 'upbit',
          exchange_read_mode: 'LIVE_READ',
          order_scope: 'OPEN',
          observed_at_utc: now,
          page: 1,
          limit: 50,
          returned_count: 0,
          records: [],
          next_page: null,
        }),
        upbit_orders_closed: () => ({
          venue: 'upbit',
          exchange_read_mode: 'LIVE_READ',
          order_scope: 'CLOSED',
          observed_at_utc: now,
          page: 1,
          limit: 50,
          returned_count: 0,
          records: [],
          next_page: null,
        }),
      },
    );

    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <WorkbenchProvider initialBalanceMasked
          initialClient={client}
          initialTransportMode="TAURI_CONNECTED"
          initialWorkspace="activity"
          disableAutoBootstrap
        >
          <LiveOpsWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );

    expect(screen.getByText('실거래 (Upbit 실계좌 LIVE)')).toBeInTheDocument();
    await waitFor(() =>
      expect(screen.getByTestId('band-title')).toHaveTextContent('진행 중인 실투자 세션이 없습니다'),
    );
    // The AI agent starts sessions: the band says so and offers no way to start one here.
    expect(screen.getByTestId('band-cause')).toHaveTextContent('전략은 AI 에이전트가 시작합니다');
    expect(screen.queryByTestId('band-primary')).toBeNull();
    expect(screen.getByTestId('band-who')).toHaveTextContent('AI가 합니다');
    expect(bundleCalls).toBe(1);

    // No MOCK filter or session creation UI exists
    expect(screen.queryByRole('button', { name: /MOCK/ })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /새 세션|새 자동화 세션/ })).not.toBeInTheDocument();

    // The account panel is under "자세히" (closed), and stays strictly lazy until [지금 조회] is clicked
    expect(screen.queryByRole('button', { name: '지금 조회' })).toBeNull();
    fireEvent.click(screen.getByTestId('live-details-toggle'));
    expect(balanceCalls).toBe(0);
    fireEvent.click(screen.getByRole('button', { name: '지금 조회' }));
    await waitFor(() => expect(balanceCalls).toBe(1));
    await waitFor(() => expect(screen.getByText('KRW')).toBeInTheDocument());
  });

  function renderLive(client: McpDesktopClient) {
    return render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialBalanceMasked
          initialClient={client}
          initialTransportMode="TAURI_CONNECTED"
          initialWorkspace="activity"
          disableAutoBootstrap
        >
          <LiveOpsWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
  }

  it('shows one failure in the roster and the main pane, never "no sessions" beside "failed to load"', async () => {
    renderLive(
      makeMockClient(() => {
        throw new Error('sqlite busy');
      }),
    );
    await waitFor(() => expect(screen.getAllByRole('alert')).toHaveLength(2));
    for (const alert of screen.getAllByRole('alert')) {
      expect(alert).toHaveTextContent('불러오지 못했습니다');
    }
    expect(screen.queryByText('활성 실거래(LIVE) 전략 세션이 없습니다')).not.toBeInTheDocument();
    expect(screen.queryByText('등록된 실거래(LIVE) 세션이 없습니다.')).not.toBeInTheDocument();
    expect(screen.getAllByRole('button', { name: '재조회' }).length).toBeGreaterThan(0);
  });

  it('shows skeletons while the first read is pending, not the empty copy', () => {
    const hang = new Promise<Response>(() => {});
    const never = new McpDesktopClient({
      baseUrl: 'http://127.0.0.1:49999',
      token: 'a'.repeat(64),
      fetchFn: () => hang,
    });
    renderLive(never);
    expect(screen.getAllByRole('status', { name: /조회 중/ }).length).toBeGreaterThan(0);
    expect(screen.queryByText('활성 실거래(LIVE) 전략 세션이 없습니다')).not.toBeInTheDocument();
  });

  it('renders active LIVE session, 6-cell gate_model, resolved_conditions, server KST date, and lazy Upbit tab from 1 bundle request', async () => {
    const bundleRequests: Array<Record<string, unknown>> = [];
    let balanceCalls = 0;
    const now = '2026-12-08T00:00:00Z';
    const session = makeAutomationSession();
    const policyRevision = {
      snapshot: {
        reference: session.policy_ref,
        revision_number: 5,
        parent_revision_id: null,
        family: 'S3',
        origin: 'BUILTIN',
        definition: {
          schema_version: '1.0',
          name: 'S3 RSI 눌림목',
          description: '',
          program: { kind: 'BUILTIN', strategy: { kind: 'S3' } },
        },
      },
      request_id: 'req-pol-01',
      created_at: now,
    } as unknown as PolicyRevision;

    const decisionRow = {
      decision_id: { family: 'automation' as const, intent_id: 'intent-btc-01' },
      market: 'KRW-BTC',
      decision_time: now,
      period_placement: 'in_period' as const,
      policy_ref: session.policy_ref,
      saved_fact_digest: 'f'.repeat(64),
      strategy_action: 'HOLD',
      constrained_action: 'HOLD',
      execution_state: 'NO_ORDER',
      reasons: [{ stage: 'STRATEGY', code: 'UNMET', label_ko: 'RSI 진입 기준 미달' }],
    };

    const decisionDetailObj: DecisionAnalysisDecisionDetail = {
      row: decisionRow,
      explanation: {
        schema_version: '1.0',
        policy_ref: session.policy_ref,
        decision_time: now,
        strategy_action: 'HOLD',
        constrained_action: 'HOLD',
        execution_state: 'NO_ORDER',
        matched_rule_id: null,
        condition_trace_capture: 'CAPTURED',
        condition_trace: [
          {
            scope: { kind: 'BUILTIN_STRATEGY', strategy: 'S3' },
            ast_path: 'builtin:entry:rsi_lt_entry_threshold',
            role: 'ENTRY',
            outcome: { status: 'FALSE' },
            engine_result: false,
            evidence: { kind: 'COMPARISON', left: 71.2, comparison: 'LT', right: 68 },
          },
        ],
        reasons: [{ stage: 'STRATEGY', code: 'UNMET', label_ko: 'RSI 진입 기준 미달' }],
        orders: [],
        fills: [],
      },
    };

    const client = makeMockClient(
      (req) => {
        bundleRequests.push(req);
        return {
          server_kst_date: '2026-12-08',
          server_utc_date: '2026-12-07',
          live_send_enabled: false,
          emergency_latched: false,
          trading_control: null,
          live_order_control: null,
          roster: [
            {
              session,
              strategy_name: 'S3 RSI 눌림목',
              sort_rank: 2,
              status_view: {
                glyph: 'ok',
                state_label: '실행 중',
                mode_glyph: null,
                mode_label: 'LIVE · 전송 OFF',
                combined_label: 'LIVE · 전송 OFF · 실행 중',
                stop_only: false,
                has_row_warning: false,
                has_error: false,
              },
            },
          ],
          active_session: session,
          active_strategy_name: 'S3 RSI 눌림목',
          dashboard: {
            session,
            observed_at_utc: new Date().toISOString(),
            feed_observed_at_utc: now,
            market_readiness: null,
            protection_availability: {
              status: 'BLOCKED',
              strategy_quantity: '0.00123456',
              hard_stop_configured: false,
              blockers: ['HARD_STOP_NOT_CONFIGURED', 'INSUFFICIENT_FREE_BALANCE'],
            },
            market_regime: {
              status: 'READY',
              source_cutoff_utc: now,
              observation: { label: 'TREND_UP', classifier_revision: 'regime-v2' },
            },
            entry_readiness: null,
            daily_debrief: null,
            review: null,
            review_limit_reached: false,
          },
          gate_model: {
            headline: {
              glyph: 'off',
              text: '신규 진입 보류 · 사유 1건 — 실주문 전송 꺼짐',
              text_with_glyph: '○ 신규 진입 보류 · 사유 1건 — 실주문 전송 꺼짐',
              reason_count: 1,
              reasons: ['실주문 전송 꺼짐'],
              raw_reasons: ['TRANSMISSION_BLOCKED'],
              can_enter: false,
            },
            cells: [
              {
                id: 'control_transmission',
                title: '제어·전송',
                glyph: 'off',
                headline: 'LIVE · 전송 OFF',
                detail: '실주문 전송 꺼짐 · 확인됨',
                masked_sensitive: false,
                raw_value_krw: null,
                raw_limit_krw: null,
                ratio_pct: null,
              },
              {
                id: 'realtime_market',
                title: '실시간 시세',
                glyph: 'ok',
                headline: '시세 정상',
                detail: '확정 봉 최신',
                masked_sensitive: false,
                raw_value_krw: null,
                raw_limit_krw: null,
                ratio_pct: null,
              },
              {
                id: 'order_reconciliation',
                title: '주문·대조',
                glyph: 'off',
                headline: '주문 보류',
                detail: '주문 제출 비활성',
                masked_sensitive: false,
                raw_value_krw: null,
                raw_limit_krw: null,
                ratio_pct: null,
              },
              {
                id: 'daily_loss',
                title: '일일 손실',
                glyph: 'ok',
                headline: '₩5,000 / ₩50,000',
                detail: 'UTC 일자 기준선',
                masked_sensitive: true,
                raw_value_krw: '5000',
                raw_limit_krw: '50000',
                ratio_pct: 10,
              },
              {
                id: 'daily_notional_open_orders',
                title: '일일 주문·미체결',
                glyph: 'ok',
                headline: '₩100,000 / ₩500,000',
                detail: '미체결 0 / 2건',
                masked_sensitive: true,
                raw_value_krw: '100000',
                raw_limit_krw: '500000',
                ratio_pct: 20,
              },
              {
                id: 'entry_quota',
                title: '진입 한도',
                glyph: 'ok',
                headline: '2 / 3회',
                detail: '추가 진입 가능',
                masked_sensitive: false,
                raw_value_krw: null,
                raw_limit_krw: null,
                ratio_pct: 66.7,
              },
            ],
            raw_reasons: ['TRANSMISSION_BLOCKED'],
          },
          orders: [],
          fills: [],
          baseline: {
            session_id: session.session_id,
            account_identity: session.account_identity,
            mode: 'LIVE',
            day_utc: '2026-12-07',
            admission_blocked: false,
            block_reasons: [],
            baseline: {
              baseline_id: 'base-01',
              account_identity: session.account_identity,
              mode: 'LIVE',
              day_utc: '2026-12-07',
              reference_time_utc: now,
              recorded_at_utc: now,
              source: 'EXCHANGE_OBSERVED_DAY_START',
              verification_state: 'VERIFIED',
              sufficient_for_risk_admission: true,
              total_equity_krw: '9950000',
              assets: [],
              exchange_evidence: null,
              block_reasons: [],
              baseline_digest: 'e'.repeat(64),
              request_id: null,
              operator_note: null,
            },
          },
          decision_totals: {
            decisions: 4,
            decisions_with_time: 4,
            unplaced_decisions: 0,
            strategy: { buy: 0, sell: 0, hold: 4, not_evaluated: 0, not_captured: 0 },
            constrained: { buy: 0, sell: 0, hold: 4, not_evaluated: 0, not_captured: 0 },
            execution: {
              not_evaluated: 0,
              no_order: 4,
              rejected: 0,
              pending: 0,
              filled: 0,
              partially_filled: 0,
              cancelled: 0,
              expired: 0,
              not_captured: 0,
            },
            orders: 1,
            fills: 2,
            reasons: [],
          },
          decisions: [decisionRow],
          live_status: liveStatus({ detail_codes: ['TRANSMISSION_BLOCKED'] }),
          selected_decision: {
            row: decisionRow,
            detail: decisionDetailObj,
            policy_revision: policyRevision,
            resolved_conditions: [
              {
                ast_path: 'builtin:entry:rsi_lt_entry_threshold',
                tier: 1,
                role: 'ENTRY',
                role_label: '진입',
                display_name: 'RSI 눌림목 진입 (RSI(14) < 68)',
                expression: 'RSI(14) < 68',
                outcome: {
                  status: 'FALSE',
                  reason: null,
                  label: '미충족',
                  detail_label: '미충족',
                  tone: 'err',
                  is_short_circuited: false,
                },
                evidence: {
                  text: '71.2 ≮ 68.0',
                  sr_text: '71.2, 68.0 미만 아님',
                  kind_label: '값 비교',
                },
                raw_trace: decisionDetailObj.explanation.condition_trace[0]!,
              },
            ],
          },
        };
      },
      {
        upbit_account_balances: () => {
          balanceCalls += 1;
          return {
            venue: 'upbit',
            mode: 'LIVE_HTTP_READ',
            observed_at_utc: now,
            accounts_count: 1,
            balances: [{ currency: 'KRW', balance: '4820450', locked: '0', avg_buy_price: '0' }],
          };
        },
        upbit_orders_open: () => ({
          venue: 'upbit',
          exchange_read_mode: 'LIVE_READ',
          order_scope: 'OPEN',
          observed_at_utc: now,
          page: 1,
          limit: 50,
          returned_count: 0,
          records: [],
          next_page: null,
        }),
        upbit_orders_closed: () => ({
          venue: 'upbit',
          exchange_read_mode: 'LIVE_READ',
          order_scope: 'CLOSED',
          observed_at_utc: now,
          page: 1,
          limit: 50,
          returned_count: 0,
          records: [],
          next_page: null,
        }),
      },
    );

    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <WorkbenchProvider initialBalanceMasked
          initialClient={client}
          initialTransportMode="TAURI_CONNECTED"
          initialWorkspace="activity"
          disableAutoBootstrap
        >
          <LiveOpsWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );

    // 0. The default view is the status band: no raw code, no 64-character id, no rule table.
    const bandCard = await screen.findByTestId('live-status-band');
    expect(bandCard.textContent).not.toMatch(/[A-Z][A-Z0-9]*(?:_[A-Z0-9]+)+/);
    expect(screen.getByTestId('live-details-toggle')).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByLabelText('신규 진입 준비도')).toBeNull();
    expect(document.body.textContent).not.toContain(session.session_id);
    expect(document.body.textContent).not.toContain('TRANSMISSION_BLOCKED');
    fireEvent.click(screen.getByTestId('live-details-toggle'));
    expect(screen.getByTestId('live-details-toggle')).toHaveAttribute('aria-expanded', 'true');
    // The readable gate comes first; the raw codes stay closed until their own control is used.
    expect(screen.queryByTestId('live-detail-codes')).toBeNull();
    fireEvent.click(screen.getByTestId('live-detail-codes-toggle'));
    expect(within(screen.getByTestId('live-detail-codes')).getByText('TRANSMISSION_BLOCKED')).toBeInTheDocument();

    // 1. 1-trip bundle request sent with kst_date: null (no client clock override)
    await waitFor(() => expect(screen.getByText('2 / 3회')).toBeInTheDocument());
    const protection = screen.getByTestId('position-protection');
    expect(protection).toHaveTextContent('손절 미설정');
    expect(protection).toHaveTextContent('손절 주문 전송 차단');
    expect(protection).toHaveTextContent('매도 가능 수량 부족');
    expect(protection).toHaveTextContent('전략 보유량 ••••••');
    expect(protection.outerHTML).not.toContain('0.00123456');
    // The evidence line names the session and policy revision and prints received time in KST.
    const evidence = screen.getByTestId('evidence-line');
    expect(evidence).toHaveTextContent(session.session_id);
    expect(evidence).toHaveTextContent(`${session.policy_ref.policy_id}@${session.policy_ref.revision_id}`);
    expect(within(evidence).getAllByTitle(/ UTC$/).length).toBeGreaterThan(0);
    // The three clocks this screen declares always render; a missing one reads "기록 없음", never vanishes.
    for (const label of ['마지막 확정 봉', '잔고 관측', '수신']) expect(evidence).toHaveTextContent(label);
    expect(evidence.textContent).not.toMatch(/\d{2}:\d{2}:\d{2}Z/);
    expect(bundleRequests).toHaveLength(1);
    expect(bundleRequests[0]).toEqual({
      selected_session_id: null,
      kst_date: null,
      selected_intent_id: null,
    });

    // 2. Session header strategy name + GateModelDto with default privacy mask
    expect(screen.getByText(/S3 RSI 눌림목/)).toBeInTheDocument();
    const gateSection = screen.getByLabelText('신규 진입 준비도');
    expect(
      within(gateSection).getByText('근본 원인 · 실주문 전송이 꺼져 있습니다'),
    ).toBeInTheDocument();
    expect(within(gateSection).queryByText('₩5,000')).not.toBeInTheDocument();
    expect(within(gateSection).getAllByText('••••••').length).toBeGreaterThanOrEqual(2);

    // 3. DecisionDetail directly renders backend resolved_conditions without raw ast_path
    const decisionSection = screen.getByLabelText('판단 상세');
    expect(
      within(decisionSection).getAllByText(/RSI 눌림목 진입 \(RSI\(14\) < 68\)/).length,
    ).toBeGreaterThan(0);
    expect(within(decisionSection).getByText('71.2 ≮ 68.0')).toBeInTheDocument();
    expect(within(decisionSection).queryByText('builtin:entry:rsi_lt_entry_threshold')).not.toBeInTheDocument();

    // 4. Daily review tab initializes date picker from bundle.server_kst_date
    const blotterSection = screen.getByLabelText('블로터');
    fireEvent.click(within(blotterSection).getByText('일일 복기'));
    const dateInput = within(blotterSection).getByLabelText('복기 일자 (KST)') as HTMLInputElement;
    expect(dateInput.value).toBe('2026-12-08');
    expect(within(blotterSection).getByText('거래소 개시 시점 관측')).toBeInTheDocument();

    // 5. Upbit real-account tab stays strictly lazy until [지금 조회] is pressed
    fireEvent.click(within(blotterSection).getByText('실계좌 조회·대조'));
    expect(balanceCalls).toBe(0);
    fireEvent.click(within(blotterSection).getByRole('button', { name: '지금 조회' }));
    await waitFor(() => expect(balanceCalls).toBe(1));
  });
});

describe('LiveOpsWorkspace — daily debrief Alexandria receipt verification', () => {
  const NOW = '2026-12-08T00:00:00Z';
  const MATCHING_DIGEST = 'd'.repeat(64);
  const DIFFERENT_DIGEST = 'e'.repeat(64);

  function makeDebrief(overrides: Partial<AutomationDailyDebrief> = {}): AutomationDailyDebrief {
    return {
      schema_version: 'spot-lab-automation-daily-debrief-v1',
      session_id: 'sess-live-1',
      account_identity: 'acct-upbit-1',
      mode: 'LIVE',
      kst_date: '2026-12-08',
      kst_day_start_utc: '2026-12-07T15:00:00Z',
      kst_day_end_utc: '2026-12-08T15:00:00Z',
      observed_until_utc: NOW,
      missing_from_utc: null,
      completeness: 'PARTIAL_CUTOFF',
      source_digest: MATCHING_DIGEST,
      opening_equity_krw: '10000000',
      observed_equity_krw: '10050000',
      observed_equity_at_utc: NOW,
      account_equity_change_krw: '50000',
      intraday_realized_pnl_krw: '50000',
      intraday_net_pnl_krw: '49500',
      cumulative_session_net_pnl_krw: '49500',
      session_mark_at_utc: NOW,
      intraday_fees_krw: '500',
      executed_fill_count: 1,
      late_received_fill_count: 0,
      balance_reconciliation_delta_krw: '0',
      balance_reconciled: true,
      unavailable_reasons: [],
      alexandria_receipt: null,
      ...overrides,
    };
  }

  function makeReceipt(overrides: Partial<AlexandriaDebriefReceipt> = {}): AlexandriaDebriefReceipt {
    const account = overrides.account_identity ?? 'acct-upbit-1';
    const kstDate = overrides.kst_date ?? '2026-12-08';
    return {
      mode: 'LIVE',
      account_identity: account,
      kst_date: kstDate,
      logical_key: `backcraft/daily-debrief/${account}/${kstDate}`,
      source_digest: MATCHING_DIGEST,
      note_id: 'alex-note-20261208',
      note_content_hash: 'c'.repeat(64),
      canonical_identity_resolved: true,
      source_readable: true,
      indexed: null,
      duplicate_safe: true,
      vector_indexed: null,
      graph_linked: null,
      temporal_linked: null,
      provider_verified_at_utc: NOW,
      observed_at_utc: NOW,
      ...overrides,
    };
  }

  async function renderDailyReviewWithDebrief(options: {
    dailyDebrief: AutomationDailyDebrief | null;
    latestReceipt: AlexandriaDebriefReceipt | null;
  }) {
    const session = makeAutomationSession();
    const client = makeMockClient(() => ({
      server_kst_date: options.dailyDebrief?.kst_date ?? '2026-12-08',
      server_utc_date: '2026-12-08',
      live_send_enabled: false,
      emergency_latched: false,
      trading_control: null,
      live_order_control: null,
      roster: [
        {
          session,
          strategy_name: 'S3 RSI 눌림목',
          sort_rank: 2,
          status_view: {
            glyph: 'ok',
            state_label: '실행 중',
            mode_glyph: null,
            mode_label: 'LIVE · 전송 OFF',
            combined_label: 'LIVE · 전송 OFF · 실행 중',
            stop_only: false,
            has_row_warning: false,
            has_error: false,
          },
        },
      ],
      active_session: session,
      active_strategy_name: 'S3 RSI 눌림목',
      dashboard: {
        session,
        observed_at_utc: NOW,
        feed_observed_at_utc: NOW,
        market_readiness: null,
        market_regime: null,
        entry_readiness: null,
        daily_debrief: options.dailyDebrief,
        latest_alexandria_receipt: options.latestReceipt,
        review: null,
        review_limit_reached: false,
      },
      gate_model: null,
      orders: [],
      fills: [],
      baseline: {
        session_id: session.session_id,
        account_identity: session.account_identity,
        mode: 'LIVE',
        day_utc: '2026-12-08',
        admission_blocked: false,
        block_reasons: [],
        baseline: null,
      },
      decision_totals: null,
      decisions: [],
      selected_decision: null,
      live_status: liveStatus(),
    }));

    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialBalanceMasked
          initialClient={client}
          initialTransportMode="TAURI_CONNECTED"
          initialWorkspace="activity"
          disableAutoBootstrap
        >
          <LiveOpsWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );

    fireEvent.click(await screen.findByTestId('live-details-toggle'));
    const blotterSection = await screen.findByLabelText('블로터');
    fireEvent.click(within(blotterSection).getByRole('tab', { name: '일일 복기' }));
    return blotterSection;
  }

  it('keeps the selected debrief unconfirmed when dashboard.latest_alexandria_receipt is for another KST date', async () => {
    const blotter = await renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({ kst_date: '2026-12-08', alexandria_receipt: null }),
      latestReceipt: makeReceipt({ kst_date: '2026-12-07' }),
    });

    await waitFor(() =>
      expect(within(blotter).getByText('해당 일자의 복기 영수증이 아직 없습니다.')).toBeInTheDocument(),
    );
    expect(within(blotter).queryByRole('list', { name: '복기 영수증 검증' })).not.toBeInTheDocument();
  });

  it('keeps the selected debrief unconfirmed when dashboard.latest_alexandria_receipt has a mismatched source_digest', async () => {
    const blotter = await renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: MATCHING_DIGEST,
        alexandria_receipt: null,
      }),
      latestReceipt: makeReceipt({
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: DIFFERENT_DIGEST,
      }),
    });

    await waitFor(() =>
      expect(within(blotter).getByText('해당 일자의 복기 영수증이 아직 없습니다.')).toBeInTheDocument(),
    );
    expect(within(blotter).queryByRole('list', { name: '복기 영수증 검증' })).not.toBeInTheDocument();
  });

  it('renders confirmed receipt evidence when kst_date, account_identity, mode, and source_digest all match', async () => {
    const matchingReceipt = makeReceipt({
      kst_date: '2026-12-08',
      account_identity: 'acct-upbit-1',
      mode: 'LIVE',
      source_digest: MATCHING_DIGEST,
    });
    const blotter = await renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: MATCHING_DIGEST,
        alexandria_receipt: null,
      }),
      latestReceipt: matchingReceipt,
    });

    const receiptList = await within(blotter).findByRole('list', { name: '복기 영수증 검증' });
    expect(receiptList).toHaveTextContent('원본 읽기: 예');
    expect(receiptList).toHaveTextContent('식별자 검증: 예');
    expect(receiptList).toHaveTextContent('색인 반영: 미제공');
    expect(within(blotter).queryByText('해당 일자의 복기 영수증이 아직 없습니다.')).not.toBeInTheDocument();
  });

  it('fails closed on null debrief, account/mode mismatch, or mismatched debrief.alexandria_receipt', () => {
    const baseDebrief = makeDebrief();
    const matching = makeReceipt();

    expect(selectMatchingDebriefReceipt(null, matching)).toBeNull();
    expect(selectMatchingDebriefReceipt(baseDebrief, makeReceipt({ account_identity: 'acct-other' }))).toBeNull();
    expect(selectMatchingDebriefReceipt(baseDebrief, makeReceipt({ mode: 'MOCK' }))).toBeNull();
    expect(
      selectMatchingDebriefReceipt(
        makeDebrief({ alexandria_receipt: makeReceipt({ source_digest: DIFFERENT_DIGEST }) }),
        makeReceipt({ kst_date: '2026-12-07' }),
      ),
    ).toBeNull();
    expect(
      selectMatchingDebriefReceipt(makeDebrief({ source_digest: '' }), makeReceipt({ source_digest: '' })),
    ).toBeNull();

    const attached = makeReceipt({ note_id: 'alex-note-attached' });
    expect(selectMatchingDebriefReceipt(makeDebrief({ alexandria_receipt: attached }), matching)).toBe(attached);
    expect(selectMatchingDebriefReceipt(baseDebrief, matching)).toBe(matching);
  });

  it('keeps the selected session unconfirmed when only another session receipt exists on the same date, account, and mode', async () => {
    const siblingOnlyCompositeReceipt = makeReceipt({
      kst_date: '2026-12-08',
      account_identity: 'acct-upbit-1',
      mode: 'LIVE',
      source_digest: 'f'.repeat(64),
      source_digest_version: 'ACCOUNT_COMPOSITE_V1',
      session_digests: [
        {
          session_id: 'sess-live-other',
          source_digest: DIFFERENT_DIGEST,
          source_digest_version: 'V31_RECEIPT_SEQUENCE',
        },
      ],
    });
    const blotter = await renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({
        session_id: 'sess-live-1',
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: MATCHING_DIGEST,
        alexandria_receipt: null,
      }),
      latestReceipt: siblingOnlyCompositeReceipt,
    });

    await waitFor(() =>
      expect(within(blotter).getByText('해당 일자의 복기 영수증이 아직 없습니다.')).toBeInTheDocument(),
    );
    expect(within(blotter).queryByRole('list', { name: '복기 영수증 검증' })).not.toBeInTheDocument();
  });

  it('renders confirmed receipt evidence when a composite receipt explicitly binds the selected session digest', async () => {
    const compositeReceipt = makeReceipt({
      kst_date: '2026-12-08',
      account_identity: 'acct-upbit-1',
      mode: 'LIVE',
      source_digest: 'f'.repeat(64),
      source_digest_version: 'ACCOUNT_COMPOSITE_V1',
      session_digests: [
        {
          session_id: 'sess-live-1',
          source_digest: MATCHING_DIGEST,
          source_digest_version: 'V31_RECEIPT_SEQUENCE',
        },
        {
          session_id: 'sess-live-2',
          source_digest: DIFFERENT_DIGEST,
          source_digest_version: 'V31_RECEIPT_SEQUENCE',
        },
      ],
    });
    const blotter = await renderDailyReviewWithDebrief({
      dailyDebrief: makeDebrief({
        session_id: 'sess-live-1',
        kst_date: '2026-12-08',
        account_identity: 'acct-upbit-1',
        mode: 'LIVE',
        source_digest: MATCHING_DIGEST,
        alexandria_receipt: compositeReceipt,
      }),
      latestReceipt: compositeReceipt,
    });

    const receiptList = await within(blotter).findByRole('list', { name: '복기 영수증 검증' });
    expect(receiptList).toHaveTextContent('원본 읽기: 예');
    expect(receiptList).toHaveTextContent('식별자 검증: 예');
    expect(within(blotter).queryByText('해당 일자의 복기 영수증이 아직 없습니다.')).not.toBeInTheDocument();
  });

  it('fails closed for composite receipts missing the selected session, duplicate session entries, or server-side partial/pre-v31 rejection', () => {
    const baseDebrief = makeDebrief({
      session_id: 'sess-live-1',
      source_digest: MATCHING_DIGEST,
      alexandria_receipt: null,
    });

    const otherSessionOnly = makeReceipt({
      source_digest: 'f'.repeat(64),
      session_digests: [{ session_id: 'sess-live-2', source_digest: MATCHING_DIGEST }],
    });
    expect(selectMatchingDebriefReceipt(baseDebrief, otherSessionOnly)).toBeNull();

    const wrongDigestForSelectedSession = makeReceipt({
      source_digest: 'f'.repeat(64),
      session_digests: [
        { session_id: 'sess-live-1', source_digest: DIFFERENT_DIGEST },
        { session_id: 'sess-live-2', source_digest: MATCHING_DIGEST },
      ],
    });
    expect(selectMatchingDebriefReceipt(baseDebrief, wrongDigestForSelectedSession)).toBeNull();

    const duplicateSessionIds = makeReceipt({
      source_digest: 'f'.repeat(64),
      session_digests: [
        { session_id: 'sess-live-1', source_digest: MATCHING_DIGEST },
        { session_id: 'sess-live-1', source_digest: MATCHING_DIGEST },
      ],
    });
    expect(selectMatchingDebriefReceipt(baseDebrief, duplicateSessionIds)).toBeNull();

    const validComposite = makeReceipt({
      source_digest: 'f'.repeat(64),
      session_digests: [
        { session_id: 'sess-live-1', source_digest: MATCHING_DIGEST },
        { session_id: 'sess-live-2', source_digest: DIFFERENT_DIGEST },
      ],
    });
    expect(selectMatchingDebriefReceipt(baseDebrief, validComposite)).toBe(validComposite);

    // Server-side fail-closed reasons must never be overridden by latest_alexandria_receipt.
    expect(
      selectMatchingDebriefReceipt(
        makeDebrief({
          session_id: 'sess-live-1',
          source_digest: MATCHING_DIGEST,
          alexandria_receipt: null,
          unavailable_reasons: ['ALEXANDRIA_RECEIPT_PARTIAL_SESSION_COVERAGE'],
        }),
        validComposite,
      ),
    ).toBeNull();
    expect(
      selectMatchingDebriefReceipt(
        makeDebrief({
          session_id: 'sess-live-1',
          source_digest: MATCHING_DIGEST,
          alexandria_receipt: null,
          unavailable_reasons: ['ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY'],
        }),
        makeReceipt(),
      ),
    ).toBeNull();
  });
});

describe('LiveOpsWorkspace — account feed restart step', () => {
  it('navigates to the 웹소켓 workspace, where the restart lives, and sends nothing itself', async () => {
    const calls: string[] = [];
    const client = makeMockClient(
      () => ({
        server_kst_date: '2026-12-08',
        server_utc_date: '2026-12-08',
        live_send_enabled: false,
        emergency_latched: false,
        trading_control: null,
        live_order_control: null,
        roster: [],
        active_session: null,
        active_strategy_name: null,
        dashboard: null,
        gate_model: null,
        orders: [],
        fills: [],
        baseline: null,
        decision_totals: null,
        decisions: [],
        selected_decision: null,
        live_status: liveStatus({
          state: 'ACCOUNT_FEED_DOWN',
          headline_ko: '계좌 실시간 연결이 끊겼습니다',
          cause_ko: '연결이 돌아올 때까지 새 주문은 막힙니다',
          next_action: nextAction({ id: 'RESTART_ACCOUNT_FEED', label_ko: '계좌 연결 다시 시작 (데스크톱)', enabled: true, who: 'OWNER_DESKTOP' }),
        }),
      }),
      new Proxy({}, { get: (_t, name) => () => (calls.push(String(name)), {}) }),
    );
    function Where() {
      return <span data-testid="where">{useWorkbench().workspace}</span>;
    }
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider initialBalanceMasked initialClient={client} initialTransportMode="TAURI_CONNECTED" initialWorkspace="activity" disableAutoBootstrap>
          <LiveOpsWorkspace />
          <Where />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    fireEvent.click(await screen.findByRole('button', { name: '계좌 연결 다시 시작 (데스크톱)' }));
    expect(screen.getByTestId('where')).toHaveTextContent('connection');
    expect(calls.filter((name) => /restart|feed/i.test(name))).toEqual([]);
  });
});
