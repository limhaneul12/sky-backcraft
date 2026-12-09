import { render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import { WorkbenchProvider } from '@/state/workbench';
import { LiveOpsWorkspace } from '../LiveOpsWorkspace';

/**
 * The header badge of the LIVE workspace, with the transport as the client really speaks it. The
 * bundle's plain `live_send_enabled` is `false` whenever no control service answered, so these
 * cases pin that an unanswered or failed read is never worded as OFF.
 */

interface Server {
  /** The shell's own control read (`live_order_control` status); `undefined` makes it fail. */
  shell?: { enabled: boolean; latched?: boolean };
  /** The bundle's control projections; `null` is an unanswered service. */
  bundleOrder: { enabled: boolean; latched?: boolean } | null;
  bundleFails?: boolean;
  /** The bundle's own plain boolean, which says false for an unanswered service. */
  plain?: boolean;
  /** A bundle from an older server: no `live_send_state` and no `roster_truncated`. */
  older?: boolean;
  /** The answer comes from the session's readiness, not from a control read. */
  readiness?: boolean;
  rosterTruncated?: boolean;
}

const controlOf = (enabled: boolean, latched = false) => ({
  live_trading_enabled: enabled,
  live_order_control_available: true,
  sequence: 1,
  boot_epoch: 'b',
  observed_at_utc: new Date().toISOString(),
  exchange_read_mode: 'LIVE_READ',
  order_admission_blocked: latched,
  emergency_latched: latched,
  confirmation_required: true,
});

function bundleOf(server: Server) {
  return {
    server_kst_date: '2026-12-10',
    server_utc_date: '2026-12-10',
    live_send_enabled: server.plain ?? server.bundleOrder?.enabled ?? false,
    ...(server.older
      ? {}
      : {
          live_send_state: server.bundleOrder
            ? {
                state: server.bundleOrder.enabled ? 'ON' : 'OFF',
                source: server.readiness ? 'SESSION_READINESS' : 'LIVE_ORDER_CONTROL',
                observed_at_utc: server.readiness ? undefined : '2026-12-10T03:00:00Z',
              }
            : { state: 'UNKNOWN', reason: 'CONTROL_UNAVAILABLE: no trading or live-order control service answered in this process' },
          roster_truncated: server.rosterTruncated ?? false,
        }),
    emergency_latched: server.bundleOrder?.latched ?? false,
    trading_control: null,
    live_order_control: server.bundleOrder ? controlOf(server.bundleOrder.enabled, server.bundleOrder.latched) : null,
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
  };
}

function clientFor(server: Server): McpDesktopClient {
  const json = (value: unknown, status = 200) =>
    new Response(JSON.stringify(value), { status, headers: { 'Content-Type': 'application/json' } });
  const fetchFn: typeof fetch = async (input, init) => {
    const url = String(input);
    const body = init?.body ? (JSON.parse(String(init.body)) as { id?: number; method?: string; params?: { name?: string } }) : {};
    if (url.endsWith('/desktop/ui/live-ops-bundle')) {
      return server.bundleFails ? new Response('sqlite busy', { status: 500 }) : json(bundleOf(server));
    }
    if (body.method === 'initialize') {
      return new Response(JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { protocolVersion: '2025-03-26' } }), {
        status: 200,
        headers: { 'Content-Type': 'application/json', 'Mcp-Session-Id': 'test-sess' },
      });
    }
    if (body.method === 'notifications/initialized') return new Response('', { status: 202 });
    const name = body.params?.name ?? '';
    const result = (structured: unknown) => json({ jsonrpc: '2.0', id: body.id, result: { structuredContent: structured, isError: false } });
    if (name === 'live_order_control') {
      return server.shell ? result(controlOf(server.shell.enabled, server.shell.latched)) : new Response('offline', { status: 500 });
    }
    if (name === 'trading_control') return new Response('offline', { status: 500 });
    if (name === 'automation_session_query') return result({ items: [], returned_count: 0, total_count: 0 });
    return result({});
  };
  return new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
}

function mount(server: Server) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider initialClient={clientFor(server)} initialTransportMode="TAURI_CONNECTED" initialWorkspace="live" disableAutoBootstrap>
        <LiveOpsWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
}

