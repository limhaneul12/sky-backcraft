import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { McpToolError } from '@/lib/api';
import type { AutomationExternalAccountFlowProjection, LiveRosterRowDto } from '@/lib/contracts';
import { deriveAckOffer, describeAckRefusal } from '@/lib/liveops/accountFlowAck';
import { hardStopRuns } from '@/lib/liveops/positionManagement';
import { heldSession } from '@/lib/liveops/positionManagement.fixture';
import { AccountFlowAckDialog } from './AccountFlowAcknowledge';
import { ackBandStep } from './liveWorkspaceHelpers';

const NOW = Date.parse('2026-12-10T03:00:00Z');
const flow: AutomationExternalAccountFlowProjection = {
  acknowledged_flow_krw: '0',
  acknowledged_deposits_krw: '0',
  acknowledged_withdrawals_krw: '0',
  acknowledgement_count: 0,
  adjusted_reference_equity_krw: '5000000',
  unexplained: {
    snapshot_sequence: 7,
    observed_at_utc: '2026-12-10T02:59:50Z',
    differing_currencies: ['KRW'],
    delta_krw: '300000',
    acknowledgeable: true,
    blocked_reasons: [],
  },
};
const readyOffer = deriveAckOffer({ flow, receivedAtMs: NOW - 5_000, readFailed: false, nowMs: NOW, maxBalanceAgeSeconds: 120 });
const row = (over: Parameters<typeof heldSession>[0]): LiveRosterRowDto =>
  ({ session: heldSession(over), strategy_name: 's', sort_rank: 0, status_view: {} }) as unknown as LiveRosterRowDto;

