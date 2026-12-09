import { describe, expect, it } from 'vitest';
import { McpToolError } from '@/lib/api';
import type { TradingControlState, TradingControlStatus } from '@/lib/contracts';
import { CONTROL_STALE_MS } from './controlFreshness';
import {
  CONTROL_ACTIONS,
  CONTROL_DENIAL_REMEDIES,
  ControlNotSentError,
  classifyControlFailure,
  controlAvailability,
  controlNotSendableReason,
  controlReadHealth,
  permitSessions,
  readControlResponse,
  type ControlAction,
  type ControlReadHealth,
} from './tradingControl';

function statusOf(state: TradingControlState | string, over: Partial<TradingControlStatus> = {}): TradingControlStatus {
  return {
    exchange_read_mode: 'LIVE_READ',
    live_trading_enabled: false,
    state: state as TradingControlState,
    sequence: 7,
    observed_at_utc: '2026-12-10T03:00:00Z',
    order_admission_blocked: state !== 'RUNNING',
    emergency_latched: state === 'EMERGENCY_STOP_ACTIVE',
    ...over,
  };
}

const view = (status: TradingControlStatus | null, health: ControlReadHealth = 'FRESH', authExpired = false) => ({
  status,
  health,
  authExpired,
});

/**
 * `decide_transition` (upbit/control.rs) accepts exactly one action per stored state when the
 * policy is on and nothing is latched: Start from Standby, Resume from Paused, Pause from Running.
 * Everything else is Denied InvalidState; every state the projection shows as DISABLED_BY_CONFIG
 * or EMERGENCY_STOP_ACTIVE accepts none of the three.
 */
const ACCEPTED: Record<string, ControlAction | null> = {
  STANDBY: 'start',
  RUNNING: 'pause',
  PAUSED: 'resume',
  DISABLED_BY_CONFIG: null,
  EMERGENCY_STOP_ACTIVE: null,
};

describe('trading-control availability mirrors the server transition table', () => {
  const states = Object.keys(ACCEPTED);
  const cells = states.flatMap((state) => CONTROL_ACTIONS.map((action) => [state, action] as const));

  it.each(cells)('%s x %s', (state, action) => {
    const offer = controlAvailability(view(statusOf(state)))[action];
    expect(offer.available, `${state} ${action}`).toBe(ACCEPTED[state] === action);
    if (!offer.available) expect(offer.reason.length).toBeGreaterThan(0);
  });

  it('offers exactly one action in each working state and none otherwise', () => {
    for (const state of states) {
      const offered = CONTROL_ACTIONS.filter((action) => controlAvailability(view(statusOf(state)))[action].available);
      expect(offered, state).toEqual(ACCEPTED[state] ? [ACCEPTED[state]] : []);
    }
  });

  it('never offers anything with the emergency latch set, whatever the state says, and says why', () => {
    for (const state of ['STANDBY', 'RUNNING', 'PAUSED', 'DISABLED_BY_CONFIG']) {
      const result = controlAvailability(view(statusOf(state, { emergency_latched: true })));
      for (const action of CONTROL_ACTIONS) {
        const offer = result[action];
        expect(offer.available, `${state} ${action}`).toBe(false);
        if (!offer.available) {
          expect(offer.code).toBe('EMERGENCY_LATCHED');
          expect(offer.reason).toContain('해제하는 방법이 없습니다');
        }
      }
    }
  });

  it('says the server policy is off for DISABLED_BY_CONFIG and does not claim pause is possible', () => {
    const offer = controlAvailability(view(statusOf('DISABLED_BY_CONFIG')));
    for (const action of CONTROL_ACTIONS) {
      const one = offer[action];
      expect(one.available).toBe(false);
      if (!one.available) {
        expect(one.code).toBe('POLICY_OFF');
        expect(one.reason).toContain('--live-order-control');
      }
    }
  });

  it('gives the server refusal that the state would meet', () => {
    const standby = controlAvailability(view(statusOf('STANDBY')));
    expect(standby.resume).toMatchObject({ available: false, code: 'STATE_REFUSED' });
    expect(standby.pause).toMatchObject({ available: false, code: 'STATE_REFUSED' });
    const running = controlAvailability(view(statusOf('RUNNING')));
    expect(running.start).toMatchObject({ available: false, code: 'STATE_REFUSED' });
    const paused = controlAvailability(view(statusOf('PAUSED')));
    expect(paused.start).toMatchObject({ available: false, code: 'STATE_REFUSED' });
    expect(paused.pause).toMatchObject({ available: false, code: 'STATE_REFUSED' });
  });

  it.each(['STALE', 'FAILED', 'LOADING'] as const)('offers nothing from a %s read, even in a working state', (health) => {
    for (const state of ['STANDBY', 'RUNNING', 'PAUSED']) {
      const result = controlAvailability(view(statusOf(state), health));
      for (const action of CONTROL_ACTIONS) expect(result[action].available, `${health} ${state} ${action}`).toBe(false);
    }
  });

  it('offers nothing when there is no read at all, loading or failed', () => {
    for (const health of ['LOADING', 'FAILED'] as const) {
      const result = controlAvailability(view(null, health));
      for (const action of CONTROL_ACTIONS) expect(result[action].available).toBe(false);
    }
    expect(controlAvailability(view(null, 'LOADING')).start).toMatchObject({ code: 'READ_LOADING' });
    expect(controlAvailability(view(null, 'FAILED')).start).toMatchObject({ code: 'READ_FAILED' });
  });

  it('offers nothing when the backend login has expired', () => {
    const result = controlAvailability(view(statusOf('STANDBY'), 'FRESH', true));
    for (const action of CONTROL_ACTIONS) expect(result[action]).toMatchObject({ available: false, code: 'AUTH_EXPIRED' });
  });

  it('offers nothing from a state this build does not know', () => {
    const result = controlAvailability(view(statusOf('QUARANTINED')));
    for (const action of CONTROL_ACTIONS) expect(result[action]).toMatchObject({ available: false, code: 'STATE_UNKNOWN' });
  });

  it('does not treat the order-sending switch as a condition: it is not what the server checks', () => {
    for (const on of [true, false]) {
      expect(controlAvailability(view(statusOf('STANDBY', { live_trading_enabled: on }))).start.available).toBe(true);
    }
  });
});

