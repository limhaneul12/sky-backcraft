import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { McpToolError } from '@/lib/api';
import type { AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import {
  ACK_PROJECTION_MAX_AGE_MS,
  deriveAckOffer,
  describeAckRefusal,
  expectedAmountText,
  referenceAfter,
  typedAmountMatches,
} from '@/lib/liveops/accountFlowAck';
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
    ['an old projection', { receivedAtMs: NOW - ACK_PROJECTION_MAX_AGE_MS - 1_000 }],
    ['a failed refresh', { readFailed: true }],
    ['an account read older than the session bound', { maxBalanceAgeSeconds: 5 }],
    ['a projection never received', { receivedAtMs: null }],
  ])('is not offered from %s: it asks for a refresh', (_name, over) => {
    const offer = offerOf(flowOf({}), over);
    expect(offer.kind).toBe('stale');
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

  it('shows an unknown server error as unknown, never as a known reason', () => {
    const refusal = describeAckRefusal(new McpToolError('boom', { code: 'TOOL_ERROR', payload: { error_code: 'X' } }));
    expect(refusal?.code).toBeNull();
    expect(refusal?.text).toContain('알지 못하는 사유');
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
    typeAmount('300,000');
    // Commas are not digits: they are dropped, leaving the exact amount.
    expect(screen.getByLabelText(/금액을 숫자로 입력/)).toHaveValue('300000');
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
    expect(refused).toHaveTextContent('아무것도 바뀌지 않았습니다');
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
    expect(warning).toHaveTextContent('손절이 작동하지 않습니다');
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
    expect(list).toHaveTextContent('이 계좌의 LIVE 세션은 모두 일시정지됩니다');
    expect(list).toHaveTextContent('KRW-ETH');
    expect(list).toHaveTextContent('대조 필요');
    expect(list).toHaveTextContent('현재 목록 기준');
  });
});
