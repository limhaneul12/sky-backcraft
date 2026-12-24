import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { McpToolError, type McpDesktopClient } from '@/lib/api';
import type { AutomationAccountAssetDelta, AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import { EmergencyStopModal } from '@/components/EmergencyStopModal';
import { deriveAckOffer, ackNotSendableReason } from '@/lib/liveops/accountFlowAck';
import { deriveReleaseOffer } from '@/lib/liveops/operatorCommands';
import { WorkbenchProvider, type WorkbenchContextValue } from '@/state/workbench';
import { AccountFlowAckDialog } from './AccountFlowAcknowledge';
import { DailyReviewTab } from './DailyReviewTab';
import { PositionReleaseDialog } from './PositionRelease';
import { AccountWorkspace } from '../account/AccountWorkspace';
import { heldSession } from '@/test/positionManagement.fixture';
import { liveStatus, nextAction } from '@/fixtures/liveStatus';

/**
 * Guards for the three operator actions that move or release real positions: the clear sends the
 * sequence read at send time, the acknowledgement sends the coin differences byte for byte, the
 * release sends the quantity string as given, and a refusal changes nothing on screen.
 */

const overrides = vi.hoisted(() => ({ current: {} as Record<string, unknown> }));
vi.mock('@/state/workbench', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/state/workbench')>();
  return { ...actual, useWorkbench: () => ({ ...actual.useWorkbench(), ...overrides.current }) };
});

const refusal = (reasonCode: string, status = 409) =>
  new McpToolError(`Desktop API failed (${status})`, {
    code: 'DESKTOP_HTTP_ERROR',
    httpStatus: status,
    payload: { error: { category: 'REFUSED', message: 'x', reason_code: reasonCode } },
  });

beforeEach(() => {
  overrides.current = {};
});

/* ---------- emergency-stop clear ---------- */

describe('emergency-stop clear', () => {
  const status = (latched: boolean, sequence: number) => ({
    exchange_read_mode: 'LIVE_READ',
    live_trading_enabled: false,
    state: latched ? 'EMERGENCY_STOP_ACTIVE' : 'PAUSED',
    sequence,
    observed_at_utc: new Date().toISOString(),
    order_admission_blocked: true,
    emergency_latched: latched,
  });

  function mountModal(options: { latched: boolean; clear?: ReturnType<typeof vi.fn> }) {
    let current = status(options.latched, 5);
    const clearEmergencyStop = options.clear ?? vi.fn(async () => ({ receipt: {}, status: {}, replayed: false }));
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:1',
      tradingControl: vi.fn(async () => current),
      liveOrderControl: vi.fn(async () => ({ ...current, boot_epoch: 'e', live_order_control_available: true })),
      automationSessionList: vi.fn(async () => ({ items: [], returned_count: 0, total_count: 0 })),
      clearEmergencyStop,
    } as unknown as McpDesktopClient;
    overrides.current = { client, estopModalOpen: true } as Partial<WorkbenchContextValue>;
    render(
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <WorkbenchProvider disableAutoBootstrap>
          <EmergencyStopModal />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    return { clearEmergencyStop, move: (next: ReturnType<typeof status>) => (current = next) };
  }

  const openClear = async () => fireEvent.click(await screen.findByRole('button', { name: '긴급 정지 해제…' }));
  const writeReason = (text: string) => fireEvent.change(screen.getByLabelText(/사유/), { target: { value: text } });
  const confirm = () => screen.getByRole('button', { name: /^(같은 요청으로 다시 시도 · )?긴급 정지 해제$/ });

  it('is not offered when the stop is not latched', async () => {
    mountModal({ latched: false });
    await screen.findByText('서버 스냅샷');
    await waitFor(() => expect(screen.getByTestId('estop-consequences')).toBeInTheDocument());
    expect(screen.queryByRole('button', { name: '긴급 정지 해제…' })).toBeNull();
  });

  it('needs a reason, and sends the sequence read at the moment of sending, not the one on screen', async () => {
    const { clearEmergencyStop, move } = mountModal({ latched: true });
    await openClear();
    expect(confirm()).toBeDisabled();
    writeReason('  업비트에서 주문을 모두 확인했습니다 ');
    expect(confirm()).toBeEnabled();
    // The control moved while the dialog was open.
    move(status(true, 9));
    fireEvent.click(confirm());
    await waitFor(() => expect(clearEmergencyStop).toHaveBeenCalledTimes(1));
    expect(clearEmergencyStop).toHaveBeenCalledWith({
      expected_sequence: 9,
      request_id: expect.stringMatching(/^estop-clear-/),
      reason: '업비트에서 주문을 모두 확인했습니다',
    });
  });

  it('shows the refusal, changes nothing, and a new try reads again and uses a new request id', async () => {
    const clear = vi.fn().mockRejectedValueOnce(refusal('OPEN_OR_RESERVED_ORDERS')).mockResolvedValue({});
    const { move } = mountModal({ latched: true, clear });
    await openClear();
    writeReason('확인');
    fireEvent.click(confirm());
    const notice = await screen.findByTestId('operator-command-notice');
    expect(notice).toHaveTextContent('미체결·예약된 주문이 있어 해제할 수 없습니다');
    expect(notice).toHaveTextContent('OPEN_OR_RESERVED_ORDERS');
    expect(screen.queryByTestId('estop-cleared')).toBeNull();
    expect(screen.getByTestId('estop-clear')).toBeInTheDocument();
    move(status(true, 6));
    fireEvent.click(confirm());
    await waitFor(() => expect(clear).toHaveBeenCalledTimes(2));
    const [first, second] = clear.mock.calls.map(([body]) => body as { request_id: string; expected_sequence: number });
    expect(second!.request_id).not.toBe(first!.request_id);
    expect(second!.expected_sequence).toBe(6);
  });

  it('shows an unknown refusal code as itself, and retries an unknown outcome as the same request', async () => {
    const clear = vi
      .fn()
      .mockRejectedValueOnce(refusal('SOMETHING_NEW_FROM_RUST'))
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValue({});
    const { move } = mountModal({ latched: true, clear });
    await openClear();
    writeReason('확인');
    fireEvent.click(confirm());
    expect(await screen.findByTestId('operator-command-notice')).toHaveTextContent('SOMETHING_NEW_FROM_RUST');
    fireEvent.click(confirm());
    await waitFor(() => expect(screen.getByTestId('operator-command-notice')).toHaveAttribute('data-kind', 'unknown'));
    move(status(true, 12));
    fireEvent.click(confirm());
    await waitFor(() => expect(clear).toHaveBeenCalledTimes(3));
    const [, sent, retried] = clear.mock.calls.map(([body]) => body as { request_id: string; expected_sequence: number });
    // The retry is the request that may have been applied: same id, same sequence, whatever the control says now.
    expect(retried).toEqual(sent);
  });
});

