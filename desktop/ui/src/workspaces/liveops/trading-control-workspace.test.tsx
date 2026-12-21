import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { McpDesktopClient } from '@/lib/api';
import type { AutomationSessionView, TradingControlState, TradingControlStatus } from '@/lib/contracts';
import { TRADING_CONTROL_STATUS_QUERY_PREFIX } from '@/lib/liveops/queries';
import { heldSession } from '@/lib/liveops/positionManagement.fixture';
import { WorkbenchProvider } from '@/state/workbench';
import { LiveOpsWorkspace } from '../LiveOpsWorkspace';
import { liveStatus, nextAction } from '@/lib/liveops/liveStatus.fixture';

/**
 * The workspace path: the block and dialog wired to the real queries, with the transport as the
 * client really speaks it (JSON-RPC over fetch). Only the server is faked.
 */

function statusOf(state: TradingControlState, sequence: number, over: Partial<TradingControlStatus> = {}): TradingControlStatus {
  return {
    exchange_read_mode: 'LIVE_READ',
    live_trading_enabled: true,
    state,
    sequence,
    observed_at_utc: new Date().toISOString(),
    order_admission_blocked: state !== 'RUNNING',
    emergency_latched: state === 'EMERGENCY_STOP_ACTIVE',
    ...over,
  };
}

const receiptOf = (action: string, requestId: string, sequence: number, outcome = 'ACKNOWLEDGED') => ({
  request_id: requestId,
  action,
  outcome,
  sequence,
  observed_at_utc: new Date().toISOString(),
});

interface Fixture {
  trading: TradingControlStatus;
  sessions: AutomationSessionView[];
  sessionsFail: boolean;
  bundleFails: boolean;
  /** Mutations received, as the server saw them. */
  calls: Array<Record<string, unknown>>;
  /** The answer to a mutation: a status (success) or `{ error }` (a tool error). */
  mutate: (args: Record<string, unknown>, callNumber: number) => { ok: TradingControlStatus } | { error: Record<string, unknown> };
}

function newFixture(state: TradingControlState, sequence = 12): Fixture {
  const fx: Fixture = {
    trading: statusOf(state, sequence),
    sessions: [{ ...heldSession({ state: 'RUNNING' as never }), session_id: 'sess-live-1', mode: 'LIVE' } as AutomationSessionView],
    sessionsFail: false,
    bundleFails: false,
    calls: [],
    mutate: (args) => ({
      ok: {
        ...statusOf(args.action === 'pause' ? 'PAUSED' : 'RUNNING', fx.trading.sequence + 1),
        receipt: receiptOf(String(args.action), String(args.request_id), fx.trading.sequence + 1) as never,
      },
    }),
  };
  return fx;
}

const EMPTY_BUNDLE = {
  server_kst_date: '2026-12-10',
  server_utc_date: '2026-12-10',
  live_send_enabled: true,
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
    cause_ko: '전략은 AI 에이전트가 시작합니다. 계좌 전체의 주문 승인(거래 제어)은 아래 "거래 제어"에서 시작·재개·일시정지할 수 있습니다',
    next_action: nextAction({ who: 'AI' }),
    holdings: null,
  }),
};

function clientFor(fx: Fixture): McpDesktopClient {
  const json = (value: unknown, status = 200) =>
    new Response(JSON.stringify(value), { status, headers: { 'Content-Type': 'application/json' } });
  let mutations = 0;
  const fetchFn: typeof fetch = async (input, init) => {
    const url = String(input);
    const body = init?.body ? (JSON.parse(String(init.body)) as { id?: number; method?: string; params?: { name?: string; arguments?: Record<string, unknown> } }) : {};
    if (url.endsWith('/desktop/ui/live-ops-bundle')) {
      return fx.bundleFails ? new Response('sqlite busy', { status: 500 }) : json(EMPTY_BUNDLE);
    }
    if (body.method === 'initialize') {
      return new Response(JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { protocolVersion: '2025-03-26' } }), {
        status: 200,
        headers: { 'Content-Type': 'application/json', 'Mcp-Session-Id': 'test-sess' },
      });
    }
    if (body.method === 'notifications/initialized') return new Response('', { status: 202 });
    const name = body.params?.name ?? '';
    const args = body.params?.arguments ?? {};
    const result = (structured: unknown, isError = false) => json({ jsonrpc: '2.0', id: body.id, result: { structuredContent: structured, isError } });
    if (name === 'trading_control') {
      if (args.action === 'status') return result(fx.trading);
      fx.calls.push(args);
      mutations += 1;
      const answer = fx.mutate(args, mutations);
      return 'ok' in answer ? result(answer.ok) : result(answer.error, true);
    }
    if (name === 'live_order_control') {
      return result({ live_trading_enabled: true, live_order_control_available: true, sequence: 1, boot_epoch: 'b', observed_at_utc: new Date().toISOString(), exchange_read_mode: 'LIVE_READ', order_admission_blocked: false, emergency_latched: false, confirmation_required: true });
    }
    if (name === 'automation_session_query') {
      if (fx.sessionsFail) return new Response('sqlite busy', { status: 500 });
      return result({ items: fx.sessions, returned_count: fx.sessions.length, total_count: fx.sessions.length });
    }
    return result({});
  };
  return new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
}

