import type { TradingControlPermitsDto, TradingControlStatus } from '@/lib/contracts';
import { sinceRefresh } from '@/components/ui/RelativeTime';
import { readErrorCode } from './accountFlowAckRefusal';
import { CONTROL_STALE_MS } from './controlFreshness';
import { EMERGENCY_CLEAR_FACT, SEND_OFF_STEP, remedy, renderRemedy, type Remedy } from './remedy';

/**
 * The account-wide trading-control permit: start (from STANDBY), resume (from PAUSED) and pause
 * (from RUNNING). The server decides (`decide_transition`, upbit/control.rs); this module only
 * decides what the app may OFFER. The status response does not say which actions are permitted,
 * so availability mirrors the server's transition table and `tradingControl.test.ts` pins every
 * state against every action. Everything fails closed: an unread, stale, failed or unrecognised
 * state offers nothing.
 *
 * The emergency stop is never offered here and nothing here clears it.
 */
export type ControlAction = 'start' | 'resume' | 'pause';

export const CONTROL_ACTIONS: readonly ControlAction[] = ['start', 'resume', 'pause'];

export const CONTROL_ACTION_KO: Record<ControlAction, string> = {
  start: '시작',
  resume: '재개',
  pause: '일시정지',
};

export type UnavailableCode =
  | 'EMERGENCY_LATCHED'
  | 'POLICY_OFF'
  | 'AUTH_EXPIRED'
  | 'READ_LOADING'
  | 'READ_FAILED'
  | 'READ_STALE'
  | 'STATE_REFUSED'
  | 'ROSTER_UNVERIFIED'
  | 'STATE_UNKNOWN';

export type ActionAvailability =
  | { available: true }
  | { available: false; code: UnavailableCode; reason: string };

/** The state of the read the operator is looking at. */
export type ControlReadHealth = 'FRESH' | 'LOADING' | 'FAILED' | 'STALE';

export interface ControlReadView {
  /** The last successful status; `null` when none was ever read. */
  status: TradingControlStatus | null;
  health: ControlReadHealth;
  /** Age of the last successful status read; `null` when none. Only worded, never judged here. */
  ageMs?: number | null;
  authExpired: boolean;
  /**
   * Health of the session list the review is built from. Start and resume list the LIVE sessions
   * that can act once admission is permitted, so they are not offered from a list that is old,
   * failed or still loading. Pause does not depend on it.
   */
  roster: ControlReadHealth;
  /** `live_order_control_available` from the send-gate read; `null` when not read. */
  orderControlAvailable?: boolean | null;
  /** Server-evaluated per-action permits (`decide_transition`), when present on the bundle read. */
  permits?: TradingControlPermitsDto | null;
}

/**
 * Health of a polled read for a permit. Stricter than the chip classification: a read that is
 * being refetched but is older than the bound still does not count, and a failed last attempt
 * never counts even when older data exists.
 */
export function controlReadHealth(input: {
  hasData: boolean;
  isError: boolean;
  isLoading: boolean;
  dataUpdatedAtMs: number;
  nowMs: number;
}): ControlReadHealth {
  if (!input.hasData) return input.isLoading ? 'LOADING' : 'FAILED';
  if (input.isError) return 'FAILED';
  const age = Math.max(0, input.nowMs - input.dataUpdatedAtMs);
  return age > CONTROL_STALE_MS ? 'STALE' : 'FRESH';
}

const NO = (code: UnavailableCode, reason: string): ActionAvailability => ({ available: false, code, reason });
const YES: ActionAvailability = { available: true };

/** Per state, the refusal the server would give an action it does not accept. */
const STATE_REFUSAL: Record<'STANDBY' | 'RUNNING' | 'PAUSED', Partial<Record<ControlAction, string>>> = {
  STANDBY: {
    resume: '대기 상태에서는 시작만 받아들입니다',
    pause: '실행 중일 때만 일시정지할 수 있습니다 (지금은 대기 상태라 주문이 나가지 않습니다)',
  },
  RUNNING: {
    start: '이미 실행 중입니다',
    resume: '이미 실행 중입니다',
  },
  PAUSED: {
    start: '일시정지 상태에서는 재개만 받아들입니다',
    pause: '이미 일시정지 상태입니다',
  },
};