describe('hard stop while the session is not running', () => {
  it.each([
    ['PAUSED', null, 'runs'],
    ['PAUSED', 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION', 'runs'],
    ['NEEDS_RECONCILIATION', 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION', 'runs'],
    ['PAUSED', 'ORDER_READBACK_REQUIRED', 'does-not-run'],
    ['NEEDS_RECONCILIATION', 'ORDER_READBACK_REQUIRED:x', 'does-not-run'],
    ['PAUSED', 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK', 'does-not-run'],
    ['NEEDS_RECONCILIATION', null, 'unknown'],
    ['PAUSED', 'MISSING_FINALIZED_CANDLE_GAP', 'unknown'],
    ['STOPPED', null, 'unknown'],
  ])('%s with %s -> %s', (state, reason, expected) => {
    expect(hardStopRuns(state, reason)).toBe(expected);
  });
});

describe('acknowledging through a STOPPED session', () => {
  it('opens the dialog from the active STOPPED session and carries its state', () => {
    const stopped = heldSession({ state: 'STOPPED' });
    const step = ackBandStep({ targetId: null, activeSession: stopped, roster: [], flow, offer: readyOffer });
    expect(step).toMatchObject({ kind: 'open', target: { sessionId: stopped.session_id, sessionState: 'STOPPED' } });
  });

  it('selects another roster session first, never builds a request for a session it has not read', () => {
    const active = heldSession({ session_id: 'a', state: 'RUNNING' });
    const roster = [row({ session_id: 'a' }), row({ session_id: 'b', state: 'STOPPED' })];
    expect(ackBandStep({ targetId: 'b', activeSession: active, roster, flow, offer: readyOffer })).toEqual({ kind: 'select', sessionId: 'b' });
    expect(ackBandStep({ targetId: 'zzz', activeSession: active, roster, flow, offer: readyOffer })).toBeNull();
  });

  it('offers nothing while the read is not ready, even for a STOPPED session', () => {
    const stale = deriveAckOffer({ flow, receivedAtMs: NOW - 120_000, readFailed: false, nowMs: NOW, maxBalanceAgeSeconds: 120 });
    expect(ackBandStep({ targetId: null, activeSession: heldSession({ state: 'STOPPED' }), roster: [], flow, offer: stale })).toBeNull();
  });

  it('words the refusal for a state the server will not accept without calling every stopped session ineligible', () => {
    const refusal = describeAckRefusal(new McpToolError('cannot acknowledge an account flow from STOPPED', { code: 'TOOL_ERROR', payload: {} }));
    expect(refusal?.code).toBe('SESSION_STATE_NOT_ELIGIBLE');
    expect(refusal?.text).toContain('종료된 세션');
    expect(refusal?.text).not.toContain('상태만 가능');
  });
});

function renderDialog(over: Partial<React.ComponentProps<typeof AccountFlowAckDialog>> = {}) {
  const props: React.ComponentProps<typeof AccountFlowAckDialog> = {
    sessionId: 'sess-1',
    sessionState: 'STOPPED',
    expectedSequence: 41,
    flow,
    delta: '300000',
    direction: 'deposit',
    sessionsOnAccount: [],
    globallyMasked: false,
    onSubmit: vi.fn(async () => ({})),
    onResume: vi.fn(async () => null),
    onRefresh: vi.fn(),
    onClose: vi.fn(),
    ...over,
  };
  return { props, ...render(<AccountFlowAckDialog {...props} />) };
}
const receipt = (affected: unknown[]) => ({
  receipt: { outcome: 'APPLIED' },
  account_flow_acknowledgement: { request_id: 'r', amount_krw: '300000', snapshot_sequence: 8, acknowledged_at_utc: '2026-12-10T03:00:05Z', affected_sessions: affected },
});
async function submit() {
  fireEvent.change(screen.getByLabelText(/금액을 숫자로 입력/), { target: { value: '300000' } });
  fireEvent.click(screen.getByRole('button', { name: /인정$/ }));
  return screen.findByTestId('ack-done');
}

describe('acknowledge dialog for a STOPPED session', () => {
  it('says the session stays stopped with no resume when the account has no running, paused or reconciling session', () => {
    renderDialog();
    expect(screen.getByTestId('ack-via-stopped')).toHaveTextContent('종료된 채로 남으며 재개할 필요가 없습니다');
  });

  it('does not promise that when other sessions are on the account', () => {
    renderDialog({ sessionsOnAccount: [{ sessionId: 'sess-2', market: 'KRW-ETH', state: 'RUNNING' }] });
    const text = screen.getByTestId('ack-via-stopped');
    expect(text).toHaveTextContent('그 세션을 선택해 인정하십시오');
    expect(text).not.toHaveTextContent('재개할 필요가 없습니다');
  });

  it('prints a STOPPED to STOPPED receipt row as staying stopped, with no resume button and no paused-position warning', async () => {
    renderDialog({ onSubmit: vi.fn(async () => receipt([{ session_id: 'sess-1', previous_state: 'STOPPED', state: 'STOPPED', holds_position: false }])) });
    await submit();
    const table = screen.getByTestId('ack-affected');
    expect(table).toHaveTextContent('종료됨 → 종료됨');
    expect(within(table).getByTestId('ack-stays-stopped')).toHaveTextContent('종료된 채로 남음 · 재개 필요 없음');
    expect(within(table).queryByRole('button', { name: '재개' })).toBeNull();
    expect(screen.queryByTestId('ack-position-warning')).toBeNull();
  });

  it('sends the owner to Upbit when a stopped session still holds a position', async () => {
    renderDialog({ onSubmit: vi.fn(async () => receipt([{ session_id: 'sess-1', previous_state: 'STOPPED', state: 'STOPPED', holds_position: true }])) });
    await submit();
    expect(screen.getByTestId('ack-stopped-holding')).toHaveTextContent('업비트에서 보유 수량을 직접 확인하십시오');
  });
});

describe('acknowledge receipt for a paused holder', () => {
  const paused = [{ session_id: 'sess-1', previous_state: 'RUNNING', state: 'PAUSED', holds_position: true }];
  it('says the stop keeps running only for a session the list shows without a read-back reason', async () => {
    renderDialog({
      sessionState: 'RUNNING',
      sessionsOnAccount: [{ sessionId: 'sess-1', market: 'KRW-BTC', state: 'RUNNING' }],
      onSubmit: vi.fn(async () => receipt(paused)),
    });
    await submit();
    expect(screen.getByTestId('ack-position-warning')).toHaveTextContent('강제 손절은 조건이 맞으면 계속 작동합니다');
  });

  it.each([
    ['a read-back reason', [{ sessionId: 'sess-1', market: 'KRW-BTC', state: 'PAUSED', recoveryReason: 'ORDER_READBACK_REQUIRED' }]],
    ['a session the list did not show', []],
  ])('does not promise a stop for %s', async (_name, sessionsOnAccount) => {
    renderDialog({ sessionState: 'RUNNING', sessionsOnAccount, onSubmit: vi.fn(async () => receipt(paused)) });
    await submit();
    const warning = screen.getByTestId('ack-position-warning');
    await waitFor(() => expect(warning).toHaveTextContent('손절이 작동하지 않을 수 있습니다'));
    expect(warning).toHaveTextContent('업비트에서 보유 수량을 직접 확인하고');
    expect(warning).not.toHaveTextContent('계속 작동합니다');
  });
});