const badge = () => screen.getByTestId('send-badge');
const detail = () => screen.getByTestId('send-badge-detail');
const settled = (kind: string) => waitFor(() => expect(badge()).toHaveAttribute('data-kind', kind));

describe('the LIVE workspace send badge', () => {
  it('does not say OFF while nothing has been read, and keeps saying so when both reads fail', async () => {
    mount({ shell: undefined, bundleOrder: null, bundleFails: true });
    expect(badge()).toHaveAttribute('data-kind', 'unknown');
    expect(badge()).not.toHaveTextContent('OFF');
    await waitFor(() => expect(detail()).toHaveTextContent('상단 조회 실패 · 이 화면 조회 실패'));
    expect(badge()).toHaveTextContent('LIVE · 전송 상태 미확인');
    expect(badge()).not.toHaveTextContent('OFF');
    expect(screen.queryByText(/전송 OFF/)).toBeNull();
  });

  it('does not turn a bundle with no control answer into OFF when the shell read says ON', async () => {
    // The bundle says live_send_enabled: false only because no control service answered it.
    mount({ shell: { enabled: true }, bundleOrder: null, plain: false });
    await settled('on');
    expect(badge()).toHaveTextContent('LIVE · 실주문 전송 ON');
    expect(screen.queryByText(/실주문 전송 OFF/)).toBeNull();
  });

  it('is unknown, saying the server did not answer, when neither read has a value', async () => {
    mount({ shell: undefined, bundleOrder: null, plain: false });
    await waitFor(() => expect(detail()).toHaveTextContent('상단 조회 실패 · 이 화면 서버가 알지 못함'));
    expect(badge()).toHaveAttribute('data-kind', 'unknown');
    expect(badge()).not.toHaveTextContent('OFF');
  });

  it('shows both values and their ages when the bundle says OFF and the shell says ON', async () => {
    mount({ shell: { enabled: true }, bundleOrder: { enabled: false } });
    await settled('disagree');
    expect(badge()).toHaveTextContent('전송 상태 불일치');
    expect(detail().textContent).toMatch(/^상단 켜짐 \(\d+초 전\) · 이 화면 꺼짐 \(\d+초 전\)$/);
    expect(badge().querySelector('.badge-warn')).not.toBeNull();
    expect(badge()).not.toHaveTextContent('OFF');
  });

  it('shows the disagreement the other way round too', async () => {
    mount({ shell: { enabled: false }, bundleOrder: { enabled: true } });
    await settled('disagree');
    expect(detail().textContent).toMatch(/^상단 꺼짐 \(\d+초 전\) · 이 화면 켜짐 \(\d+초 전\)$/);
  });

  it('says OFF, with no extra line, when both current reads say off', async () => {
    mount({ shell: { enabled: false }, bundleOrder: { enabled: false } });
    await settled('off');
    expect(badge()).toHaveTextContent('LIVE · 실주문 전송 OFF');
    expect(screen.queryByTestId('send-badge-detail')).toBeNull();
  });

  it('takes the latch from the shell read when the bundle does not carry it', async () => {
    mount({ shell: { enabled: true, latched: true }, bundleOrder: { enabled: true, latched: false } });
    await settled('latched');
    expect(badge()).toHaveTextContent('긴급 정지 발동');
  });

  it('shows no truncation line for a complete roster and the plain line when the server says it was cut short', async () => {
    mount({ shell: { enabled: true }, bundleOrder: { enabled: true } });
    await settled('on');
    expect(screen.queryByTestId('roster-truncated')).toBeNull();
    expect(screen.queryByTestId('roster-completeness-unknown')).toBeNull();
  });

  it('says more LIVE sessions exist when roster_truncated is true', async () => {
    mount({ shell: { enabled: true }, bundleOrder: { enabled: true }, rosterTruncated: true });
    const line = await screen.findByTestId('roster-truncated');
    expect(line).toHaveTextContent('실거래 세션이 더 있습니다. 최근 100개만 표시합니다.');
    expect(line.className).toContain('text-[var(--warn)]');
  });
});
