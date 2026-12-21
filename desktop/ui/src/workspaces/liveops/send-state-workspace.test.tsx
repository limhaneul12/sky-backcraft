import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { act } from '@testing-library/react';
import { McpDesktopClient } from '@/lib/api';
import type { AutomationSessionView } from '@/lib/contracts';
import { heldSession } from '@/lib/liveops/positionManagement.fixture';
import { WorkbenchProvider } from '@/state/workbench';
import { LiveOpsWorkspace } from '../LiveOpsWorkspace';
import { liveStatus } from '@/lib/liveops/liveStatus.fixture';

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
  /** A LIVE roster row and the active session, worded by the server as `rowWord` (a stale word is the point). */
  rows?: { word: 'ON' | 'OFF' | '미확인' };
}

const SESSION = { ...heldSession({ state: 'RUNNING' as never }), session_id: 'sess-live-1', mode: 'LIVE' } as AutomationSessionView;

/** The server's own pre-worded row, as it is on the wire: the send word is baked into the labels. */
const rowOf = (word: string) => ({
  session: SESSION,
  strategy_name: 'S3 RSI',
  sort_rank: 2,
  status_view: {
    glyph: 'ok',
    state_label: '실행 중',
    mode_glyph: word === 'ON' ? 'live' : null,
    mode_label: `LIVE · 전송 ${word}`,
    combined_label: `LIVE · 전송 ${word} · 실행 중`,
    stop_only: false,
    has_row_warning: false,
    has_error: false,
  },
});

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
                observed_at_utc: server.readiness ? undefined : new Date().toISOString(),
              }
            : { state: 'UNKNOWN', reason: 'CONTROL_UNAVAILABLE: no trading or live-order control service answered in this process' },
          roster_truncated: server.rosterTruncated ?? false,
        }),
    emergency_latched: server.bundleOrder?.latched ?? false,
    trading_control: null,
    live_order_control: server.bundleOrder ? controlOf(server.bundleOrder.enabled, server.bundleOrder.latched) : null,
    roster: server.rows ? [rowOf(server.rows.word)] : [],
    active_session: server.rows ? SESSION : null,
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
  const { unmount } = render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider initialClient={clientFor(server)} initialTransportMode="TAURI_CONNECTED" initialWorkspace="activity" disableAutoBootstrap>
        <LiveOpsWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  return { queryClient, server, unmount };
}

const badge = () => screen.getByTestId('send-badge');
const detail = () => screen.getByTestId('send-badge-detail');
/** No element of the screen may word the switch as OFF; the header and the rows are checked too. */
const nothingSaysOff = () => {
  const text = document.body.textContent ?? '';
  expect(text).not.toContain('전송 OFF');
};
/** The evidence line names the control read by its identifier, so it sits under "자세히". */
const openDetails = async () => {
  expect(screen.queryByTestId('send-evidence')).toBeNull();
  fireEvent.click(await screen.findByTestId('live-details-toggle'));
};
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
    await waitFor(() => expect(detail()).toHaveTextContent('상단 조회 실패 · 이 화면 서버가 확인하지 못함'));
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
    expect(line).toHaveTextContent('실거래 세션이 더 있습니다. 진행 중인 세션부터 100개까지만 표시합니다.');
    expect(line.className).toContain('text-[var(--warn)]');
  });

  it('shows the roster count as 100+ when the roster was cut short', async () => {
    mount({ shell: { enabled: true }, bundleOrder: { enabled: true }, rosterTruncated: true, rows: { word: 'ON' } });
    await screen.findByTestId('roster-truncated');
    expect(screen.getByRole('navigation', { name: '실거래 세션' })).toHaveTextContent('실거래 세션 1+');
  });

  it('says the roster completeness is unknown, and the answer unknown, for an older server', async () => {
    mount({ shell: undefined, bundleOrder: null, older: true });
    expect(await screen.findByTestId('roster-completeness-unknown')).toBeInTheDocument();
    await openDetails();
    await waitFor(() => expect(screen.getByTestId('send-evidence')).toHaveTextContent('이전 버전의 서버'));
    expect(detail()).toHaveTextContent('이 화면 서버가 알려 주지 않음');
  });

  it('separates an UNKNOWN answer ("확인하지 못함") from a missing one ("알려 주지 않음")', async () => {
    mount({ shell: undefined, bundleOrder: null });
    await waitFor(() => expect(detail()).toHaveTextContent('이 화면 서버가 확인하지 못함'));
    expect(detail()).not.toHaveTextContent('알려 주지 않음');
  });

  it('names a value taken from the session readiness as inferred, beside a roster that follows the badge', async () => {
    mount({ shell: undefined, bundleOrder: { enabled: true }, readiness: true, rows: { word: 'ON' } });
    await settled('on');
    await openDetails();
    expect(screen.getByTestId('send-evidence')).toHaveAttribute('data-inferred', 'true');
    expect(screen.getByTestId('send-evidence')).toHaveTextContent('제어 조회가 아닙니다');
  });
});

