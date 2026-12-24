import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { McpToolError } from '@/lib/api';
import type { AutomationExternalAccountFlowProjection, LiveRosterRowDto } from '@/lib/contracts';
import { classifyAckFailure } from '@/lib/liveops/accountFlowAck';
import { heldSession } from '@/test/positionManagement.fixture';
import { AccountFlowAckDialog } from './AccountFlowAcknowledge';
import { deriveSessionsOnAccount } from './liveWorkspaceHelpers';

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

describe('deriveSessionsOnAccount forwards server hard_stop_runs', () => {
  it('maps hard_stop_runs from LiveRosterRowDto onto AckSessionRow without client re-derivation', () => {
    const active = heldSession({ session_id: 'sess-1', state: 'RUNNING' });
    const paused = heldSession({ session_id: 'sess-2', state: 'PAUSED' });
    const roster: LiveRosterRowDto[] = [
      {
        session: active,
        strategy_name: 'S1',
        sort_rank: 2,
        status_view: { stop_only: false, has_row_warning: false, has_error: false },
        holding: 'held',
        hard_stop_runs: 'unknown',
      },
      {
        session: paused,
        strategy_name: 'S2',
        sort_rank: 3,
        status_view: { stop_only: false, has_row_warning: false, has_error: false },
        holding: 'held',
        hard_stop_runs: 'runs',
      },
    ];
    expect(deriveSessionsOnAccount(roster, active)).toEqual([
      { sessionId: 'sess-1', market: 'KRW-BTC', state: 'RUNNING', recoveryReason: null, hardStopRuns: 'unknown' },
      { sessionId: 'sess-2', market: 'KRW-BTC', state: 'PAUSED', recoveryReason: null, hardStopRuns: 'runs' },
    ]);
  });
});

describe('acknowledging through a STOPPED session', () => {
  it('words the refusal for a state the server will not accept without calling every stopped session ineligible', () => {
    const failure = classifyAckFailure(new McpToolError('cannot acknowledge an account flow from STOPPED', { code: 'TOOL_ERROR', payload: {} }));
    const refusal = failure.kind === 'refused' ? failure.refusal : null;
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
    pushToast: vi.fn(),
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
  it('says the stop keeps running only when the server roster row reports hardStopRuns=runs', async () => {
    renderDialog({
      sessionState: 'RUNNING',
      sessionsOnAccount: [{ sessionId: 'sess-1', market: 'KRW-BTC', state: 'RUNNING', hardStopRuns: 'runs' }],
      onSubmit: vi.fn(async () => receipt(paused)),
    });
    await submit();
    expect(screen.getByTestId('ack-position-warning')).toHaveTextContent('강제 손절은 조건이 맞으면 계속 작동합니다');
  });

  it.each([
    ['a read-back reason (hardStopRuns=does-not-run)', [{ sessionId: 'sess-1', market: 'KRW-BTC', state: 'PAUSED', recoveryReason: 'ORDER_READBACK_REQUIRED', hardStopRuns: 'does-not-run' as const }]],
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
