import { describe, expect, it } from 'vitest';
import { McpToolError } from '@/lib/api';
import { describeAckRefusal, describeBlockedReasons } from '@/lib/liveops/accountFlowAck';
import { deriveCauseLadder } from '@/lib/liveops/causes';
import { knownBlockCodeLabel } from '@/lib/liveops/labels';
import {
  copyForReason,
  recoveryRestore,
  type ManagementReasonCode,
  type PositionManagement,
} from '@/lib/liveops/positionManagement';
import { unevaluatedHeldCopy } from '@/workspaces/liveops/PositionManagementBanner';

/**
 * Every sentence that maps a server code to a next step, pinned to the kind of step it may name.
 * The backend was read for each code (the emitter and what actually clears it); a relabel that
 * attaches a market-affecting remedy to a code, or drops one, fails here.
 *
 * Kinds:
 *   none      no step named; the sentence only describes
 *   wait      clears by itself; the sentence names no operator action
 *   refresh   reading the account or screen again is the step
 *   cannot    says the app cannot clear it
 *   operator  names a step, listed in `actions`
 */
type ActionKind =
  | 'send_switch_on'
  | 'resume_session'
  | 'resume_control'
  | 'acknowledge_flow'
  | 'new_session'
  | 'manual_position'
  | 'clear_latch';

const ACTION_PATTERNS: Record<ActionKind, RegExp> = {
  send_switch_on: /스위치를 켜세요/,
  resume_session: /(세션을 재개하세요|재개하거나)/,
  resume_control: /(거래 제어를 재개해야|거래 제어가 실행 중이어야 풀립니다)/,
  acknowledge_flow: /입(금\/출금|출금)을 인정하거나/,
  new_session: /새 세션을 시작하세요/,
  manual_position: /포지션을 (직접 )?정리/,
  // No production path clears the emergency latch, so no sentence may tell the operator to.
  clear_latch: /(해제하세요|해제한 뒤|해제한 다음)/,
};

type Kind = 'none' | 'wait' | 'refresh' | 'cannot' | 'operator';
interface Pin {
  kind: Kind;
  actions?: ActionKind[];
}

const WAIT = /(기다|스스로|풀립니다|돌아옵니다|다음 봉|갱신|끝난 뒤)/;
const REFRESH = /(새로|다시)/;
const CANNOT = /(할 수 없습니다|풀리지 않습니다|바뀝니다)/;
// Imperatives that are not an action on the market or the session.
const SAFE_IMPERATIVE = /(확인|기다리|판단|새로고침해|입력|확인하고)(하)?세요/g;

function detectedActions(text: string): ActionKind[] {
  return (Object.keys(ACTION_PATTERNS) as ActionKind[]).filter((kind) => ACTION_PATTERNS[kind].test(text));
}

const stub = {
  status: 'unmanaged',
  position: 'held',
  reasons: [],
  notes: [],
  stopLoss: 'none',
  lastFinalizedAgeSeconds: null,
  maxFeedAgeSeconds: 300,
  maxFeedAgeSource: 'session',
  lastFinalizedCandleAt: null,
  recoveryReason: null,
  sessionState: 'RUNNING',
  canResume: null,
} as PositionManagement;

const restoreOf = (code: ManagementReasonCode, over: Partial<PositionManagement> = {}, detail: string | null = null) =>
  copyForReason({ code, severity: 'unmanaged', detail }, { ...stub, ...over }).restore;

const ladder = (code: string) => deriveCauseLadder([code])?.root.action ?? '';

const refusal = (code: string) =>
  describeAckRefusal(new McpToolError('x', { code: 'TOOL_ERROR', payload: { minimal_fix_hint: `(${code}: x)` } }))?.text ?? '';