/** The one action the server accepts from each state when the policy is on and nothing is latched. */
const ACCEPTED: Record<'STANDBY' | 'RUNNING' | 'PAUSED', ControlAction> = {
  STANDBY: 'start',
  RUNNING: 'pause',
  PAUSED: 'resume',
};

const ROSTER_UNVERIFIED_REASON =
  '실행 중인 LIVE 세션 목록을 최신으로 읽지 못했습니다 (읽는 중이거나, 읽지 못했거나, 갱신한 지 20초가 넘었습니다). 영향받는 세션을 보여줄 수 없어, 시작·재개는 세션 목록을 새로 불러온 뒤에만 할 수 있습니다';
const EMERGENCY_UNAVAILABLE =
  `긴급 정지가 걸려 있어 서버가 받아들이지 않습니다. ${EMERGENCY_CLEAR_FACT}`;
const SEND_OFF_UNAVAILABLE = `실주문 전송이 꺼져 있어 서버가 시작·재개를 거절합니다. ${SEND_OFF_STEP}`;
const POLICY_OFF_UNAVAILABLE =
  '이 서버 프로세스에서는 실주문 실행이 허용되어 있지 않습니다 (서버 시작 설정 --live-order-control). 이 상태에서는 시작·재개를 서버가 거절하고, 일시정지가 받아들여지는지는 읽은 값으로 알 수 없습니다';

/**
 * What the app offers for each action given the read in view. Mirrors `decide_transition`:
 * the emergency latch refuses everything, Start and Resume need the server policy, Start is
 * accepted only from STANDBY, Resume only from PAUSED and Pause only from RUNNING.
 */
export function controlAvailability(view: ControlReadView): Record<ControlAction, ActionAvailability> {
  const all = (blocked: ActionAvailability): Record<ControlAction, ActionAvailability> => ({
    start: blocked,
    resume: blocked,
    pause: blocked,
  });
  if (view.authExpired) {
    return all(NO('AUTH_EXPIRED', '백엔드 인증이 만료되어 제어가 잠겨 있습니다. 시스템 · 저장소에서 연결을 확인하십시오'));
  }
  const status = view.status;
  if (!status) {
    return all(
      view.health === 'LOADING'
        ? NO('READ_LOADING', '거래 제어 상태를 읽는 중입니다')
        : NO('READ_FAILED', '거래 제어 상태를 읽지 못해 제어를 제공하지 않습니다'),
    );
  }
  if (view.health === 'FAILED') {
    return all(NO('READ_FAILED', '마지막 읽기가 실패했습니다. 이전에 읽은 값으로는 제어하지 않습니다 · 새로 불러오십시오'));
  }
  if (view.health === 'STALE') {
    return all(NO('READ_STALE', `상태를 ${sinceRefresh(view.ageMs ?? null)}. 새로 불러온 뒤에만 제어할 수 있습니다`));
  }
  if (view.health === 'LOADING') return all(NO('READ_LOADING', '거래 제어 상태를 읽는 중입니다'));
  if (view.permits) {
    const knownState =
      status.state === 'STANDBY' || status.state === 'RUNNING' || status.state === 'PAUSED'
        ? status.state
        : null;
    const out = {} as Record<ControlAction, ActionAvailability>;
    for (const action of CONTROL_ACTIONS) {
      const permit = view.permits[action];
      if (!permit.allowed) {
        if (permit.denied_code === 'EMERGENCY_LATCHED') {
          out[action] = NO('EMERGENCY_LATCHED', EMERGENCY_UNAVAILABLE);
        } else if (permit.denied_code === 'SEND_OFF') {
          out[action] = NO('POLICY_OFF', SEND_OFF_UNAVAILABLE);
        } else if (permit.denied_code === 'POLICY_OFF') {
          out[action] = NO('POLICY_OFF', POLICY_OFF_UNAVAILABLE);
        } else if (permit.denied_code === 'STATE_REFUSED') {
          out[action] = NO(
            'STATE_REFUSED',
            (knownState ? STATE_REFUSAL[knownState][action] : undefined) ?? '지금 상태에서는 받아들이지 않습니다',
          );
        } else {
          out[action] = NO('STATE_UNKNOWN', '이 앱이 알지 못하는 거래 제어 상태입니다');
        }
      } else if (action !== 'pause' && view.roster !== 'FRESH') {
        out[action] = NO('ROSTER_UNVERIFIED', ROSTER_UNVERIFIED_REASON);
      } else {
        out[action] = YES;
      }
    }
    return out;
  }
  if (status.emergency_latched === true || status.state === 'EMERGENCY_STOP_ACTIVE') {
    return all(NO('EMERGENCY_LATCHED', EMERGENCY_UNAVAILABLE));
  }
  if (status.state === 'DISABLED_BY_CONFIG') return all(NO('POLICY_OFF', view.orderControlAvailable === true ? SEND_OFF_UNAVAILABLE : POLICY_OFF_UNAVAILABLE));
  if (status.state !== 'STANDBY' && status.state !== 'RUNNING' && status.state !== 'PAUSED') {
    return all(NO('STATE_UNKNOWN', '이 앱이 알지 못하는 거래 제어 상태입니다'));
  }
  const accepted = ACCEPTED[status.state];
  const refusal = STATE_REFUSAL[status.state];
  const out = {} as Record<ControlAction, ActionAvailability>;
  for (const action of CONTROL_ACTIONS) {
    if (action !== accepted) {
      out[action] = NO('STATE_REFUSED', refusal[action] ?? '지금 상태에서는 받아들이지 않습니다');
    } else if (action !== 'pause' && view.roster !== 'FRESH') {
      out[action] = NO('ROSTER_UNVERIFIED', ROSTER_UNVERIFIED_REASON);
    } else {
      out[action] = YES;
    }
  }
  return out;
}

