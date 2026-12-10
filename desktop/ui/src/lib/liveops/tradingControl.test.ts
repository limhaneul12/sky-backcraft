import { describe, expect, it } from 'vitest';
import { McpDesktopClient, McpToolError } from '@/lib/api';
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

const view = (
  status: TradingControlStatus | null,
  health: ControlReadHealth = 'FRESH',
  authExpired = false,
  roster: ControlReadHealth = 'FRESH',
) => ({
  status,
  health,
  authExpired,
  roster,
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
          expect(offer.reason).toContain('창에서 사유를 적어 해제할 수 있습니다');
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

describe('start and resume need a fresh session list; pause does not', () => {
  it.each(['STALE', 'FAILED', 'LOADING'] as const)('does not offer start or resume from a %s session list', (roster) => {
    const standby = controlAvailability(view(statusOf('STANDBY'), 'FRESH', false, roster));
    expect(standby.start).toMatchObject({ available: false, code: 'ROSTER_UNVERIFIED' });
    const paused = controlAvailability(view(statusOf('PAUSED'), 'FRESH', false, roster));
    expect(paused.resume).toMatchObject({ available: false, code: 'ROSTER_UNVERIFIED' });
  });

  it('still offers pause from a session list that is old or failed, since pause lists nothing it must be sure of', () => {
    for (const roster of ['STALE', 'FAILED', 'LOADING'] as const) {
      expect(controlAvailability(view(statusOf('RUNNING'), 'FRESH', false, roster)).pause.available).toBe(true);
    }
  });

  it('gives the state refusal, not the list reason, for an action the state does not accept', () => {
    const result = controlAvailability(view(statusOf('STANDBY'), 'FRESH', false, 'FAILED'));
    expect(result.resume).toMatchObject({ code: 'STATE_REFUSED' });
    expect(result.pause).toMatchObject({ code: 'STATE_REFUSED' });
  });

  it('the full table with a fresh list is unchanged', () => {
    for (const state of Object.keys(ACCEPTED)) {
      const offered = CONTROL_ACTIONS.filter((action) => controlAvailability(view(statusOf(state)))[action].available);
      expect(offered, state).toEqual(ACCEPTED[state] ? [ACCEPTED[state]] : []);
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
    expect(outcome).toMatchObject({
      kind: 'applied',
      applied: {
        requestId: REQ,
        receipt: { sequence: 8 },
        snapshot: { state: 'RUNNING', sequence: 8 },
        current: true,
      },
    });
  });

  it('keeps the receipt and the snapshot apart when a replay returns a newer snapshot', () => {
    // Resume (receipt sequence 8) was applied, then someone paused (snapshot sequence 9, PAUSED).
    const outcome = readControlResponse('resume', REQ, {
      ...statusOf('PAUSED', { sequence: 9 }),
      receipt: { request_id: REQ, action: 'resume', outcome: 'ACKNOWLEDGED', sequence: 8, observed_at_utc: '2026-12-10T03:00:05Z' },
    });
    expect(outcome.kind).toBe('applied');
    if (outcome.kind !== 'applied') return;
    expect(outcome.applied.receipt.sequence).toBe(8);
    expect(outcome.applied.snapshot).toMatchObject({ state: 'PAUSED', sequence: 9 });
    expect(outcome.applied.current).toBe(false);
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

/**
 * The error as the transport really builds it: the server answers `isError` with the detail in
 * `structuredContent` (`error_code`, `minimal_fix_hint`), so `McpToolError.message` is the generic
 * text and `code` is `TOOL_ERROR`. The errors below come out of the real client, not a hand-built
 * `McpToolError`.
 */
async function realToolError(structured: unknown, httpStatus = 200): Promise<unknown> {
  const fetchFn: typeof fetch = async (_input, init) => {
    const body = init?.body ? (JSON.parse(String(init.body)) as { method?: string; id?: number }) : {};
    if (body.method === 'initialize') {
      return new Response(JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { protocolVersion: '2025-03-26' } }), {
        status: 200,
        headers: { 'Content-Type': 'application/json', 'Mcp-Session-Id': 'test-sess' },
      });
    }
    if (body.method === 'notifications/initialized') return new Response('', { status: 202 });
    if (httpStatus !== 200) return new Response('bad gateway', { status: httpStatus });
    return new Response(
      JSON.stringify({ jsonrpc: '2.0', id: body.id, result: { isError: true, structuredContent: structured, content: [{ type: 'text', text: 'x' }] } }),
      { status: 200, headers: { 'Content-Type': 'application/json' } },
    );
  };
  const client = new McpDesktopClient({ baseUrl: 'http://127.0.0.1:49999', token: 'a'.repeat(64), fetchFn });
  try {
    await client.tradingControl({ action: 'start', request_id: 'r', expected_sequence: 1, approval_token: null });
  } catch (error) {
    return error;
  }
  throw new Error('expected the call to fail');
}

describe('sorting a failure (errors as the real transport builds them)', () => {
  it('has the generic message and TOOL_ERROR for a server error, with the detail only in the payload', async () => {
    const error = (await realToolError({ error_code: 'CONFLICT', retryable: false, minimal_fix_hint: 'trading control sequence conflict: expected 7, current 8' })) as McpToolError;
    expect(error).toBeInstanceOf(McpToolError);
    expect(error.message).toBe('MCP tool reported an error');
    expect(error.code).toBe('TOOL_ERROR');
    expect(error.payload).toMatchObject({ error_code: 'CONFLICT' });
  });

  it('decides a conflict from the structured error_code, and the hint only says which one', async () => {
    const sequence = classifyControlFailure(
      await realToolError({ error_code: 'CONFLICT', retryable: false, minimal_fix_hint: 'trading control sequence conflict: expected 7, current 8' }),
    );
    expect(sequence).toMatchObject({ kind: 'refused', refusal: { code: 'SEQUENCE_CONFLICT', certainty: 'none_changed', refreshable: true } });
    const reused = classifyControlFailure(
      await realToolError({ error_code: 'CONFLICT', retryable: false, minimal_fix_hint: 'trading control request_id was already used for a different command' }),
    );
    expect(reused).toMatchObject({ kind: 'refused', refusal: { code: 'REQUEST_ID_REUSED' } });
    const cas = classifyControlFailure(
      await realToolError({ error_code: 'CONFLICT', retryable: false, minimal_fix_hint: 'trading control state changed during compare-and-swap' }),
    );
    expect(cas).toMatchObject({ kind: 'refused', refusal: { code: 'SEQUENCE_CONFLICT' } });
  });

  it('treats a conflict whose hint is not recognised as a refusal with the raw code CONFLICT', async () => {
    const failure = classifyControlFailure(
      await realToolError({ error_code: 'CONFLICT', retryable: false, minimal_fix_hint: 'something this build does not know' }),
    );
    expect(failure).toMatchObject({ kind: 'refused', refusal: { code: 'CONFLICT', certainty: 'none_changed' } });
  });

  it('treats the server OUTCOME_UNKNOWN as unknown', async () => {
    const failure = classifyControlFailure(
      await realToolError({ error_code: 'OUTCOME_UNKNOWN', retryable: true, minimal_fix_hint: 'read back the receipt' }),
    );
    expect(failure).toMatchObject({ kind: 'unknown', code: 'OUTCOME_UNKNOWN' });
  });

  it('treats an HTTP failure as unknown', async () => {
    expect(classifyControlFailure(await realToolError(null, 502)).kind).toBe('unknown');
  });

  it('treats a transport failure and a non-error as unknown', () => {
    expect(classifyControlFailure(new TypeError('Failed to fetch')).kind).toBe('unknown');
    expect(classifyControlFailure('boom').kind).toBe('unknown');
  });

  it('shows another server error raw, claiming neither that it changed nothing nor that it applied', async () => {
    const failure = classifyControlFailure(
      await realToolError({ error_code: 'NEW_CODE', retryable: false, minimal_fix_hint: 'whatever' }),
    );
    expect(failure).toMatchObject({ kind: 'refused', refusal: { code: 'NEW_CODE', certainty: 'unconfirmed' } });
  });

  it('never echoes the server free-text hint', async () => {
    const failure = classifyControlFailure(
      await realToolError({ error_code: 'CONFLICT', retryable: false, minimal_fix_hint: 'trading control sequence conflict: expected 7, current 8 internal-detail-xyz' }),
    );
    expect(JSON.stringify(failure)).not.toContain('internal-detail-xyz');
  });

  it('treats a JSON-RPC invalid-params error as a refusal with its code', () => {
    const failure = classifyControlFailure(new McpToolError('Invalid params', { code: '-32602' }));
    expect(failure).toMatchObject({ kind: 'refused', refusal: { code: '-32602' } });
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
  it('says the list is truncated only when the server counts more than it returned, and unknown without counts', () => {
    const items = [row('a', 'RUNNING')];
    expect(permitSessions(items, { total: 80, returned: 50 })).toMatchObject({ truncated: true, total: 80, returned: 50 });
    expect(permitSessions(items, { total: 50, returned: 50 })?.truncated).toBe(false);
    expect(permitSessions(items)?.truncated).toBeNull();
  });
});