const REASON_CODES: Record<ManagementReasonCode, true> = {
  SESSION_RECOVERY: true,
  SESSION_PAUSED: true,
  SESSION_STOPPED: true,
  SESSION_BLOCKED_APPROVAL: true,
  SESSION_FAULTED: true,
  SESSION_STATE_UNRECOGNISED: true,
  LIVE_POLICY_OFF: true,
  SEND_SWITCH_OFF: true,
  ADMISSION_PAUSED: true,
  EMERGENCY_LATCHED: true,
  LIVE_GRANT_INACTIVE: true,
  EXIT_ORDERS_BLOCKED: true,
  UNRESOLVED_ORDER: true,
  OPEN_ORDER_LIMIT: true,
  INTERVAL_ORDER_LIMIT: true,
  BALANCE_NOT_FRESH: true,
  FEED_NOT_FRESH: true,
  ADMISSION_UNRECOGNISED: true,
  CANDLE_STALE: true,
  NO_FINALIZED_CANDLE: true,
  POSITION_UNKNOWN: true,
  VIEW_STALE: true,
  STOP_LOSS_NOT_ARMED: true,
};

/** One entry: a sentence and what it is pinned to. The key names its source and the code. */
const ROWS: Array<{ key: string; text: string; pin: Pin }> = [
  // ---- cause ladder (causes.ts) ----
  { key: 'ladder:EMERGENCY_STOP_LATCHED', text: ladder('EMERGENCY_STOP_LATCHED'), pin: { kind: 'none' } },
  { key: 'ladder:TRANSMISSION_BLOCKED', text: ladder('TRANSMISSION_BLOCKED'), pin: { kind: 'none' } },
  { key: 'ladder:LIVE_TRADING_DISABLED', text: ladder('LIVE_TRADING_DISABLED'), pin: { kind: 'cannot' } },
  {
    key: 'ladder:ORDER_ADMISSION_BLOCKED',
    text: ladder('ORDER_ADMISSION_BLOCKED'),
    pin: { kind: 'operator', actions: ['resume_control'] },
  },
  {
    key: 'ladder:TRADING_CONTROL_PAUSED',
    text: ladder('TRADING_CONTROL_PAUSED'),
    pin: { kind: 'operator', actions: ['resume_control'] },
  },
  {
    key: 'ladder:LIVE_GRANT_INACTIVE',
    text: ladder('LIVE_GRANT_INACTIVE'),
    pin: { kind: 'operator', actions: ['resume_control'] },
  },
  { key: 'ladder:EFFECT_AUTHORIZATION_BLOCKED', text: ladder('EFFECT_AUTHORIZATION_BLOCKED'), pin: { kind: 'none' } },
  {
    key: 'ladder:LIVE_ACCOUNT_FLOW_UNRECONCILED',
    text: ladder('LIVE_ACCOUNT_FLOW_UNRECONCILED'),
    pin: { kind: 'operator', actions: ['acknowledge_flow'] },
  },
  {
    key: 'ladder:RECOVERY:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
    text: ladder('RECOVERY:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION'),
    pin: { kind: 'operator', actions: ['acknowledge_flow'] },
  },
  { key: 'ladder:RECONCILIATION_REQUIRED', text: ladder('RECONCILIATION_REQUIRED'), pin: { kind: 'wait' } },
  {
    key: 'ladder:UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED',
    text: ladder('UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED'),
    pin: { kind: 'wait' },
  },
  { key: 'ladder:PRIVATE_ACCOUNT_RECOVERY_REQUIRED', text: ladder('PRIVATE_ACCOUNT_RECOVERY_REQUIRED'), pin: { kind: 'wait' } },
  { key: 'ladder:BALANCE_SNAPSHOT_NOT_FRESH:Stale', text: ladder('BALANCE_SNAPSHOT_NOT_FRESH:Stale'), pin: { kind: 'wait' } },
  { key: 'ladder:FINALIZED_FEED_NOT_FRESH:Stale', text: ladder('FINALIZED_FEED_NOT_FRESH:Stale'), pin: { kind: 'wait' } },
  { key: 'ladder:DATA_NOT_READY', text: ladder('DATA_NOT_READY'), pin: { kind: 'wait' } },
  { key: 'ladder:LOSS_REFERENCE_UNAVAILABLE', text: ladder('LOSS_REFERENCE_UNAVAILABLE'), pin: { kind: 'none' } },
  { key: 'ladder:LOSS_LIMIT_REACHED', text: ladder('LOSS_LIMIT_REACHED'), pin: { kind: 'none' } },
  { key: 'ladder:SESSION_NOT_RUNNING', text: ladder('SESSION_NOT_RUNNING'), pin: { kind: 'none' } },
  { key: 'ladder:MARKET_CONDITION_UNMET', text: ladder('MARKET_CONDITION_UNMET'), pin: { kind: 'none' } },
  // A code this build cannot name gets no remedy except to look at the server log.
  { key: 'ladder:SOMETHING_NEW_FROM_RUST', text: ladder('SOMETHING_NEW_FROM_RUST'), pin: { kind: 'none' } },

  // ---- recovery reasons (recoveryRestore) ----
  ...[
    'MISSING_FINALIZED_CANDLE_GAP',
    'FIRST_POST_START_CANDLE_MISSING',
    'CANDLE_BACKLOG_EXCEEDS_FEED_PAGE',
    'PROVIDER_ABSENCE_PROOF_CONTRADICTED',
    'PROVIDER_ABSENCE_EVIDENCE_CORRUPT',
    'PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT',
    'PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED',
    'PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT',
  ].map((code) => ({
    key: `recovery:${code}`,
    text: recoveryRestore(code),
    pin: { kind: 'operator', actions: ['new_session'] } as Pin,
  })),
  { key: 'recovery:AWAITING_PROVIDER_ABSENCE_CONFIRMATION', text: recoveryRestore('AWAITING_PROVIDER_ABSENCE_CONFIRMATION'), pin: { kind: 'wait' } },
  {
    key: 'recovery:PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
    text: recoveryRestore('PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK'),
    pin: { kind: 'wait' },
  },
  { key: 'recovery:ORDER_READBACK_REQUIRED', text: recoveryRestore('ORDER_READBACK_REQUIRED'), pin: { kind: 'wait' } },
  {
    key: 'recovery:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
    text: recoveryRestore('LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION'),
    pin: { kind: 'operator', actions: ['acknowledge_flow'] },
  },
  { key: 'recovery:LIVE_TRADING_DISABLED', text: recoveryRestore('LIVE_TRADING_DISABLED'), pin: { kind: 'cannot' } },
  {
    key: 'recovery:LIVE_GRANT_INACTIVE',
    text: recoveryRestore('LIVE_GRANT_INACTIVE'),
    pin: { kind: 'operator', actions: ['new_session'] },
  },
  { key: 'recovery:SOMETHING_NEW', text: recoveryRestore('SOMETHING_NEW'), pin: { kind: 'none' } },
  { key: 'recovery:(none recorded)', text: recoveryRestore(null), pin: { kind: 'none' } },

  // ---- position-management reasons (positionManagement.ts) ----
  { key: 'position:SESSION_RECOVERY', text: restoreOf('SESSION_RECOVERY', { recoveryReason: 'ORDER_READBACK_REQUIRED' }), pin: { kind: 'wait' } },
  {
    key: 'position:SESSION_PAUSED(can_resume)',
    text: restoreOf('SESSION_PAUSED', { canResume: true }),
    pin: { kind: 'operator', actions: ['resume_session'] },
  },
  {
    key: 'position:SESSION_PAUSED(cannot_resume)',
    text: restoreOf('SESSION_PAUSED', { canResume: false }),
    // Resume after the blockers clear, or a new session: both are steps the server accepts.
    pin: { kind: 'operator', actions: ['new_session', 'resume_session'] },
  },
  {
    key: 'position:SESSION_STOPPED',
    text: restoreOf('SESSION_STOPPED'),
    pin: { kind: 'operator', actions: ['new_session'] },
  },
  {
    key: 'position:SESSION_BLOCKED_APPROVAL',
    text: restoreOf('SESSION_BLOCKED_APPROVAL'),
    pin: { kind: 'operator', actions: ['new_session'] },
  },
  {
    key: 'position:SESSION_FAULTED',
    text: restoreOf('SESSION_FAULTED'),
    pin: { kind: 'operator', actions: ['new_session'] },
  },
  { key: 'position:SESSION_STATE_UNRECOGNISED', text: restoreOf('SESSION_STATE_UNRECOGNISED'), pin: { kind: 'none' } },
  { key: 'position:LIVE_POLICY_OFF', text: restoreOf('LIVE_POLICY_OFF'), pin: { kind: 'cannot' } },
  {
    key: 'position:SEND_SWITCH_OFF',
    text: restoreOf('SEND_SWITCH_OFF'),
    pin: { kind: 'operator', actions: ['send_switch_on'] },
  },
  {
    key: 'position:ADMISSION_PAUSED',
    text: restoreOf('ADMISSION_PAUSED'),
    pin: { kind: 'operator', actions: ['resume_control'] },
  },
  { key: 'position:EMERGENCY_LATCHED', text: restoreOf('EMERGENCY_LATCHED'), pin: { kind: 'cannot' } },
  {
    key: 'position:LIVE_GRANT_INACTIVE',
    text: restoreOf('LIVE_GRANT_INACTIVE'),
    pin: { kind: 'operator', actions: ['resume_control'] },
  },
  { key: 'position:EXIT_ORDERS_BLOCKED', text: restoreOf('EXIT_ORDERS_BLOCKED'), pin: { kind: 'none' } },
  { key: 'position:UNRESOLVED_ORDER', text: restoreOf('UNRESOLVED_ORDER'), pin: { kind: 'wait' } },
  { key: 'position:OPEN_ORDER_LIMIT', text: restoreOf('OPEN_ORDER_LIMIT'), pin: { kind: 'wait' } },
  { key: 'position:INTERVAL_ORDER_LIMIT', text: restoreOf('INTERVAL_ORDER_LIMIT'), pin: { kind: 'wait' } },
  { key: 'position:BALANCE_NOT_FRESH', text: restoreOf('BALANCE_NOT_FRESH'), pin: { kind: 'wait' } },
  { key: 'position:FEED_NOT_FRESH', text: restoreOf('FEED_NOT_FRESH'), pin: { kind: 'wait' } },
  { key: 'position:ADMISSION_UNRECOGNISED', text: restoreOf('ADMISSION_UNRECOGNISED'), pin: { kind: 'none' } },
  { key: 'position:CANDLE_STALE', text: restoreOf('CANDLE_STALE'), pin: { kind: 'none' } },
  { key: 'position:NO_FINALIZED_CANDLE', text: restoreOf('NO_FINALIZED_CANDLE'), pin: { kind: 'none' } },
  { key: 'position:POSITION_UNKNOWN', text: restoreOf('POSITION_UNKNOWN'), pin: { kind: 'none' } },
  { key: 'position:VIEW_STALE', text: restoreOf('VIEW_STALE'), pin: { kind: 'refresh' } },
  { key: 'position:STOP_LOSS_NOT_ARMED', text: restoreOf('STOP_LOSS_NOT_ARMED'), pin: { kind: 'none' } },

  // ---- held position while the session is not evaluated (banner) ----
  {
    key: 'banner:PAUSED(can_resume)',
    text: unevaluatedHeldCopy({ ...stub, sessionState: 'PAUSED', canResume: true }) ?? '',
    pin: { kind: 'operator', actions: ['resume_session', 'manual_position'] },
  },
  {
    key: 'banner:PAUSED(cannot_resume)',
    text: unevaluatedHeldCopy({ ...stub, sessionState: 'PAUSED', canResume: false }) ?? '',
    pin: { kind: 'operator', actions: ['manual_position'] },
  },
  {
    key: 'banner:NEEDS_RECONCILIATION',
    text: unevaluatedHeldCopy({ ...stub, sessionState: 'NEEDS_RECONCILIATION' }) ?? '',
    pin: { kind: 'operator', actions: ['manual_position'] },
  },

  // ---- account-flow acknowledgement (accountFlowAck.ts) ----
  { key: 'ack-refusal:ACCOUNT_FLOW_DELTA_MISMATCH', text: refusal('ACCOUNT_FLOW_DELTA_MISMATCH'), pin: { kind: 'refresh' } },
  { key: 'ack-refusal:NO_KRW_DIFFERENCE', text: refusal('NO_KRW_DIFFERENCE'), pin: { kind: 'none' } },
  { key: 'ack-refusal:NON_KRW_CURRENCY_DIFFERS', text: refusal('NON_KRW_CURRENCY_DIFFERS'), pin: { kind: 'none' } },
  { key: 'ack-refusal:OPEN_OR_RESERVED_ORDERS', text: refusal('OPEN_OR_RESERVED_ORDERS'), pin: { kind: 'wait' } },
  { key: 'ack-refusal:EMERGENCY_LATCHED', text: refusal('EMERGENCY_LATCHED'), pin: { kind: 'cannot' } },
  { key: 'ack-refusal:LIVE_TRADING_DISABLED', text: refusal('LIVE_TRADING_DISABLED'), pin: { kind: 'cannot' } },
  { key: 'ack-refusal:LIVE_ACTIVATION_REFERENCE_MISSING', text: refusal('LIVE_ACTIVATION_REFERENCE_MISSING'), pin: { kind: 'none' } },
  { key: 'ack-refusal:LIVE_ACTIVATION_REFERENCE_MARKS_PENDING', text: refusal('LIVE_ACTIVATION_REFERENCE_MARKS_PENDING'), pin: { kind: 'wait' } },
  ...[
    ['NON_KRW_CURRENCY_DIFFERS', 'none'],
    ['NO_KRW_DIFFERENCE', 'none'],
    ['OPEN_OR_RESERVED_ORDERS', 'wait'],
    ['EMERGENCY_LATCHED', 'cannot'],
    ['ACTIVATION_REFERENCE_NOT_VERIFIED', 'none'],
  ].map(([code, kind]) => ({
    key: `ack-blocked:${code}`,
    text: describeBlockedReasons([code!])[0]!.text,
    pin: { kind } as Pin,
  })),
];

