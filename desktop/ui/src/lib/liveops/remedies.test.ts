import { describe, expect, it } from 'vitest';
import { McpToolError } from '@/lib/api';
import {
  ACK_REFUSAL_REMEDIES,
  BLOCKED_REASON_CODES,
  describeAckRefusal,
  describeBlockedReasons,
} from '@/lib/liveops/accountFlowAck';
import { CAUSE_RULE_EXAMPLES, causeRemedyOf, deriveCauseLadder } from '@/lib/liveops/causes';
import { knownBlockCodeLabel } from '@/lib/liveops/labels';
import {
  KNOWN_RECOVERY_HEADS,
  copyForReason,
  recoveryRemedy,
  unevaluatedHeldRemedy,
  type ManagementReasonCode,
  type PositionManagement,
} from '@/lib/liveops/positionManagement';
import { isMarketAffecting, renderRemedy, renderRemedyShort, type Remedy, type RemedyKind } from '@/lib/liveops/remedy';
import { CONTROL_DENIAL_REMEDIES } from '@/lib/liveops/tradingControl';
import { unevaluatedHeldCopy } from '@/workspaces/liveops/PositionManagementBanner';

/**
 * Every sentence that maps a server code to a next step carries a typed remedy kind, and its text
 * is rendered from that kind plus a description. The tables below are the one place a kind is
 * assigned to a code. The backend was read for each code (the emitter, and what actually clears
 * it). The tests fail when:
 *   - a code's kind changes (a relabel attaching a step to a code, or dropping one),
 *   - a code the source lists is missing from its table (so a new code cannot ship unpinned),
 *   - a step affecting the session, trading control or the position appears outside a table,
 *   - a text is not exactly what its remedy renders to,
 *   - a text promises something the backend does not do (clearing the emergency latch, a session
 *     that returns by itself after a restart, an MCP-only resume).
 */

const GAP_HEADS = [
  'MISSING_FINALIZED_CANDLE_GAP',
  'FIRST_POST_START_CANDLE_MISSING',
  'CANDLE_BACKLOG_EXCEEDS_FEED_PAGE',
  'PROVIDER_ABSENCE_PROOF_CONTRADICTED',
  'PROVIDER_ABSENCE_EVIDENCE_CORRUPT',
  'PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT',
  'PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED',
  'PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT',
  'SOURCE_COVERAGE_GAP',
] as const;

/** Cause ladder: raw block code to kind. */
const LADDER: Record<string, RemedyKind> = {
  EMERGENCY_STOP_LATCHED: 'exchange-manual',
  TRANSMISSION_BLOCKED: 'none',
  LIVE_TRADING_DISABLED: 'operator:server-setting',
  TRADING_CONTROL_PAUSED: 'operator:resume-trading-control',
  ORDER_ADMISSION_BLOCKED: 'operator:resume-trading-control',
  LIVE_GRANT_INACTIVE: 'operator:resume-trading-control',
  EFFECT_AUTHORIZATION_BLOCKED: 'none',
  LIVE_ACCOUNT_FLOW_UNRECONCILED: 'operator:acknowledge-flow',
  'RECOVERY:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION': 'operator:acknowledge-flow',
  'RECOVERY:PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK': 'operator:resume-trading-control',
  'RECOVERY:ORDER_READBACK_REQUIRED': 'wait-server',
  RECONCILIATION_REQUIRED: 'wait-server',
  UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED: 'wait-server',
  PRIVATE_ACCOUNT_RECOVERY_REQUIRED: 'wait-server',
  'BALANCE_SNAPSHOT_NOT_FRESH:Stale': 'wait-server',
  'FINALIZED_FEED_NOT_FRESH:Stale': 'wait-server',
  LIVE_ACTIVATION_FEED_NOT_FRESH: 'wait-server',
  DATA_NOT_READY: 'wait-server',
  DATA_BLOCKED_OR_STALE: 'wait-server',
  ...Object.fromEntries(GAP_HEADS.map((head) => [`RECOVERY:${head}`, 'operator:new-session' as RemedyKind])),
  'RECOVERY:AWAITING_PROVIDER_ABSENCE_CONFIRMATION': 'wait-server',
  'RECOVERY:LIVE_TRADING_DISABLED': 'operator:server-setting',
  'RECOVERY:LIVE_GRANT_INACTIVE': 'operator:new-session',
  'RECOVERY:SOMETHING_NEW': 'none',
  LOSS_REFERENCE_UNAVAILABLE: 'none',
  LOSS_LIMIT_REACHED: 'none',
  DAILY_NOTIONAL_LIMIT_REACHED: 'none',
  ASSET_EXPOSURE_LIMIT_REACHED: 'none',
  ASSET_EXPOSURE_UNKNOWN: 'none',
  OPEN_ORDER_LIMIT_REACHED: 'none',
  INTERVAL_ORDER_LIMIT_REACHED: 'none',
  STRATEGY_LOSS_LIMIT_REACHED: 'none',
  CAPITAL_ALLOCATION_REQUIRED: 'none',
  LIVE_ENTRY_EXIT_GUARANTEE_MISSING: 'none',
  CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK: 'none',
  SESSION_NOT_RUNNING: 'none',
  EXECUTION_NOT_RUNNING: 'none',
  MARKET_CONDITION_UNMET: 'none',
  ENTRY_EVIDENCE_UNAVAILABLE: 'none',
  NO_RECORDED_ENTRY_REQUEST: 'none',
};