/* ---------- the server's answer ---------- */

export type ControlDenialCode = 'LIVE_TRADING_DISABLED' | 'APPROVAL_REQUIRED' | 'INVALID_STATE';

/** What each denial the server can give means, as a typed remedy (see `remedy.ts`). */
const DENIALS: Record<ControlDenialCode, Remedy> = {
  LIVE_TRADING_DISABLED: remedy(
    'operator:server-setting',
    '이 서버 프로세스에서는 실주문 실행이 허용되어 있지 않아 서버가 시작·재개를 받아들이지 않았습니다',
  ),
  APPROVAL_REQUIRED: remedy('none', '서버가 이 요청의 승인을 인정하지 않아 받아들이지 않았습니다'),
  INVALID_STATE: remedy('refresh', '서버의 현재 상태에서는 이 조작을 받아들이지 않습니다'),
};

/** The denials this build recognises, for the structural table in `remedies.test.ts`. */
export const CONTROL_DENIAL_REMEDIES: ReadonlyArray<{ code: string; remedy: Remedy }> = Object.entries(DENIALS).map(
  ([code, step]) => ({ code, remedy: step }),
);

export interface ControlRefusal {
  /** Raw code, shown secondary and copyable; null when the server named none. */
  code: string | null;
  text: string;
  remedy: Remedy;
  /** Reading the state again can fix it. */
  refreshable: boolean;
  /**
   * `none_changed`: the server answered with a recognised refusal, so nothing was recorded.
   * `unconfirmed`: an error this build cannot place; it may or may not have been applied.
   * `not_sent`: this app stopped the request itself, so the server never saw it.
   */
  certainty: 'none_changed' | 'unconfirmed' | 'not_sent';
}

export interface ControlApplied {
  requestId: string;
  action: string;
  /** What this request did: the receipt's own resulting sequence and clock. */
  receipt: { sequence: number; observedAtUtc: string };
  /**
   * What the state is now. On a replay the server returns the stored receipt together with the
   * CURRENT snapshot, so this can be newer than the request.
   */
  snapshot: { state: string; sequence: number; observedAtUtc: string };
  /** The snapshot is the state this request left (same sequence), not a later one. */
  current: boolean;
}

export type ControlOutcome =
  | { kind: 'applied'; applied: ControlApplied }
  | { kind: 'refused'; refusal: ControlRefusal }
  /** The response does not carry this request's receipt: the outcome is not confirmed. */
  | { kind: 'unconfirmed'; message: string };

const refusalFrom = (
  code: string | null,
  step: Remedy,
  certainty: ControlRefusal['certainty'],
  refreshable: boolean,
): ControlRefusal => ({ code, text: renderRemedy(step) ?? '', remedy: step, refreshable, certainty });

const ACTION_WIRE: Record<ControlAction, string> = { start: 'start', resume: 'resume', pause: 'pause' };

