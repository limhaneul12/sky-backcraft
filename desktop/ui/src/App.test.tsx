import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';

const chartSeriesDataCalls: unknown[] = [];
const chartMarkerCalls: unknown[] = [];

vi.mock('lightweight-charts', () => {
  const makeChart = () => ({
    addSeries: vi.fn(() => ({
      setData: vi.fn((data: unknown) => {
        chartSeriesDataCalls.push(data);
      }),
    })),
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
    createSeriesMarkers: vi.fn((_series: unknown, markers: unknown) => {
      chartMarkerCalls.push(markers);
    }),
  };
});

import App from './App';
import { McpDesktopClient } from './lib/api';
import type { DesktopBootstrapDto, RealtimeStatus } from './lib/contracts';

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

    if (url.endsWith('/desktop/ui/oauth-grants')) {
      return new Response(
        JSON.stringify({
          oauth_enabled: true,
          clients: [
            {
              client_id: 'claude-desktop-1',
              client_name: 'Claude Desktop',
              active_scopes: ['mcp', 'trading:read'],
              active_access_tokens: 1,
              active_refresh_tokens: 1,
            },
          ],
        }),
        { status: 200 },
      );
    }

    if (url.endsWith('/desktop/ui/policies-overview')) {
      return new Response(
        JSON.stringify({ total_count: 0, unreferenced_user_count: 0, items: [] }),
        { status: 200 },
      );
    }

    if (url.endsWith('/desktop/ui/datasets-catalog')) {
      return new Response(
        JSON.stringify({ total_count: 0, unreferenced_count: 0, items: [] }),
        { status: 200 },
      );
    }

    if (url.endsWith('/desktop/ui/resource-delete')) {
      return new Response(
        JSON.stringify({
          deleted: true,
          kind: body.kind ?? 'unknown',
          id: body.id ?? '',
          reclaimed_bytes: 0,
        }),
        { status: 200 },
      );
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
  it('exposes explicit OFFLINE / DISCONNECTED state outside Tauri and defaults balance privacy masking ON', () => {
    render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{ disableAutoBootstrap: true }}
      />,
    );

    expect(screen.getByText('OFFLINE / DISCONNECTED')).toBeInTheDocument();
    expect(screen.getByText('DESKTOP TRANSPORT OFFLINE')).toBeInTheDocument();
    // Privacy masking defaults ON and inspector defaults closed
    expect(screen.getByText('금액 숨김')).toBeInTheDocument();
    expect(document.querySelector('aside[aria-label="상세 원문 보기"]')).toBeNull();
  });

  it('opens Command Palette on Cmd+K and renders Global WebSocket Health Monitor telemetry', async () => {
    const realtimeStatus: RealtimeStatus = {
      observed_at_utc: '2026-11-20T06:00:00Z',
      market: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 1,
        last_received_at_utc: '2026-11-20T05:59:59Z',
        last_reconciled_at_utc: '2026-11-20T05:59:58Z',
        reconnect_count: 2,
        dropped_messages: 0,
        ready_for_decisions: true,
        received_event_count: 14820,
        events_last_60s: 24,
        disconnect_count: 2,
        last_reconnect_duration_ms: 1420,
        total_downtime_ms: 4800,
        recent_reconnects: [
          {
            disconnected_at_utc: '2026-11-20T04:00:00Z',
            reconnected_at_utc: '2026-11-20T04:00:01Z',
            duration_ms: 1420,
            reason: 'Remote EOF',
          },
        ],
        subscription_readiness: [
          {
            market: 'KRW-BTC',
            interval: 'h1',
            ready: true,
            blockers: [],
          },
        ],
        throughput_history: [
          { at_utc: '2026-11-20T05:59:40Z', events_per_min: 18, disconnected: false },
          { at_utc: '2026-11-20T05:59:50Z', events_per_min: 24, disconnected: false },
          { at_utc: '2026-11-20T06:00:00Z', events_per_min: 30, disconnected: false },
        ],
      },
      private: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 1,
        last_received_at_utc: '2026-11-20T05:59:50Z',
        last_reconciled_at_utc: '2026-11-20T05:59:45Z',
        reconnect_count: 1,
        dropped_messages: 0,
        ready_for_decisions: true,
        received_event_count: 312,
        events_last_60s: 4,
        disconnect_count: 1,
        last_reconnect_duration_ms: 980,
        total_downtime_ms: 980,
        recent_reconnects: [],
        throughput_history: [
          { at_utc: '2026-11-20T06:00:00Z', events_per_min: 4, disconnected: false },
        ],
      },
    };

    render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{
          disableAutoBootstrap: true,
          initialRealtimeStatus: realtimeStatus,
        }}
      />,
    );

    // Footer chip opens the 웹소켓 workspace -> immediately displays backend 3-bucket history
    fireEvent.click(screen.getByTitle('연결 상태 보기'));
    const drawer = screen.getByRole('region', { name: '전역 WebSocket 실시간 헬스 모니터' });
    expect(within(drawer).getByRole('heading', { name: '웹소켓' })).toBeInTheDocument();
    // Each feed draws its own lane from its own history: 3 market buckets, 1 account bucket.
    expect(within(drawer).getByText('분당 이벤트 유입')).toBeInTheDocument();
    expect(drawer.querySelectorAll('[title*="건/분"]')).toHaveLength(4);
    expect(screen.getByText('14,820')).toBeInTheDocument();
    expect(screen.getByText('Remote EOF')).toBeInTheDocument();
    expect(screen.getByText('KRW-BTC · h1')).toBeInTheDocument();

    // Cmd+K opens command palette
    fireEvent.keyDown(window, { key: 'k', metaKey: true });
    expect(screen.getByRole('dialog', { name: '커맨드 팔레트' })).toBeInTheDocument();
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(screen.queryByRole('dialog', { name: '커맨드 팔레트' })).not.toBeInTheDocument();
  });

  it('enforces exact ENABLE_LIVE_ORDER_SENDING confirmation and 30s 긴급 정지 acknowledgement', async () => {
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
      upbit_account_balances: () => ({ venue: 'upbit', mode: 'LIVE_HTTP_READ', observed_at_utc: nowIso, accounts_count: 0, balances: [] }),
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

    // 2. 긴급 정지 모달: 결과(되돌릴 수 없음, 모든 주문 중지, 포지션은 직접 처리)를 먼저 보여 주고, 확인은 한 번
    fireEvent.click(screen.getByRole('button', { name: /긴급 정지/ }));
    await waitFor(() =>
      expect(screen.getByTestId('estop-consequences')).toHaveTextContent('이 창에서 사유를 적어야만 해제할 수 있습니다'),
    );
    expect(screen.getByRole('button', { name: '취소' })).toHaveFocus();
    expect(screen.queryByRole('checkbox')).toBeNull();
    const estopSubmit = screen.getByRole('button', { name: /긴급 정지 실행/ });
    expect(estopSubmit).not.toHaveFocus();
  });

  it('assembles Live Ops supervision console with 6-cell gate, Korean decision rows + 5-section EvidenceRecord.decision, lazy baseline/account reads, and single can_cancel_order gate', async () => {
    const nowIso = new Date().toISOString();
    const policyRef = {
      policy_id: 'pol-1',
      revision_id: 'rev-05',
      definition_digest: 'a'.repeat(64),
    };
    const snapshotDigest = 'd'.repeat(64);
    let baselineCalls = 0;
    let balanceCalls = 0;

    const sessionFixture = {
      session_id: 'live-btc-h1-01',
      account_identity: 'acct-1',
      mode: 'LIVE' as const,
      state: 'RUNNING' as const,
      sequence: 12,
      policy_ref: policyRef,
      market: 'KRW-BTC',
      decision_interval: 'h1' as const,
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
      created_at_utc: nowIso,
      updated_at_utc: nowIso,
      last_finalized_candle_at: nowIso,
      last_balance_observed_at: nowIso,
      unresolved_order_count: 0,
      fill_count: 2,
      recovery_reason: null,
      account_risk: {
        balance: {
          source: 'UPBIT_LIVE_READ',
          observed_at_utc: nowIso,
          received_at_utc: nowIso,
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
          open_order_count: 1,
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
          observation_close_at_utc: nowIso,
          received_at_utc: nowIso,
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
    };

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
        state: 'RUNNING',
        sequence: 3,
        observed_at_utc: nowIso,
        order_admission_blocked: false,
        emergency_latched: false,
      }),
      automation_session_query: (args) => {
        if (args.action === 'list') {
          return {
            items: [sessionFixture],
            returned_count: 1,
            total_count: 1,
          };
        }
        if (args.action === 'dashboard') {
          return {
            session: sessionFixture,
            observed_at_utc: nowIso,
            feed_observed_at_utc: nowIso,
            market_readiness: null,
            market_regime: {
              status: 'READY',
              source_cutoff_utc: nowIso,
              observation: { label: 'TREND_UP', classifier_revision: 'regime-v2' },
            },
            entry_readiness: {
              execution_state: 'RUNNING',
              data_ready: true,
              trading_control_active: true,
              transmission_permitted: false,
              order_capable: false,
              active_holding_risk_krw: null,
              can_enter_new_position: false,
              entry_block_reasons: ['TRANSMISSION_BLOCKED'],
              cumulative_entries_used: 2,
              cumulative_entry_limit: 3,
            },
            daily_debrief: {
              schema_version: 'spot-lab-automation-daily-debrief-v1',
              session_id: 'live-btc-h1-01',
              account_identity: 'acct-1',
              mode: 'LIVE',
              kst_date: '2026-11-20',
              kst_day_start_utc: nowIso,
              kst_day_end_utc: nowIso,
              observed_until_utc: nowIso,
              missing_from_utc: null,
              completeness: 'PARTIAL_CUTOFF',
              source_digest: 'b'.repeat(64),
              opening_equity_krw: '10000000',
              observed_equity_krw: '10094300',
              observed_equity_at_utc: nowIso,
              account_equity_change_krw: '94300',
              intraday_realized_pnl_krw: '84200.00',
              intraday_net_pnl_krw: '79150.00',
              cumulative_session_net_pnl_krw: '506800',
              session_mark_at_utc: nowIso,
              intraday_fees_krw: '5050.00',
              executed_fill_count: 2,
              late_received_fill_count: 0,
              balance_reconciliation_delta_krw: '0',
              balance_reconciled: true,
              unavailable_reasons: [],
              alexandria_receipt: {
                mode: 'LIVE',
                account_identity: 'acct-1',
                kst_date: '2026-11-20',
                logical_key: 'k',
                source_digest: 'b'.repeat(64),
                note_id: 'alex-note-01',
                note_content_hash: 'c'.repeat(64),
                canonical_identity_resolved: true,
                source_readable: true,
                indexed: null,
                duplicate_safe: true,
                vector_indexed: null,
                graph_linked: null,
                temporal_linked: null,
                provider_verified_at_utc: nowIso,
                observed_at_utc: nowIso,
              },
            },
            review: null,
            review_limit_reached: false,
          };
        }
        if (args.action === 'baseline') {
          baselineCalls += 1;
          return {
            session_id: 'live-btc-h1-01',
            account_identity: 'acct-1',
            mode: 'LIVE',
            day_utc: '2026-11-20',
            admission_blocked: false,
            block_reasons: [],
            baseline: {
              baseline_id: 'base-01',
              account_identity: 'acct-1',
              mode: 'LIVE',
              day_utc: '2026-11-20',
              reference_time_utc: nowIso,
              recorded_at_utc: nowIso,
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
          };
        }
        if (args.action === 'ledger') {
          return {
            orders: [
              {
                client_identifier: 'ord-live-reserved-01',
                intent_id: 'intent-01',
                market: 'KRW-BTC',
                side: 'BID',
                state: 'OPEN',
                venue_order_uuid: 'uuid-01',
                requested_notional_krw: '100000',
                reserved_fee_krw: '50',
                executed_volume: '0',
                paid_fee_krw: '0',
                locked_quote_krw: '100050',
                locked_base: null,
                trade_count: 0,
                created_at_utc: nowIso,
                updated_at_utc: nowIso,
              },
            ],
            fills: [],
            next_sequence: null,
          };
        }
        return { orders: [], fills: [], next_sequence: null };
      },
      decision_analysis_query: (args) => {
        if (args.action === 'overview') {
          return {
            action: 'overview',
            schema_version: '1.0',
            source_snapshot: {
              selection: {
                population: {
                  source: { family: 'automation', session_id: 'live-btc-h1-01' },
                  period: { start: nowIso, end: nowIso },
                  market: 'KRW-BTC',
                },
                fence: { family: 'automation', snapshot_digest: snapshotDigest },
              },
              mode: 'LIVE',
              policy_ref: policyRef,
            },
            population_complete: true,
            totals: {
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
          };
        }
        if (args.action === 'decisions') {
          return {
            page: {
              items: [
                {
                  decision_id: { family: 'automation', intent_id: 'intent-btc-01' },
                  market: 'KRW-BTC',
                  decision_time: nowIso,
                  period_placement: 'in_period',
                  policy_ref: policyRef,
                  saved_fact_digest: 'f'.repeat(64),
                  strategy_action: 'HOLD',
                  constrained_action: 'HOLD',
                  execution_state: 'NO_ORDER',
                  reasons: [{ stage: 'STRATEGY', code: 'UNMET', label_ko: 'RSI 진입 기준 미달' }],
                },
              ],
              total_count: 1,
              returned_count: 1,
            },
          };
        }
        if (args.action === 'decision') {
          return {
            decision: {
              row: {
                decision_id: { family: 'automation', intent_id: 'intent-btc-01' },
                market: 'KRW-BTC',
                decision_time: nowIso,
                period_placement: 'in_period',
                policy_ref: policyRef,
                saved_fact_digest: 'f'.repeat(64),
                strategy_action: 'HOLD',
                constrained_action: 'HOLD',
                execution_state: 'NO_ORDER',
                reasons: [{ stage: 'STRATEGY', code: 'UNMET', label_ko: 'RSI 진입 기준 미달' }],
              },
              explanation: {
                schema_version: '1.0',
                policy_ref: policyRef,
                decision_time: nowIso,
                strategy_action: 'HOLD',
                constrained_action: 'HOLD',
                execution_state: 'NO_ORDER',
                matched_rule_id: null,
                condition_trace_capture: 'CAPTURED',
                condition_trace: [
                  {
                    scope: { kind: 'BUILTIN_STRATEGY', strategy: 'S3' },
                    ast_path: 'builtin:entry:rsi_lt_entry_threshold',
                    role: 'UNSPECIFIED',
                    outcome: { status: 'FALSE' },
                    engine_result: false,
                    evidence: { kind: 'COMPARISON', left: 71.2, comparison: 'LT', right: 68 },
                  },
                ],
                reasons: [{ stage: 'STRATEGY', code: 'UNMET', label_ko: 'RSI 진입 기준 미달' }],
                orders: [],
                fills: [],
              },
            },
          };
        }
        return {};
      },
      policy_query: (args) => {
        if (args.action === 'get') {
          return {
            snapshot: {
              reference: policyRef,
              revision_number: 5,
              parent_revision_id: null,
              family: 'S3',
              origin: 'BUILTIN',
              definition: {
                schema_version: '1.0',
                name: 'S3 RSI 눌림목',
                description: '',
                program: {
                  kind: 'BUILTIN',
                  strategy: {
                    kind: 'S3',
                    trend_length: 50,
                    rsi_length: 14,
                    entry_threshold: 68,
                    exit_threshold: 75,
                    max_holding_bars: 12,
                    signal_expiry_bars: 3,
                  },
                },
              },
            },
            request_id: 'req-pol-01',
            created_at: nowIso,
          };
        }
        return { items: [], total_count: 0, returned_count: 0 };
      },
      upbit_account_balances: () => {
        balanceCalls += 1;
        return {
          venue: 'upbit',
          mode: 'LIVE_HTTP_READ',
          observed_at_utc: nowIso,
          accounts_count: 1,
          balances: [{ currency: 'KRW', balance: '4820450', locked: '0', avg_buy_price: '0' }],
        };
      },
      upbit_orders_open: () => ({
        venue: 'upbit',
        exchange_read_mode: 'LIVE_READ',
        order_scope: 'OPEN',
        observed_at_utc: nowIso,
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
        observed_at_utc: nowIso,
        page: 1,
        limit: 50,
        returned_count: 0,
        records: [],
        next_page: null,
      }),
    },
    {
      '/desktop/ui/live-ops-bundle': () => {
        const liveOrderControlFixture = {
          boot_epoch: 'epoch-20261120',
          live_order_control_available: true,
          live_trading_enabled: false,
          sequence: 7,
          observed_at_utc: nowIso,
          exchange_read_mode: 'LIVE_READ' as const,
          order_admission_blocked: false,
          emergency_latched: false,
          confirmation_required: true,
        };
        const tradingControlFixture = {
          exchange_read_mode: 'LIVE_READ' as const,
          live_trading_enabled: false,
          state: 'RUNNING' as const,
          sequence: 3,
          observed_at_utc: nowIso,
          order_admission_blocked: false,
          emergency_latched: false,
        };
        const decisionRow = {
          decision_id: { family: 'automation' as const, intent_id: 'intent-btc-01' },
          market: 'KRW-BTC',
          decision_time: nowIso,
          period_placement: 'in_period' as const,
          policy_ref: policyRef,
          saved_fact_digest: 'f'.repeat(64),
          strategy_action: 'HOLD',
          constrained_action: 'HOLD',
          execution_state: 'NO_ORDER',
          reasons: [{ stage: 'STRATEGY', code: 'UNMET', label_ko: 'RSI 진입 기준 미달' }],
        };
        const traceRow = {
          scope: { kind: 'BUILTIN_STRATEGY' as const, strategy: 'S3' as const },
          ast_path: 'builtin:entry:rsi_lt_entry_threshold',
          role: 'UNSPECIFIED' as const,
          outcome: { status: 'FALSE' as const },
          engine_result: false,
          evidence: { kind: 'COMPARISON' as const, left: 71.2, comparison: 'LT' as const, right: 68 },
        };
        return {
          server_kst_date: '2026-11-20',
          server_utc_date: '2026-11-20',
          live_send_enabled: false,
          emergency_latched: false,
          trading_control: tradingControlFixture,
          live_order_control: liveOrderControlFixture,
          roster: [
            {
              session: sessionFixture,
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
          active_session: sessionFixture,
          active_strategy_name: 'S3 RSI 눌림목',
          dashboard: {
            session: sessionFixture,
            observed_at_utc: nowIso,
            feed_observed_at_utc: nowIso,
            market_readiness: null,
            market_regime: {
              status: 'READY',
              source_cutoff_utc: nowIso,
              observation: { label: 'TREND_UP', classifier_revision: 'regime-v2' },
            },
            entry_readiness: {
              execution_state: 'RUNNING',
              data_ready: true,
              trading_control_active: true,
              transmission_permitted: false,
              order_capable: false,
              active_holding_risk_krw: null,
              can_enter_new_position: false,
              entry_block_reasons: ['TRANSMISSION_BLOCKED'],
              cumulative_entries_used: 2,
              cumulative_entry_limit: 3,
            },
            daily_debrief: {
              schema_version: 'spot-lab-automation-daily-debrief-v1',
              session_id: 'live-btc-h1-01',
              account_identity: 'acct-1',
              mode: 'LIVE',
              kst_date: '2026-11-20',
              kst_day_start_utc: nowIso,
              kst_day_end_utc: nowIso,
              observed_until_utc: nowIso,
              missing_from_utc: null,
              completeness: 'PARTIAL_CUTOFF',
              source_digest: 'b'.repeat(64),
              opening_equity_krw: '10000000',
              observed_equity_krw: '10094300',
              observed_equity_at_utc: nowIso,
              account_equity_change_krw: '94300',
              intraday_realized_pnl_krw: '84200.00',
              intraday_net_pnl_krw: '79150.00',
              cumulative_session_net_pnl_krw: '506800',
              session_mark_at_utc: nowIso,
              intraday_fees_krw: '5050.00',
              executed_fill_count: 2,
              late_received_fill_count: 0,
              balance_reconciliation_delta_krw: '0',
              balance_reconciled: true,
              unavailable_reasons: [],
              alexandria_receipt: {
                mode: 'LIVE',
                account_identity: 'acct-1',
                kst_date: '2026-11-20',
                logical_key: 'k',
                source_digest: 'b'.repeat(64),
                note_id: 'alex-note-01',
                note_content_hash: 'c'.repeat(64),
                canonical_identity_resolved: true,
                source_readable: true,
                indexed: null,
                duplicate_safe: true,
                vector_indexed: null,
                graph_linked: null,
                temporal_linked: null,
                provider_verified_at_utc: nowIso,
                observed_at_utc: nowIso,
              },
            },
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
                headline: '정상',
                detail: '시세 정상',
                masked_sensitive: false,
                raw_value_krw: null,
                raw_limit_krw: null,
                ratio_pct: null,
              },
              {
                id: 'order_reconciliation',
                title: '주문·대조',
                glyph: 'ok',
                headline: '정상',
                detail: '미해결 주문 0건',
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
                detail: 'UTC 일일 기준',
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
                detail: '미체결 1 / 2건',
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
                detail: '잔여 1회',
                masked_sensitive: false,
                raw_value_krw: null,
                raw_limit_krw: null,
                ratio_pct: null,
              },
            ],
            raw_reasons: ['TRANSMISSION_BLOCKED'],
          },
          orders: [
            {
              client_identifier: 'ord-live-reserved-01',
              intent_id: 'intent-01',
              market: 'KRW-BTC',
              side: 'BID',
              state: 'OPEN',
              venue_order_uuid: 'uuid-01',
              requested_notional_krw: '100000',
              reserved_fee_krw: '50',
              executed_volume: '0',
              paid_fee_krw: '0',
              locked_quote_krw: '100050',
              locked_base: null,
              trade_count: 0,
              created_at_utc: nowIso,
              updated_at_utc: nowIso,
            },
          ],
          fills: [],
          baseline: null,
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
          selected_decision: {
            row: decisionRow,
            detail: {
              row: decisionRow,
              explanation: {
                schema_version: '1.0',
                policy_ref: policyRef,
                decision_time: nowIso,
                strategy_action: 'HOLD',
                constrained_action: 'HOLD',
                execution_state: 'NO_ORDER',
                matched_rule_id: null,
                condition_trace_capture: 'CAPTURED',
                condition_trace: [traceRow],
                reasons: [{ stage: 'STRATEGY', code: 'UNMET', label_ko: 'RSI 진입 기준 미달' }],
                orders: [],
                fills: [],
              },
            },
            policy_revision: {
              snapshot: {
                reference: policyRef,
                revision_number: 5,
                parent_revision_id: null,
                family: 'S3',
                origin: 'BUILTIN',
                definition: {
                  schema_version: '1.0',
                  name: 'S3 RSI 눌림목',
                  description: '',
                  program: {
                    kind: 'BUILTIN',
                    strategy: {
                      kind: 'S3',
                      trend_length: 50,
                      rsi_length: 14,
                      entry_threshold: 68,
                      exit_threshold: 75,
                      max_holding_bars: 12,
                      signal_expiry_bars: 3,
                    },
                  },
                },
              },
              request_id: 'req-pol-01',
              created_at: nowIso,
            },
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
                  sr_text: '71.2, 68.0 미만 미충족',
                  kind_label: '수치 비교',
                },
                raw_trace: traceRow,
              },
            ],
          },
        };
      },
    });

    const realtimeStatus: RealtimeStatus = {
      observed_at_utc: nowIso,
      market: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 1,
        last_received_at_utc: nowIso,
        last_reconciled_at_utc: nowIso,
        reconnect_count: 0,
        dropped_messages: 0,
        ready_for_decisions: true,
      },
      private: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 1,
        last_received_at_utc: nowIso,
        last_reconciled_at_utc: nowIso,
        reconnect_count: 0,
        dropped_messages: 0,
        ready_for_decisions: true,
      },
    };

    render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{
          initialClient: client,
          initialTransportMode: 'TAURI_CONNECTED',
          initialWorkspace: 'live',
          initialRealtimeStatus: realtimeStatus,
          disableAutoBootstrap: true,
        }}
      />,
    );

    fireEvent.click(await screen.findByTestId('live-details-toggle'));
    // 1. Readiness Gate: 6 cells + entry quota '2 / 3회' + global switch hold '신규 진입 보류 · 사유 1건 — 실주문 전송 꺼짐'
    await waitFor(
      () => expect(screen.getByText('2 / 3회')).toBeInTheDocument(),
    );
    const gateSection = screen.getByLabelText('신규 진입 준비도');
    expect(within(gateSection).getByText('2 / 3회')).toBeInTheDocument();
    await waitFor(() =>
      expect(
        within(gateSection).getByText('근본 원인 · 실주문 전송이 꺼져 있습니다'),
      ).toBeInTheDocument(),
    );

    // 2. Decision Detail: Korean builtin name + concrete config formula + unmet inequality '71.2 ≮ 68.0' (no raw ast_path in body)
    const decisionSection = screen.getByLabelText('판단 상세');
    await waitFor(() =>
      expect(
        within(decisionSection).getAllByText(/RSI 눌림목 진입 \(RSI\(14\) < 68\)/).length,
      ).toBeGreaterThan(0),
    );
    expect(within(decisionSection).getByText('71.2 ≮ 68.0')).toBeInTheDocument();
    expect(within(decisionSection).queryByText('builtin:entry:rsi_lt_entry_threshold')).not.toBeInTheDocument();

    // Lazy query invariants: neither baseline nor Upbit balances have been queried on initial mount!
    expect(baselineCalls).toBe(0);
    expect(balanceCalls).toBe(0);

    // 3. Inspector starts closed by default -> open via button -> verifies 5-section EvidenceRecord.decision
    const inspectorToggle = screen.getByTitle('상세 원문 보기 (⌘I)');
    expect(inspectorToggle.getAttribute('aria-pressed')).toBe('false');
    fireEvent.click(inspectorToggle);
    const evidenceAside = document.querySelector('aside[aria-label="상세 원문 보기"]') as HTMLElement;
    expect(evidenceAside).not.toBeNull();
    expect(within(evidenceAside).getByLabelText('표시 이름 ↔ 조건 원문')).toBeInTheDocument();
    expect(within(evidenceAside).getByLabelText('판정 원문')).toBeInTheDocument();
    expect(within(evidenceAside).getByLabelText('근거 원문')).toBeInTheDocument();
    expect(within(evidenceAside).getByLabelText('정책 리비전')).toBeInTheDocument();
    expect(within(evidenceAside).getByLabelText('판단 식별')).toBeInTheDocument();
    expect(within(evidenceAside).getByText('builtin:entry:rsi_lt_entry_threshold')).toBeInTheDocument();
    expect(within(evidenceAside).getByText('intent-btc-01')).toBeInTheDocument();

    // 4. Session Orders tab: capabilities.can_cancel_order === false hides cancel button and shows LIVE private READY copy
    const blotterSection = screen.getByLabelText('블로터');
    fireEvent.click(within(blotterSection).getByText('세션 주문'));
    await waitFor(() => expect(within(blotterSection).getByText('앱에서 취소 불가')).toBeInTheDocument());
    expect(within(blotterSection).getByText(/업비트에서 취소하면 자동 반영/)).toBeInTheDocument();
    expect(within(blotterSection).queryByText('주문 취소')).not.toBeInTheDocument();

    // 5. Daily Review tab: triggers baseline query ONLY now, keeps session PnL & account equity separate, preserves Alexandria null as 미제공, masks balances by default
    fireEvent.click(within(blotterSection).getByText('일일 복기'));
    await waitFor(() => expect(baselineCalls).toBe(1));
    await waitFor(() =>
      expect(within(blotterSection).getByText(/시장 국면: 상승 추세 · 산출됨/)).toBeInTheDocument(),
    );
    expect(within(blotterSection).getByText('거래소 개시 시점 관측')).toBeInTheDocument();
    expect(within(blotterSection).getByText('색인 반영: 미제공')).toBeInTheDocument();
    expect(within(blotterSection).getByText('원본 읽기: 예')).toBeInTheDocument();

    // Balance masked by default
    expect(within(blotterSection).queryByText('+₩79,150.00')).not.toBeInTheDocument();
    expect(within(blotterSection).queryByText('₩9,950,000')).not.toBeInTheDocument();

    // Toggle privacy mask OFF -> reveals exact Decimal KRW figures (nested baseline + session PnL + account equity)
    fireEvent.click(screen.getByText('금액 숨김'));
    expect(within(blotterSection).getByText('+₩79,150.00')).toBeInTheDocument();
    expect(within(blotterSection).getByText('+₩94,300.00')).toBeInTheDocument();
    expect(within(blotterSection).getByText('₩9,950,000')).toBeInTheDocument();

    // 6. Live Account Read & Reconcile tab: NO fetch on tab open, fetches ONLY when [지금 조회] is clicked
    fireEvent.click(within(blotterSection).getByText('실계좌 조회·대조'));
    expect(balanceCalls).toBe(0);
    fireEvent.click(within(blotterSection).getByText('지금 조회'));
    await waitFor(() => expect(within(blotterSection).getByText('₩4,820,450')).toBeInTheDocument());
    expect(balanceCalls).toBe(1);
  });

  it('switches across all 4 pure observer workspaces with WS/REST continuity in Paper and dataset/schedule observer in System', async () => {
    const nowIso = new Date().toISOString();
    const realtimeStatus: RealtimeStatus = {
      observed_at_utc: nowIso,
      market: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 1,
        last_received_at_utc: nowIso,
        last_reconciled_at_utc: nowIso,
        reconnect_count: 1,
        dropped_messages: 0,
        ready_for_decisions: true,
        received_event_count: 320,
        events_last_60s: 12,
        disconnect_count: 1,
        last_reconnect_duration_ms: 2100,
        total_downtime_ms: 2100,
        recent_reconnects: [
          {
            disconnected_at_utc: '2026-12-07T02:15:00Z',
            reconnected_at_utc: '2026-12-07T02:15:02Z',
            duration_ms: 2100,
            reason: 'Socket EOF',
          },
        ],
        subscription_readiness: [
          {
            market: 'KRW-BTC',
            interval: 'h1',
            ready: true,
            last_received_at_utc: nowIso,
            blockers: [],
          },
        ],
      },
      private: {
        state: 'IDLE',
        connection_count: 0,
        subscription_count: 0,
        last_received_at_utc: null,
        last_reconciled_at_utc: null,
        reconnect_count: 0,
        dropped_messages: 0,
        ready_for_decisions: false,
      },
    };

    const client = createMockDesktopClient(
      {
        collection_schedule: () => ({
          items: [
            {
              id: 'sched-btc-h1',
              request: {
                request_id: 'req-sched-1',
                markets: ['KRW-BTC'],
                interval: 'h1',
                lookback_bars: 200,
                cadence_seconds: 3600,
                retry: { max_retries: 3, backoff_seconds: 30 },
              },
              input_digest: 'a'.repeat(64),
              status: 'active',
              created_at: nowIso,
              next_action_at: nowIso,
              last_success_dataset_id: 'ds-btc-h1-001',
              last_success_boundary: nowIso,
              recovery_state: 'idle',
              recovery_attempt_count: 0,
              pending_gap: null,
            },
          ],
          total_count: 1,
          returned_count: 1,
        }),
        policy_query: () => ({ items: [], total_count: 0, returned_count: 0 }),
        history_query: () => ({ items: [], total_count: 0 }),
        paper_session_query: () => ({
          items: [
            {
              session_id: 'paper-session-7e0381abcdef1234',
              origin_request_id: 'req-paper-1',
              state: 'RUNNING',
              sequence: 602,
              policy_ref: {
                policy_id: 'pol-btc-momentum',
                revision_id: 'rev-001',
                definition_digest: 'b'.repeat(64),
              },
              decision_interval: 'h1',
              execution_resolution: 'h1',
              mode: 'SIMULATED',
              created_at: nowIso,
              started_at: nowIso,
              paused_at: null,
              stopped_at: null,
              last_evaluated_at: nowIso,
              event_count: 42,
              markets: [
                {
                  market: 'KRW-BTC',
                  model_id: 'model-btc-1',
                  initial_cash: '10000000',
                  cash_total: '9000000',
                  cash_free: '9000000',
                  cash_reserved: '0',
                  quantity: '0.01',
                  mark_price: '120000000',
                  equity: '10200000',
                  realized_pnl: '50000',
                  unrealized_pnl: '150000',
                  total_fees: '1200',
                  drawdown_amount: '0',
                  drawdown_fraction: '0.012',
                  signal_count: 5,
                  fill_count: 2,
                  event_count: 42,
                  last_source_event_at: nowIso,
                  last_finalized_candle_at: nowIso,
                  last_account_mark_at: nowIso,
                  last_heartbeat_at: nowIso,
                  freshness: 'LIVE',
                  verification: {
                    status: 'PASS',
                    reason: 'PAPER_INDEPENDENT_VERIFICATION_PASS; VERIFIED=42',
                  },
                },
              ],
            },
          ],
          total_count: 1,
        }),
        automation_session_query: () => ({ items: [], returned_count: 0, total_count: 0 }),
        storage_maintenance: () => ({
          result: 'usage',
          usage: {
            sqlite: {
              allocated_bytes: 150_994_944,
              live_bytes: 150_994_944,
              reusable_bytes: 0,
              wal_bytes: 32_505_856,
              limit_bytes: 8_589_934_592,
              effective_db_bytes: 183_500_800,
            },
            raw_bytes: 114_294_784,
            sealed_ledger_bytes: 0,
            exports_bytes: 0,
            managed_backup_bytes: 0,
            managed_backup_count: 0,
            managed_backup_limit_bytes: 4_294_967_296,
            managed_backup_limit_count: 8,
            total_managed_bytes: 297_795_584,
          },
        }),
      },
      {
        '/desktop/ui/policies-overview': () => ({
          total_count: 1,
          unreferenced_user_count: 0,
          items: [
            {
              policy_id: 'pol-btc-momentum',
              name: 'BTC 모멘텀 돌파',
              description: '상승 추세 진입 전략',
              origin: 'USER',
              family: 'OTHER',
              head_revision_id: 'rev-001',
              revision_count: 1,
              created_at: nowIso,
              indicators_summary: ['EMA(20)', 'RSI(14)'],
              rules_summary: 'EMA 상승 및 RSI 조건 충족 시 진입',
              run_count: 1,
              active_paper_count: 1,
              active_live_count: 0,
              referenced: true,
            },
          ],
        }),
        '/desktop/ui/paper-overview': () => ({
          active_count: 1,
          stopped_count: 0,
          ws_banner: {
            tone: 'ok',
            pulse: true,
            headline_ko: '실시간 Upbit WebSocket 수신 중',
            events_last_60s: 12,
            last_received_at_utc: nowIso,
            recovery_pages_scanned: null,
            recovery_page_limit: null,
          },
          recent_reconnects: [
            {
              disconnected_at_utc: '2026-12-07T02:15:00Z',
              reconnected_at_utc: '2026-12-07T02:15:02Z',
              duration_ms: 2100,
              reason: 'Socket EOF',
              disconnected_hm_kst: '11:15',
              duration_ko: '2.1초',
            },
          ],
          sessions: [
            {
              session: {
                session_id: 'paper-session-7e0381abcdef1234',
                origin_request_id: 'req-paper-1',
                state: 'RUNNING',
                sequence: 602,
                policy_ref: {
                  policy_id: 'pol-btc-momentum',
                  revision_id: 'rev-001',
                  definition_digest: 'b'.repeat(64),
                },
                decision_interval: 'h1',
                execution_resolution: 'h1',
                mode: 'SIMULATED',
                created_at: nowIso,
                started_at: nowIso,
                paused_at: null,
                stopped_at: null,
                last_evaluated_at: nowIso,
                event_count: 42,
                markets: [
                  {
                    market: 'KRW-BTC',
                    model_id: 'model-btc-1',
                    initial_cash: '10000000',
                    cash_total: '9000000',
                    cash_free: '9000000',
                    cash_reserved: '0',
                    quantity: '0.01',
                    mark_price: '120000000',
                    equity: '10200000',
                    realized_pnl: '50000',
                    unrealized_pnl: '150000',
                    total_fees: '1200',
                    drawdown_amount: '0',
                    drawdown_fraction: '0.012',
                    signal_count: 5,
                    fill_count: 2,
                    event_count: 42,
                    last_source_event_at: nowIso,
                    last_finalized_candle_at: nowIso,
                    last_account_mark_at: nowIso,
                    last_heartbeat_at: nowIso,
                    freshness: 'LIVE',
                    verification: {
                      status: 'PASS',
                      reason: 'PAPER_INDEPENDENT_VERIFICATION_PASS; VERIFIED=42',
                    },
                  },
                ],
              },
              strategy_name: 'BTC 모멘텀 돌파',
              rules_summary: 'EMA 상승 및 RSI 조건 충족 시 진입',
              interval_label_ko: '1시간봉 (h1)',
              state_label_ko: '실행 중',
              state_tone: 'ok',
              market_views: [
                {
                  market: 'KRW-BTC',
                  ws_status_label_ko: '실시간 WS 정상',
                  ws_status_tone: 'ok',
                  return_ratio: '0.02',
                  last_ws_received_at_utc: nowIso,
                  recovery_progress: null,
                },
              ],
            },
          ],
        }),
        '/desktop/ui/datasets-catalog': () => ({
          total_count: 2,
          unreferenced_count: 1,
          items: [
            {
              dataset_id: 'ds-btc-h1-001',
              markets: ['KRW-BTC'],
              data_resolution: 'h1',
              row_count: 720,
              status: 'COMPLETED',
              range_start: nowIso,
              range_end: nowIso,
              quality_issue_count: 0,
              referenced: false,
            },
          ],
        }),
      },
    );

    render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{
          initialClient: client,
          initialTransportMode: 'TAURI_CONNECTED',
          initialRealtimeStatus: realtimeStatus,
          initialWorkspace: 'strategy',
          disableAutoBootstrap: true,
        }}
      />,
    );

    // 1. 전략 · 백테스트 (홈이 기본 화면이라 명시적으로 연다)
    await waitFor(() => expect(screen.getAllByText('BTC 모멘텀 돌파').length).toBeGreaterThan(0));

    // 2. Tab 2: 모의투자 — pure observer backed by 1-trip /desktop/ui/paper-overview
    const nav = screen.getByRole('navigation', { name: '워크스페이스 탐색' });
    fireEvent.click(within(nav).getByRole('button', { name: /모의투자/ }));
    expect(screen.getByText(/VIRTUAL \/ SIMULATED · 실주문 없음/)).toBeInTheDocument();
    await waitFor(() => expect(screen.getByText(/실시간 Upbit WebSocket 수신 중/)).toBeInTheDocument());
    expect(screen.getByText(/단절 복구 완료:/)).toBeInTheDocument();
    expect(screen.getAllByText('BTC 모멘텀 돌파').length).toBeGreaterThan(0);
    expect(screen.getByText('실시간 WS 정상')).toBeInTheDocument();
    expect(screen.getByText('미실현 손익')).toBeInTheDocument();
    expect(screen.queryByText('새 Paper 세션')).not.toBeInTheDocument();
    expect(screen.queryByText(/Shadow 정책 리비전 비교 보드/)).not.toBeInTheDocument();
    expect(screen.queryByText(/CAS #602/)).not.toBeInTheDocument();
    expect(screen.queryByText(/PAPER_INDEPENDENT_VERIFICATION_PASS/)).not.toBeInTheDocument();

    // 3. Tab 4: 서버 · 시스템 — OAuth grants + Dataset/Schedule observer (no manual 2-step delete form)
    fireEvent.click(within(nav).getByRole('button', { name: /서버 · 시스템/ }));
    await waitFor(() => expect(screen.getByText('Claude Desktop')).toBeInTheDocument());
    expect(screen.getByText('mcp trading:read')).toBeInTheDocument();
    expect(screen.getByText('수집 데이터셋 · 정기 수집 현황')).toBeInTheDocument();
    await waitFor(() => expect(screen.getByText('전체 2건 · 미참조 1건')).toBeInTheDocument());
    expect(screen.getByText('비활성 스케줄 정리')).toBeInTheDocument();
    expect(screen.queryByText(/리소스 2단계 삭제/)).not.toBeInTheDocument();
  });

  it('shows REST backfill progress banner during Paper disconnect recovery and calls direct deleteResource & stopAllPaperSessions', async () => {
    const nowIso = new Date().toISOString();
    const deleteCalls: unknown[] = [];
    let stopAllCalls = 0;
    let paperWriteStopCalls = 0;

    const client = createMockDesktopClient(
      {
        paper_session_write: (args) => {
          if (args.action === 'stop') {
            paperWriteStopCalls += 1;
          }
          return { ok: true };
        },
        automation_session_query: () => ({ items: [], returned_count: 0, total_count: 0 }),
      },
      {
        '/desktop/ui/paper-overview': () => ({
          active_count: 1,
          stopped_count: 0,
          ws_banner: {
            tone: 'warn',
            pulse: true,
            headline_ko: '연결 단절 감지 → 끊긴 시간 구간 REST 캔들 보충 중 · 보충 완료 즉시 실시간 WS로 이어집니다',
            events_last_60s: 0,
            last_received_at_utc: nowIso,
            recovery_pages_scanned: 2,
            recovery_page_limit: 10,
          },
          recent_reconnects: [],
          sessions: [
            {
              session: {
                session_id: 'paper-session-recover-01',
                origin_request_id: 'req-rec-1',
                state: 'RUNNING',
                sequence: 4,
                policy_ref: {
                  policy_id: 'pol-eth-swing',
                  revision_id: 'rev-1',
                  definition_digest: 'c'.repeat(64),
                },
                decision_interval: 'm15',
                execution_resolution: 'm15',
                mode: 'SIMULATED',
                created_at: nowIso,
                started_at: nowIso,
                paused_at: null,
                stopped_at: null,
                last_evaluated_at: nowIso,
                event_count: 10,
                markets: [
                  {
                    market: 'KRW-ETH',
                    model_id: 'model-eth-1',
                    initial_cash: '5000000',
                    cash_total: '5000000',
                    cash_free: '5000000',
                    cash_reserved: '0',
                    quantity: '0',
                    mark_price: '4200000',
                    equity: '5000000',
                    realized_pnl: '0',
                    unrealized_pnl: '0',
                    total_fees: '0',
                    drawdown_amount: '0',
                    drawdown_fraction: '0',
                    signal_count: 0,
                    fill_count: 0,
                    event_count: 10,
                    last_source_event_at: nowIso,
                    last_finalized_candle_at: nowIso,
                    last_account_mark_at: nowIso,
                    last_heartbeat_at: nowIso,
                    freshness: 'DELAYED',
                    verification: { status: 'PASS', reason: 'PAPER_INDEPENDENT_VERIFICATION_PASS' },
                  },
                ],
              },
              strategy_name: 'ETH 스윙 전략',
              rules_summary: 'RSI 눌림목 진입',
              interval_label_ko: '15분봉 (m15)',
              state_label_ko: '실행 중',
              state_tone: 'ok',
              market_views: [
                {
                  market: 'KRW-ETH',
                  ws_status_label_ko: 'REST 구간 보충 중',
                  ws_status_tone: 'warn',
                  return_ratio: '0',
                  last_ws_received_at_utc: nowIso,
                  recovery_progress: {
                    next_page_to_utc: nowIso,
                    pages_scanned: 2,
                    rows_scanned: 400,
                    page_limit: 10,
                    row_limit: 2000,
                    pending_absence_confirmation: false,
                  },
                },
              ],
            },
          ],
        }),
        '/desktop/ui/paper-stop-all': () => {
          stopAllCalls += 1;
          return { stopped_count: 1 };
        },
        '/desktop/ui/resource-delete': (body) => {
          deleteCalls.push(body);
          return { deleted: true, kind: 'paper_session', id: 'paper-session-recover-01', reclaimed_bytes: 0 };
        },
      },
    );

    render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{
          initialClient: client,
          initialTransportMode: 'TAURI_CONNECTED',
          initialWorkspace: 'paper',
          disableAutoBootstrap: true,
        }}
      />,
    );

    await waitFor(() =>
      expect(screen.getByText(/연결 단절 감지 → 끊긴 시간 구간 REST 캔들 보충 중/)).toBeInTheDocument(),
    );
    expect(screen.getAllByText(/스캔 2\/10 페이지/).length).toBeGreaterThanOrEqual(1);
    expect(screen.getAllByText('ETH 스윙 전략').length).toBeGreaterThan(0);
    expect(screen.getByText('REST 구간 보충 중')).toBeInTheDocument();

    // 1-trip stop-all without client-side paper_session_write loop. It lives in the roster menu
    // and names the count in a confirmation before anything is sent.
    fireEvent.click(screen.getByRole('button', { name: '세션 목록 정리' }));
    fireEvent.click(screen.getByRole('menuitem', { name: /진행 중 세션 전체 종료 \(1건\)/ }));
    expect(stopAllCalls).toBe(0);
    const stopDialog = screen.getByRole('dialog');
    expect(within(stopDialog).getByText('1건')).toBeInTheDocument();
    fireEvent.click(within(stopDialog).getByRole('button', { name: '세션 1건 종료' }));
    await waitFor(() => expect(stopAllCalls).toBe(1));
    expect(paperWriteStopCalls).toBe(0);

    // Delete is not beside 종료: it is in the session menu and confirmed. Direct deleteResource
    // without preliminary paper_session_write(stop).
    expect(screen.queryByRole('button', { name: '삭제' })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: '세션 관리' }));
    fireEvent.click(screen.getByRole('menuitem', { name: '세션 삭제…' }));
    expect(deleteCalls).toEqual([]);
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: '세션 1건 삭제' }));
    await waitFor(() =>
      expect(deleteCalls).toEqual([{ kind: 'paper_session', id: 'paper-session-recover-01' }]),
    );
    expect(paperWriteStopCalls).toBe(0);
  });

  it('binds Strategy & Backtest tab directly to 1-trip bundle, policy-detail, atomic strategies_and_runs prune, and server CSV export', async () => {
    const nowIso = '2026-12-07T06:00:00Z';
    const bundleCalls: unknown[] = [];
    const policyDetailCalls: unknown[] = [];
    const pruneCalls: unknown[] = [];
    const csvCalls: unknown[] = [];
    let legacySummaryCalls = 0;
    const ledgerLimits: number[] = [];
    chartSeriesDataCalls.length = 0;
    chartMarkerCalls.length = 0;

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
            if (args.action === 'summary') legacySummaryCalls += 1;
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
                  program: { kind: 'BUILTIN', strategy: { kind: 'BUY_AND_HOLD' } },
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
            initialWorkspace: 'strategy',
            disableAutoBootstrap: true,
          }}
        />,
      );

      // 1-trip run-chart-bundle populates backend Net PnL, MDD, EMA 20/60 overlays & markers with zero legacy result_query(summary) waterfall
      await waitFor(() => expect(screen.getByText('−2.50%')).toBeInTheDocument());
      expect(legacySummaryCalls).toBe(0);
      // The server refuses a ledger page above 100 rows.
      await waitFor(() => expect(ledgerLimits.length).toBeGreaterThan(0));
      expect(Math.max(...ledgerLimits)).toBeLessThanOrEqual(100);
      // Return is a direction (red up, blue down) with an arrow; the drawdown is a fall.
      expect(screen.getByText('+4.50%')).toHaveAttribute('data-direction', 'positive');
      expect(screen.getByText('−2.50%').className).toContain('--dir-down');
      // Evidence and assumptions: what the projection carries is shown, the rest is missing.
      const assumptions = screen.getByLabelText('백테스트 가정');
      expect(assumptions).toHaveTextContent('초기 자본');
      expect(assumptions).toHaveTextContent('수수료율 —');
      expect(assumptions).toHaveTextContent('데이터 기간 —');
      expect(screen.getAllByTestId('evidence-line')[0]).toHaveTextContent('model-btc-trend');
      expect(screen.getAllByTestId('evidence-line')[0]).toHaveTextContent('pol-trend@rev-1');
      expect(bundleCalls).toHaveLength(1);
      expect(bundleCalls[0]).toMatchObject({ run_id: 'run-btc-01', max_points: 600 });
      expect(chartSeriesDataCalls).toContainEqual([
        { time: Math.floor(Date.parse(nowIso) / 1000), value: 140000000 },
      ]);
      expect(chartSeriesDataCalls).toContainEqual([
        { time: Math.floor(Date.parse(nowIso) / 1000), value: 138000000 },
      ]);
      expect(chartMarkerCalls.length).toBeGreaterThan(0);

      // Reveal privacy mask to verify backend net_pnl
      fireEvent.click(screen.getByText('금액 숨김'));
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

      // 1-call atomic strategies_and_runs prune
      fireEvent.click(screen.getByRole('button', { name: '미참조 전략·백테스트 정리' }));
      expect(pruneCalls).toEqual([]);
      fireEvent.click(
        within(screen.getByRole('dialog')).getByRole('button', { name: '미참조 전략·백테스트 삭제' }),
      );
      await waitFor(() =>
        expect(pruneCalls).toEqual([
          { target: 'strategies_and_runs', keep_recent: 0, compact: false },
        ]),
      );
    } finally {
      anchorClickSpy.mockRestore();
      URL.createObjectURL = origCreateObjectURL;
      URL.revokeObjectURL = origRevokeObjectURL;
    }
  });

  it('renders live Upbit API (LIVE_READ) and Cloudflare tunnel operational status strip in 서버 · 시스템 without redundant polling', async () => {
    const consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    const nowIso = new Date().toISOString();
    let tradingControlCalls = 0;

    try {

    // 1. Standalone loopback mode (!inTauri) with LIVE_READ backend — shares trading_control cache with GlobalAuthorityBanner
    const standaloneClient = createMockDesktopClient({
      trading_control: () => {
        tradingControlCalls += 1;
        return {
          exchange_read_mode: 'LIVE_READ',
          live_trading_enabled: false,
          state: 'STANDBY',
          sequence: 1,
          observed_at_utc: nowIso,
          order_admission_blocked: false,
          emergency_latched: false,
        };
      },
      live_order_control: () => ({
        boot_epoch: 'epoch-sys-1',
        live_order_control_available: true,
        live_trading_enabled: false,
        sequence: 1,
        observed_at_utc: nowIso,
        exchange_read_mode: 'LIVE_READ',
        order_admission_blocked: false,
        emergency_latched: false,
        confirmation_required: true,
      }),
      history_query: () => ({ items: [], total_count: 0 }),
      automation_session_query: () => ({ items: [], returned_count: 0, total_count: 0 }),
      collection_schedule: () => ({ items: [] }),
    });

    const standaloneRender = render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{
          initialClient: standaloneClient,
          initialTransportMode: 'STANDALONE_CONNECTED',
          initialWorkspace: 'strategy',
          disableAutoBootstrap: true,
        }}
      />,
    );

    await waitFor(() => expect(tradingControlCalls).toBe(1));
    const nav = screen.getByRole('navigation', { name: '워크스페이스 탐색' });
    fireEvent.click(within(nav).getByRole('button', { name: /서버 · 시스템/ }));

    const standaloneStrip = await screen.findByTestId('system-connectivity-strip');
    expect(within(standaloneStrip).getByText('루프백 진단 모드')).toHaveClass('badge-muted');
    expect(within(standaloneStrip).getByText('실계좌 조회 모드')).toHaveClass('badge-ok');
    expect(within(standaloneStrip).queryByRole('group', { name: '업비트 API 키 관리' })).toBeNull();
    expect(within(standaloneStrip).getByText('http://127.0.0.1:49200')).toBeInTheDocument();
    // Shared TanStack Query cache: switching to Tab 4 adds zero redundant trading_control requests
    expect(tradingControlCalls).toBe(1);
    standaloneRender.unmount();

    // 2. Tauri with external cloudflared daemon, a stored key and LIVE_READ
    const prevTauriInternals = window.__TAURI_INTERNALS__;
    window.__TAURI_INTERNALS__ = {};
    const makeIdleSseFetch = () =>
      vi.fn<typeof fetch>(async (_input, init) => {
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            init?.signal?.addEventListener('abort', () => {
              try {
                controller.close();
              } catch {
                // Already closed
              }
            });
          },
        });
        return new Response(stream, { status: 200 });
      });

    const emptyRealtime: RealtimeStatus = {
      observed_at_utc: nowIso,
      market: {
        state: 'READY',
        connection_count: 1,
        subscription_count: 0,
        last_received_at_utc: nowIso,
        last_reconciled_at_utc: nowIso,
        reconnect_count: 0,
        dropped_messages: 0,
        ready_for_decisions: true,
      },
      private: {
        state: 'IDLE',
        connection_count: 0,
        subscription_count: 0,
        last_received_at_utc: null,
        last_reconciled_at_utc: null,
        reconnect_count: 0,
        dropped_messages: 0,
        ready_for_decisions: false,
      },
    };

    try {
      const tauriLiveBootstrap = async (): Promise<DesktopBootstrapDto> => ({
        desktopBaseUrl: 'http://127.0.0.1:49200',
        desktopToken: 'b'.repeat(64),
        publicPort: 8130,
        domain: 'skybackcraft.store',
        authMode: 'oauth',
        tradingMcpEnabled: false,
        balancePrivacyMasked: true,
        runtime: {
          state: 'running',
          publicUrl: 'https://skybackcraft.store',
          desktopPort: 49200,
          pid: 4242,
          tunnelRunning: true,
          externalTunnelDetected: true,
          upbitCredentialsConfigured: true,
          upbitCredentialState: 'stored',
          oauthOwnerCodeAvailable: true,
          lastError: null,
        },
      });

      const tauriLiveFetch = createMockDesktopFetch({
        realtime_status: () => emptyRealtime,
        trading_control: () => ({
          exchange_read_mode: 'LIVE_READ',
          live_trading_enabled: false,
          state: 'STANDBY',
          sequence: 2,
          observed_at_utc: nowIso,
          order_admission_blocked: false,
          emergency_latched: false,
        }),
        live_order_control: () => ({
          boot_epoch: 'epoch-sys-2',
          live_order_control_available: true,
          live_trading_enabled: false,
          sequence: 2,
          observed_at_utc: nowIso,
          exchange_read_mode: 'LIVE_READ',
          order_admission_blocked: false,
          emergency_latched: false,
          confirmation_required: true,
        }),
        collection_schedule: () => ({ items: [] }),
      });

      const tauriLiveRender = render(
        <App
          queryClient={createTestQueryClient()}
          workbenchProps={{
            initialWorkspace: 'system',
            bootstrapLoader: tauriLiveBootstrap,
            clientFetchFn: tauriLiveFetch,
            sseFetchFn: makeIdleSseFetch(),
          }}
        />,
      );

      const tauriLiveStrip = await screen.findByTestId('system-connectivity-strip');
      await waitFor(() =>
        expect(
          within(tauriLiveStrip).getByText('실계좌 조회 모드'),
        ).toHaveClass('badge-ok'),
      );
      expect(within(tauriLiveStrip).getByText('터널 연결됨 (외부 데몬)')).toHaveClass('badge-ok');
      expect(within(tauriLiveStrip).getByRole('button', { name: 'API 키 교체' })).toBeDisabled();
      expect(within(tauriLiveStrip).getByText('https://skybackcraft.store')).toBeInTheDocument();
      expect(within(tauriLiveStrip).getByText('Desktop 루프백 127.0.0.1:49200')).toBeInTheDocument();
      tauriLiveRender.unmount();

      // 3. Tauri host mode with missing credentials / MOCK mode and undetected tunnel
      const tauriMockBootstrap = async (): Promise<DesktopBootstrapDto> => ({
        desktopBaseUrl: 'http://127.0.0.1:49201',
        desktopToken: 'c'.repeat(64),
        publicPort: 8130,
        domain: 'skybackcraft.store',
        authMode: 'oauth',
        tradingMcpEnabled: false,
        balancePrivacyMasked: true,
        runtime: {
          state: 'running',
          publicUrl: null,
          desktopPort: 49201,
          pid: 4243,
          tunnelRunning: false,
          externalTunnelDetected: false,
          upbitCredentialsConfigured: false,
          upbitCredentialState: 'missing',
          oauthOwnerCodeAvailable: false,
          lastError: null,
        },
      });

      const tauriMockFetch = createMockDesktopFetch({
        realtime_status: () => emptyRealtime,
        trading_control: () => ({
          exchange_read_mode: 'MOCK',
          live_trading_enabled: false,
          state: 'DISABLED_BY_CONFIG',
          sequence: 1,
          observed_at_utc: nowIso,
          order_admission_blocked: true,
          emergency_latched: false,
        }),
        live_order_control: () => ({
          boot_epoch: 'epoch-sys-3',
          live_order_control_available: false,
          live_trading_enabled: false,
          sequence: 1,
          observed_at_utc: nowIso,
          exchange_read_mode: 'MOCK',
          order_admission_blocked: true,
          emergency_latched: false,
          confirmation_required: true,
        }),
        collection_schedule: () => ({ items: [] }),
      });

      const tauriMockRender = render(
        <App
          queryClient={createTestQueryClient()}
          workbenchProps={{
            initialWorkspace: 'system',
            bootstrapLoader: tauriMockBootstrap,
            clientFetchFn: tauriMockFetch,
            sseFetchFn: makeIdleSseFetch(),
          }}
        />,
      );

      const tauriMockStrip = await screen.findByTestId('system-connectivity-strip');
      await waitFor(() =>
        expect(within(tauriMockStrip).getByText('Desktop 루프백 127.0.0.1:49201')).toBeInTheDocument(),
      );
      expect(within(tauriMockStrip).getByText('터널 미감지')).toHaveClass('badge-muted');
      expect(await within(tauriMockStrip).findByText('실계좌 조회 꺼짐')).toHaveClass('badge-warn');
      expect(within(tauriMockStrip).getByRole('button', { name: 'API 키 등록' })).toBeDisabled();
      tauriMockRender.unmount();

      // 4. Tauri host mode with child-managed tunnel (tunnelRunning: true, externalTunnelDetected: false)
      const tauriChildTunnelBootstrap = async (): Promise<DesktopBootstrapDto> => ({
        desktopBaseUrl: 'http://127.0.0.1:49202',
        desktopToken: 'd'.repeat(64),
        publicPort: 8130,
        domain: 'skybackcraft.store',
        authMode: 'oauth',
        tradingMcpEnabled: false,
        balancePrivacyMasked: true,
        runtime: {
          state: 'running',
          publicUrl: 'https://quick.trycloudflare.com',
          desktopPort: 49202,
          pid: 4244,
          tunnelRunning: true,
          externalTunnelDetected: false,
          upbitCredentialsConfigured: true,
          oauthOwnerCodeAvailable: false,
          lastError: null,
        },
      });

      const tauriChildTunnelRender = render(
        <App
          queryClient={createTestQueryClient()}
          workbenchProps={{
            initialWorkspace: 'system',
            bootstrapLoader: tauriChildTunnelBootstrap,
            clientFetchFn: tauriLiveFetch,
            sseFetchFn: makeIdleSseFetch(),
          }}
        />,
      );

      const tauriChildStrip = await screen.findByTestId('system-connectivity-strip');
      await waitFor(() =>
        expect(within(tauriChildStrip).getByText('터널 실행 중')).toHaveClass('badge-ok'),
      );
      expect(within(tauriChildStrip).getByText('https://quick.trycloudflare.com')).toBeInTheDocument();
      expect(within(tauriChildStrip).getByText('Desktop 루프백 127.0.0.1:49202')).toBeInTheDocument();
      tauriChildTunnelRender.unmount();

      expect(consoleErrorSpy).not.toHaveBeenCalled();
    } finally {
      window.__TAURI_INTERNALS__ = prevTauriInternals;
    }
    } finally {
      consoleErrorSpy.mockRestore();
    }
  });

  it('recovers a system read when the loopback transport is briefly unavailable at startup', async () => {
    let attempts = 0;
    const client = createMockDesktopClient({
      storage_maintenance: ({ action }) => {
        if (action !== 'list_backups') return {};
        if (++attempts === 1) throw new TypeError('Load failed');
        return { backups: [] };
      },
    });
    render(
      <App
        queryClient={createTestQueryClient()}
        workbenchProps={{
          initialClient: client,
          initialTransportMode: 'TAURI_CONNECTED',
          initialWorkspace: 'system',
          disableAutoBootstrap: true,
        }}
      />,
    );
    expect(await screen.findByText('관리 백업 목록 조회됨 (0건)', {}, { timeout: 2500 })).toBeInTheDocument();
    expect(attempts).toBe(2);
  });

  it('shows the host-reported data root with copy and mode-specific CLI helper in 서버 · 시스템', async () => {
    const consoleErrorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    const nowIso = new Date().toISOString();
    const prevTauriInternals = window.__TAURI_INTERNALS__;
    window.__TAURI_INTERNALS__ = {};
    const writeText = vi.fn(async () => undefined);
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const idleSse = () =>
      vi.fn<typeof fetch>(async (_input, init) => {
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            init?.signal?.addEventListener('abort', () => {
              try {
                controller.close();
              } catch {
                // Already closed
              }
            });
          },
        });
        return new Response(stream, { status: 200 });
      });
    const bootstrapFor =
      (authMode: 'oauth' | 'none', dataRoot: string | null): (() => Promise<DesktopBootstrapDto>) =>
      async () => ({
        desktopBaseUrl: 'http://127.0.0.1:49300',
        desktopToken: 'd'.repeat(64),
        publicPort: 8130,
        domain: 'skybackcraft.store',
        authMode,
        tradingMcpEnabled: false,
        balancePrivacyMasked: true,
        runtime: {
          state: 'running',
          publicUrl: 'https://skybackcraft.store',
          desktopPort: 49300,
          dataRoot,
          pid: 4243,
          tunnelRunning: true,
          oauthOwnerCodeAvailable: true,
          lastError: null,
        },
      });
    const fetchFn = createMockDesktopFetch({
      trading_control: () => ({
        exchange_read_mode: 'LIVE_READ',
        live_trading_enabled: false,
        state: 'STANDBY',
        sequence: 1,
        observed_at_utc: nowIso,
        order_admission_blocked: false,
        emergency_latched: false,
      }),
      collection_schedule: () => ({ items: [] }),
    });
    const renderSystem = (loader: () => Promise<DesktopBootstrapDto>) =>
      render(
        <App
          queryClient={createTestQueryClient()}
          workbenchProps={{
            initialWorkspace: 'system',
            bootstrapLoader: loader,
            clientFetchFn: fetchFn,
            sseFetchFn: idleSse(),
          }}
        />,
      );

    try {
      const oauthRoot = '/Users/operator/Library/Application Support/Sky Backcraft/data/oauth-runtime-state';
      const oauthRender = renderSystem(bootstrapFor('oauth', oauthRoot));
      const oauthRow = await screen.findByTestId('system-data-root-row');
      await waitFor(() =>
        expect(within(oauthRow).getByTestId('system-data-root-value')).toHaveTextContent(oauthRoot),
      );
      expect(within(oauthRow).getByText('데이터 루트')).toBeInTheDocument();
      expect(within(oauthRow).getByTestId('system-data-root-value')).toHaveAttribute('title', oauthRoot);
      expect(within(oauthRow).getByTestId('system-data-root-helper')).toHaveTextContent(
        'backcraft CLI가 이 경로를 자동으로 사용합니다 (BACKCRAFT_DATA_ROOT로 바꿀 수 있음)',
      );
      fireEvent.click(within(oauthRow).getByRole('button', { name: '데이터 루트 경로 복사' }));
      await waitFor(() => expect(writeText).toHaveBeenCalledWith(oauthRoot));
      oauthRender.unmount();

      const noneRoot = '/Users/operator/Library/Application Support/Sky Backcraft/data/public-no-auth';
      const noneRender = renderSystem(bootstrapFor('none', noneRoot));
      const noneRow = await screen.findByTestId('system-data-root-row');
      await waitFor(() =>
        expect(within(noneRow).getByTestId('system-data-root-value')).toHaveTextContent(noneRoot),
      );
      expect(within(noneRow).getByTestId('system-data-root-helper')).toHaveTextContent(
        '공개(no-auth) 모드에서는 CLI 통로가 열리지 않습니다',
      );
      noneRender.unmount();

      // Unknown is not empty: a host that reports no root renders it as missing, with no copy button.
      const missingRender = renderSystem(bootstrapFor('oauth', null));
      const missingRow = await screen.findByTestId('system-data-root-row');
      await waitFor(() => expect(within(missingRow).getByText('미확인')).toBeInTheDocument());
      expect(within(missingRow).queryByRole('button', { name: '데이터 루트 경로 복사' })).toBeNull();
      missingRender.unmount();

      expect(consoleErrorSpy).not.toHaveBeenCalled();
    } finally {
      window.__TAURI_INTERNALS__ = prevTauriInternals;
      consoleErrorSpy.mockRestore();
    }
  });
});