describe('rows and the header follow the resolved send state, never the server wording', () => {
  const rowButton = () => screen.findByRole('button', { name: /KRW-BTC/ });

  it('says nothing is OFF while the shell read says ON and the bundle still says OFF, then ON everywhere once the bundle says ON', async () => {
    const { queryClient, server } = mount({ shell: { enabled: true }, bundleOrder: { enabled: false }, rows: { word: 'OFF' } });
    const row = await rowButton();
    // The server worded the row "전송 OFF"; the screen words it from its own resolved state.
    nothingSaysOff();
    expect(row.getAttribute('aria-label')).toMatch(/전송 (확인 중|미확인)/);
    expect(document.body.textContent).not.toContain('전송 ON ·');

    // The operator turned sending on: the bundle is re-read and now says ON.
    server.bundleOrder = { enabled: true };
    server.rows = { word: 'ON' };
    await act(async () => {
      await queryClient.invalidateQueries({ queryKey: ['live-ops-bundle'] });
    });
    await settled('on');
    nothingSaysOff();
    expect((await rowButton()).getAttribute('aria-label')).toContain('LIVE · 전송 ON');
    expect(screen.getAllByText('LIVE · 전송 ON').length).toBeGreaterThanOrEqual(2);
    expect(document.body.textContent).not.toContain('전송 미확인');
    expect(document.body.textContent).not.toContain('전송 확인 중');
  });

  it('shows 불일치 only after the difference survives a fresh read, and the rows then say 미확인, not OFF', async () => {
    mount({ shell: { enabled: true }, bundleOrder: { enabled: false }, rows: { word: 'OFF' } });
    await settled('disagree');
    nothingSaysOff();
    expect((await rowButton()).getAttribute('aria-label')).toContain('전송 미확인');
    expect(screen.getAllByText('LIVE · 전송 미확인').length).toBeGreaterThanOrEqual(2);
  });

  it('words the rows of an older server from the resolved state: ON from the shell read, 미확인 with none', async () => {
    mount({ shell: { enabled: true }, bundleOrder: { enabled: false }, older: true, rows: { word: 'OFF' } });
    await settled('on');
    nothingSaysOff();
    expect((await rowButton()).getAttribute('aria-label')).toContain('LIVE · 전송 ON');
  });

  it('says 미확인 on the rows and the header for an older server whose shell read also fails', async () => {
    mount({ shell: undefined, bundleOrder: { enabled: false }, older: true, rows: { word: 'OFF' } });
    await settled('unknown');
    nothingSaysOff();
    expect((await rowButton()).getAttribute('aria-label')).toContain('LIVE · 전송 미확인');
  });

  it('says sending is blocked by the emergency stop on the rows under the latch, and keeps the switch value in the evidence line', async () => {
    mount({ shell: { enabled: true, latched: true }, bundleOrder: { enabled: true }, rows: { word: 'OFF' } });
    await settled('latched');
    nothingSaysOff();
    const label = (await rowButton()).getAttribute('aria-label') ?? '';
    expect(label).toContain('LIVE · 긴급 정지로 전송 차단');
    // A row never reads "전송 ON" beside the latch: orders do not flow.
    expect(document.body.textContent).not.toContain('LIVE · 전송 ON');
    expect(screen.getAllByText('LIVE · 긴급 정지로 전송 차단').length).toBeGreaterThanOrEqual(2);
    await openDetails();
    expect(screen.getByTestId('send-evidence')).toHaveTextContent('전송 스위치는 켜짐 (긴급 정지로 주문은 나가지 않음) · LIVE_ORDER_CONTROL');
  });
});