/* ---------- account-flow acknowledgement with coins ---------- */

const flowWith = (
  unexplained: Partial<NonNullable<AutomationExternalAccountFlowProjection['unexplained']>>,
): AutomationExternalAccountFlowProjection => ({
  acknowledged_flow_krw: '0',
  acknowledged_deposits_krw: '0',
  acknowledged_withdrawals_krw: '0',
  acknowledgement_count: 0,
  adjusted_reference_equity_krw: '5000000',
  unexplained: {
    snapshot_sequence: 7,
    observed_at_utc: '2026-12-10T02:59:50Z',
    differing_currencies: ['BTC'],
    delta_krw: '0',
    acknowledgeable: true,
    blocked_reasons: [],
    ...unexplained,
  },
});

describe('acknowledgement with coin differences', () => {
  const NOW = Date.parse('2026-12-10T03:00:00Z');
  const assets: AutomationAccountAssetDelta[] = [
    { currency: 'BTC', delta: '-0.00050000' },
    { currency: 'ETH', delta: '1E-8' },
  ];
  const offerOf = (flow: AutomationExternalAccountFlowProjection) =>
    deriveAckOffer({ flow, receivedAtMs: NOW - 1_000, readFailed: false, nowMs: NOW, maxBalanceAgeSeconds: 120, mode: 'LIVE' });

  it('offers a coin-only difference and carries the preview strings untouched, KRW part included', () => {
    const offer = offerOf(flowWith({ asset_deltas: assets }));
    expect(offer.kind).toBe('ready');
    if (offer.kind !== 'ready') return;
    expect(offer.delta).toBe('0');
    expect(offer.direction).toBeNull();
    expect(offer.assetDeltas.map((asset) => asset.delta)).toEqual(['-0.00050000', '1E-8']);
  });

  it('does not offer a preview without its KRW difference', () => {
    expect(offerOf(flowWith({ delta_krw: null, asset_deltas: assets })).kind).toBe('no_amount');
  });

  it('does not offer a coin difference it cannot read', () => {
    expect(offerOf(flowWith({ asset_deltas: [{ currency: 'BTC', delta: 'abc' }] })).kind).toBe('no_amount');
    expect(offerOf(flowWith({ asset_deltas: [] })).kind).toBe('no_amount');
  });

  it('sends expected_asset_deltas exactly as the preview gave them, behind an explicit statement', async () => {
    const onSubmit = vi.fn(async () => ({}));
    render(
      <AccountFlowAckDialog
        sessionId="sess-1"
        expectedSequence={41}
        flow={flowWith({ asset_deltas: assets })}
        delta="0"
        direction={null}
        assetDeltas={assets}
        sessionsOnAccount={[]}
        globallyMasked={false}
        onSubmit={onSubmit}
        onResume={async () => null}
        onRefresh={() => {}}
        onClose={() => {}}
        pushToast={() => {}}
      />,
    );
    const list = screen.getByTestId('ack-asset-deltas');
    expect(within(list).getByTestId('ack-asset-BTC')).toHaveTextContent('-0.00050000');
    expect(within(list).getByTestId('ack-asset-ETH')).toHaveTextContent('1E-8');
    const button = screen.getByRole('button', { name: /인정$/ });
    expect(button).toBeDisabled();
    fireEvent.click(screen.getByRole('checkbox'));
    expect(button).toBeEnabled();
    fireEvent.click(button);
    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    const sent = (onSubmit.mock.calls[0] as unknown as [{ expectedDeltaKrw: string; expectedAssetDeltas: AutomationAccountAssetDelta[] }])[0];
    expect(sent.expectedDeltaKrw).toBe('0');
    expect(sent.expectedAssetDeltas.map((asset) => [asset.currency, asset.delta])).toEqual([
      ['BTC', '-0.00050000'],
      ['ETH', '1E-8'],
    ]);
  });

  it('refuses to send when the coin difference on screen moved since the dialog was confirmed', () => {
    const ready = offerOf(flowWith({ asset_deltas: assets }));
    const request = { sessionId: 's', expectedSequence: 1, expectedDeltaKrw: '0', expectedAssetDeltas: assets };
    const current = { offer: ready, sessionId: 's', sequence: 1 };
    expect(ackNotSendableReason(request, current)).toBeNull();
    const moved = offerOf(flowWith({ asset_deltas: [{ currency: 'BTC', delta: '-0.00050001' }, assets[1]!] }));
    expect(ackNotSendableReason(request, { ...current, offer: moved })).toContain('코인 수량 차이가 바뀌었습니다');
  });
});