function mount(fx: Fixture) {
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <WorkbenchProvider initialClient={clientFor(fx)} initialTransportMode="TAURI_CONNECTED" initialWorkspace="activity" disableAutoBootstrap>
        <LiveOpsWorkspace />
      </WorkbenchProvider>
    </QueryClientProvider>,
  );
  return queryClient;
}

const block = () => screen.getByTestId('trading-control-block');
const rowButton = (action: 'start' | 'resume' | 'pause') => within(screen.getByTestId(`control-row-${action}`)).getByRole('button');
const waitForState = (state: string, sequence?: number) =>
  waitFor(() => {
    expect(block()).toHaveAttribute('data-state', state);
    expect(block()).toHaveAttribute('data-health', 'FRESH');
    if (sequence !== undefined) expect(screen.getByTestId('control-sequence')).toHaveTextContent(`순번 ${sequence}`);
  });
/** Waits until the start button reflects both reads (status and session list). */
const waitForOffer = (action: 'start' | 'resume' | 'pause') => waitFor(() => expect(rowButton(action)).toHaveProperty('disabled', false));

describe('the 거래 제어 block does not depend on a session or the bundle read', () => {
  it('is shown, with its own read, when the roster has no LIVE session, and the empty copy points to it', async () => {
    mount(newFixture('STANDBY'));
    await waitFor(() => expect(screen.getByText('진행 중인 실투자 세션이 없습니다')).toBeInTheDocument());
    await waitForState('STANDBY', 12);
    expect(screen.getByTestId('band-cause')).toHaveTextContent(/아래 "거래 제어"에서 시작·재개·일시정지할 수 있습니다/);
    await waitForOffer('start');
  });

  it('is shown when the bundle read failed', async () => {
    const fx = newFixture('PAUSED');
    fx.bundleFails = true;
    mount(fx);
    await waitFor(() => expect(screen.getAllByRole('alert').length).toBeGreaterThan(0));
    await waitForState('PAUSED', 12);
    await waitForOffer('resume');
  });
});

describe('start through the workspace', () => {
  it('sends the reviewed sequence with a request id and no approval token, and shows the server answer', async () => {
    const fx = newFixture('STANDBY');
    mount(fx);
    await waitForOffer('start');
    fireEvent.click(rowButton('start'));
    const dialog = await screen.findByTestId('control-dialog');
    expect(within(dialog).getByTestId('control-reviewed')).toHaveTextContent('대기 · 순번 12');
    fireEvent.click(screen.getByRole('button', { name: '거래 제어 시작' }));
    await screen.findByTestId('control-done');
    expect(fx.calls).toHaveLength(1);
    expect(fx.calls[0]).toMatchObject({ action: 'start', expected_sequence: 12, approval_token: null });
    expect(String(fx.calls[0]!.request_id)).toMatch(/^auto-control-start-[A-Za-z0-9_.:-]{8,}$/);
    expect(screen.getByTestId('control-done')).toHaveAttribute('data-settled', 'true');
  });

  it('opens nothing for an action that is not offered', async () => {
    const fx = newFixture('RUNNING');
    mount(fx);
    await waitForOffer('pause');
    expect(rowButton('start')).toHaveProperty('disabled', true);
    fireEvent.click(rowButton('start'));
    fireEvent.click(rowButton('resume'));
    expect(screen.queryByTestId('control-dialog')).toBeNull();
    expect(fx.calls).toHaveLength(0);
  });

  it('sends nothing, and says so, when the status moved after the review was opened', async () => {
    const fx = newFixture('STANDBY');
    const queryClient = mount(fx);
    await waitForOffer('start');
    fireEvent.click(rowButton('start'));
    await screen.findByTestId('control-dialog');
    // Someone else changed the sequence; the read behind the dialog catches up.
    fx.trading = statusOf('STANDBY', 13);
    await queryClient.refetchQueries({ queryKey: TRADING_CONTROL_STATUS_QUERY_PREFIX });
    await waitFor(() => expect(screen.getByTestId('control-sequence')).toHaveTextContent('순번 13'));
    fireEvent.click(screen.getByRole('button', { name: '거래 제어 시작' }));
    const refused = await screen.findByTestId('control-refused');
    expect(refused).toHaveAttribute('data-certainty', 'not_sent');
    expect(refused).toHaveTextContent('서버에는 아무것도 보내지 않았습니다');
    expect(fx.calls).toHaveLength(0);
  });

  it('sends nothing when the action stopped being offered after the review (state changed)', async () => {
    const fx = newFixture('STANDBY');
    const queryClient = mount(fx);
    await waitForOffer('start');
    fireEvent.click(rowButton('start'));
    await screen.findByTestId('control-dialog');
    fx.trading = statusOf('EMERGENCY_STOP_ACTIVE', 13);
    await queryClient.refetchQueries({ queryKey: TRADING_CONTROL_STATUS_QUERY_PREFIX });
    await waitFor(() => expect(block()).toHaveAttribute('data-state', 'EMERGENCY_STOP_ACTIVE'));
    fireEvent.click(screen.getByRole('button', { name: '거래 제어 시작' }));
    await screen.findByTestId('control-refused');
    expect(fx.calls).toHaveLength(0);
  });
});