/**
 * Reads the response to a mutation. Only a receipt that names this request id and action counts;
 * a response without one is an unconfirmed outcome, never success. A `DENIED` receipt is the
 * server's recognised refusal (it arrives as a normal response, with nothing changed).
 */
export function readControlResponse(
  action: ControlAction,
  requestId: string,
  response: TradingControlStatus | null | undefined,
  orderControlAvailable: boolean | null = null,
): ControlOutcome {
  const receipt = response?.receipt;
  if (!response || !receipt || receipt.request_id !== requestId || receipt.action !== ACTION_WIRE[action]) {
    return { kind: 'unconfirmed', message: '서버 응답에 이 요청의 영수증이 없어 반영 여부를 확인하지 못했습니다.' };
  }
  if (receipt.outcome === 'DENIED') {
    const code = receipt.denied_code ?? response.denied_code ?? null;
    // With a shared send gate the code means the gate is off, not a start-up setting.
    const known =
      code === 'LIVE_TRADING_DISABLED' && orderControlAvailable === true
        ? remedy('none', `실주문 전송이 꺼져 있어 서버가 시작·재개를 받아들이지 않았습니다. ${SEND_OFF_STEP}`)
        : code !== null && Object.hasOwn(DENIALS, code)
          ? DENIALS[code as ControlDenialCode]
          : null;
    const step = known ?? remedy('none', '이 앱이 알지 못하는 거절 사유입니다 · 서버 로그를 확인하십시오');
    return {
      kind: 'refused',
      refusal: refusalFrom(code, step, 'none_changed', known?.kind === 'refresh'),
    };
  }
  if (receipt.outcome !== 'ACKNOWLEDGED') {
    return { kind: 'unconfirmed', message: '서버 영수증의 결과를 이 앱이 해석하지 못해 반영 여부를 확인하지 못했습니다.' };
  }
  return {
    kind: 'applied',
    applied: {
      requestId,
      action: receipt.action,
      receipt: { sequence: receipt.sequence, observedAtUtc: receipt.observed_at_utc },
      snapshot: { state: response.state, sequence: response.sequence, observedAtUtc: response.observed_at_utc },
      current: response.sequence === receipt.sequence,
    },
  };
}

export type ControlFailure =
  | { kind: 'refused'; refusal: ControlRefusal }
  /** The write may or may not have been applied: only a retry with the same request id settles it. */
  | { kind: 'unknown'; message: string; code: string | null };

const UNKNOWN_TEXT = '요청 결과를 확인하지 못했습니다. 서버가 받았을 수 있습니다.';

/**
 * Sorts a thrown error into what the screen may honestly say. A refusal this build recognises
 * (a documented pre-commit conflict) is "nothing changed". The server's own `OUTCOME_UNKNOWN`
 * and every transport failure are an unknown outcome. Any other server error is shown with its
 * raw code and no claim either way. The free-text fix hint is never shown.
 */
