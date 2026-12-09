import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { McpToolError } from '@/lib/api';
import type { AutomationSessionView, TradingControlState, TradingControlStatus } from '@/lib/contracts';
import { controlAvailability, type ControlAction, type ControlReadHealth } from '@/lib/liveops/tradingControl';
import { heldSession } from '@/lib/liveops/positionManagement.fixture';
import { TradingControlBlock, type TradingControlRead } from './TradingControlBlock';
import { TradingControlDialog, type TradingControlDialogProps } from './TradingControlDialog';

function statusOf(state: TradingControlState, over: Partial<TradingControlStatus> = {}): TradingControlStatus {
  return {
    exchange_read_mode: 'LIVE_READ',
    live_trading_enabled: false,
    state,
    sequence: 7,
    observed_at_utc: '2026-12-10T03:00:00Z',
    order_admission_blocked: state !== 'RUNNING',
    emergency_latched: state === 'EMERGENCY_STOP_ACTIVE',
    ...over,
  };
}

function rosterOf(
  items: readonly AutomationSessionView[] | null,
  over: Partial<TradingControlRead['roster']> = {},
): TradingControlRead['roster'] {
  return {
    items,
    total: items ? items.length : null,
    returned: items ? items.length : null,
    receivedAtMs: items ? Date.now() - 3000 : null,
    health: 'FRESH',
    ...over,
  };
}

function readOf(
  status: TradingControlStatus | null,
  health: ControlReadHealth = 'FRESH',
  over: Partial<TradingControlRead> = {},
): TradingControlRead {
  return {
    view: { status, health, authExpired: false, roster: over.roster?.health ?? 'FRESH' },
    roster: rosterOf([]),
    status,
    receivedAtMs: status ? Date.now() - 2000 : null,
    refreshing: false,
    refetch: () => {},
    sendSwitch: false,
    ...over,
  };
}

describe('the 거래 제어 block', () => {
  it.each([
    ['STANDBY', 'start'],
    ['PAUSED', 'resume'],
    ['RUNNING', 'pause'],
  ] as const)('offers only %s -> %s and says why for the others', (state, offered) => {
    render(<TradingControlBlock read={readOf(statusOf(state))} onOpen={() => {}} />);
    for (const action of ['start', 'resume', 'pause'] as const) {
      const row = screen.getByTestId(`control-row-${action}`);
      const button = within(row).getByRole('button');
      expect(button).toHaveProperty('disabled', action !== offered);
      if (action !== offered) expect(screen.getByTestId(`control-reason-${action}`).textContent?.length).toBeGreaterThan(5);
    }
  });

  it('shows state, sequence, and the server and received clocks', () => {
    render(<TradingControlBlock read={readOf(statusOf('STANDBY', { sequence: 12 }))} onOpen={() => {}} />);
    const block = screen.getByTestId('trading-control-block');
    expect(block).toHaveTextContent('대기');
    expect(screen.getByTestId('control-sequence')).toHaveTextContent('순번 12');
    expect(block).toHaveTextContent('서버 관측');
    expect(block).toHaveTextContent('수신');
  });

  it('opens the review for the offered action only', () => {
    const onOpen = vi.fn();
    render(<TradingControlBlock read={readOf(statusOf('PAUSED'))} onOpen={onOpen} />);
    fireEvent.click(within(screen.getByTestId('control-row-start')).getByRole('button'));
    expect(onOpen).not.toHaveBeenCalled();
    fireEvent.click(within(screen.getByTestId('control-row-resume')).getByRole('button'));
    expect(onOpen).toHaveBeenCalledWith('resume');
  });

  it('with the emergency latch set offers nothing and says there is no way to clear it here', () => {
    render(<TradingControlBlock read={readOf(statusOf('EMERGENCY_STOP_ACTIVE'))} onOpen={() => {}} />);
    for (const action of ['start', 'resume', 'pause'] as const) {
      expect(within(screen.getByTestId(`control-row-${action}`)).getByRole('button')).toHaveProperty('disabled', true);
    }
    expect(screen.getByTestId('control-reason-all')).toHaveTextContent('해제하는 방법이 없습니다');
    expect(screen.getByTestId('control-reason-all').getAttribute('data-code')).toBe('EMERGENCY_LATCHED');
  });

  it('with the server policy off offers nothing and names the setting', () => {
    render(<TradingControlBlock read={readOf(statusOf('DISABLED_BY_CONFIG'))} onOpen={() => {}} />);
    expect(within(screen.getByTestId('control-row-start')).getByRole('button')).toHaveProperty('disabled', true);
    expect(screen.getByTestId('control-reason-all')).toHaveTextContent('--live-order-control');
  });

  it.each(['STALE', 'FAILED'] as const)('with a %s read offers nothing in a working state and says so', (health) => {
    render(<TradingControlBlock read={readOf(statusOf('STANDBY'), health)} onOpen={() => {}} />);
    expect(screen.getByTestId('trading-control-block')).toHaveAttribute('data-health', health);
    for (const action of ['start', 'resume', 'pause'] as const) {
      expect(within(screen.getByTestId(`control-row-${action}`)).getByRole('button')).toHaveProperty('disabled', true);
    }
    expect(screen.getByTestId('control-reason-all').getAttribute('data-code')).toBe(
      health === 'STALE' ? 'READ_STALE' : 'READ_FAILED',
    );
  });

  it('shows a missing read as missing, not as a state or sequence', () => {
    render(<TradingControlBlock read={readOf(null, 'FAILED')} onOpen={() => {}} />);
    expect(screen.getByTestId('control-sequence')).toHaveTextContent('순번 —');
    expect(screen.getByTestId('trading-control-block')).toHaveTextContent('확인 불가');
  });

  it('puts the reason of a disabled button on the button for assistive technology', () => {
    render(<TradingControlBlock read={readOf(statusOf('STANDBY'))} onOpen={() => {}} />);
    const button = within(screen.getByTestId('control-row-pause')).getByRole('button');
    const id = button.getAttribute('aria-describedby');
    expect(id).toBeTruthy();
    expect(document.getElementById(id!)).toBe(screen.getByTestId('control-reason-pause'));
  });
});

