import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { McpToolError } from '@/lib/api';
import type { AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import {
  ACK_PROJECTION_MAX_AGE_MS,
  ackNotSendableReason,
  AckNotSentError,
  classifyAckFailure,
  deriveAckOffer,
  describeAckRefusal,
  describeResumeFailure,
  expectedAmountText,
  isAcceptableAmountInput,
  previewAckEffect,
  resumeAfterFreshRoster,
  referenceAfter,
  typedAmountMatches,
} from '@/lib/liveops/accountFlowAck';
import { knownBlockCodeLabel } from '@/lib/liveops/labels';
import { AccountFlowAckDialog, AccountFlowAckEntry } from './AccountFlowAcknowledge';

const NOW = Date.parse('2026-12-10T03:00:00Z');

function flowOf(
  unexplained: Partial<NonNullable<AutomationExternalAccountFlowProjection['unexplained']>> | null,
  adjusted: string | null = '5000000',
): AutomationExternalAccountFlowProjection {
  return {
    acknowledged_flow_krw: '0',
    acknowledged_deposits_krw: '0',
    acknowledged_withdrawals_krw: '0',
    acknowledgement_count: 0,
    adjusted_reference_equity_krw: adjusted,
    unexplained: unexplained
      ? {
          snapshot_sequence: 7,
          observed_at_utc: '2026-12-10T02:59:50Z',
          differing_currencies: ['KRW'],
          delta_krw: '300000',
          acknowledgeable: true,
          blocked_reasons: [],
          ...unexplained,
        }
      : null,
  };
}

const offerOf = (flow: AutomationExternalAccountFlowProjection, over: Partial<Parameters<typeof deriveAckOffer>[0]> = {}) =>
  deriveAckOffer({ flow, receivedAtMs: NOW - 5_000, readFailed: false, nowMs: NOW, maxBalanceAgeSeconds: 120, ...over });

describe('acknowledge offer', () => {
  it('is absent when nothing is unexplained', () => {
    expect(offerOf(flowOf(null)).kind).toBe('none');
  });

  it('says why, in Korean with the raw code, and offers no button when not acknowledgeable', () => {
    const offer = offerOf(
      flowOf({ acknowledgeable: false, blocked_reasons: ['OPEN_OR_RESERVED_ORDERS', 'NEW_CODE_X'] }),
    );
    expect(offer.kind).toBe('blocked');
    render(<AccountFlowAckEntry offer={offer} onOpen={() => {}} onRefresh={() => {}} />);
    const blocked = screen.getByTestId('ack-blocked');
    expect(blocked).toHaveTextContent('미체결·예약된 주문이 있습니다');
    expect(blocked).toHaveTextContent('OPEN_OR_RESERVED_ORDERS');
    expect(blocked).toHaveTextContent('이 앱이 알지 못하는 사유입니다');
    expect(blocked).toHaveTextContent('NEW_CODE_X');
    expect(screen.queryByRole('button')).toBeNull();
  });

  it.each([
    ['an old projection', { receivedAtMs: NOW - ACK_PROJECTION_MAX_AGE_MS - 1_000 }, 'projection-old'],
    ['a failed refresh', { readFailed: true }, 'read-failed'],
    ['an account read older than the session bound', { maxBalanceAgeSeconds: 5 }, 'account-read-old'],
    ['a projection never received', { receivedAtMs: null }, 'projection-old'],
  ])('is not offered from %s: it asks for a refresh', (_name, over, cause) => {
    const offer = offerOf(flowOf({}), over);
    expect(offer).toMatchObject({ kind: 'stale', cause });
    const onRefresh = vi.fn();
    render(<AccountFlowAckEntry offer={offer} onOpen={() => {}} onRefresh={onRefresh} />);
    expect(screen.queryByRole('button', { name: /입금 인정|출금 인정/ })).toBeNull();
    expect(screen.getByTestId('ack-stale')).toHaveTextContent('오래된 값으로는 인정할 수 없습니다');
    fireEvent.click(screen.getByRole('button', { name: '새로 불러온 뒤 인정' }));
    expect(onRefresh).toHaveBeenCalledTimes(1);
  });

  it('offers a button named by direction and never carrying the amount', () => {
    const deposit = offerOf(flowOf({ delta_krw: '300000' }));
    const withdrawal = offerOf(flowOf({ delta_krw: '-182400' }));
    expect(deposit).toMatchObject({ kind: 'ready', direction: 'deposit' });
    expect(withdrawal).toMatchObject({ kind: 'ready', direction: 'withdrawal' });
    const { container } = render(<AccountFlowAckEntry offer={withdrawal} onOpen={() => {}} onRefresh={() => {}} />);
    expect(screen.getByRole('button', { name: '출금 인정…' })).toBeInTheDocument();
    expect(container.innerHTML).not.toMatch(/182,?400/);
  });

  it('does not offer an amount it does not have', () => {
    expect(offerOf(flowOf({ delta_krw: null })).kind).toBe('no_amount');
  });

  it.each([
    ['missing', undefined],
    ['null', null],
    ['zero', 0],
    ['not finite', Number.NaN],
  ])('fails closed when the session balance-age bound is %s, never skipping the age check', (_name, bound) => {
    const offer = offerOf(flowOf({}), { maxBalanceAgeSeconds: bound as number | null | undefined });
    expect(offer.kind).toBe('unverifiable');
    render(<AccountFlowAckEntry offer={offer} onOpen={() => {}} onRefresh={() => {}} />);
    expect(screen.queryByRole('button')).toBeNull();
    expect(screen.getByTestId('ack-unverifiable')).toHaveTextContent('최신인지 판단할 수 없습니다');
  });

  it('offers nothing for a MOCK session, and treats a missing acknowledgeable field as not acknowledgeable', () => {
    expect(offerOf(flowOf({}), { mode: 'MOCK' }).kind).toBe('none');
    const missing = flowOf({});
    delete (missing.unexplained as { acknowledgeable?: boolean }).acknowledgeable;
    expect(offerOf(missing).kind).toBe('blocked');
  });
});

describe('exact amount handling', () => {
  it('compares the typed digits with the server amount without its sign, as exact strings', () => {
    expect(expectedAmountText('-300000')).toBe('300000');
    expect(expectedAmountText('300000.50')).toBe('300000.5');
    expect(typedAmountMatches('300000', '-300000')).toBe(true);
    expect(typedAmountMatches('300000', '300000')).toBe(true);
    expect(typedAmountMatches('30000', '300000')).toBe(false);
    expect(typedAmountMatches('3000000', '300000')).toBe(false);
    expect(typedAmountMatches('', '300000')).toBe(false);
    expect(typedAmountMatches('300,000', '300000')).toBe(false);
  });

  it('rejects, rather than cleans, anything that is not a digit', () => {
    expect(isAcceptableAmountInput('300000', '300000')).toBe(true);
    expect(isAcceptableAmountInput('', '300000')).toBe(true);
    for (const bad of ['300,000', '300000원', ' 300000', '-300000', '+300000', '3O0000', '300000.5', '1824.00']) {
      expect(isAcceptableAmountInput(bad, '300000')).toBe(false);
    }
    // A fraction is allowed only when the server's own amount has one.
    expect(isAcceptableAmountInput('300000.5', '300000.5')).toBe(true);
    expect(isAcceptableAmountInput('300000.5.1', '300000.5')).toBe(false);
  });

  it('adds the signed difference to the reference with exact decimals, and shows nothing without a reference', () => {
    expect(referenceAfter('5000000.10', '-182400.20')).toBe('4817599.9');
    expect(referenceAfter('0.1', '0.2')).toBe('0.3');
    expect(referenceAfter(null, '300000')).toBeNull();
  });
});

const DELTA_MISMATCH = new McpToolError('MCP tool reported an error', {
  code: 'TOOL_ERROR',
  payload: {
    error_code: 'CONFLICT',
    minimal_fix_hint: 'Re-read ... (ACCOUNT_FLOW_DELTA_MISMATCH: expected_delta_krw 300000 does not equal the computed unexplained KRW difference 310000).',
  },
});

describe('refusal reading', () => {
  it('names the server reason in Korean and keeps the raw code', () => {
    const refusal = describeAckRefusal(DELTA_MISMATCH);
    expect(refusal?.code).toBe('ACCOUNT_FLOW_DELTA_MISMATCH');
    expect(refusal?.text).toContain('화면이 오래된 값');
    expect(refusal?.refreshable).toBe(true);
    // The server's message carries amounts; the sentence shown never repeats them.
    expect(refusal?.text).not.toMatch(/310000/);
  });

  it('does not treat a transport failure as a refusal', () => {
    expect(describeAckRefusal(new TypeError('Failed to fetch'))).toBeNull();
    expect(describeAckRefusal(new McpToolError('x', { code: 'HTTP_ERROR', httpStatus: 502 }))).toBeNull();
  });

  it('shows an unrecognised server error with its raw code and no claim about the outcome', () => {
    const refusal = describeAckRefusal(
      new McpToolError('boom', {
        code: 'TOOL_ERROR',
        payload: { error_code: 'SOMETHING_NEW', minimal_fix_hint: 'amount 310000 was wrong' },
      }),
    );
    expect(refusal?.code).toBe('SOMETHING_NEW');
    expect(refusal?.certainty).toBe('unconfirmed');
    expect(refusal?.text).toContain('알지 못하는 사유');
    // The backend's free-text hint can carry amounts: it is never read into what is shown.
    expect(JSON.stringify(refusal)).not.toMatch(/310000/);
  });

  it('calls only a recognised pre-commit refusal "nothing changed"', () => {
    expect(describeAckRefusal(DELTA_MISMATCH)?.certainty).toBe('none_changed');
  });

  it('reads the server\'s lost-reply error as an unknown outcome, never as a refusal', () => {
    const lost = new McpToolError('MCP tool reported an error', {
      code: 'TOOL_ERROR',
      payload: { error_code: 'OUTCOME_UNKNOWN', retryable: true, minimal_fix_hint: 'read back and retry' },
    });
    expect(describeAckRefusal(lost)).toBeNull();
    expect(classifyAckFailure(lost)).toMatchObject({ kind: 'unknown', code: 'OUTCOME_UNKNOWN' });
  });

  it('reads a JSON-RPC invalid-params error as terminal, with its code and the endpoint message', () => {
    const invalid = new McpToolError('Invalid params: missing field `confirmation`', { code: '-32602' });
    const refusal = describeAckRefusal(invalid);
    expect(refusal).toMatchObject({ code: '-32602', certainty: 'none_changed', refreshable: false });
    expect(refusal?.detail).toContain('missing field');
  });

  it('keeps the process-level execution policy apart from the runtime send switch', () => {
    const disabled = describeAckRefusal(
      new McpToolError('x', { code: 'TOOL_ERROR', payload: { minimal_fix_hint: 'LIVE_TRADING_DISABLED' } }),
    );
    expect(disabled?.code).toBe('LIVE_TRADING_DISABLED');
    expect(disabled?.text).toContain('서버 시작 설정(--live-order-control)');
    expect(disabled?.text).toContain('실주문 전송 스위치로는 바뀌지 않습니다');
    expect(disabled?.text).not.toMatch(/전송을 켠/);
    const label = knownBlockCodeLabel('LIVE_TRADING_DISABLED');
    expect(label).toContain('서버 시작 설정');
    expect(knownBlockCodeLabel('TRANSMISSION_BLOCKED')).toBe('실주문 전송 꺼짐');
  });

  it('describes a failed resume as a refusal (with its code) or as an unknown outcome', () => {
    const refused = new McpToolError('x', { code: 'TOOL_ERROR', payload: { error_code: 'CONFLICT' } });
    expect(describeResumeFailure(refused)).toBe('서버가 재개를 거절했습니다 · CONFLICT');
    const lost = new McpToolError('x', { code: 'TOOL_ERROR', payload: { error_code: 'OUTCOME_UNKNOWN' } });
    expect(describeResumeFailure(lost)).toContain('반영되었을 수 있으니');
    expect(describeResumeFailure(new TypeError('Failed to fetch'))).toContain('반영되었을 수 있으니');
  });
});

describe('resuming an affected session', () => {
  const roster = (state: string, sequence = 12) => ({
    roster: [{ session: { session_id: 'sess-1', sequence, state } }],
  });
  const label = (state: string) => `L:${state}`;

  it('sends with the sequence of the roster it just read, not an older one', async () => {
    const sendResume = vi.fn(async () => ({}));
    const result = await resumeAfterFreshRoster(
      { refreshRoster: async () => ({ isError: false, data: roster('PAUSED', 12) }), sendResume, stateLabel: label },
      'sess-1',
    );
    expect(result).toBeNull();
    expect(sendResume).toHaveBeenCalledWith(12);
  });

  it('does not send when the refresh failed, even though the cache still holds an older roster', async () => {
    const sendResume = vi.fn();
    const result = await resumeAfterFreshRoster(
      { refreshRoster: async () => ({ isError: true, data: roster('PAUSED', 9) }), sendResume, stateLabel: label },
      'sess-1',
    );
    expect(result).toContain('새로 읽지 못해 재개하지 않았습니다');
    expect(sendResume).not.toHaveBeenCalled();
    const thrown = await resumeAfterFreshRoster(
      {
        refreshRoster: async () => {
          throw new Error('offline');
        },
        sendResume,
        stateLabel: label,
      },
      'sess-1',
    );
    expect(thrown).toContain('새로 읽지 못해 재개하지 않았습니다');
    expect(sendResume).not.toHaveBeenCalled();
  });

  it('does not send for a session the fresh roster no longer shows as paused, or no longer lists', async () => {
    const sendResume = vi.fn();
    const running = await resumeAfterFreshRoster(
      { refreshRoster: async () => ({ isError: false, data: roster('RUNNING') }), sendResume, stateLabel: label },
      'sess-1',
    );
    expect(running).toContain('L:RUNNING');
    const gone = await resumeAfterFreshRoster(
      { refreshRoster: async () => ({ isError: false, data: roster('PAUSED') }), sendResume, stateLabel: label },
      'sess-other',
    );
    expect(gone).toContain('목록에 이 세션이 없습니다');
    expect(sendResume).not.toHaveBeenCalled();
  });

  it('tells a server refusal from an unknown outcome', async () => {
    const deps = (error: unknown) => ({
      refreshRoster: async () => ({ isError: false, data: roster('PAUSED') }),
      sendResume: async () => {
        throw error;
      },
      stateLabel: label,
    });
    const refused = await resumeAfterFreshRoster(
      deps(new McpToolError('x', { code: 'TOOL_ERROR', payload: { error_code: 'CONFLICT' } })),
      'sess-1',
    );
    expect(refused).toBe('서버가 재개를 거절했습니다 · CONFLICT');
    const unknown = await resumeAfterFreshRoster(deps(new TypeError('Failed to fetch')), 'sess-1');
    expect(unknown).toContain('반영되었을 수 있으니');
  });
});

describe('what the acknowledgement does to each session', () => {
  it('follows the server: running pauses, a flow hold pauses, another hold stays, paused stays', () => {
    expect(previewAckEffect('RUNNING', null)).toBe('일시정지됩니다');
    expect(previewAckEffect('PAUSED', null)).toBe('일시정지 그대로');
    expect(previewAckEffect('NEEDS_RECONCILIATION', 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION')).toContain('일시정지로 바뀝니다');
    expect(previewAckEffect('NEEDS_RECONCILIATION', 'ORDER_READBACK_REQUIRED')).toContain('대조 필요 그대로');
    expect(previewAckEffect('NEEDS_RECONCILIATION', null)).toContain('대조 필요 그대로');
    expect(previewAckEffect('STOPPED', null)).toBeNull();
    expect(previewAckEffect('FAULTED', null)).toBeNull();
  });

  it('refuses to send when the live projection no longer matches what was confirmed', () => {
    const request = { sessionId: 'sess-1', expectedSequence: 41, expectedDeltaKrw: '300000' };
    const ready = offerOf(flowOf({ delta_krw: '300000' }));
    const current = { offer: ready, sessionId: 'sess-1', sequence: 41 };
    expect(ackNotSendableReason(request, current)).toBeNull();
    expect(ackNotSendableReason(request, { ...current, sequence: 42 })).toContain('세션이 바뀌었습니다');
    expect(ackNotSendableReason(request, { ...current, sessionId: 'sess-2' })).toContain('선택된 세션');
    expect(ackNotSendableReason(request, { ...current, offer: offerOf(flowOf({ delta_krw: '310000' })) })).toContain('차이 금액');
    expect(ackNotSendableReason(request, { ...current, offer: offerOf(flowOf({}), { readFailed: true }) })).toContain('최신이 아니거나');
    expect(
      ackNotSendableReason(request, { ...current, offer: offerOf(flowOf({ acknowledgeable: false, blocked_reasons: ['X'] })) }),
    ).toContain('인정할 수 없는 상태');
  });
});

function renderDialog(over: Partial<React.ComponentProps<typeof AccountFlowAckDialog>> = {}) {
  const props: React.ComponentProps<typeof AccountFlowAckDialog> = {
    sessionId: 'sess-1',
    expectedSequence: 41,
    flow: flowOf({ delta_krw: '300000' }),
    delta: '300000',
    direction: 'deposit',
    sessionsOnAccount: [{ sessionId: 'sess-1', market: 'KRW-BTC', state: 'RUNNING' }],
    globallyMasked: true,
    onSubmit: vi.fn(async () => ({})),
    onResume: vi.fn(async () => null),
    onRefresh: vi.fn(),
    onClose: vi.fn(),
    ...over,
  };
  return { props, ...render(<AccountFlowAckDialog {...props} />) };
}

const typeAmount = (value: string) => fireEvent.change(screen.getByLabelText(/금액을 숫자로 입력/), { target: { value } });
const confirmButton = () => screen.getByRole('button', { name: /인정$/ });
const RECEIPT = (affected: unknown[] = []) => ({
  receipt: { outcome: 'APPLIED' },
  account_flow_acknowledgement: {
    request_id: 'r',
    amount_krw: '300000',
    snapshot_sequence: 8,
    acknowledged_at_utc: '2026-12-10T03:00:05Z',
    affected_sessions: affected,
  },
});

describe('acknowledge dialog (T3)', () => {
  it('starts on cancel, hides the amount until it is asked for, and cannot be typed against before that', () => {
    const { container } = renderDialog();
    expect(screen.getByRole('button', { name: '취소' })).toHaveFocus();
    expect(screen.getByTestId('ack-amount')).toHaveTextContent('••••••');
    expect(container.ownerDocument.body.innerHTML).not.toMatch(/300,?000/);
    expect(screen.getByLabelText(/금액을 숫자로 입력/)).toBeDisabled();
    expect(confirmButton()).toBeDisabled();
    fireEvent.click(screen.getByRole('button', { name: '금액 보기' }));
    expect(screen.getByTestId('ack-amount')).toHaveTextContent('+₩300,000');
    expect(screen.getByText(/입금 300,000원 인정/, { selector: 'button' })).toBeInTheDocument();
  });

  it('never puts the amount in a title, aria attribute or tooltip, revealed or not', () => {
    const { baseElement } = renderDialog({ delta: '-300000', direction: 'withdrawal', flow: flowOf({ delta_krw: '-300000' }) });
    const scan = () => {
      for (const el of Array.from(baseElement.querySelectorAll('*'))) {
        for (const attr of Array.from(el.attributes)) {
          if (attr.name === 'title' || attr.name.startsWith('aria-') || attr.name === 'placeholder' || attr.name === 'value') {
            expect(attr.value).not.toMatch(/300,?000|5,?000,?000/);
          }
        }
      }
    };
    scan();
    fireEvent.click(screen.getByRole('button', { name: '금액 보기' }));
    expect(baseElement.textContent).toMatch(/300,000/);
    scan();
    fireEvent.click(screen.getByRole('button', { name: '금액 숨기기' }));
    expect(baseElement.textContent).not.toMatch(/300,?000/);
  });

  it('shows the amount straight away when privacy is off, with no reveal button', () => {
    renderDialog({ globallyMasked: false });
    expect(screen.getByTestId('ack-amount')).toHaveTextContent('+₩300,000');
    expect(screen.queryByRole('button', { name: '금액 보기' })).toBeNull();
  });

  it('gates confirm on the exact typed amount, and Enter does not confirm', () => {
    const { props } = renderDialog();
    fireEvent.click(screen.getByRole('button', { name: '금액 보기' }));
    typeAmount('30000');
    expect(confirmButton()).toBeDisabled();
    expect(screen.getByRole('status')).toHaveTextContent('금액이 다릅니다');
    typeAmount('3000000');
    expect(confirmButton()).toBeDisabled();
    typeAmount('300000');
    expect(confirmButton()).toBeEnabled();
    fireEvent.keyDown(screen.getByLabelText(/금액을 숫자로 입력/), { key: 'Enter' });
    expect(props.onSubmit).not.toHaveBeenCalled();
  });

  it('shows the reference before and after, and says which number is computed here', () => {
    renderDialog({ globallyMasked: false });
    const reference = screen.getByTestId('ack-reference');
    expect(reference).toHaveTextContent('지금 ₩5,000,000');
    expect(reference).toHaveTextContent('인정 후 ₩5,300,000');
    expect(reference).toHaveTextContent('서버 값');
    expect(reference).toHaveTextContent('이 화면에서 정확한 소수 덧셈으로 계산한 값');
  });

  it('shows no "after" figure when the projection gave no reference', () => {
    renderDialog({ globallyMasked: false, flow: flowOf({ delta_krw: '300000' }, null) });
    expect(screen.getByTestId('ack-reference')).toHaveTextContent('기준 평가액을 확인하지 못했습니다');
    expect(screen.getByTestId('ack-reference')).not.toHaveTextContent('₩0');
  });

  it('needs the second statement for a withdrawal, worded plainly', () => {
    renderDialog({ globallyMasked: false, delta: '-182400', direction: 'withdrawal', flow: flowOf({ delta_krw: '-182400' }) });
    typeAmount('182400');
    expect(confirmButton()).toHaveTextContent('출금 182,400원 인정');
    expect(confirmButton()).toBeDisabled();
    const box = screen.getByRole('checkbox', {
      name: '이 금액은 내가 직접 출금한 것이며, 앱 밖에서의 매매 손실이 아닙니다',
    });
    fireEvent.click(box);
    expect(confirmButton()).toBeEnabled();
    expect(screen.getByText(/가리게 됩니다/)).toBeInTheDocument();
  });

  it('has no checkbox for a deposit', () => {
    renderDialog({ globallyMasked: false });
    expect(screen.queryByRole('checkbox')).toBeNull();
  });

  it('submits once with the sequence and amount it was opened with, however fast it is clicked', async () => {
    let release: (value: unknown) => void = () => {};
    const onSubmit = vi.fn((_request: { requestId: string }) => new Promise((resolve) => (release = resolve)));
    renderDialog({ globallyMasked: false, onSubmit });
    typeAmount('300000');
    const button = confirmButton();
    fireEvent.click(button);
    fireEvent.click(button);
    fireEvent.click(button);
    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith(
      expect.objectContaining({ sessionId: 'sess-1', expectedSequence: 41, expectedDeltaKrw: '300000' }),
    );
    expect(String(vi.mocked(onSubmit).mock.calls[0]?.[0]?.requestId)).toMatch(/^auto-ack-flow/);
    release(RECEIPT());
    await waitFor(() => expect(screen.getByTestId('ack-done')).toBeInTheDocument());
    expect(onSubmit).toHaveBeenCalledTimes(1);
  });

  it('reuses the request id when the outcome is unknown, and uses a new one for a new dialog', async () => {
    const onSubmit = vi
      .fn()
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockResolvedValueOnce(RECEIPT());
    const first = renderDialog({ globallyMasked: false, onSubmit });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    await waitFor(() => expect(screen.getByTestId('ack-unknown')).toBeInTheDocument());
    expect(screen.getByTestId('ack-unknown')).toHaveTextContent('같은 요청 번호로 다시 시도');
    fireEvent.click(screen.getByRole('button', { name: /같은 요청으로 다시 시도/ }));
    await waitFor(() => expect(screen.getByTestId('ack-done')).toBeInTheDocument());
    expect(onSubmit).toHaveBeenCalledTimes(2);
    expect(onSubmit.mock.calls[1]![0].requestId).toBe(onSubmit.mock.calls[0]![0].requestId);
    first.unmount();

    const onSubmit2 = vi.fn(async (_request: { requestId: string }) => RECEIPT());
    renderDialog({ globallyMasked: false, onSubmit: onSubmit2 });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    await waitFor(() => expect(onSubmit2).toHaveBeenCalled());
    expect(onSubmit2.mock.calls[0]![0].requestId).not.toBe(onSubmit.mock.calls[0]![0].requestId);
  });

  it('renders a server refusal in Korean with the raw code, and offers refresh when that helps', async () => {
    const onSubmit = vi.fn().mockRejectedValue(DELTA_MISMATCH);
    const { props } = renderDialog({ globallyMasked: false, onSubmit });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const refused = await screen.findByTestId('ack-refused');
    expect(refused).toHaveTextContent('세션과 기준은 바뀌지 않았습니다');
    expect(refused).toHaveTextContent('화면이 오래된 값입니다');
    expect(within(refused).getByText('ACCOUNT_FLOW_DELTA_MISMATCH')).toBeInTheDocument();
    expect(refused.textContent).not.toMatch(/310000/);
    expect(screen.queryByRole('button', { name: /인정$/ })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: '새로 불러오고 닫기' }));
    expect(props.onRefresh).toHaveBeenCalledTimes(1);
    expect(props.onClose).toHaveBeenCalledTimes(1);
  });

  it('offers no refresh for a refusal a refresh cannot fix', async () => {
    const latched = new McpToolError('x', {
      code: 'TOOL_ERROR',
      payload: { minimal_fix_hint: 'blocked (EMERGENCY_LATCHED: clear the emergency latch)' },
    });
    renderDialog({ globallyMasked: false, onSubmit: vi.fn().mockRejectedValue(latched) });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const refused = await screen.findByTestId('ack-refused');
    expect(refused).toHaveTextContent('긴급 정지가 걸려 있어');
    expect(screen.queryByRole('button', { name: '새로 불러오고 닫기' })).toBeNull();
  });

  it('shows the result from the response, warns in the Fault register about a held position, and never resumes by itself', async () => {
    const affected = [
      { session_id: 'sess-1', previous_state: 'RUNNING', state: 'PAUSED', holds_position: true },
      { session_id: 'sess-2', previous_state: 'NEEDS_RECONCILIATION', state: 'PAUSED', holds_position: false },
    ];
    const { props } = renderDialog({ globallyMasked: false, onSubmit: vi.fn(async () => RECEIPT(affected)) });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const done = await screen.findByTestId('ack-done');
    expect(done).toHaveTextContent('서버가 입출금을 인정했습니다');
    const warning = screen.getByTestId('ack-position-warning');
    expect(warning).toHaveAttribute('role', 'alert');
    expect(warning.className).toContain('--fault-solid');
    expect(warning).toHaveTextContent('세션은 전략 판단을 하지 않습니다');
    expect(warning).toHaveTextContent('강제 손절은 조건이 맞으면 계속 작동합니다');
    const table = screen.getByTestId('ack-affected');
    expect(table).toHaveTextContent('실행 중 → 일시정지');
    expect(table).toHaveTextContent('대조 필요 → 일시정지');
    expect(table).toHaveTextContent('보유 중');
    expect(props.onResume).not.toHaveBeenCalled();

    // 재개 asks again, in its own dialog, before anything is sent.
    fireEvent.click(within(table).getAllByRole('button', { name: '재개' })[0]!);
    const confirm = screen.getByRole('dialog', { name: '세션 재개' });
    expect(props.onResume).not.toHaveBeenCalled();
    fireEvent.click(within(confirm).getByRole('button', { name: '세션 재개' }));
    await waitFor(() => expect(props.onResume).toHaveBeenCalledWith('sess-1'));
    await waitFor(() => expect(within(table).getByText('재개 요청 반영됨')).toBeInTheDocument());
  });

  it('says so when the response carries no receipt, instead of claiming success', async () => {
    renderDialog({ globallyMasked: false, onSubmit: vi.fn(async () => ({ receipt: { outcome: 'APPLIED' } })) });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    await screen.findByTestId('ack-unknown');
    expect(screen.queryByTestId('ack-done')).toBeNull();
  });

  it('lists the sessions that will pause, marked as the current list', () => {
    renderDialog({
      sessionsOnAccount: [
        { sessionId: 'sess-1', market: 'KRW-BTC', state: 'RUNNING' },
        { sessionId: 'sess-2', market: 'KRW-ETH', state: 'NEEDS_RECONCILIATION' },
      ],
    });
    const list = screen.getByTestId('ack-sessions');
    expect(list).toHaveTextContent('이 계좌의 LIVE 세션에 미치는 영향');
    expect(list).toHaveTextContent('KRW-ETH');
    expect(list).toHaveTextContent('대조 필요');
    expect(list).toHaveTextContent('현재 목록 기준');
    expect(list).not.toHaveTextContent('모두 일시정지됩니다');
  });

  it('previews each session by what the server does to it, and leaves out sessions it does not touch', () => {
    renderDialog({
      sessionsOnAccount: [
        { sessionId: 'sess-1', market: 'KRW-BTC', state: 'RUNNING' },
        { sessionId: 'sess-2', market: 'KRW-ETH', state: 'NEEDS_RECONCILIATION', recoveryReason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' },
        { sessionId: 'sess-3', market: 'KRW-XRP', state: 'NEEDS_RECONCILIATION', recoveryReason: 'ORDER_READBACK_REQUIRED' },
        { sessionId: 'sess-4', market: 'KRW-ADA', state: 'PAUSED' },
      ],
    });
    const rows = within(screen.getByTestId('ack-sessions')).getAllByRole('listitem');
    expect(rows[0]).toHaveTextContent('실행 중 → 일시정지됩니다');
    expect(rows[1]).toHaveTextContent('→ 일시정지로 바뀝니다');
    expect(rows[2]).toHaveTextContent('→ 대조 필요 그대로');
    expect(rows[3]).toHaveTextContent('일시정지 → 일시정지 그대로');
  });

  it('shows no sentence about pausing everything, and no tier jargon', () => {
    const { baseElement } = renderDialog();
    expect(baseElement.textContent).not.toMatch(/T3|최고 확인 단계/);
  });

  it('rejects a non-digit character visibly and keeps the last accepted text', () => {
    const { props } = renderDialog({ globallyMasked: false });
    typeAmount('3000');
    typeAmount('3,000');
    expect(screen.getByLabelText(/금액을 숫자로 입력/)).toHaveValue('3000');
    expect(screen.getByTestId('ack-typed-rejected')).toHaveTextContent('숫자만 입력할 수 있습니다');
    typeAmount('300000');
    expect(screen.queryByTestId('ack-typed-rejected')).toBeNull();
    expect(confirmButton()).toBeEnabled();
    expect(props.onSubmit).not.toHaveBeenCalled();
    // A pasted "300,000" can never reach the exact string by being cleaned.
    typeAmount('300,000');
    expect(screen.getByLabelText(/금액을 숫자로 입력/)).toHaveValue('300000');
  });

  it('puts the outcome first: no standing warning banner above a result', async () => {
    renderDialog({ globallyMasked: false, onSubmit: vi.fn(async () => RECEIPT()) });
    expect(screen.getByText(/인정하면 되돌릴 수 없습니다/)).toBeInTheDocument();
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const done = await screen.findByTestId('ack-done');
    expect(screen.queryByText(/인정하면 되돌릴 수 없습니다/)).toBeNull();
    expect(screen.getByTestId('ack-dialog').firstElementChild).toBe(done);
  });

  it('treats the server\'s lost-reply error as an unknown outcome with its code, and retries the same request id', async () => {
    const lost = new McpToolError('MCP tool reported an error', {
      code: 'TOOL_ERROR',
      payload: { error_code: 'OUTCOME_UNKNOWN', retryable: true },
    });
    const onSubmit = vi.fn().mockRejectedValueOnce(lost).mockResolvedValueOnce(RECEIPT());
    renderDialog({ globallyMasked: false, onSubmit });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const unknown = await screen.findByTestId('ack-unknown');
    expect(unknown).toHaveTextContent('결과를 알 수 없다고 답했습니다');
    expect(unknown).toHaveTextContent('OUTCOME_UNKNOWN');
    expect(screen.queryByTestId('ack-refused')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: /같은 요청으로 다시 시도/ }));
    await screen.findByTestId('ack-done');
    expect(onSubmit.mock.calls[1]![0].requestId).toBe(onSubmit.mock.calls[0]![0].requestId);
  });

  it('shows an unrecognised server error with its raw code and without "nothing changed"', async () => {
    const odd = new McpToolError('MCP tool reported an error', {
      code: 'TOOL_ERROR',
      payload: { error_code: 'SOMETHING_NEW', minimal_fix_hint: 'amount 310000' },
    });
    renderDialog({ globallyMasked: false, onSubmit: vi.fn().mockRejectedValue(odd) });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const refused = await screen.findByTestId('ack-refused');
    expect(refused).toHaveAttribute('data-certainty', 'unconfirmed');
    expect(refused).toHaveTextContent('인정이 반영되었는지 확인되지 않았습니다');
    expect(refused).toHaveTextContent('SOMETHING_NEW');
    expect(refused).not.toHaveTextContent('바뀌지 않았습니다');
    expect(refused.textContent).not.toMatch(/310000/);
  });

  it('ends on an invalid-params error with the endpoint message, shown only while the amount is visible', async () => {
    const invalid = new McpToolError('Invalid params: missing field `confirmation`', { code: '-32602' });
    renderDialog({ globallyMasked: true, onSubmit: vi.fn().mockRejectedValue(invalid) });
    fireEvent.click(screen.getByRole('button', { name: '금액 보기' }));
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const refused = await screen.findByTestId('ack-refused');
    expect(refused).toHaveTextContent('-32602');
    expect(refused).toHaveTextContent('missing field');
    expect(screen.queryByRole('button', { name: /같은 요청으로 다시 시도/ })).toBeNull();
    expect(screen.queryByRole('button', { name: '새로 불러오고 닫기' })).toBeNull();
  });

  it('says nothing was sent when the app itself stops the request after the projection changed', async () => {
    const onSubmit = vi.fn().mockRejectedValue(new AckNotSentError('그 사이 세션이 바뀌었습니다'));
    renderDialog({ globallyMasked: false, onSubmit });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const refused = await screen.findByTestId('ack-refused');
    expect(refused).toHaveAttribute('data-certainty', 'not_sent');
    expect(refused).toHaveTextContent('서버에 보내지 않았습니다');
    expect(screen.getByRole('button', { name: '새로 불러오고 닫기' })).toBeInTheDocument();
  });

  it('does not offer retry as a refusal for a resume that fails, and reports which kind of failure it was', async () => {
    const affected = [{ session_id: 'sess-1', previous_state: 'RUNNING', state: 'PAUSED', holds_position: false }];
    const onResume = vi.fn(async () => '서버가 재개를 거절했습니다 · CONFLICT');
    renderDialog({ globallyMasked: false, onSubmit: vi.fn(async () => RECEIPT(affected)), onResume });
    typeAmount('300000');
    fireEvent.click(confirmButton());
    const table = await screen.findByTestId('ack-affected');
    fireEvent.click(within(table).getByRole('button', { name: '재개' }));
    fireEvent.click(within(screen.getByRole('dialog', { name: '세션 재개' })).getByRole('button', { name: '세션 재개' }));
    await waitFor(() => expect(within(table).getByText('서버가 재개를 거절했습니다 · CONFLICT')).toBeInTheDocument());
  });
});