describe('an unknown outcome through the workspace', () => {
  const unknownThenReplay = (fx: Fixture, replaySnapshot: () => TradingControlStatus) => {
    fx.mutate = (args, callNumber) =>
      callNumber === 1
        ? { error: { error_code: 'OUTCOME_UNKNOWN', retryable: true, minimal_fix_hint: 'read back the receipt' } }
        : { ok: { ...replaySnapshot(), receipt: receiptOf(String(args.action), String(args.request_id), 13) as never } };
  };

  it('retries only on request, with the same id and sequence, skipping the send-time check the first attempt may have invalidated', async () => {
    const fx = newFixture('STANDBY');
    unknownThenReplay(fx, () => statusOf('RUNNING', 13));
    const queryClient = mount(fx);
    await waitForOffer('start');
    fireEvent.click(rowButton('start'));
    await screen.findByTestId('control-dialog');
    fireEvent.click(screen.getByRole('button', { name: '거래 제어 시작' }));
    await screen.findByTestId('control-unknown');
    expect(fx.calls).toHaveLength(1);
    // The first attempt was in fact applied: the read moves on, and the action is no longer offered.
    fx.trading = statusOf('RUNNING', 13);
    await queryClient.refetchQueries({ queryKey: TRADING_CONTROL_STATUS_QUERY_PREFIX });
    await waitFor(() => expect(block()).toHaveAttribute('data-state', 'RUNNING'));
    expect(fx.calls).toHaveLength(1);
    fireEvent.click(screen.getByRole('button', { name: /같은 요청으로 다시 시도/ }));
    await screen.findByTestId('control-done');
    expect(fx.calls).toHaveLength(2);
    expect(fx.calls[1]!.request_id).toBe(fx.calls[0]!.request_id);
    expect(fx.calls[1]!.expected_sequence).toBe(12);
    expect(fx.calls[1]).toMatchObject({ approval_token: null });
    expect(screen.getByTestId('control-done')).toHaveAttribute('data-settled', 'true');
  });

  it('shows a replay whose snapshot is newer as two facts and does not claim admission is permitted', async () => {
    const fx = newFixture('PAUSED');
    unknownThenReplay(fx, () => statusOf('PAUSED', 14));
    const queryClient = mount(fx);
    await waitForOffer('resume');
    fireEvent.click(rowButton('resume'));
    await screen.findByTestId('control-dialog');
    fireEvent.click(screen.getByRole('button', { name: '거래 제어 재개' }));
    await screen.findByTestId('control-unknown');
    fx.trading = statusOf('PAUSED', 14);
    await queryClient.refetchQueries({ queryKey: TRADING_CONTROL_STATUS_QUERY_PREFIX });
    fireEvent.click(screen.getByRole('button', { name: /같은 요청으로 다시 시도/ }));
    const done = await screen.findByTestId('control-done');
    expect(done).toHaveAttribute('data-settled', 'false');
    expect(done).toHaveTextContent('지금 거래 제어는 일시정지 · 순번 14입니다');
    expect(screen.getByTestId('control-done-differs')).toHaveTextContent('그 뒤 상태가 바뀌었습니다');
    expect(screen.getByTestId('control-done-note')).not.toHaveTextContent('주문 승인이 허용되었습니다');
  });
});

describe('a session list that is not current blocks start and resume', () => {
  it('does not offer start when the session list read failed, and says why', async () => {
    const fx = newFixture('STANDBY');
    fx.sessionsFail = true;
    mount(fx);
    await waitForState('STANDBY', 12);
    await waitFor(() => expect(screen.getByTestId('control-reason-start')).toHaveAttribute('data-code', 'ROSTER_UNVERIFIED'));
    expect(rowButton('start')).toHaveProperty('disabled', true);
    fireEvent.click(rowButton('start'));
    expect(screen.queryByTestId('control-dialog')).toBeNull();
    expect(fx.calls).toHaveLength(0);
  });

  it('does not offer resume either, but still offers pause', async () => {
    const paused = newFixture('PAUSED');
    paused.sessionsFail = true;
    mount(paused);
    await waitForState('PAUSED', 12);
    await waitFor(() => expect(screen.getByTestId('control-reason-resume')).toHaveAttribute('data-code', 'ROSTER_UNVERIFIED'));
    expect(rowButton('resume')).toHaveProperty('disabled', true);
  });

  it('keeps pause available from RUNNING while the session list failed', async () => {
    const fx = newFixture('RUNNING');
    fx.sessionsFail = true;
    mount(fx);
    await waitForState('RUNNING', 12);
    await waitForOffer('pause');
  });
});