function sessionsOf(...states: string[]): AutomationSessionView[] {
  return states.map((state, index) => ({ ...heldSession({ state: state as never }), session_id: `sess-${index}`, mode: 'LIVE' }) as AutomationSessionView);
}

function ackResponse(action: ControlAction, requestId: string, over: Partial<TradingControlStatus> = {}): TradingControlStatus {
  const state: TradingControlState = action === 'pause' ? 'PAUSED' : 'RUNNING';
  return statusOf(state, {
    sequence: 8,
    receipt: { request_id: requestId, action, outcome: 'ACKNOWLEDGED', sequence: 8, observed_at_utc: '2026-12-10T03:00:05Z' },
    ...over,
  });
}

function dialog(action: ControlAction, over: Partial<TradingControlDialogProps> = {}) {
  const props: TradingControlDialogProps = {
    action,
    reviewed: { state: action === 'start' ? 'STANDBY' : action === 'resume' ? 'PAUSED' : 'RUNNING', sequence: 7, observedAtUtc: '2026-12-10T03:00:00Z', receivedAtMs: Date.now() - 2000 },
    sendSwitch: false,
    roster: rosterOf(sessionsOf('RUNNING', 'PAUSED')),
    globallyMasked: false,
    current: { state: null, sequence: null, receivedAtMs: null, usable: false },
    onSubmit: vi.fn(async (request) => ackResponse(request.action, request.requestId)),
    onRefresh: vi.fn(),
    onClose: vi.fn(),
    ...over,
  };
  render(<TradingControlDialog {...props} />);
  return props;
}

const confirm = (action: ControlAction) => screen.getByRole('button', { name: new RegExp(`거래 제어 ${{ start: '시작', resume: '재개', pause: '일시정지' }[action]}$`) });

