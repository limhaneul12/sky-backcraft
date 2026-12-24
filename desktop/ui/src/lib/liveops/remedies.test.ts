import { describe, expect, it } from 'vitest';
import { McpToolError } from '@/lib/api';
import {
  ACK_REFUSAL_REMEDIES,
  BLOCKED_REASON_CODES,
  classifyAckFailure,
  describeBlockedReasons,
} from '@/lib/liveops/accountFlowAck';
import { CAUSE_RULE_EXAMPLES, deriveCauseLadder, describeOrderRefusal } from '@/lib/liveops/causes';
import { knownBlockCodeLabel } from '@/lib/liveops/labels';
import { recoveryRemedy } from '@/lib/liveops/positionManagement';
import { renderRemedy, type Remedy, type RemedyKind } from '@/lib/liveops/remedy';
import { CONTROL_DENIAL_REMEDIES } from '@/lib/liveops/tradingControl';

/**
 * Every sentence that maps a server code to a next step carries a typed remedy kind, and its text
 * is rendered from that kind plus a description. The tests fail when:
 *   - a text is not exactly what its remedy renders to,
 *   - a step affecting the session, trading control or the position is worded into a kind that
 *     names none,
 *   - a text promises something the backend does not do (clearing the emergency latch, a session
 *     that returns by itself after a restart, an MCP-only resume).
 */

/** Kinds that name a step affecting the session, trading control or the position. */
const MARKET_AFFECTING_KINDS: ReadonlySet<RemedyKind> = new Set<RemedyKind>([
  'operator:resume-session',
  'operator:resume-trading-control',
  'operator:acknowledge-flow',
  'operator:release-position',
  'operator:server-setting',
  'operator:new-session',
  'exchange-manual',
]);

/**
 * Codes the Rust block and recovery enums carry (`EntryBlockCategory` in decision.rs,
 * `AdmissionDeferredReason` in decision_preparation.rs, `TradingControlDeniedCode` in
 * upbit/control.rs) that no cause rule names. None of them has a step: the raw code is shown.
 */
const RUST_CODES_WITHOUT_STEP = [
  'POLICY_ENTRY_LIMIT_EXHAUSTED',
  'ADMISSION_BLOCKED',
  'INSUFFICIENT_RISK_BUDGET',
  'APPROVAL_REQUIRED',
  'INVALID_STATE',
  'SOMETHING_NEW_FROM_RUST',
] as const;

/* The one place a kind is pinned to a code: a relabel that attaches or drops a step fails here. */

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

/** Order-refusal reasons as the server stores them (entry_guard.rs, admission.rs, orders.rs). */
const ORDER_REFUSALS = [
  ...[
    'ORDERBOOK_SPREAD_EXCEEDED',
    'ORDERBOOK_SLIPPAGE_EXCEEDED',
    'ORDERBOOK_STALE',
    'ORDERBOOK_UNAVAILABLE',
    'ORDERBOOK_INVALID_OR_CROSSED',
    'INSUFFICIENT_ORDERBOOK_DEPTH',
    'EXIT_ESTIMATE_ORDERBOOK_SLIPPAGE_EXCEEDED',
    'MARKET_INVESTMENT_WARNING_ACTIVE',
    'MARKET_NOT_LISTED_IN_KRW_CATALOG',
    'MARKET_CATALOG_UNVERIFIED',
  ].map((code) => `${code}: detail`),
  'EXIT_ESTIMATE_VOLUME_OVERFLOW',
  'BLOCKED_EVIDENCE: finalized feed became stale before send',
  'LIVE_ORDER_SENDING_DISABLED',
];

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
  ...Object.fromEntries(ORDER_REFUSALS.map((reason) => [reason, 'none' as RemedyKind])),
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

/** Recovery reason heads, with no order-control context. */
const RECOVERY: Record<string, RemedyKind> = {
  ...Object.fromEntries(GAP_HEADS.map((head) => [head, 'operator:new-session' as RemedyKind])),
  AWAITING_PROVIDER_ABSENCE_CONFIRMATION: 'wait-server',
  PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK: 'operator:resume-trading-control',
  ORDER_READBACK_REQUIRED: 'wait-server',
  LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION: 'operator:acknowledge-flow',
  LIVE_TRADING_DISABLED: 'operator:server-setting',
  LIVE_GRANT_INACTIVE: 'operator:new-session',
};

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

const refusalOf = (code: string) => {
  const failure = classifyAckFailure(new McpToolError('x', { code: 'TOOL_ERROR', payload: { minimal_fix_hint: `(${code}: x)` } }));
  return failure.kind === 'refused' ? failure.refusal : null;
};

/** Every (source, code, text, remedy) the screens can print, gathered from the source registries. */
interface Printed {
  key: string;
  text: string;
  remedy: Remedy;
}