/* ---------- position release ---------- */

describe('position release', () => {
  const session = (mode: string, state: string, releasable_quantity?: string) =>
    ({ mode, state, releasable_quantity }) as never;

  it('is offered only for a STOPPED LIVE session whose releasable_quantity is positive, string unmodified', () => {
    expect(deriveReleaseOffer(session('LIVE', 'STOPPED', '0.00050000'))).toEqual({ kind: 'offered', quantity: '0.00050000' });
    expect(deriveReleaseOffer(session('LIVE', 'RUNNING', '0.00050000'))).toBeNull();
    expect(deriveReleaseOffer(session('LIVE', 'PAUSED', '0.00050000'))).toBeNull();
    expect(deriveReleaseOffer(session('MOCK', 'STOPPED', '0.00050000'))).toBeNull();
    expect(deriveReleaseOffer(session('LIVE', 'STOPPED', '0'))).toBeNull();
    expect(deriveReleaseOffer(session('LIVE', 'STOPPED'))).toBeNull();
    expect(deriveReleaseOffer(null)).toBeNull();
  });

  function mountRelease(release: ReturnType<typeof vi.fn>, quantity = '0.00050000') {
    const onReleased = vi.fn();
    const client = { releasePosition: release } as unknown as McpDesktopClient;
    function Harness() {
      const [open, setOpen] = useState(false);
      return (
        <>
          <button type="button" onClick={() => setOpen(true)}>
            보유 기록 해제…
          </button>
          {open ? (
            <PositionReleaseDialog
              client={client}
              sessionId="sess-9"
              market="KRW-BTC"
              quantity={quantity}
              masked={false}
              onReleased={onReleased}
              onClose={() => setOpen(false)}
            />
          ) : null}
        </>
      );
    }
    render(<Harness />, {
      wrapper: ({ children }) => (
        <QueryClientProvider client={new QueryClient()}>
          <WorkbenchProvider disableAutoBootstrap>{children}</WorkbenchProvider>
        </QueryClientProvider>
      ),
    });
    fireEvent.click(screen.getByRole('button', { name: '보유 기록 해제…' }));
    return onReleased;
  }
  const writeReason = (text: string) => fireEvent.change(screen.getByLabelText(/사유/), { target: { value: text } });
  const confirm = () => screen.getByRole('button', { name: /^(같은 요청으로 다시 시도 · )?보유 기록 해제$/ });

  it('says what it does, needs a reason and sends the quantity string as the server gave it', async () => {
    const release = vi.fn(async () => ({ request_id: 'r', session_id: 'sess-9', market: 'KRW-BTC', quantity: '0.0005', note: 'NOTE-FROM-SERVER', replayed: false }));
    const onReleased = mountRelease(release);
    const dialog = screen.getByRole('dialog');
    expect(dialog).toHaveTextContent('아무것도 팔지 않습니다');
    expect(dialog).toHaveTextContent('되돌릴 수 없습니다');
    expect(within(dialog).getByTestId('release-quantity')).toHaveTextContent('0.00050000');
    expect(confirm()).toBeDisabled();
    writeReason('업비트 앱에서 직접 팔았습니다');
    fireEvent.click(confirm());
    expect(await screen.findByTestId('release-done')).toHaveTextContent('NOTE-FROM-SERVER');
    expect(onReleased).toHaveBeenCalledTimes(1);
    fireEvent.click(within(screen.getByTestId('release-done').parentElement!).getByText('닫기', { selector: 'button' }));
    expect(onReleased).toHaveBeenCalledTimes(1);
    expect(release).toHaveBeenCalledWith({
      request_id: expect.stringMatching(/^position-release-/),
      session_id: 'sess-9',
      expected_quantity: '0.00050000',
      reason: '업비트 앱에서 직접 팔았습니다',
    });
  });

  it('keeps the success view and records the release once when the next read no longer offers it', async () => {
    const session = (releasable: string) => ({ ...heldSession({ state: 'STOPPED' as never, releasable_quantity: releasable }), session_id: 'sess-9' });
    const row = (releasable: string) => ({
      session: session(releasable),
      strategy_name: 'S',
      sort_rank: 1,
      status_view: { stop_only: true, has_row_warning: false, has_error: false },
      holding: 'held',
      hard_stop_runs: 'unknown',
    });
    const bundle = (releasable: string) => ({
      server_kst_date: '2026-12-10',
      server_utc_date: '2026-12-10',
      live_send_enabled: false,
      emergency_latched: false,
      trading_control: null,
      live_order_control: null,
      roster: [row(releasable)],
      active_session: session(releasable),
      active_strategy_name: 'S',
      dashboard: null,
      gate_model: null,
      orders: [],
      fills: [],
      baseline: null,
      decision_totals: null,
      decisions: [],
      selected_decision: null,
      live_status:
        Number(releasable) > 0
          ? liveStatus({
              state: 'STOPPED_HOLDING_RECORD',
              headline_ko: '세션이 종료되었고 보유 기록이 남아 있습니다',
              cause_ko: '중지된 세션이 아직 보유한 것으로 기록되어 있습니다. 해제는 아무것도 팔지 않습니다',
              next_action: nextAction({ id: 'RELEASE', label_ko: '보유 기록 해제…', enabled: true, who: 'OWNER_DESKTOP', target_session_id: 'sess-9' }),
            })
          : liveStatus({ state: 'STOPPED', headline_ko: '세션이 종료되었습니다', cause_ko: '새 세션은 AI 에이전트가 시작합니다', next_action: nextAction({ who: 'AI' }) }),
    });
    let releasable = '0.00050000';
    const release = vi.fn(async () => ({ request_id: 'r', session_id: 'sess-9', market: 'KRW-BTC', quantity: '0.00050000', note: 'NOTE-FROM-SERVER', replayed: false }));
    const client = {
      getBaseUrl: () => 'http://127.0.0.1:1',
      fetchLiveOpsBundle: vi.fn(async () => bundle(releasable)),
      tradingControl: vi.fn(async () => ({ state: 'RUNNING', sequence: 1, observed_at_utc: new Date().toISOString(), emergency_latched: false })),
      liveOrderControl: vi.fn(async () => ({ live_trading_enabled: false, sequence: 1, observed_at_utc: new Date().toISOString(), emergency_latched: false })),
      automationSessionList: vi.fn(async () => ({ items: [], returned_count: 0, total_count: 0 })),
      releasePosition: release,
    } as unknown as McpDesktopClient;
    const inspectEvidence = vi.fn();
    overrides.current = { client, inspectEvidence } as Partial<WorkbenchContextValue>;
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={queryClient}>
        <WorkbenchProvider disableAutoBootstrap>
          <AccountWorkspace />
        </WorkbenchProvider>
      </QueryClientProvider>,
    );
    fireEvent.click(await screen.findByRole('button', { name: '보유 기록 해제…' }));
    fireEvent.change(screen.getByLabelText(/사유/), { target: { value: '직접 매도' } });
    fireEvent.click(screen.getByRole('button', { name: '보유 기록 해제' }));
    expect(await screen.findByTestId('release-done')).toHaveTextContent('NOTE-FROM-SERVER');
    // The quantity is the target session's roster value; the server sentence carries no amount.
    expect(release).toHaveBeenCalledWith(expect.objectContaining({ session_id: 'sess-9', expected_quantity: '0.00050000' }));
    // The next read: the session holds nothing, so nothing offers the release any more.
    releasable = '0';
    const reads = (client.fetchLiveOpsBundle as ReturnType<typeof vi.fn>).mock.calls.length;
    await queryClient.invalidateQueries();
    await waitFor(() => expect((client.fetchLiveOpsBundle as ReturnType<typeof vi.fn>).mock.calls.length).toBeGreaterThan(reads));
    expect(screen.getByTestId('release-done')).toHaveTextContent('NOTE-FROM-SERVER');
    expect(inspectEvidence).toHaveBeenCalledTimes(1);
    fireEvent.click(within(screen.getByTestId('release-done').parentElement!).getByText('닫기', { selector: 'button' }));
    await waitFor(() => expect(screen.queryByRole('button', { name: '보유 기록 해제…' })).toBeNull());
  });

  it('shows a refusal in plain words and leaves the screen as it was', async () => {
    const release = vi.fn().mockRejectedValue(refusal('POSITION_RELEASE_QUANTITY_MISMATCH'));
    const onReleased = mountRelease(release);
    writeReason('확인');
    fireEvent.click(confirm());
    const notice = await screen.findByTestId('operator-command-notice');
    expect(notice).toHaveTextContent('보유 수량이 화면의 수량과 다릅니다');
    expect(notice).toHaveTextContent('POSITION_RELEASE_QUANTITY_MISMATCH');
    expect(onReleased).not.toHaveBeenCalled();
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });
});