describe('the permit dialog', () => {
  it('puts the consequence first for start: which LIVE sessions can act, the send switch and the policy', () => {
    dialog('start', { sendSwitch: true });
    const consequence = screen.getByTestId('control-consequence');
    expect(consequence).toHaveTextContent('실행 중으로 보이는 LIVE 세션 1개');
    expect(consequence).toHaveTextContent('주문을 낼 수 있게 됩니다');
    expect(screen.getByTestId('control-send-switch')).toHaveTextContent('켜짐');
    expect(screen.getByTestId('control-policy')).toHaveTextContent('켜짐');
    const sessions = screen.getByTestId('control-sessions');
    expect(sessions).toHaveTextContent('읽은 목록 기준');
    expect(sessions).toHaveTextContent('sess-0');
    expect(sessions).toHaveTextContent('sess-1');
  });

  it('says the switch is off as off', () => {
    dialog('resume', { sendSwitch: false });
    expect(screen.getByTestId('control-send-switch')).toHaveTextContent('꺼짐');
    expect(screen.getByTestId('control-send-switch')).toHaveTextContent('주문은 나가지 않습니다');
  });

  it('does not claim a switch state it has not read', () => {
    dialog('start', { sendSwitch: null });
    expect(screen.getByTestId('control-send-switch')).toHaveTextContent('확인하지 못했습니다');
  });

  it('does not invent a roster', () => {
    dialog('start', { roster: rosterOf(null, { health: 'FAILED' }) });
    expect(screen.getByTestId('control-consequence')).toHaveTextContent('세션 목록을 읽지 못해 영향을 알 수 없습니다');
    expect(screen.queryByTestId('control-sessions')).toBeNull();
  });

  it('never states "no running session" as a fact: it says what the list shows and that it can be incomplete', () => {
    dialog('start', { roster: rosterOf([]) });
    const lead = screen.getByTestId('control-consequence').textContent ?? '';
    expect(lead).toContain('읽은 목록에는 실행 중인 LIVE 세션이 보이지 않습니다');
    expect(lead).toContain('불완전하거나 그 사이 바뀌었을 수 있으며');
    expect(lead).toContain('실행 중인 모든 LIVE 세션은 주문 승인이 허용되는 순간 주문을 낼 수 있게 됩니다');
    expect(lead).not.toContain('실행 중인 LIVE 세션은 없습니다');
  });

  it('shows the age of the list and says when it was cut off by the server count', () => {
    dialog('start', { roster: rosterOf(sessionsOf('RUNNING'), { total: 80, returned: 50 }) });
    expect(screen.getByTestId('control-sessions')).toHaveTextContent('읽음');
    expect(screen.getByTestId('control-roster-truncated')).toHaveTextContent('전체 세션 80개 중 50개만 읽음');
  });

  it('says it cannot tell whether the list is complete when the server gave no count', () => {
    dialog('start', { roster: rosterOf(sessionsOf('RUNNING'), { total: null, returned: null }) });
    expect(screen.getByTestId('control-roster-count-unknown')).toBeInTheDocument();
  });

  it('says what start does not do and what to verify afterwards', () => {
    dialog('start');
    const text = screen.getByTestId('control-dialog').textContent ?? '';
    expect(text).toContain('세션을 만들거나 시작하지 않으며');
    expect(text).toContain('실주문 전송 스위치도 바꾸지 않습니다');
    expect(text).toContain('긴급 정지를 해제하지 않습니다');
    expect(text).toContain('정상 가동');
  });

  it('for pause says sessions stay, no order leaves, and held positions have no stop-loss management', () => {
    dialog('pause');
    const text = screen.getByTestId('control-dialog').textContent ?? '';
    expect(text).toContain('세션은 그대로 남고');
    expect(text).toContain('새 주문과 청산·손절 주문이 승인되지 않습니다');
    expect(text).toContain('손절 관리가 되지 않습니다');
    expect(screen.getByTestId('control-held')).toHaveTextContent('KRW-BTC');
  });

  it('starts focus on cancel and Enter on the dialog does not send', () => {
    const props = dialog('start');
    expect(screen.getByRole('button', { name: '취소' })).toHaveFocus();
    fireEvent.keyDown(screen.getByRole('button', { name: '취소' }), { key: 'Enter' });
    fireEvent.keyDown(screen.getByTestId('control-dialog'), { key: 'Enter' });
    expect(props.onSubmit).not.toHaveBeenCalled();
  });

  it('sends the reviewed sequence once, however many times the button is pressed', async () => {
    let release!: (value: TradingControlStatus) => void;
    const onSubmit = vi.fn(
      () => new Promise<TradingControlStatus>((resolve) => { release = resolve; }),
    );
    dialog('start', { onSubmit });
    const button = confirm('start');
    fireEvent.click(button);
    fireEvent.click(button);
    fireEvent.click(button);
    expect(onSubmit).toHaveBeenCalledTimes(1);
    const request = (onSubmit.mock.calls as unknown[][])[0]![0] as { expectedSequence: number; requestId: string; retry: boolean; action: string };
    expect(request).toMatchObject({ expectedSequence: 7, retry: false, action: 'start' });
    release(ackResponse('start', request.requestId));
    await waitFor(() => expect(screen.getByTestId('control-dialog')).toHaveAttribute('data-phase', 'done'));
    expect(onSubmit).toHaveBeenCalledTimes(1);
  });

  it('shows the new state and sequence from the response, and the receipt, and a verify note', async () => {
    dialog('resume');
    fireEvent.click(confirm('resume'));
    const done = await screen.findByTestId('control-done');
    expect(done).toHaveTextContent('서버가 받아들였습니다 · 거래 제어 정상 가동 · 순번 8');
    expect(screen.getByTestId('control-receipt')).toHaveTextContent('이 요청의 순번 8');
    expect(done).toHaveTextContent('세션을 만들거나 시작한 것은 아니며');
    expect(done).toHaveTextContent('정상 가동');
    expect(screen.queryByTestId('control-done-differs')).toBeNull();
  });

  it('flags a response whose state is not what the action leaves', async () => {
    dialog('start', {
      onSubmit: vi.fn(async (request) => ackResponse(request.action, request.requestId, { state: 'PAUSED' })),
    });
    fireEvent.click(confirm('start'));
    expect(await screen.findByTestId('control-done-differs')).toHaveTextContent('이 조작이 만든 상태');
  });

  it('shows a denied receipt as a refusal with the Korean reason and the raw code', async () => {
    dialog('start', {
      onSubmit: vi.fn(async (request) =>
        statusOf('DISABLED_BY_CONFIG', {
          receipt: { request_id: request.requestId, action: 'start', outcome: 'DENIED', sequence: 7, observed_at_utc: '2026-12-10T03:00:05Z', denied_code: 'LIVE_TRADING_DISABLED' },
        }),
      ),
    });
    fireEvent.click(confirm('start'));
    const refused = await screen.findByTestId('control-refused');
    expect(refused).toHaveAttribute('data-certainty', 'none_changed');
    expect(refused).toHaveTextContent('LIVE_TRADING_DISABLED');
    expect(refused).toHaveTextContent('실주문 실행이 허용되어 있지 않아');
    expect(refused).toHaveTextContent('거래 제어는 바뀌지 않았습니다');
  });

  it('shows a response without this request receipt as not confirmed, never as success', async () => {
    dialog('start', { onSubmit: vi.fn(async () => statusOf('RUNNING', { sequence: 8 })) });
    fireEvent.click(confirm('start'));
    const unknown = await screen.findByTestId('control-unknown');
    expect(unknown).toHaveTextContent('결과를 확인하지 못했습니다');
    expect(screen.queryByTestId('control-done')).toBeNull();
  });

  it('keeps the request id and sequence on an explicit retry of an unknown outcome and never resends by itself', async () => {
    const onSubmit = vi
      .fn()
      .mockRejectedValueOnce(new TypeError('Failed to fetch'))
      .mockImplementation(async (request: { action: ControlAction; requestId: string }) => ackResponse(request.action, request.requestId));
    dialog('start', { onSubmit });
    fireEvent.click(confirm('start'));
    await screen.findByTestId('control-unknown');
    expect(onSubmit).toHaveBeenCalledTimes(1);
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(onSubmit).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByRole('button', { name: /같은 요청으로 다시 시도/ }));
    await screen.findByTestId('control-done');
    expect(onSubmit).toHaveBeenCalledTimes(2);
    const [first, second] = (onSubmit.mock.calls as unknown[][]).map((call) => call[0]) as Array<{ requestId: string; expectedSequence: number; retry: boolean }>;
    expect(second!.requestId).toBe(first!.requestId);
    expect(second!.expectedSequence).toBe(first!.expectedSequence);
    expect(first!.retry).toBe(false);
    expect(second!.retry).toBe(true);
  });

  it('keeps the unknown outcome visible while the status is read again, and shows what was read', async () => {
    const onRefresh = vi.fn();
    const onSubmit = vi.fn().mockRejectedValue(new McpToolError('storage outcome unknown', { code: 'TOOL_ERROR', payload: { error_code: 'OUTCOME_UNKNOWN' } }));
    dialog('start', { onSubmit, onRefresh, current: { state: 'RUNNING', sequence: 8, receivedAtMs: Date.now() - 1000, usable: true } });
    fireEvent.click(confirm('start'));
    const unknown = await screen.findByTestId('control-unknown');
    expect(unknown).toHaveTextContent('OUTCOME_UNKNOWN');
    fireEvent.click(screen.getByRole('button', { name: '지금 상태 새로 읽기' }));
    expect(onRefresh).toHaveBeenCalledTimes(1);
    expect(screen.getByTestId('control-unknown')).toBeInTheDocument();
    expect(screen.getByTestId('control-current')).toHaveTextContent('정상 가동 · 순번 8');
    expect(onSubmit).toHaveBeenCalledTimes(1);
  });

  it('shows a sender-side stop as not sent, with nothing changed', async () => {
    const { ControlNotSentError } = await import('@/lib/liveops/tradingControl');
    dialog('start', { onSubmit: vi.fn(async () => { throw new ControlNotSentError('그 사이 거래 제어 상태가 바뀌었습니다'); }) });
    fireEvent.click(confirm('start'));
    const refused = await screen.findByTestId('control-refused');
    expect(refused).toHaveAttribute('data-certainty', 'not_sent');
    expect(refused).toHaveTextContent('서버에는 아무것도 보내지 않았습니다');
  });

  it('shows a sequence conflict as a refusal with a refresh, with its raw code', async () => {
    dialog('start', {
      onSubmit: vi.fn(async () => {
        throw new McpToolError('trading control sequence conflict: expected 7, current 8', { code: 'TOOL_ERROR' });
      }),
    });
    fireEvent.click(confirm('start'));
    const refused = await screen.findByTestId('control-refused');
    expect(refused).toHaveTextContent('SEQUENCE_CONFLICT');
    expect(screen.getByRole('button', { name: '새로 불러오고 닫기' })).toBeInTheDocument();
  });

  it('does not close while a request is in flight', async () => {
    let release!: (value: TradingControlStatus) => void;
    const onSubmit = vi.fn(() => new Promise<TradingControlStatus>((resolve) => { release = resolve; }));
    const props = dialog('start', { onSubmit });
    fireEvent.click(confirm('start'));
    expect(screen.getByRole('button', { name: '취소' })).toHaveProperty('disabled', true);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(props.onClose).not.toHaveBeenCalled();
    release(ackResponse('start', 'x'));
    await screen.findByTestId('control-unknown');
  });

  it('masks a held quantity when amounts are hidden', () => {
    dialog('pause', { globallyMasked: true });
    expect(screen.getByTestId('control-held').textContent).not.toMatch(/\d+\.\d+/);
  });
});