export function classifyControlFailure(error: unknown): ControlFailure {
  const unknown = (message: string, code: string | null = null): ControlFailure => ({ kind: 'unknown', message, code });
  if (!(error instanceof Error)) return unknown(UNKNOWN_TEXT);
  const payload = (error as { payload?: unknown }).payload;
  const status = (error as { httpStatus?: number }).httpStatus;
  const rawCode = (error as { code?: unknown }).code;
  const errorCode = readErrorCode(payload);
  if (typeof status === 'number') return unknown(UNKNOWN_TEXT);
  let haystack = error.message;
  if (payload !== undefined) {
    try {
      haystack += ` ${typeof payload === 'string' ? payload : JSON.stringify(payload)}`;
    } catch {
      /* unreadable payload: the message alone is searched */
    }
  }
  if (errorCode === 'OUTCOME_UNKNOWN' || haystack.includes('OUTCOME_UNKNOWN')) {
    return unknown('서버가 결과를 알 수 없다고 답했습니다. 반영되었을 수도, 아닐 수도 있습니다.', 'OUTCOME_UNKNOWN');
  }
  const refused = (code: string, step: Remedy, refreshable: boolean): ControlFailure => ({
    kind: 'refused',
    refusal: refusalFrom(code, step, 'none_changed', refreshable),
  });
  if (String(rawCode) === '-32602') {
    return refused(
      '-32602',
      remedy('none', '서버가 요청 형식을 받아들이지 않았습니다. 이 앱과 서버 버전이 맞지 않을 수 있습니다'),
      false,
    );
  }
  // The server reports every conflict as `error_code: CONFLICT` (structured) with the detail in
  // the fix hint, so the code decides "refused, nothing recorded" and the hint only refines which.
  if (errorCode === 'CONFLICT' || /trading control sequence conflict|trading control state changed during compare-and-swap/i.test(haystack)) {
    if (/request_id was already used for a different command/i.test(haystack)) {
      return refused(
        'REQUEST_ID_REUSED',
        remedy('none', '같은 요청 번호가 이미 다른 명령에 쓰였습니다. 창을 닫고 새로 여십시오'),
        true,
      );
    }
    if (/sequence conflict|changed during compare-and-swap/i.test(haystack)) {
      return refused('SEQUENCE_CONFLICT', remedy('refresh', '그 사이 거래 제어 상태가 바뀌었습니다'), true);
    }
    return refused('CONFLICT', remedy('refresh', '서버가 현재 상태와 맞지 않는다며 거절했습니다'), true);
  }
  if (/request_id was already used for a different command/i.test(haystack)) {
    return refused(
      'REQUEST_ID_REUSED',
      remedy('none', '같은 요청 번호가 이미 다른 명령에 쓰였습니다. 창을 닫고 새로 여십시오'),
      true,
    );
  }
  if (rawCode === 'TOOL_ERROR') {
    return {
      kind: 'refused',
      refusal: refusalFrom(
        errorCode,
        remedy('none', '이 앱이 알지 못하는 사유입니다. 거래 제어 상태를 직접 확인한 뒤 새로 여십시오'),
        'unconfirmed',
        true,
      ),
    };
  }
  return unknown(UNKNOWN_TEXT);
}

/* ---------- what a permit affects, from the roster the operator is looking at ---------- */

export interface PermitSessionRow {
  sessionId: string;
  market: string;
  state: string;
}

/**
 * The LIVE sessions of a roster, split by whether admission being permitted lets them act: only
 * a RUNNING session sends orders. The split is of the list as read: it can be older than the
 * server, and when the server holds more sessions than it returned (`total` over `returned`) it
 * is incomplete. `truncated` is `null` when the response did not say.
 */
export function permitSessions(
  items: ReadonlyArray<{ session_id: string; market: string; state: string; mode: string }> | null,
  counts: { total: number | null; returned: number | null } = { total: null, returned: null },
): { running: PermitSessionRow[]; others: PermitSessionRow[]; truncated: boolean | null; total: number | null; returned: number | null } | null {
  if (items === null) return null;
  const rows = items
    .filter((item) => item.mode === 'LIVE')
    .map((item) => ({ sessionId: item.session_id, market: item.market, state: item.state }));
  const known = counts.total !== null && counts.returned !== null;
  return {
    running: rows.filter((row) => row.state === 'RUNNING'),
    others: rows.filter((row) => row.state !== 'RUNNING' && row.state !== 'STOPPED'),
    truncated: known ? (counts.total as number) > (counts.returned as number) : null,
    total: counts.total,
    returned: counts.returned,
  };
}

/** The state a request is expected to leave, to flag a response that says otherwise. */
export const STATE_AFTER: Record<ControlAction, string> = {
  start: 'RUNNING',
  resume: 'RUNNING',
  pause: 'PAUSED',
};

/** Thrown by the sender when the live read no longer matches what the dialog was opened on. */
export class ControlNotSentError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'ControlNotSentError';
  }
}

export interface ControlLiveView {
  availability: ActionAvailability;
  state: string | null;
  sequence: number | null;
}

/**
 * Compares what the operator reviewed with the read as it is now, at the moment of sending.
 * Returns the reason the request must not leave, or `null` when it may. The sequence sent is the
 * one that was reviewed, so a changed sequence or state means the review is out of date.
 */
export function controlNotSendableReason(
  reviewed: { action: ControlAction; state: string; sequence: number },
  live: ControlLiveView,
): string | null {
  if (!live.availability.available) return `그 사이 이 조작을 제공할 수 없게 되었습니다 (${live.availability.reason})`;
  if (live.state !== reviewed.state || live.sequence !== reviewed.sequence) {
    return '그 사이 거래 제어 상태가 바뀌었습니다';
  }
  return null;
}
