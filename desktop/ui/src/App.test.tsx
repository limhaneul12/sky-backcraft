import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';

vi.mock('lightweight-charts', () => {
  const makeChart = () => ({
    addSeries: vi.fn(() => ({ setData: vi.fn() })),
    timeScale: () => ({
      fitContent: vi.fn(),
      subscribeVisibleLogicalRangeChange: vi.fn(),
      setVisibleLogicalRange: vi.fn(),
    }),
    applyOptions: vi.fn(),
    remove: vi.fn(),
  });
  return {
    AreaSeries: 'AreaSeries',
    CandlestickSeries: 'CandlestickSeries',
    LineSeries: 'LineSeries',
    ColorType: { Solid: 'solid' },
    CrosshairMode: { Normal: 0 },
    createChart: vi.fn(makeChart),
    createSeriesMarkers: vi.fn(),
  };
});

import App from './App';
import { McpDesktopClient } from './lib/api';

function createTestQueryClient() {
  return new QueryClient({
    defaultOptions: {
      queries: { retry: false, staleTime: 0 },
    },
  });
}

function createMockDesktopFetch(
  toolHandlers: Record<string, (args: Record<string, unknown>) => unknown>,
  httpHandlers: Record<string, (body: unknown) => unknown> = {},
) {
  return vi.fn<typeof fetch>(async (input, init) => {
    const url = String(input);
    const body = init?.body ? JSON.parse(String(init.body)) : {};

    for (const [suffix, handler] of Object.entries(httpHandlers)) {
      if (url.endsWith(suffix)) {
        return new Response(JSON.stringify(handler(body)), { status: 200 });
      }
    }

    if (url.includes('/desktop/ui/')) {
      return new Response('not found', { status: 404 });
    }

    if (body.method === 'initialize') {
      return new Response(
        JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { protocolVersion: '2025-03-26' } }),
        { status: 200, headers: { 'Content-Type': 'application/json', 'mcp-session-id': 'test-sess' } },
      );
    }
    if (body.method === 'notifications/initialized') {
      return new Response(null, { status: 202 });
    }
    if (body.method === 'tools/call') {
      const handler = toolHandlers[body.params.name];
      const payload = handler ? handler(body.params.arguments ?? {}) : {};
      return new Response(
        JSON.stringify({
          jsonrpc: '2.0',
          id: body.id,
          result: { content: [{ type: 'text', text: JSON.stringify(payload) }], isError: false },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    }
    return new Response(JSON.stringify({}), { status: 200 });
  });
}

function createMockDesktopClient(
  toolHandlers: Record<string, (args: Record<string, unknown>) => unknown>,
  httpHandlers: Record<string, (body: unknown) => unknown> = {},
) {
  const mockFetch = createMockDesktopFetch(toolHandlers, httpHandlers);
  return new McpDesktopClient({
    baseUrl: 'http://127.0.0.1:49200',
    token: 'a'.repeat(64),
    fetchFn: mockFetch,
  });
}

describe('Sky Backcraft 5-Zone Workbench & Safety Invariants', () => {
  it('exposes explicit OFFLINE / DISCONNECTED state outside Tauri and shows amounts by default', () => {
    render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{ disableAutoBootstrap: true }}
      />,
    );

    expect(screen.getByText('서버 연결 끊김')).toBeInTheDocument();
    expect(screen.getByText('DESKTOP TRANSPORT OFFLINE')).toBeInTheDocument();
    // Amounts are visible on open (owner decision 2026-12-19) and the inspector starts closed
    expect(screen.getByText('금액 표시')).toBeInTheDocument();
    expect(document.querySelector('aside[aria-label="상세 원문 보기"]')).toBeNull();
  });

  it('enforces exact ENABLE_LIVE_ORDER_SENDING confirmation and opens 긴급 정지 from the rail', async () => {
    const nowIso = new Date().toISOString();
    const client = createMockDesktopClient({
      live_order_control: () => ({
        boot_epoch: 'epoch-20261120',
        live_order_control_available: true,
        live_trading_enabled: false,
        sequence: 7,
        observed_at_utc: nowIso,
        exchange_read_mode: 'LIVE_READ',
        order_admission_blocked: false,
        emergency_latched: false,
        confirmation_required: true,
      }),
      trading_control: () => ({
        exchange_read_mode: 'LIVE_READ',
        live_trading_enabled: false,
        state: 'STANDBY',
        sequence: 3,
        observed_at_utc: nowIso,
        order_admission_blocked: false,
        emergency_latched: false,
      }),
      automation_session_query: () => ({ items: [], returned_count: 0, total_count: 0 }),
      paper_session_query: () => ({ items: [], total_count: 0 }),
      storage_maintenance: () => ({
        sqlite: { allocated_bytes: 1024, live_bytes: 1024, reusable_bytes: 0, wal_bytes: 0, limit_bytes: 1073741824, effective_db_bytes: 1024 },
        raw_bytes: 0,
        sealed_ledger_bytes: 0,
        exports_bytes: 0,
        managed_backup_bytes: 0,
        managed_backup_count: 0,
        managed_backup_limit_bytes: 4294967296,
        managed_backup_limit_count: 8,
        total_managed_bytes: 1024,
      }),
    });

    render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{
          initialClient: client,
          initialTransportMode: 'TAURI_CONNECTED',
          disableAutoBootstrap: true,
        }}
      />,
    );

    // 1. 실주문 전송 모달: ENABLE_LIVE_ORDER_SENDING 정확 일치 요구
    await waitFor(() =>
      expect(screen.getByTestId('transmission-chip')).toHaveTextContent('실주문 전송 꺼짐'),
    );
    fireEvent.click(screen.getByTestId('transmission-chip'));
    await waitFor(() => expect(screen.getByText('epoch-20261120')).toBeInTheDocument());
    const enableBtn = screen.getByRole('button', { name: /실주문 전송 스위치 ON 활성화/ });
    expect(enableBtn).toBeDisabled();

    fireEvent.change(screen.getByPlaceholderText('ENABLE_LIVE_ORDER_SENDING'), {
      target: { value: 'ENABLE_LIVE_ORDER_SENDING' },
    });
    expect(enableBtn).toBeEnabled();
    fireEvent.keyDown(window, { key: 'Escape' });

    // 2. 레일의 긴급 정지 버튼이 긴급 정지 창을 엽니다. 창의 내용과 초점은 shell-chrome.test가 고정합니다.
    fireEvent.click(screen.getByRole('button', { name: /긴급 정지/ }));
    await waitFor(() => expect(screen.getByTestId('estop-consequences')).toBeInTheDocument());
  });

  it('binds Strategy & Backtest tab directly to 1-trip bundle, policy-detail and server CSV export', async () => {
    const nowIso = '2026-12-07T06:00:00Z';
    const bundleCalls: unknown[] = [];
    const policyDetailCalls: unknown[] = [];
    const pruneCalls: unknown[] = [];
    const csvCalls: unknown[] = [];
    const ledgerLimits: number[] = [];

    // Stub URL/anchor download APIs used by triggerCsvDownload in jsdom
    const origCreateObjectURL = URL.createObjectURL;
    const origRevokeObjectURL = URL.revokeObjectURL;
    URL.createObjectURL = vi.fn(() => 'blob:mock-csv');
    URL.revokeObjectURL = vi.fn();
    const anchorClickSpy = vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(() => {});

    try {
      const client = createMockDesktopClient(
        {
          history_query: () => ({
            items: [
              {
                run_id: 'run-btc-01',
                job_id: 'job-1',
                attempt_id: 'att-1',
                plan_id: 'plan-1',
                created_at: nowIso,
                status: 'COMPLETED',
                input_digest: 'a'.repeat(64),
                semantic_digest: 'b'.repeat(64),
                completed_models: 1,
                blocked_models: 0,
                failed_models: 0,
                model_count: 1,
                policy_revisions: [
                  { policy_id: 'pol-trend', revision_id: 'rev-1', definition_digest: 'c'.repeat(64) },
                ],
              },
            ],
            total_count: 1,
          }),
          result_query: (args) => {
            if (args.action === 'ledger') {
              ledgerLimits.push((args.query as { limit: number }).limit);
              return { items: [] };
            }
            return {};
          },
          automation_session_query: () => ({ items: [], returned_count: 0, total_count: 0 }),
        },
        {
          '/desktop/ui/policies-overview': () => ({
            total_count: 1,
            unreferenced_user_count: 0,
            items: [
              {
                policy_id: 'pol-trend',
                name: 'BTC 추세 돌파',
                description: 'EMA 크로스 전략',
                origin: 'USER',
                family: 'OTHER',
                head_revision_id: 'rev-1',
                revision_count: 1,
                created_at: nowIso,
                indicators_summary: ['EMA(20)', 'EMA(60)'],
                rules_summary: '규칙 1개 · 기본 HOLD',
                run_count: 1,
                active_paper_count: 0,
                active_live_count: 0,
                referenced: true,
              },
            ],
          }),
          '/desktop/ui/run-chart-bundle': (body) => {
            bundleCalls.push(body);
            return {
              summary: {
                run_id: 'run-btc-01',
                job_id: 'job-1',
                attempt_id: 'att-1',
                plan_id: 'plan-1',
                state: 'COMPLETED',
                input_digest: 'a'.repeat(64),
                semantic_digest: 'b'.repeat(64),
                policy_revisions: [
                  { policy_id: 'pol-trend', revision_id: 'rev-1', definition_digest: 'c'.repeat(64) },
                ],
                last_event_seq: 10,
                models: [
                  {
                    model_id: 'model-btc-trend',
                    market: 'KRW-BTC',
                    strategy: 'OTHER',
                    policy_ref: {
                      policy_id: 'pol-trend',
                      revision_id: 'rev-1',
                      definition_digest: 'c'.repeat(64),
                    },
                    status: 'COMPLETED',
                    last_event_seq: 10,
                    signal_count: 4,
                    order_event_count: 2,
                    fill_count: 2,
                    account_mark_count: 2,
                    episode_count: 1,
                    initial_cash: '10000000',
                    terminal_equity: '10450000',
                    total_fees: '5000',
                    total_return_ratio: '0.045',
                    win_rate: '1',
                    closed_positions: 1,
                  },
                ],
                validations: [],
                artifact_count: 1,
              },
              selected_model_id: 'model-btc-trend',
              model_costs: {
                run_id: 'run-btc-01',
                model_id: 'model-btc-trend',
                fill_count: 2,
                buy_notional: '5000000',
                sell_notional: '5455000',
                total_fees: '5000',
                price_cost_attribution: '0',
                price_cost_attribution_unit: 'KRW',
                terminal_equity: '10450000',
              },
              equity_chart: {
                run_id: 'run-btc-01',
                model_id: 'model-btc-trend',
                records: [
                  {
                    timestamp: nowIso,
                    equity: '10450000',
                    mark_price: '141000000',
                    drawdown_ratio: '-0.025',
                  },
                ],
                candles: [],
              },
              net_pnl: '450000',
              max_drawdown_ratio: '-0.025',
              ema_20: [{ time_utc: nowIso, value: 140000000 }],
              ema_60: [{ time_utc: nowIso, value: 138000000 }],
              markers: [{ time_utc: nowIso, side: 'BUY', text: '매수' }],
            };
          },
          '/desktop/ui/policy-detail': (body) => {
            policyDetailCalls.push(body);
            return {
              snapshot: {
                reference: { policy_id: 'pol-trend', revision_id: 'rev-1', definition_digest: 'c'.repeat(64) },
                revision_number: 1,
                parent_revision_id: null,
                family: 'OTHER',
                origin: 'USER',
                definition: {
                  schema_version: '1.0',
                  name: 'BTC 추세 돌파',
                  description: '서버에서 직접 로드한 전략 설명',
                  program: {
                    kind: 'RULES',
                    program: {
                      indicators: [],
                      states: [],
                      rules: [],
                      fallback: { kind: 'WEIGHT', value: { op: 'CONSTANT', value: 1 } },
                      signal_expiry: { kind: 'END_OF_RANGE' },
                    },
                  },
                },
              },
              request_id: 'req-pol-detail',
              created_at: nowIso,
            };
          },
          '/desktop/ui/storage-prune': (body) => {
            pruneCalls.push(body);
            return {
              target: 'strategies_and_runs',
              compacted: false,
              pruned_schedule_fires: 0,
              deleted_datasets: 0,
              deleted_jobs: 0,
              deleted_runs: 3,
              deleted_policies: 2,
              deleted_paper_sessions: 0,
              deleted_schedules: 0,
              reclaimed_bytes: 4096,
              before: { allocated_bytes: 0, live_bytes: 0, reusable_bytes: 0, wal_bytes: 0, limit_bytes: 1, utilization: 0, main_db_utilization: 0, effective_db_bytes: 0, effective_utilization: 0 },
              after: { allocated_bytes: 0, live_bytes: 0, reusable_bytes: 0, wal_bytes: 0, limit_bytes: 1, utilization: 0, main_db_utilization: 0, effective_db_bytes: 0, effective_utilization: 0 },
            };
          },
          '/desktop/ui/run-ledger-csv': (body) => {
            csvCalls.push(body);
            return {
              filename: 'sky-backcraft-run-btc-01-model-btc-trend-fills.csv',
              csv: 'run_id,model_id\nrun-btc-01,model-btc-trend\n',
              row_count: 2,
            };
          },
        },
      );

      render(
        <App
          queryClient={createTestQueryClient()}
          workbenchProps={{
            initialClient: client,
            initialTransportMode: 'TAURI_CONNECTED',
            initialWorkspace: 'research',
            disableAutoBootstrap: true,
          }}
        />,
      );

      // 1-trip run-chart-bundle populates backend Net PnL, MDD, EMA 20/60 overlays & markers
      await waitFor(() => expect(screen.getByText('−2.50%')).toBeInTheDocument());
      // The server refuses a ledger page above 100 rows.
      await waitFor(() => expect(ledgerLimits.length).toBeGreaterThan(0));
      expect(Math.max(...ledgerLimits)).toBeLessThanOrEqual(100);
      // Evidence and assumptions: what the projection carries is shown, the rest is missing.
      const assumptions = screen.getByLabelText('백테스트 가정');
      expect(assumptions).toHaveTextContent('초기 자본');
      expect(assumptions).toHaveTextContent('이 실행에 기록되지 않았습니다');
      expect(screen.getAllByTestId('evidence-line')[0]).toHaveTextContent('model-btc-trend');
      expect(screen.getAllByTestId('evidence-line')[0]).toHaveTextContent('pol-trend@rev-1');
      expect(bundleCalls).toHaveLength(1);

      // Amounts are visible by default: the backend net_pnl prints as is
      expect(screen.getByText('+₩450,000.00')).toBeInTheDocument();

      // Server-side CSV export in 1 call
      fireEvent.click(screen.getByRole('button', { name: 'CSV 내보내기' }));
      await waitFor(() =>
        expect(csvCalls).toEqual([
          { run_id: 'run-btc-01', model_id: 'model-btc-trend', section: 'fills' },
        ]),
      );

      // 1-trip policy-detail on expanding "전략 정의 보기"
      fireEvent.click(screen.getByRole('button', { name: /BTC 추세 돌파/ }));
      fireEvent.click(screen.getByRole('button', { name: '전략 정의 보기' }));
      await waitFor(() =>
        expect(screen.getByText(/서버에서 직접 로드한 전략 설명/)).toBeInTheDocument(),
      );
      expect(policyDetailCalls).toEqual([{ policy_id: 'pol-trend', run_id: 'run-btc-01' }]);

      // The prune lives in 설정 now; this screen offers no destructive control.
      expect(screen.queryByRole('button', { name: '미참조 전략·백테스트 정리' })).not.toBeInTheDocument();
      expect(pruneCalls).toEqual([]);
    } finally {
      anchorClickSpy.mockRestore();
      URL.createObjectURL = origCreateObjectURL;
      URL.revokeObjectURL = origRevokeObjectURL;
    }
  });
});