describe('an unknown outcome cannot be dismissed by accident', () => {
  async function toUnknown() {
    const props = dialog('start', { onSubmit: vi.fn().mockRejectedValue(new TypeError('Failed to fetch')) });
    fireEvent.click(confirm('start'));
    await screen.findByTestId('control-unknown');
    return props;
  }

  it('ignores Escape, so the request id is not lost', async () => {
    const props = await toUnknown();
    fireEvent.keyDown(document, { key: 'Escape' });
    fireEvent.keyDown(window, { key: 'Escape' });
    expect(props.onClose).not.toHaveBeenCalled();
    expect(screen.getByTestId('control-unknown')).toBeInTheDocument();
  });

  it('closes only through the explicit button that says the result is unconfirmed', async () => {
    const props = await toUnknown();
    expect(screen.queryByRole('button', { name: '취소' })).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: '닫기 (결과 미확인)' }));
    expect(props.onClose).toHaveBeenCalledTimes(1);
  });

  it('tells the operator what closing gives up', async () => {
    await toUnknown();
    expect(screen.getByTestId('control-unknown')).toHaveTextContent('이 요청 번호를 잃어');
  });
});

describe('a replayed receipt with a newer snapshot', () => {
  const replay = (action: ControlAction, requestId: string, snapshot: TradingControlState, snapshotSeq: number, receiptSeq = 8) =>
    statusOf(snapshot, {
      sequence: snapshotSeq,
      receipt: { request_id: requestId, action, outcome: 'ACKNOWLEDGED', sequence: receiptSeq, observed_at_utc: '2026-12-10T03:00:05Z' },
    });

  it('makes the current state the headline and the request outcome a secondary line, and does not claim admission is permitted', async () => {
    dialog('resume', { onSubmit: vi.fn(async (request) => replay('resume', request.requestId, 'PAUSED', 9)) });
    fireEvent.click(confirm('resume'));
    const done = await screen.findByTestId('control-done');
    expect(done).toHaveAttribute('data-settled', 'false');
    expect(done).toHaveTextContent('지금 거래 제어는 일시정지 · 순번 9입니다');
    expect(screen.getByTestId('control-done-differs')).toHaveTextContent('이 요청은 받아들여졌지만 그 뒤 상태가 바뀌었습니다');
    expect(screen.getByTestId('control-receipt')).toHaveTextContent('이 요청의 순번 8');
    expect(screen.getByTestId('control-snapshot')).toHaveTextContent('일시정지 · 순번 9');
    expect(done).not.toHaveTextContent('서버가 받아들였습니다');
    expect(screen.getByTestId('control-done-note')).not.toHaveTextContent('주문 승인이 허용되었습니다');
    expect(screen.getByTestId('control-done-note')).toHaveTextContent('주문이 나가지 않고');
  });

  it('with a newer RUNNING snapshot says admission is permitted now, from the snapshot, not as this request result', async () => {
    dialog('pause', { onSubmit: vi.fn(async (request) => replay('pause', request.requestId, 'RUNNING', 10)) });
    fireEvent.click(confirm('pause'));
    await screen.findByTestId('control-done');
    expect(screen.getByTestId('control-done-differs')).toBeInTheDocument();
    expect(screen.getByTestId('control-done-note')).toHaveTextContent('이 상태는 이 요청이 만든 것이 아닐 수 있습니다');
    expect(screen.getByTestId('control-done')).not.toHaveTextContent('일시정지했습니다');
  });

  it('with an unsupported state makes no claim about admission', async () => {
    dialog('resume', { onSubmit: vi.fn(async (request) => replay('resume', request.requestId, 'EMERGENCY_STOP_ACTIVE', 11)) });
    fireEvent.click(confirm('resume'));
    await screen.findByTestId('control-done');
    expect(screen.getByTestId('control-done-note')).toHaveTextContent('허용되었다고 말할 수 없습니다');
  });

  it('keeps the plain success when the snapshot is the state this request left', async () => {
    dialog('resume');
    fireEvent.click(confirm('resume'));
    const done = await screen.findByTestId('control-done');
    expect(done).toHaveAttribute('data-settled', 'true');
    expect(done).toHaveTextContent('서버가 받아들였습니다 · 거래 제어 정상 가동 · 순번 8');
    expect(screen.queryByTestId('control-done-differs')).toBeNull();
  });
});