describe('read health for a permit', () => {
  const NOW = 1_000_000;
  it('is fresh only within the bound and not failed', () => {
    const base = { hasData: true, isError: false, isLoading: false, dataUpdatedAtMs: NOW - 1000, nowMs: NOW };
    expect(controlReadHealth(base)).toBe('FRESH');
    expect(controlReadHealth({ ...base, dataUpdatedAtMs: NOW - CONTROL_STALE_MS - 1 })).toBe('STALE');
    expect(controlReadHealth({ ...base, isError: true })).toBe('FAILED');
  });
  it('is loading or failed without data', () => {
    const none = { hasData: false, isError: false, isLoading: true, dataUpdatedAtMs: 0, nowMs: NOW };
    expect(controlReadHealth(none)).toBe('LOADING');
    expect(controlReadHealth({ ...none, isLoading: false, isError: true })).toBe('FAILED');
  });
});

describe('reading the server answer', () => {
  const REQ = 'auto-control-start-1';
  const answer = (over: Partial<Omit<TradingControlStatus, 'receipt'>> & { receipt?: Partial<NonNullable<TradingControlStatus['receipt']>> | null }) => {
    const { receipt, ...rest } = over;
    return statusOf('RUNNING', {
      sequence: 8,
      receipt:
        receipt === null
          ? null
          : {
              request_id: REQ,
              action: 'start',
              outcome: 'ACKNOWLEDGED',
              sequence: 8,
              observed_at_utc: '2026-12-10T03:00:05Z',
              ...receipt,
            },
      ...rest,
    });
  };

  it('takes the new state and sequence from the response, only with this request receipt', () => {
    const outcome = readControlResponse('start', REQ, answer({}));
    expect(outcome).toMatchObject({ kind: 'applied', applied: { state: 'RUNNING', sequence: 8, receiptSequence: 8, requestId: REQ } });
  });

  it.each([
    ['no receipt', answer({ receipt: null })],
    ['another request id', answer({ receipt: { request_id: 'other' } })],
    ['another action', answer({ receipt: { action: 'pause' } })],
    ['an unreadable outcome', answer({ receipt: { outcome: 'MAYBE' as never } })],
  ])('is not confirmed with %s', (_name, response) => {
    expect(readControlResponse('start', REQ, response).kind).toBe('unconfirmed');
  });

  it('is not confirmed for an empty response', () => {
    expect(readControlResponse('start', REQ, null).kind).toBe('unconfirmed');
    expect(readControlResponse('start', REQ, undefined).kind).toBe('unconfirmed');
  });

  it('shows a denied receipt as the server refusal, Korean text with the raw code', () => {
    const outcome = readControlResponse(
      'start',
      REQ,
      answer({ state: 'DISABLED_BY_CONFIG', receipt: { outcome: 'DENIED', denied_code: 'LIVE_TRADING_DISABLED', sequence: 7 } }),
    );
    expect(outcome.kind).toBe('refused');
    if (outcome.kind !== 'refused') return;
    expect(outcome.refusal.code).toBe('LIVE_TRADING_DISABLED');
    expect(outcome.refusal.certainty).toBe('none_changed');
    expect(outcome.refusal.text).toContain('--live-order-control');
  });

  it('keeps an unknown denied code raw, with no step', () => {
    const outcome = readControlResponse('start', REQ, answer({ receipt: { outcome: 'DENIED', denied_code: 'SOMETHING_NEW' } }));
    expect(outcome.kind).toBe('refused');
    if (outcome.kind !== 'refused') return;
    expect(outcome.refusal.code).toBe('SOMETHING_NEW');
    expect(outcome.refusal.remedy.kind).toBe('none');
    expect(outcome.refusal.text).toContain('알지 못하는 거절 사유');
  });

  it('INVALID_STATE offers a refresh', () => {
    const outcome = readControlResponse('start', REQ, answer({ receipt: { outcome: 'DENIED', denied_code: 'INVALID_STATE' } }));
    expect(outcome).toMatchObject({ kind: 'refused', refusal: { code: 'INVALID_STATE', refreshable: true } });
  });

  it('has a typed remedy for each denial it recognises', () => {
    expect(CONTROL_DENIAL_REMEDIES.map((entry) => entry.code).sort()).toEqual(
      ['APPROVAL_REQUIRED', 'INVALID_STATE', 'LIVE_TRADING_DISABLED'].sort(),
    );
  });
});