function collectPrinted(): Printed[] {
  const printed: Printed[] = [];
  for (const code of [...CAUSE_RULE_EXAMPLES.flatMap((rule) => rule.examples), ...RUST_CODES_WITHOUT_STEP]) {
    const root = deriveCauseLadder([code])!.root;
    printed.push({ key: `ladder:${code}`, text: root.action ?? '', remedy: root.remedy });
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
    expect(deriveCauseLadder([code])!.root.remedy.kind).toBe(kind);
  });

  it.each([...RUST_CODES_WITHOUT_STEP])('Rust-only code %s has no step and is shown raw', (code) => {
    const root = deriveCauseLadder([code])!.root;
    expect(root.remedy.kind).toBe('none');
    if (knownBlockCodeLabel(code) === null) {
      expect(root.known).toBe(false);
      expect(root.label).toBe(code);
    }
  });

  it.each(Object.entries(RECOVERY))('recovery %s -> %s', (head, kind) => {
    expect(recoveryRemedy(head).kind).toBe(kind);
    expect(recoveryRemedy(`${head}:detail`).kind).toBe(kind);
  });

  it.each(Object.entries(ACK_REFUSALS))('acknowledge refusal %s -> %s', (code, kind) => {
    expect(refusalOf(code)!.remedy.kind).toBe(kind);
  });

  it.each(Object.entries(ACK_BLOCKED))('acknowledge blocked reason %s -> %s', (code, kind) => {
    expect(describeBlockedReasons([code])[0]!.remedy.kind).toBe(kind);
  });

  it.each(Object.entries(CONTROL_DENIALS))('trading-control denial %s -> %s', (code, kind) => {
    expect(CONTROL_DENIAL_REMEDIES.find((entry) => entry.code === code)!.remedy.kind).toBe(kind);
  });

  it.each(ORDER_REFUSALS)('order refusal %s has a Korean cause and check', (reason) => {
    for (const side of ['BID', 'ASK'] as const) {
      const found = describeOrderRefusal(reason, side)!;
      expect(found.label).toMatch(/[가-힣]/);
      expect(found.action).toMatch(/[가-힣]/);
    }
  });

  it.each([
    'LIVE_TRADING_DISABLED',
    'PRIVATE_ACCOUNT_RECOVERY_REQUIRED',
    'VENUE_ACCOUNT_SCOPE_MISMATCH',
    'EMERGENCY_STOP_BLOCKS_ORDER_CLAIM',
    'TRADING_PAUSE_BLOCKS_ORDER_CLAIM',
    'VENUE_REQUEST_THROTTLED_BEFORE_SEND',
    'VENUE_REQUESTS_BLOCKED_BEFORE_SEND',
    'ORDER_REQUEST_SIGNING_FAILED',
    'ORDER_REQUEST_INVALID',
    'SESSION_FENCED_BEFORE_SEND',
    'VENUE_REJECTED:insufficient_funds_ask',
    'VENUE_ORDER_NOT_FOUND_RELEASED',
    'RESERVED_EXIT_AWAITING_SEND',
  ])('order outcome %s has a Korean cause and check', (reason) => {
    for (const side of ['BID', 'ASK'] as const) {
      const found = describeOrderRefusal(reason, side)!;
      expect(found.label).toMatch(/[가-힣]/);
      expect(found.action).toMatch(/[가-힣]/);
    }
    // A sell that did not go out says so.
    const sell = describeOrderRefusal(reason, 'ASK')!;
    expect(`${sell.label} ${sell.action}`).toMatch(/전송되지 않았|거부했습니다|실행되지 않았|전송을 기다리/);
  });

  it('keeps the venue error name as sent', () => {
    expect(describeOrderRefusal('VENUE_REJECTED:insufficient_funds_ask', 'ASK')!.venueError).toBe('insufficient_funds_ask');
  });

  it('gives an unknown or unrecorded recovery reason no step', () => {
    expect(recoveryRemedy('SOMETHING_NEW').kind).toBe('none');
    expect(recoveryRemedy(null).kind).toBe('none');
    // A `:detail` suffix maps by its head.
    expect(recoveryRemedy('ORDER_READBACK_REQUIRED:detail').kind).toBe('wait-server');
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
      for (const code of rule.examples) expect(Object.keys(LADDER), `${rule.key}: ${code}`).toContain(code);
    }
  });

  it('has a kind for every acknowledge refusal, blocked reason and control denial the app recognises', () => {
    for (const entry of ACK_REFUSAL_REMEDIES) expect(Object.keys(ACK_REFUSALS), entry.code).toContain(entry.code);
    for (const code of BLOCKED_REASON_CODES) expect(Object.keys(ACK_BLOCKED), code).toContain(code);
    for (const entry of CONTROL_DENIAL_REMEDIES) expect(Object.keys(CONTROL_DENIALS), entry.code).toContain(entry.code);
  });

  it('never gives a market-affecting step to a code a rule does not name', () => {
    for (const code of ['SOMETHING_NEW_FROM_RUST', 'RECOVERY:SOMETHING_NEW', 'BASELINE:LIVE_PROVIDER_AS_OF_UNAVAILABLE']) {
      expect(MARKET_AFFECTING_KINDS.has(deriveCauseLadder([code])!.root.remedy.kind), code).toBe(false);
    }
  });
});

describe('texts are rendered from the remedy and promise only what the backend does', () => {
  const printed = collectPrinted();

  it('renders every printed text from its remedy', () => {
    for (const row of printed) expect(row.text, row.key).toBe(renderRemedy(row.remedy) ?? '');
  });

  it('keeps imperatives about the market inside a market-affecting kind', () => {
    const IMPERATIVE = /(재개하십시오|시작하십시오|켜십시오|인정하십시오|해제하십시오|정리하십시오|청산하십시오|중지하십시오|취소하십시오)/;
    for (const row of printed) {
      if (MARKET_AFFECTING_KINDS.has(row.remedy.kind)) continue;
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
    for (const key of ['ladder:EMERGENCY_STOP_LATCHED']) {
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
      expect(row.text, row.key).toContain('Upbit API 키가 연결되어 있을 때');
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
    for (const key of ['ladder:LIVE_ACCOUNT_FLOW_UNRECONCILED']) {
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
    for (const key of ['ladder:RECOVERY:LIVE_GRANT_INACTIVE']) {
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