describe('the block notes a hidden stored state', () => {
  it('says the stored state is not shown while the policy is off', () => {
    render(<TradingControlBlock read={readOf(statusOf('DISABLED_BY_CONFIG'))} onOpen={() => {}} />);
    expect(screen.getByTestId('control-stored-hidden')).toHaveTextContent('저장된 상태');
    expect(screen.getByTestId('control-stored-hidden')).toHaveTextContent('알 수 없습니다');
  });
  it('does not say it in other states', () => {
    render(<TradingControlBlock read={readOf(statusOf('PAUSED'))} onOpen={() => {}} />);
    expect(screen.queryByTestId('control-stored-hidden')).toBeNull();
  });
  it('gives the session-list reason for start from a failed list', () => {
    render(<TradingControlBlock read={readOf(statusOf('STANDBY'), 'FRESH', { roster: rosterOf(null, { health: 'FAILED' }) })} onOpen={() => {}} />);
    expect(within(screen.getByTestId('control-row-start')).getByRole('button')).toHaveProperty('disabled', true);
    expect(screen.getByTestId('control-reason-start')).toHaveAttribute('data-code', 'ROSTER_UNVERIFIED');
  });
});

describe('availability and the dialog agree', () => {
  it('opens no review for an action the availability table refuses', () => {
    const read = readOf(statusOf('RUNNING'));
    const table = controlAvailability(read.view);
    expect(table.start.available).toBe(false);
    expect(table.pause.available).toBe(true);
  });
});