describe('sorting a failure', () => {
  it('treats the sequence conflict as a refusal that changed nothing and asks for a refresh', () => {
    const failure = classifyControlFailure(
      new McpToolError('trading control sequence conflict: expected 7, current 8', { code: 'TOOL_ERROR' }),
    );
    expect(failure).toMatchObject({ kind: 'refused', refusal: { code: 'SEQUENCE_CONFLICT', certainty: 'none_changed', refreshable: true } });
  });

  it('treats a reused request id as a refusal', () => {
    const failure = classifyControlFailure(
      new McpToolError('request_id was already used for a different command', { code: 'TOOL_ERROR' }),
    );
    expect(failure).toMatchObject({ kind: 'refused', refusal: { code: 'REQUEST_ID_REUSED' } });
  });

  it('treats the server OUTCOME_UNKNOWN as unknown', () => {
    const failure = classifyControlFailure(
      new McpToolError('storage outcome unknown', { code: 'TOOL_ERROR', payload: { error_code: 'OUTCOME_UNKNOWN' } }),
    );
    expect(failure).toMatchObject({ kind: 'unknown', code: 'OUTCOME_UNKNOWN' });
  });

  it('treats a transport failure and an HTTP status as unknown', () => {
    expect(classifyControlFailure(new TypeError('Failed to fetch')).kind).toBe('unknown');
    expect(classifyControlFailure(new McpToolError('bad gateway', { httpStatus: 502 })).kind).toBe('unknown');
    expect(classifyControlFailure('boom').kind).toBe('unknown');
  });

  it('shows another server error raw, claiming neither that it changed nothing nor that it applied', () => {
    const failure = classifyControlFailure(
      new McpToolError('something else', { code: 'TOOL_ERROR', payload: { error_code: 'NEW_CODE' } }),
    );
    expect(failure).toMatchObject({ kind: 'refused', refusal: { code: 'NEW_CODE', certainty: 'unconfirmed' } });
  });

  it('never echoes the server free-text message in a recognised refusal', () => {
    const failure = classifyControlFailure(
      new McpToolError('trading control sequence conflict: expected 7, current 8 internal-detail-xyz', { code: 'TOOL_ERROR' }),
    );
    if (failure.kind !== 'refused') throw new Error('expected a refusal');
    expect(JSON.stringify(failure)).not.toContain('internal-detail-xyz');
  });
});

describe('the send-time check', () => {
  const reviewed = { action: 'start' as const, state: 'STANDBY', sequence: 7 };
  const live = (state: string, sequence: number, available = true) => ({
    availability: available ? ({ available: true } as const) : ({ available: false, code: 'READ_STALE', reason: '오래됨' } as const),
    state,
    sequence,
  });
  it('lets the request leave when the read still matches what was reviewed', () => {
    expect(controlNotSendableReason(reviewed, live('STANDBY', 7))).toBeNull();
  });
  it('stops a request when the sequence or state moved', () => {
    expect(controlNotSendableReason(reviewed, live('STANDBY', 8))).toContain('바뀌었습니다');
    expect(controlNotSendableReason(reviewed, live('PAUSED', 7))).toContain('바뀌었습니다');
  });
  it('stops a request when the action is no longer offered', () => {
    expect(controlNotSendableReason(reviewed, live('STANDBY', 7, false))).toContain('오래됨');
  });
  it('has a sender-side error type that is not a server error', () => {
    expect(new ControlNotSentError('x')).toBeInstanceOf(Error);
  });
});

describe('what a permit affects', () => {
  const row = (id: string, state: string, mode = 'LIVE') => ({ session_id: id, market: 'KRW-BTC', state, mode });
  it('splits LIVE sessions into those that act once permitted and the rest, from the list as given', () => {
    const split = permitSessions([row('a', 'RUNNING'), row('b', 'PAUSED'), row('c', 'STOPPED'), row('d', 'RUNNING', 'PAPER'), row('e', 'NEEDS_RECONCILIATION')]);
    expect(split?.running.map((r) => r.sessionId)).toEqual(['a']);
    expect(split?.others.map((r) => r.sessionId)).toEqual(['b', 'e']);
  });
  it('is unknown when the list was not read', () => {
    expect(permitSessions(null)).toBeNull();
  });
});