/* ---------- review: total PnL after a release ---------- */

describe('daily review after a release', () => {
  const props = {
    mode: 'LIVE' as const,
    kstDate: '2026-12-10',
    onKstDateChange: () => {},
    baseline: null,
    debrief: null,
    receipt: null,
  };
  const review = (over: object) =>
    ({
      snapshot_digest: 'd',
      snapshot_at_utc: '2026-12-10T03:00:00Z',
      mark_at_utc: null,
      strategy_quantity: '0',
      strategy_cost_krw: '0',
      max_drawdown_ratio: { value: null, unit: 'RATIO', unavailable_reason: null },
      cumulative_net_pnl_krw: { value: null, unit: 'KRW', unavailable_reason: 'POSITION_RELEASED_UNPRICED' },
      ...over,
    }) as never;

  it('shows the total as unavailable with the reason, never as 0, and lists each release', () => {
    render(
      <QueryClientProvider client={new QueryClient()}>
      <WorkbenchProvider disableAutoBootstrap>
        <DailyReviewTab
          {...props}
          review={review({
            position_releases: [
              { request_id: 'rel-1', quantity: '0.00050000', released_at_utc: '2026-12-10T02:00:00Z', reason: '직접 매도' },
            ],
          })}
        />
      </WorkbenchProvider>
      </QueryClientProvider>,
    );
    const total = screen.getByTestId('session-total-pnl');
    expect(screen.getByTestId('total-pnl-unavailable')).toHaveTextContent('산출 불가');
    expect(total).toHaveTextContent('POSITION_RELEASED_UNPRICED');
    expect(total).not.toHaveTextContent(/₩\s*0|(^|\s)0원/);
    const releases = screen.getByTestId('position-releases');
    expect(releases).toHaveTextContent('0.00050000');
    expect(releases).toHaveTextContent('직접 매도');
    expect(releases).toHaveTextContent('앱이 판매하지 않음');
  });
});