/** Denials of the trading-control permit itself (`TradingControlDeniedCode`): kind per code. */
const CONTROL_DENIALS: Record<string, RemedyKind> = {
  LIVE_TRADING_DISABLED: 'operator:server-setting',
  APPROVAL_REQUIRED: 'none',
  INVALID_STATE: 'refresh',
};

/**
 * Codes the Rust block and recovery enums carry (`EntryBlockCategory` in decision.rs,
 * `AdmissionDeferredReason` in decision_preparation.rs, `TradingControlDeniedCode` in
 * upbit/control.rs) that no rule above names. None of them has a step: the raw code is shown.
 */
const RUST_CODES_WITHOUT_STEP = [
  'POLICY_ENTRY_LIMIT_EXHAUSTED',
  'ADMISSION_BLOCKED',
  'INSUFFICIENT_RISK_BUDGET',
  'APPROVAL_REQUIRED',
  'INVALID_STATE',
  'SOMETHING_NEW_FROM_RUST',
] as const;

/** Position-management reasons: `restore` is rendered from the remedy of each row. */
interface ReasonRow {
  key: string;
  code: ManagementReasonCode;
  over?: Partial<PositionManagement>;
  detail?: string | null;
  kind: RemedyKind;
}

const REASON_ROWS: ReasonRow[] = [
  { key: 'SESSION_RECOVERY(restart)', code: 'SESSION_RECOVERY', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' }, kind: 'operator:resume-trading-control' },
  { key: 'SESSION_RECOVERY(readback)', code: 'SESSION_RECOVERY', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: 'ORDER_READBACK_REQUIRED' }, kind: 'wait-server' },
  { key: 'SESSION_RECOVERY(flow)', code: 'SESSION_RECOVERY', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' }, kind: 'operator:acknowledge-flow' },
  { key: 'SESSION_RECOVERY(gap)', code: 'SESSION_RECOVERY', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: 'MISSING_FINALIZED_CANDLE_GAP' }, kind: 'operator:new-session' },
  { key: 'SESSION_RECOVERY(none recorded)', code: 'SESSION_RECOVERY', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: null }, kind: 'none' },
  { key: 'SESSION_PAUSED(can_resume)', code: 'SESSION_PAUSED', over: { sessionState: 'PAUSED', canResume: true }, kind: 'operator:resume-session' },
  { key: 'SESSION_PAUSED(cannot_resume)', code: 'SESSION_PAUSED', over: { sessionState: 'PAUSED', canResume: false }, kind: 'operator:resume-session' },
  { key: 'SESSION_PAUSED(restart reason)', code: 'SESSION_PAUSED', over: { sessionState: 'PAUSED', recoveryReason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' }, kind: 'operator:resume-session' },
  { key: 'SESSION_PAUSED(flow reason)', code: 'SESSION_PAUSED', over: { sessionState: 'PAUSED', recoveryReason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' }, kind: 'operator:acknowledge-flow' },
  { key: 'SESSION_STOPPED', code: 'SESSION_STOPPED', kind: 'operator:new-session' },
  { key: 'SESSION_BLOCKED_APPROVAL', code: 'SESSION_BLOCKED_APPROVAL', kind: 'operator:new-session' },
  { key: 'SESSION_FAULTED', code: 'SESSION_FAULTED', kind: 'operator:new-session' },
  { key: 'SESSION_STATE_UNRECOGNISED', code: 'SESSION_STATE_UNRECOGNISED', kind: 'none' },
  { key: 'LIVE_POLICY_OFF', code: 'LIVE_POLICY_OFF', kind: 'operator:server-setting' },
  { key: 'SEND_SWITCH_OFF', code: 'SEND_SWITCH_OFF', kind: 'none' },
  { key: 'SEND_SWITCH_UNKNOWN', code: 'SEND_SWITCH_UNKNOWN', kind: 'refresh' },
  { key: 'ADMISSION_UNKNOWN', code: 'ADMISSION_UNKNOWN', kind: 'refresh' },
  { key: 'ADMISSION_PAUSED', code: 'ADMISSION_PAUSED', kind: 'operator:resume-trading-control' },
  { key: 'EMERGENCY_LATCHED', code: 'EMERGENCY_LATCHED', kind: 'exchange-manual' },
  { key: 'LIVE_GRANT_INACTIVE', code: 'LIVE_GRANT_INACTIVE', kind: 'operator:resume-trading-control' },
  { key: 'EXIT_ORDERS_BLOCKED', code: 'EXIT_ORDERS_BLOCKED', kind: 'none' },
  { key: 'UNRESOLVED_ORDER', code: 'UNRESOLVED_ORDER', kind: 'wait-server' },
  { key: 'OPEN_ORDER_LIMIT', code: 'OPEN_ORDER_LIMIT', kind: 'wait-server' },
  { key: 'INTERVAL_ORDER_LIMIT', code: 'INTERVAL_ORDER_LIMIT', kind: 'wait-server' },
  { key: 'BALANCE_NOT_FRESH', code: 'BALANCE_NOT_FRESH', kind: 'wait-server' },
  { key: 'FEED_NOT_FRESH', code: 'FEED_NOT_FRESH', kind: 'wait-server' },
  { key: 'ADMISSION_UNRECOGNISED', code: 'ADMISSION_UNRECOGNISED', kind: 'none' },
  { key: 'CANDLE_STALE', code: 'CANDLE_STALE', kind: 'none' },
  { key: 'NO_FINALIZED_CANDLE', code: 'NO_FINALIZED_CANDLE', kind: 'none' },
  { key: 'POSITION_UNKNOWN', code: 'POSITION_UNKNOWN', kind: 'none' },
  { key: 'VIEW_STALE', code: 'VIEW_STALE', kind: 'refresh' },
  { key: 'STOP_LOSS_NOT_ARMED', code: 'STOP_LOSS_NOT_ARMED', kind: 'none' },
];

/** Every reason code needs a row; `Record` makes a new code a type error here. */
const REASON_CODES: Record<ManagementReasonCode, true> = {
  SESSION_RECOVERY: true,
  SESSION_PAUSED: true,
  SESSION_STOPPED: true,
  SESSION_BLOCKED_APPROVAL: true,
  SESSION_FAULTED: true,
  SESSION_STATE_UNRECOGNISED: true,
  LIVE_POLICY_OFF: true,
  SEND_SWITCH_OFF: true,
  SEND_SWITCH_UNKNOWN: true,
  ADMISSION_UNKNOWN: true,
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

/** Recovery reason heads: kind for a session that is NEEDS_RECONCILIATION (the default). */
const RECOVERY: Record<string, RemedyKind> = {
  ...Object.fromEntries(GAP_HEADS.map((head) => [head, 'operator:new-session' as RemedyKind])),
  AWAITING_PROVIDER_ABSENCE_CONFIRMATION: 'wait-server',
  PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK: 'operator:resume-trading-control',
  ORDER_READBACK_REQUIRED: 'wait-server',
  LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION: 'operator:acknowledge-flow',
  LIVE_TRADING_DISABLED: 'operator:server-setting',
  LIVE_GRANT_INACTIVE: 'operator:new-session',
};

/** A held position whose session is not evaluated: the step for each state and reason. */
const UNEVALUATED: Array<{ key: string; over: Partial<PositionManagement>; kind: RemedyKind | null }> = [
  { key: 'PAUSED(can_resume)', over: { sessionState: 'PAUSED', canResume: true }, kind: 'operator:resume-session' },
  { key: 'PAUSED(cannot_resume)', over: { sessionState: 'PAUSED', canResume: false }, kind: 'exchange-manual' },
  { key: 'PAUSED(restart reason)', over: { sessionState: 'PAUSED', recoveryReason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' }, kind: 'operator:resume-session' },
  { key: 'NEEDS_RECONCILIATION(restart)', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK' }, kind: 'operator:resume-trading-control' },
  { key: 'NEEDS_RECONCILIATION(readback)', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: 'ORDER_READBACK_REQUIRED' }, kind: 'wait-server' },
  { key: 'NEEDS_RECONCILIATION(flow)', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION' }, kind: 'operator:acknowledge-flow' },
  { key: 'NEEDS_RECONCILIATION(gap)', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: 'MISSING_FINALIZED_CANDLE_GAP' }, kind: 'operator:new-session' },
  { key: 'NEEDS_RECONCILIATION(none recorded)', over: { sessionState: 'NEEDS_RECONCILIATION', recoveryReason: null }, kind: 'none' },
  { key: 'RUNNING', over: { sessionState: 'RUNNING' }, kind: null },
];

/** Acknowledgement refusals and the projection's blocked reasons. */
const ACK_REFUSALS: Record<string, RemedyKind> = {
  ACCOUNT_FLOW_DELTA_MISMATCH: 'refresh',
  NO_KRW_DIFFERENCE: 'none',
  NON_KRW_CURRENCY_DIFFERS: 'refresh',
  NON_KRW_POSITION_SHORTFALL: 'operator:release-position',
  ASSET_MARK_UNAVAILABLE: 'refresh',
  OPEN_OR_RESERVED_ORDERS: 'wait-server',
  EMERGENCY_LATCHED: 'exchange-manual',
  LIVE_TRADING_DISABLED: 'operator:server-setting',
  LIVE_ACTIVATION_REFERENCE_MISSING: 'wait-server',
  LIVE_ACTIVATION_REFERENCE_MARKS_PENDING: 'wait-server',
};

const ACK_BLOCKED: Record<string, RemedyKind> = {
  NON_KRW_CURRENCY_DIFFERS: 'refresh',
  NON_KRW_POSITION_SHORTFALL: 'operator:release-position',
  ASSET_MARK_UNAVAILABLE: 'refresh',
  NO_KRW_DIFFERENCE: 'none',
  OPEN_OR_RESERVED_ORDERS: 'wait-server',
  EMERGENCY_LATCHED: 'exchange-manual',
  ACTIVATION_REFERENCE_NOT_VERIFIED: 'wait-server',
};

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
  protectiveStop: false,
} as PositionManagement;

const reasonCopy = (row: ReasonRow) =>
  copyForReason({ code: row.code, severity: 'unmanaged', detail: row.detail ?? null }, { ...stub, ...row.over });

const refusalOf = (code: string) =>
  describeAckRefusal(new McpToolError('x', { code: 'TOOL_ERROR', payload: { minimal_fix_hint: `(${code}: x)` } }));

/** Every (source, code, text, remedy) the screens can print, gathered from the source registries. */
interface Printed {
  key: string;
  text: string;
  remedy: Remedy;
}

function collectPrinted(): Printed[] {
  const printed: Printed[] = [];
  for (const code of [...Object.keys(LADDER), ...RUST_CODES_WITHOUT_STEP]) {
    const root = deriveCauseLadder([code])!.root;
    printed.push({ key: `ladder:${code}`, text: root.action ?? '', remedy: root.remedy });
  }
  for (const row of REASON_ROWS) {
    const copy = reasonCopy(row);
    printed.push({ key: `reason:${row.key}`, text: copy.restore, remedy: copy.remedy });
  }
  for (const row of UNEVALUATED) {
    const step = unevaluatedHeldRemedy({ ...stub, ...row.over });
    if (step) printed.push({ key: `unevaluated:${row.key}`, text: unevaluatedHeldCopy({ ...stub, ...row.over }) ?? '', remedy: step });
  }
  for (const entry of ACK_REFUSAL_REMEDIES) {
    printed.push({ key: `ack-refusal:${entry.code}`, text: refusalOf(entry.code)?.text ?? '', remedy: entry.remedy });
  }
  for (const code of BLOCKED_REASON_CODES) {
    const reason = describeBlockedReasons([code])[0]!;
    printed.push({ key: `ack-blocked:${code}`, text: reason.text, remedy: reason.remedy });
  }
  for (const entry of CONTROL_DENIAL_REMEDIES) {
    printed.push({ key: `control-denial:${entry.code}`, text: renderRemedy(entry.remedy) ?? '', remedy: entry.remedy });
  }
  return printed;
}

describe('server code to next step: the typed remedy kind per code', () => {
  it.each(Object.entries(LADDER))('ladder %s -> %s', (code, kind) => {
    const root = deriveCauseLadder([code])!.root;
    expect(root.remedy.kind).toBe(kind);
    expect(causeRemedyOf(code).kind).toBe(kind);
    expect(root.action).toBe(renderRemedy(root.remedy));
  });

  it.each([...RUST_CODES_WITHOUT_STEP])('Rust-only code %s has no step and is shown raw', (code) => {
    const root = deriveCauseLadder([code])!.root;
    expect(root.remedy.kind).toBe('none');
    // Not named by this build (or named without a rule): the raw code is what the row shows.
    if (knownBlockCodeLabel(code) === null) {
      expect(root.known).toBe(false);
      expect(root.label).toBe(code);
    }
  });

  it.each(REASON_ROWS.map((row) => [row.key, row] as const))('reason %s', (_key, row) => {
    const copy = reasonCopy(row);
    expect(copy.remedy.kind).toBe(row.kind);
    expect(copy.restore).toBe(renderRemedy(copy.remedy) ?? '');
  });

  it.each(Object.entries(RECOVERY))('recovery %s -> %s', (head, kind) => {
    expect(recoveryRemedy(head).kind).toBe(kind);
    // A `:detail` suffix maps by its head.
    expect(recoveryRemedy(`${head}:detail`).kind).toBe(kind);
  });

  it('keeps a user pause or stop after a restart as a session step, not a wait', () => {
    const head = 'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK';
    expect(recoveryRemedy(head, { state: 'PAUSED' }).kind).toBe('operator:resume-session');
    expect(recoveryRemedy(head, { state: 'STOPPED' }).kind).toBe('operator:resume-session');
    expect(recoveryRemedy(head, { state: 'NEEDS_RECONCILIATION' }).kind).toBe('operator:resume-trading-control');
  });

  it('gives an unknown or unrecorded recovery reason no step', () => {
    expect(recoveryRemedy('SOMETHING_NEW').kind).toBe('none');
    expect(recoveryRemedy(null).kind).toBe('none');
  });

  it.each(UNEVALUATED.map((row) => [row.key, row] as const))('held position %s', (_key, row) => {
    const step = unevaluatedHeldRemedy({ ...stub, ...row.over });
    expect(step?.kind ?? null).toBe(row.kind);
  });

  it.each(Object.entries(ACK_REFUSALS))('acknowledge refusal %s -> %s', (code, kind) => {
    const refusal = refusalOf(code)!;
    expect(refusal.remedy.kind).toBe(kind);
    expect(refusal.text).toBe(renderRemedy(refusal.remedy));
  });

  it.each(Object.entries(ACK_BLOCKED))('acknowledge blocked reason %s -> %s', (code, kind) => {
    const reason = describeBlockedReasons([code])[0]!;
    expect(reason.remedy.kind).toBe(kind);
    expect(reason.text).toBe(renderRemedy(reason.remedy));
  });

  it.each(Object.entries(CONTROL_DENIALS))('trading-control denial %s -> %s', (code, kind) => {
    const entry = CONTROL_DENIAL_REMEDIES.find((candidate) => candidate.code === code)!;
    expect(entry.remedy.kind).toBe(kind);
  });

  it('names the "거래 제어" block, not a missing control, wherever a step is to start or resume trading control', () => {
    for (const code of ['TRADING_CONTROL_PAUSED', 'ORDER_ADMISSION_BLOCKED', 'LIVE_GRANT_INACTIVE']) {
      const text = deriveCauseLadder([code])!.root.action ?? '';
      expect(text, code).toContain('"거래 제어" 블록');
      expect(text, code).not.toMatch(/조작이 없습니다|이 앱 화면에는/);
    }
  });

  it('shows an unknown blocked reason raw with no step', () => {
    const reason = describeBlockedReasons(['SOMETHING_NEW'])[0]!;
    expect(reason.code).toBe('SOMETHING_NEW');
    expect(reason.known).toBe(false);
    expect(reason.remedy.kind).toBe('none');
  });
});

describe('no step outside a table', () => {
  it('has a ladder row for every code a cause rule is exercised with, and an example for every rule', () => {
    for (const rule of CAUSE_RULE_EXAMPLES) {
      expect(rule.examples.length, rule.key).toBeGreaterThan(0);
      for (const code of rule.examples) {
        expect(Object.keys(LADDER), `${rule.key}: ${code}`).toContain(code);
      }
    }
  });

  it('has a reason row for every reason code', () => {
    for (const code of Object.keys(REASON_CODES)) {
      expect(REASON_ROWS.some((row) => row.code === code), code).toBe(true);
    }
  });

  it('has a recovery kind for every reason head the app explains', () => {
    for (const head of KNOWN_RECOVERY_HEADS) expect(Object.keys(RECOVERY), head).toContain(head);
  });

  it('has an acknowledge kind for every refusal and blocked reason the app recognises', () => {
    for (const entry of ACK_REFUSAL_REMEDIES) expect(Object.keys(ACK_REFUSALS), entry.code).toContain(entry.code);
    for (const code of BLOCKED_REASON_CODES) expect(Object.keys(ACK_BLOCKED), code).toContain(code);
  });

  it('never gives a market-affecting step to a code a rule does not name', () => {
    for (const code of ['SOMETHING_NEW_FROM_RUST', 'RECOVERY:SOMETHING_NEW', 'BASELINE:LIVE_PROVIDER_AS_OF_UNAVAILABLE']) {
      expect(isMarketAffecting(causeRemedyOf(code).kind), code).toBe(false);
    }
  });
});

describe('texts are rendered from the remedy and promise only what the backend does', () => {
  const printed = collectPrinted();

  it('renders every printed text from its remedy', () => {
    for (const row of printed) {
      // The held-position line is a headline: the kind's short phrase, with the full text below it.
      if (row.key.startsWith('unevaluated:')) expect(row.text, row.key).toContain(renderRemedyShort(row.remedy) ?? '포지션 보유 중');
      else expect(row.text, row.key).toBe(renderRemedy(row.remedy) ?? '');
    }
  });

  it('keeps imperatives about the market inside a market-affecting kind', () => {
    const IMPERATIVE = /(재개하십시오|시작하십시오|켜십시오|인정하십시오|해제하십시오|정리하십시오|청산하십시오|중지하십시오|취소하십시오)/;
    for (const row of printed) {
      if (isMarketAffecting(row.remedy.kind)) continue;
      expect(row.remedy.description ?? '', row.key).not.toMatch(IMPERATIVE);
    }
  });

  it('says where the emergency stop is cleared, and never tells the operator to clear it as a step', () => {
    for (const row of printed) {
      // A position record may be released; the emergency stop never is a step.
      expect(row.text.replaceAll('포지션 기록을 해제한 뒤', ''), row.key).not.toMatch(/해제하십시오|해제한 뒤|해제할 수 없습니다|풀리기 전/);
    }
    const latched = printed.filter((row) => /긴급 정지가 걸려|긴급 정지는/.test(row.text));
    expect(latched.length).toBeGreaterThan(0);
    for (const row of latched) expect(row.text, row.key).toMatch(/"긴급 정지" 창에서 사유를 적어 해제할 수 있/);
  });

  it('says plainly that no order, exits and stop-losses included, leaves while the latch is set', () => {
    for (const key of ['ladder:EMERGENCY_STOP_LATCHED', 'reason:EMERGENCY_LATCHED']) {
      const row = printed.find((candidate) => candidate.key === key)!;
      expect(row.text, key).toMatch(/청산·손절을 포함해 어떤 주문도 보내지 않습니다/);
      expect(row.remedy.kind, key).toBe('exchange-manual');
      expect(row.text, key).toMatch(/업비트에서 직접/);
    }
  });

  it('does not say a restarted session returns by itself, or that resuming control is MCP-only', () => {
    for (const row of printed) {
      expect(row.text, row.key).not.toMatch(/스스로|MCP trading_control로만|MCP trading_control의 재개로만/);
    }
  });

  it('names trading control as a condition of every restart recovery', () => {
    const restart = printed.filter((row) => /RESTART_REQUIRES|restart\)|restart reason/.test(row.key));
    expect(restart.length).toBeGreaterThan(0);
    for (const row of restart) {
      expect(renderRemedy(row.remedy) ?? '', row.key).toMatch(/거래 제어/);
      expect(row.remedy.kind, row.key).not.toBe('wait-server');
      expect(row.remedy.kind, row.key).not.toBe('none');
    }
  });

  it('says where the live execution policy lives, without telling the operator to turn it on', () => {
    const policy = printed.filter((row) => row.remedy.kind === 'operator:server-setting');
    expect(policy.length).toBeGreaterThan(0);
    for (const row of policy) {
      expect(row.text, row.key).toContain('--live-order-control');
      expect(row.text, row.key).toContain('Trading MCP 노출');
      expect(row.text, row.key).not.toMatch(/켜십시오|켠 뒤|전송을 켜|활성화하십시오/);
    }
    expect(knownBlockCodeLabel('LIVE_TRADING_DISABLED') ?? '').not.toMatch(/켜십시오|십시오/);
  });

  it('names the two steps of a position shortfall in order, and a missing coin price as a wait for the next candle', () => {
    for (const key of ['ack-blocked:NON_KRW_POSITION_SHORTFALL', 'ack-refusal:NON_KRW_POSITION_SHORTFALL']) {
      const row = printed.find((candidate) => candidate.key === key)!;
      expect(row.remedy.kind, key).toBe('operator:release-position');
      expect(row.text, key).toMatch(/먼저 종료한 뒤.*보유 기록을 해제/);
      expect(row.text, key).toMatch(/아무것도 팔지 않고/);
    }
    for (const key of ['ack-blocked:ASSET_MARK_UNAVAILABLE', 'ack-refusal:ASSET_MARK_UNAVAILABLE']) {
      const row = printed.find((candidate) => candidate.key === key)!;
      expect(row.text, key).toMatch(/확정 시세가 아직 없어/);
      expect(row.text, key).toMatch(/다음 확정 봉/);
    }
    for (const key of ['ladder:LIVE_ACCOUNT_FLOW_UNRECONCILED', 'reason:SESSION_RECOVERY(flow)']) {
      const row = printed.find((candidate) => candidate.key === key)!;
      expect(row.text, key).toMatch(/원화 또는 코인/);
    }
  });

  it('says a new session does not take over a position, and sends the coins to Upbit or the release first', () => {
    const fresh = printed.filter((row) => row.remedy.kind === 'operator:new-session');
    expect(fresh.length).toBeGreaterThan(0);
    for (const row of fresh) {
      const text = renderRemedy(row.remedy) ?? '';
      expect(text, row.key).toContain('이 세션이 산 코인이 남아 있으면 먼저 업비트에서 팔거나 데스크톱에서 포지션 기록을 해제한 뒤 새 세션을 시작하십시오');
      expect(text, row.key).toContain('새 세션은 기존 포지션을 이어받지 않습니다');
      expect(text, row.key).toContain('코인을 보유한 종료된 세션도 없을 때만');
      expect(text, row.key).not.toMatch(/이어받습니다|손절 설정으로/);
    }
    for (const key of ['reason:SESSION_BLOCKED_APPROVAL', 'reason:SESSION_FAULTED', 'ladder:RECOVERY:LIVE_GRANT_INACTIVE']) {
      const row = printed.find((candidate) => candidate.key === key)!;
      expect(row.text, key).toMatch(/거래 제어가 실행 중이고/);
    }
  });

  it('gives the activation-reference codes their true description', () => {
    for (const key of ['ack-refusal:LIVE_ACTIVATION_REFERENCE_MISSING', 'ack-blocked:ACTIVATION_REFERENCE_NOT_VERIFIED']) {
      const row = printed.find((candidate) => candidate.key === key)!;
      expect(row.remedy.kind, key).toBe('wait-server');
      expect(row.text, key).toMatch(/LIVE 계좌를 읽으면/);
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
      expect(label, code).not.toMatch(/세요|십시오/);
    }
  });
});