describe('server code to next step: what each remedy may name', () => {
  it('has a pin for every sentence and a sentence for every pin', () => {
    const keys = ROWS.map((row) => row.key);
    expect(new Set(keys).size).toBe(keys.length);
    for (const key of Object.keys(REASON_CODES)) {
      expect(keys.some((candidate) => candidate.startsWith(`position:${key}`))).toBe(true);
    }
    // A code with no step named has an empty sentence; any other kind must say something.
    for (const row of ROWS) if (row.pin.kind !== 'none') expect(row.text, row.key).not.toBe('');
  });

  it.each(ROWS.map((row) => [row.key, row] as const))('%s names exactly the pinned steps', (_key, row) => {
    const actions = detectedActions(row.text);
    expect(actions.sort(), row.key).toEqual([...(row.pin.actions ?? [])].sort());
    // Nothing the app cannot do is ever offered.
    expect(actions).not.toContain('clear_latch');
    // No other imperative sneaks in beside the pinned ones.
    const rest = row.text.replace(SAFE_IMPERATIVE, '');
    expect(/(켜|해제|인정|시작|허용|중지|재개)(하)?세요/.test(rest) && row.pin.kind !== 'operator', row.key).toBe(false);
    switch (row.pin.kind) {
      case 'none':
        break;
      case 'wait':
        expect(row.text, row.key).toMatch(WAIT);
        break;
      case 'refresh':
        expect(row.text, row.key).toMatch(REFRESH);
        break;
      case 'cannot':
        expect(row.text, row.key).toMatch(CANNOT);
        break;
      case 'operator':
        expect(actions.length, row.key).toBeGreaterThan(0);
        break;
    }
  });

  it('never tells the operator to turn the send switch on for the server start-up policy', () => {
    for (const text of [
      ladder('LIVE_TRADING_DISABLED'),
      restoreOf('LIVE_POLICY_OFF'),
      refusal('LIVE_TRADING_DISABLED'),
      recoveryRestore('LIVE_TRADING_DISABLED'),
      knownBlockCodeLabel('LIVE_TRADING_DISABLED') ?? '',
    ]) {
      expect(text).not.toMatch(/켜세요|켠 뒤|전송을 켜/);
    }
  });

  it('keeps labels free of any remedy', () => {
    for (const code of [
      'EMERGENCY_STOP_LATCHED',
      'LIVE_TRADING_DISABLED',
      'TRANSMISSION_BLOCKED',
      'LIVE_GRANT_INACTIVE',
      'EFFECT_AUTHORIZATION_BLOCKED',
      'ORDER_ADMISSION_BLOCKED',
      'PRIVATE_ACCOUNT_RECOVERY_REQUIRED',
      'RECONCILIATION_REQUIRED',
    ]) {
      const label = knownBlockCodeLabel(code) ?? '';
      expect(label, code).not.toBe('');
      expect(detectedActions(label), code).toEqual([]);
      expect(label, code).not.toMatch(/세요/);
    }
  });
});
