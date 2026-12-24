import type { EntryBlockCategory, AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import { formatKrw } from '@/lib/decimal';
import { knownBlockCodeLabel, labelOfBlockReason } from './labels';
import { describeRecoveryReason, recoveryRemedy } from './positionManagement';
import { EMERGENCY_CLEAR_FACT, SEND_OFF_LABEL, SEND_OFF_STEP, remedy, renderRemedy, type Remedy } from './remedy';

/**
 * The cause ladder: the backend's flat list of admission block codes, put in the order an
 * operator should read them. Presentation only. The codes are the projection's; this module
 * names them, groups codes that describe the same condition, and ranks the groups.
 *
 * Backend request B1 asks for the catalogue (`code -> label, root-cause group, rank, next
 * action, clears-when`) to ride in the gate projection. Until it does, the table below is the
 * single client-side stand-in, and a code it does not list is shown as the raw code.
 */
export interface Cause {
  /** Codes that describe the same condition share one key and one row. */
  key: string;
  /** Every raw code folded into this row, for the copyable detail. */
  codes: string[];
  label: string;
  /** One line on what restores entry, rendered from `remedy`; `null` when there is none to give. */
  action: string | null;
  /** The typed step behind `action`; `remedies.test.ts` pins its kind per code. */
  remedy: Remedy;
  /** False when this build has no name for the code; the label is then the raw code. */
  known: boolean;
}

export interface CauseLadder {
  root: Cause;
  rest: Cause[];
}

interface Rule {
  key: string;
  /** Codes with different next steps must not share a row; a rule can split itself per code. */
  keyOf?: (code: string) => string;
  rank: number;
  match: (code: string) => boolean;
  /** Codes this rule is exercised with in `remedies.test.ts`. */
  examples: readonly string[];
  label?: (code: string, context: LadderContext) => string;
  /** The step for the code; absent means no step is named. */
  remedy?: (code: string, context: LadderContext) => Remedy;
}

/** What the screen knows beyond the codes; `null`/absent means not read, never "no". */
export interface LadderContext {
  /** `live_order_control_available`: a shared send gate exists, so the code means the gate is off. */
  orderControlAvailable?: boolean | null;
  /** The session's `unresolved_order_count`; absent means not read (the generic code is then kept). */
  unresolvedOrderCount?: number | null;
  sessionState?: string | null;
  /** The session's raw `recovery_reason`. */
  recoveryReason?: string | null;
  /** Side of the refused order, when the refusal is one order's. */
  side?: 'BID' | 'ASK' | null;
}

const ACCOUNT_FLOW_CODES: ReadonlySet<string> = new Set([
  'LIVE_ACCOUNT_FLOW_UNRECONCILED',
  'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION',
]);

/** `RECOVERY:HEAD:detail` carries the recovery reason after the first colon. */
function recoveryHeadOf(code: string): string | null {
  return code.startsWith('RECOVERY:') ? (code.slice('RECOVERY:'.length).split(':', 1)[0] ?? '') : null;
}

const exact = (...codes: string[]) => {
  const set = new Set(codes);
  return (code: string) => set.has(code);
};

/** `CODE: detail` is how an order refusal is stored; the code is the part before the colon. */
const refusalHead = (code: string) => code.split(':', 1)[0] ?? code;

/** The one stale-feed release, documented as a whole string in docs/mcp_guide/live-trading-mcp.md. */
const STALE_RELEASE = 'BLOCKED_EVIDENCE: finalized feed became stale before send';

/** Orderbook guard codes: what happened, and what to check. `EXIT_ESTIMATE_` wraps the same codes. */
const BOOK_GUARD_KO: Readonly<Record<string, readonly [label: string, check: string]>> = {
  ORDERBOOK_SPREAD_EXCEEDED: ['호가 스프레드가 한도를 넘었습니다', '호가창의 스프레드와 세션의 스프레드 한도를 확인하십시오'],
  ORDERBOOK_SLIPPAGE_EXCEEDED: ['예상 슬리피지가 한도를 넘었습니다', '호가 잔량, 주문 금액, 세션의 슬리피지 한도를 확인하십시오'],
  ORDERBOOK_STALE: ['호가가 너무 오래되었습니다', '실시간 시세 연결 상태를 확인하십시오'],
  ORDERBOOK_UNAVAILABLE: ['호가를 받지 못했습니다', '실시간 시세 연결 상태를 확인하십시오'],
  ORDERBOOK_INVALID_OR_CROSSED: ['호가가 비정상(역전 또는 마켓 불일치)입니다', '해당 마켓의 호가와 시세 연결 상태를 확인하십시오'],
  INSUFFICIENT_ORDERBOOK_DEPTH: ['호가 잔량이 부족합니다', '호가 잔량과 주문 금액을 확인하십시오'],
};

const MARKET_GUARD_KO: Readonly<Record<string, readonly [label: string, check: string]>> = {
  MARKET_INVESTMENT_WARNING_ACTIVE: ['투자 유의 종목이라 매수하지 않았습니다', '업비트 공지와 정책의 대상 마켓을 확인하십시오'],
  MARKET_NOT_LISTED_IN_KRW_CATALOG: ['원화 마켓 목록에 없는 종목이라 매수하지 않았습니다', '정책의 대상 마켓이 업비트에서 거래 중인지 확인하십시오'],
  MARKET_CATALOG_UNVERIFIED: ['마켓 목록을 확인하지 못해 매수하지 않았습니다', '업비트 공개 API 연결 상태를 확인하십시오'],
};

const UNPROTECTED_SELL = '매도 주문은 전송되지 않았고 이 포지션을 보호하는 주문이 없습니다';

const sideWord = (side: LadderContext['side']) => (side === 'ASK' ? '매도 ' : side === 'BID' ? '매수 ' : '');

/** Refusals of one LIVE order (`INTENT_REJECTED` reasons). Read by the gate ladder and the timeline. */
const REFUSAL_RULES: readonly Rule[] = [
  {
    key: 'book_guard',
    keyOf: (code) => `book_guard:${refusalHead(code)}`,
    rank: 6,
    match: (code) => refusalHead(code) in BOOK_GUARD_KO,
    examples: Object.keys(BOOK_GUARD_KO).map((code) => `${code}: detail`),
    label: (code) => `${BOOK_GUARD_KO[refusalHead(code)]![0]}. 매수하지 않았습니다`,
    remedy: (code) => remedy('none', BOOK_GUARD_KO[refusalHead(code)]![1]),
  },
  {
    // The entry was sized for its exit and the bid side could not take it back.
    key: 'exit_estimate',
    keyOf: (code) => `exit_estimate:${refusalHead(code)}`,
    rank: 6,
    match: (code) => refusalHead(code).startsWith('EXIT_ESTIMATE_'),
    examples: ['EXIT_ESTIMATE_ORDERBOOK_SLIPPAGE_EXCEEDED: detail', 'EXIT_ESTIMATE_VOLUME_OVERFLOW'],
    label: (code) => {
      const inner = BOOK_GUARD_KO[refusalHead(code).slice('EXIT_ESTIMATE_'.length)]?.[0];
      return `산 뒤 전량을 되팔 때의 조건을 맞추지 못해 매수하지 않았습니다${inner ? ` (${inner})` : ''}`;
    },
    remedy: () => remedy('none', '매수호가 잔량, 보유 수량과 주문 금액, 세션의 호가 조건을 확인하십시오'),
  },
  {
    key: 'market_guard',
    keyOf: (code) => `market_guard:${refusalHead(code)}`,
    rank: 6,
    match: (code) => refusalHead(code) in MARKET_GUARD_KO,
    examples: Object.keys(MARKET_GUARD_KO).map((code) => `${code}: detail`),
    label: (code) => MARKET_GUARD_KO[refusalHead(code)]![0],
    remedy: (code) => remedy('none', MARKET_GUARD_KO[refusalHead(code)]![1]),
  },
  {
    key: 'stale_release',
    rank: 5,
    match: exact(STALE_RELEASE),
    examples: [STALE_RELEASE],
    label: (_code, context) => `확정 시세가 늦어져 예약한 ${sideWord(context.side)}주문을 보내지 않고 해제했습니다`,
    remedy: (_code, context) =>
      remedy(
        'none',
        context.side === 'ASK'
          ? `${UNPROTECTED_SELL}. 보유 수량, 시세 연결, 세션 상태를 확인하십시오`
          : '시세 연결과 세션 상태를 확인하십시오',
      ),
  },
  {
    key: 'sending_disabled',
    rank: 1,
    match: exact('LIVE_ORDER_SENDING_DISABLED'),
    examples: ['LIVE_ORDER_SENDING_DISABLED'],
    label: (_code, context) => `실주문 전송이 꺼져 있어 ${sideWord(context.side)}주문을 보내지 않았습니다`,
    remedy: (_code, context) =>
      remedy(
        'none',
        context.side === 'ASK'
          ? `${UNPROTECTED_SELL}. 상단의 실주문 전송 상태와 보유 수량을 확인하십시오`
          : '상단의 실주문 전송 상태를 확인하십시오',
      ),
  },
];

/** Reasons the server writes before it sends an order: what blocked it, and what to check. */
const BEFORE_SEND_KO: Readonly<Record<string, readonly [why: string, check: string]>> = {
  LIVE_TRADING_DISABLED: ['서버에서 실거래 실행이 꺼져 있습니다', '상단의 실주문 전송 상태와 서버 시작 설정을 확인하십시오'],
  PRIVATE_ACCOUNT_RECOVERY_REQUIRED: ['계좌 연결이 복구되지 않았습니다', '계좌 연결 상태를 확인하십시오'],
  VENUE_ACCOUNT_SCOPE_MISMATCH: ['주문의 계좌가 연결된 업비트 계좌와 다릅니다', '연결된 업비트 API 키의 계좌를 확인하십시오'],
  EMERGENCY_STOP_BLOCKS_ORDER_CLAIM: ['긴급 정지가 걸려 있습니다', '긴급 정지 상태를 확인하십시오'],
  TRADING_PAUSE_BLOCKS_ORDER_CLAIM: ['거래 제어가 일시정지 상태입니다', '거래 제어 상태를 확인하십시오'],
  VENUE_REQUEST_THROTTLED_BEFORE_SEND: ['업비트 요청 한도에 걸렸습니다', '잠시 뒤 주문 내역과 요청 상태를 확인하십시오'],
  VENUE_REQUESTS_BLOCKED_BEFORE_SEND: ['업비트 요청이 차단된 상태입니다', '업비트 API 연결 상태를 확인하십시오'],
  ORDER_REQUEST_SIGNING_FAILED: ['주문 요청에 서명하지 못했습니다', '업비트 API 키 설정을 확인하십시오'],
  ORDER_REQUEST_INVALID: ['주문 요청 값이 올바르지 않습니다', '주문 금액, 수량과 서버 로그를 확인하십시오'],
  SESSION_FENCED_BEFORE_SEND: ['세션이 실행 상태를 벗어나(복구 대기 등) 예약한 주문을 해제했습니다', '세션 상태를 확인하십시오'],
};

/**
 * Outcomes of one order, kept out of the gate ladder: several codes mean something else as an
 * admission block (`LIVE_TRADING_DISABLED`, `PRIVATE_ACCOUNT_RECOVERY_REQUIRED`).
 */
const ORDER_OUTCOME_RULES: readonly Rule[] = [
  {
    key: 'before_send',
    rank: 0,
    match: (code) => refusalHead(code) in BEFORE_SEND_KO,
    examples: Object.keys(BEFORE_SEND_KO),
    label: (code, context) => `${BEFORE_SEND_KO[refusalHead(code)]![0]}. ${sideWord(context.side)}주문은 전송되지 않았습니다`,
    remedy: (code, context) => {
      const check = BEFORE_SEND_KO[refusalHead(code)]![1];
      return remedy('none', context.side === 'ASK' ? `${UNPROTECTED_SELL}. ${check}` : check);
    },
  },
  {
    key: 'venue_rejected',
    rank: 0,
    match: (code) => code.startsWith('VENUE_REJECTED:'),
    examples: ['VENUE_REJECTED:insufficient_funds_ask'],
    label: (_code, context) => `거래소가 ${sideWord(context.side)}주문을 거부했습니다`,
    remedy: (_code, context) =>
      remedy(
        'none',
        context.side === 'ASK'
          ? '거부 이름, 업비트 주문 내역, 보유 수량을 확인하십시오'
          : '거부 이름, 업비트 주문 내역, 주문 가능 잔고, 주문 금액을 확인하십시오',
      ),
  },
  {
    key: 'not_found_released',
    rank: 0,
    match: exact('VENUE_ORDER_NOT_FOUND_RELEASED'),
    examples: ['VENUE_ORDER_NOT_FOUND_RELEASED'],
    label: (_code, context) => `거래소에 닿지 않은 ${sideWord(context.side)}주문이라 서버가 취소 처리했습니다`,
    remedy: (_code, context) =>
      remedy(
        'none',
        context.side === 'ASK'
          ? '예약이 풀렸습니다. 매도는 실행되지 않았고 포지션을 그대로 보유하고 있습니다. 업비트 주문 내역에 실제로 없는지와 보유 수량을 확인하십시오'
          : '예약금이 풀렸습니다. 업비트 주문 내역에 실제로 없는지와 보유 수량을 확인하십시오',
      ),
  },
  {
    key: 'exit_waiting',
    rank: 0,
    match: exact('RESERVED_EXIT_AWAITING_SEND'),
    examples: ['RESERVED_EXIT_AWAITING_SEND'],
    label: () => '예약한 매도 주문이 전송을 기다리고 있습니다',
    remedy: () =>
      remedy(
        'none',
        '봉은 저장하지만 이 주문이 나가기 전에는 새로 판단하지 않습니다. 실주문 전송 상태, 계좌 연결, 세션 상태를 확인하십시오',
      ),
  },
];

/**
 * The Korean sentence for a stored order reason, or `null` when this build has no name for it.
 * `venueError` is the exchange's own error name, shown as it came.
 */
export function describeOrderRefusal(
  reason: string,
  side: LadderContext['side'],
): { label: string; action: string; venueError: string | null } | null {
  const rule = [...REFUSAL_RULES, ...ORDER_OUTCOME_RULES].find((candidate) => candidate.match(reason));
  if (!rule) return null;
  const context = { side };
  return {
    label: rule.label!(reason, context),
    action: renderRemedy(rule.remedy!(reason, context))!,
    venueError: reason.startsWith('VENUE_REJECTED:') ? reason.slice('VENUE_REJECTED:'.length) : null,
  };
}

/**
 * Lower rank is read first, root cause before consequence:
 * emergency stop, then the send switch / trading control / grant, then the account-flow
 * mismatch, restart read-back, order and balance reconciliation, feed stale or gap, risk
 * limits, and last the session and policy state that merely follows from the rest.
 */
const READBACK_RECOVERY_HEADS: ReadonlySet<string> = new Set([
  'PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
  'ORDER_READBACK_REQUIRED',
]);

const RULES: readonly Rule[] = [
  ...REFUSAL_RULES,
  {
    key: 'emergency',
    rank: 0,
    match: exact('EMERGENCY_STOP_LATCHED'),
    examples: ['EMERGENCY_STOP_LATCHED'],
    label: () => '긴급 정지가 걸려 있습니다',
    remedy: () =>
      remedy(
        'exchange-manual',
        `${EMERGENCY_CLEAR_FACT}. 걸려 있는 동안 이 서버는 청산·손절을 포함해 어떤 주문도 보내지 않습니다`,
      ),
  },
  {
    key: 'send_off',
    rank: 1,
    match: exact('TRANSMISSION_BLOCKED'),
    examples: ['TRANSMISSION_BLOCKED'],
    label: () => '실주문 전송이 꺼져 있습니다',
    remedy: () => remedy('none', '상단 칩의 실주문 전송이 켜지기 전에는 주문이 나가지 않습니다'),
  },
  {
    // With a send gate this is the gate being off; without one it is the process-level execution
    // policy fixed when the server started, which the send switch does not change.
    key: 'live_policy_off',
    rank: 1,
    match: exact('LIVE_TRADING_DISABLED'),
    examples: ['LIVE_TRADING_DISABLED'],
    label: (_code, context) =>
      context.orderControlAvailable === true ? SEND_OFF_LABEL : '이 서버에서는 실주문 실행이 허용되어 있지 않습니다',
    remedy: (_code, context) =>
      context.orderControlAvailable === true
        ? remedy('none', SEND_OFF_STEP)
        : remedy('operator:server-setting', '상단의 실주문 전송 스위치로는 바뀌지 않습니다'),
  },
  {
    key: 'paused',
    rank: 1,
    match: exact('TRADING_CONTROL_PAUSED', 'ORDER_ADMISSION_BLOCKED'),
    examples: ['TRADING_CONTROL_PAUSED', 'ORDER_ADMISSION_BLOCKED'],
    remedy: () =>
      remedy(
        'operator:resume-trading-control',
        '재개는 서버가 실주문 실행을 허용하고 긴급 정지가 없을 때만 받아들여집니다',
      ),
  },
  {
    key: 'grant',
    rank: 1,
    match: exact('LIVE_GRANT_INACTIVE'),
    examples: ['LIVE_GRANT_INACTIVE'],
    remedy: () =>
      remedy(
        'operator:resume-trading-control',
        '거래 제어가 실행 중이어야 풀립니다. 시작·재개는 서버가 실주문 실행을 허용하고 긴급 정지가 없을 때만 받아들여집니다',
      ),
  },
  {
    // The risk guard refused the order effect right before sending (paused or emergency stop).
    // What clears the order is its identifier read-back, so no operator step is named.
    key: 'effect_authorization',
    rank: 1,
    match: exact('EFFECT_AUTHORIZATION_BLOCKED'),
    examples: ['EFFECT_AUTHORIZATION_BLOCKED'],
  },
  {
    key: 'account_flow',
    rank: 2,
    match: (code) => ACCOUNT_FLOW_CODES.has(code) || ACCOUNT_FLOW_CODES.has(recoveryHeadOf(code) ?? ''),
    examples: ['LIVE_ACCOUNT_FLOW_UNRECONCILED', 'RECOVERY:LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION'],
    label: () => '계좌 잔고가 장부와 다릅니다',
    remedy: () =>
      remedy(
        'operator:acknowledge-flow',
        '계좌 잔고(원화 또는 코인)가 장부와 다릅니다. 거래소에서 직접 사고판 경우도 계좌 전체의 차이로 모든 LIVE 세션을 멈춥니다',
      ),
  },
  {
    key: 'recovery:readback',
    keyOf: (code) => `recovery:readback:${recoveryHeadOf(code)}`,
    rank: 3,
    match: (code) => READBACK_RECOVERY_HEADS.has(recoveryHeadOf(code) ?? ''),
    examples: [
      'RECOVERY:PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK',
      'RECOVERY:ORDER_READBACK_REQUIRED',
    ],
    label: (code, context) => describeRecoveryReason(recoveryHeadOf(code) ?? code, context.orderControlAvailable),
    remedy: (code, context) => recoveryRemedy(recoveryHeadOf(code), context),
  },
  {
    key: 'order_reconciliation',
    rank: 4,
    match: exact('RECONCILIATION_REQUIRED', 'UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED'),
    examples: ['RECONCILIATION_REQUIRED', 'UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED'],
    remedy: () => remedy('wait-server', '미확정 주문의 대조가 끝나면 풀립니다'),
  },
  {
    key: 'account_recovery',
    rank: 4,
    match: exact('PRIVATE_ACCOUNT_RECOVERY_REQUIRED'),
    examples: ['PRIVATE_ACCOUNT_RECOVERY_REQUIRED'],
    remedy: () => remedy('wait-server', '계좌 연결이 복구되면 풀립니다'),
  },
  {
    key: 'balance_stale',
    rank: 4,
    match: (code) => code.startsWith('BALANCE_SNAPSHOT_NOT_FRESH'),
    examples: ['BALANCE_SNAPSHOT_NOT_FRESH:Stale'],
    remedy: () => remedy('wait-server', '잔고 관측이 갱신되면 풀립니다'),
  },
  {
    key: 'data',
    rank: 5,
    match: (code) =>
      code.startsWith('FINALIZED_FEED_NOT_FRESH') ||
      ['LIVE_ACTIVATION_FEED_NOT_FRESH', 'DATA_NOT_READY', 'DATA_BLOCKED_OR_STALE'].includes(code),
    examples: ['FINALIZED_FEED_NOT_FRESH:Stale', 'LIVE_ACTIVATION_FEED_NOT_FRESH', 'DATA_NOT_READY', 'DATA_BLOCKED_OR_STALE'],
    remedy: () => remedy('wait-server', '시세 연결과 확정 봉이 갱신되면 풀립니다'),
  },
  {
    // Candle gaps and absence-proof failures: the feed's own problem, ranked with it.
    // One row per recovery reason: a gap that blocks resuming must not be folded into a row
    // that says "wait".
    key: 'recovery',
    keyOf: (code) => `recovery:${recoveryHeadOf(code)}`,
    rank: 5,
    match: (code) => recoveryHeadOf(code) !== null,
    examples: [
      'RECOVERY:MISSING_FINALIZED_CANDLE_GAP',
      'RECOVERY:FIRST_POST_START_CANDLE_MISSING',
      'RECOVERY:CANDLE_BACKLOG_EXCEEDS_FEED_PAGE',
      'RECOVERY:PROVIDER_ABSENCE_PROOF_CONTRADICTED',
      'RECOVERY:PROVIDER_ABSENCE_EVIDENCE_CORRUPT',
      'RECOVERY:PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT',
      'RECOVERY:PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED',
      'RECOVERY:PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT',
      'RECOVERY:AWAITING_PROVIDER_ABSENCE_CONFIRMATION',
      'RECOVERY:LIVE_TRADING_DISABLED',
      'RECOVERY:LIVE_GRANT_INACTIVE',
      'RECOVERY:SOMETHING_NEW',
    ],
    label: (code, context) => describeRecoveryReason(recoveryHeadOf(code) ?? code, context.orderControlAvailable),
    remedy: (code, context) => recoveryRemedy(recoveryHeadOf(code), context),
  },
  {
    key: 'loss_basis',
    rank: 6,
    match: exact('LOSS_REFERENCE_UNAVAILABLE'),
    examples: ['LOSS_REFERENCE_UNAVAILABLE'],
  },
  // Each limit is its own condition, so each keeps its own row. The last two refuse new entries
  // only: a held position's exits and hard stop are still admitted.
  ...[
    'LOSS_LIMIT_REACHED',
    'DAILY_NOTIONAL_LIMIT_REACHED',
    'ASSET_EXPOSURE_LIMIT_REACHED',
    'ASSET_EXPOSURE_UNKNOWN',
    'OPEN_ORDER_LIMIT_REACHED',
    'INTERVAL_ORDER_LIMIT_REACHED',
    'STRATEGY_LOSS_LIMIT_REACHED',
    'CAPITAL_ALLOCATION_NOT_VALID_FOR_NEW_RISK',
  ].map((code): Rule => ({ key: code, rank: 6, match: exact(code), examples: [code] })),
  // Buy refusals storage applies at admission; sells and the hard stop stay admitted for both.
  {
    key: 'CAPITAL_ALLOCATION_REQUIRED',
    rank: 6,
    match: exact('CAPITAL_ALLOCATION_REQUIRED'),
    examples: ['CAPITAL_ALLOCATION_REQUIRED'],
    remedy: () => remedy('none', '배정된 자본이 없어 새로 사지 않습니다 · 청산과 강제 손절은 계속 승인됩니다'),
  },
  {
    key: 'LIVE_ENTRY_EXIT_GUARANTEE_MISSING',
    rank: 6,
    match: exact('LIVE_ENTRY_EXIT_GUARANTEE_MISSING'),
    examples: ['LIVE_ENTRY_EXIT_GUARANTEE_MISSING'],
    remedy: () => remedy('none', '강제 손절이나 진입 호가 조건이 설정되지 않아 새로 사지 않습니다 · 청산과 강제 손절은 계속 승인됩니다'),
  },
  {
    key: 'not_running',
    rank: 7,
    match: exact('SESSION_NOT_RUNNING', 'EXECUTION_NOT_RUNNING'),
    examples: ['SESSION_NOT_RUNNING', 'EXECUTION_NOT_RUNNING'],
  },
  {
    key: 'condition',
    rank: 8,
    match: exact('MARKET_CONDITION_UNMET', 'ENTRY_EVIDENCE_UNAVAILABLE', 'NO_RECORDED_ENTRY_REQUEST'),
    examples: ['MARKET_CONDITION_UNMET', 'ENTRY_EVIDENCE_UNAVAILABLE', 'NO_RECORDED_ENTRY_REQUEST'],
  },
];

/**
 * The codes each rule is exercised with: `remedies.test.ts` renders every rule's text from them, so
 * a rule's step cannot escape the wording checks there.
 */
export const CAUSE_RULE_EXAMPLES: ReadonlyArray<{ key: string; examples: readonly string[] }> = RULES.map(
  ({ key, examples }) => ({ key, examples }),
);

/**
 * A code this build cannot name is read right after the emergency stop and the control and
 * sending causes (rank 1), because nothing is known about what it blocks.
 */
const UNKNOWN_RANK = 1.5;
const UNKNOWN_DESCRIPTION = '알 수 없는 차단 사유 · 서버 로그를 확인하십시오';

/** Flattens a typed category to `{ code, label }`; the code is what the backend actually sent. */
function normalize(reason: EntryBlockCategory | string): { code: string; label: string | null } {
  if (typeof reason === 'string') return { code: reason, label: null };
  if ('POLICY_ENTRY_LIMIT_EXHAUSTED' in reason) {
    return { code: 'POLICY_ENTRY_LIMIT_EXHAUSTED', label: labelOfBlockReason(reason) };
  }
  if ('ADMISSION_BLOCKED' in reason) return { code: reason.ADMISSION_BLOCKED.reason, label: null };
  if ('DATA_BLOCKED_OR_STALE' in reason) return { code: reason.DATA_BLOCKED_OR_STALE.detail, label: null };
  if ('INSUFFICIENT_RISK_BUDGET' in reason) return { code: reason.INSUFFICIENT_RISK_BUDGET.reason, label: null };
  return { code: Object.keys(reason as object)[0] ?? 'UNKNOWN', label: null };
}

/**
 * The server marks "reconciliation required" for ANY recovery reason, so a start that never
 * happened (LIVE_GRANT_INACTIVE) read as a reconciliation with zero open orders. That row is
 * kept only when orders really are unresolved or the recovery reason is itself a read-back or a
 * flow reconciliation; otherwise it names the session's own recovery reason, or nothing.
 */
const RECONCILIATION_HEADS: ReadonlySet<string> = new Set([...READBACK_RECOVERY_HEADS, 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION']);

function honestReconciliation(
  rawReasons: ReadonlyArray<EntryBlockCategory | string>,
  context: LadderContext,
): ReadonlyArray<EntryBlockCategory | string> {
  const { unresolvedOrderCount, recoveryReason } = context;
  if (unresolvedOrderCount === undefined || unresolvedOrderCount === null || unresolvedOrderCount > 0) return rawReasons;
  const head = recoveryReason ? (recoveryReason.split(':', 1)[0] ?? recoveryReason) : null;
  if (head !== null && RECONCILIATION_HEADS.has(head)) return rawReasons;
  return rawReasons.flatMap((reason) => {
    if (normalize(reason).code !== 'RECONCILIATION_REQUIRED') return [reason];
    return recoveryReason ? [`RECOVERY:${recoveryReason}`] : [];
  });
}

/**
 * Returns `null` when there are no raw codes to rank; the caller then keeps the headline the
 * backend wrote, because inventing a cause from nothing would be a guess.
 */
export function deriveCauseLadder(
  rawReasons: ReadonlyArray<EntryBlockCategory | string>,
  context: LadderContext = {},
): CauseLadder | null {
  const byKey = new Map<string, { cause: Cause; rank: number }>();
  for (const reason of honestReconciliation(rawReasons, context)) {
    const { code, label: typedLabel } = normalize(reason);
    const rule = RULES.find((candidate) => candidate.match(code));
    const key = rule ? (rule.keyOf?.(code) ?? rule.key) : `unknown:${code}`;
    const existing = byKey.get(key);
    if (existing) {
      if (!existing.cause.codes.includes(code)) existing.cause.codes.push(code);
      continue;
    }
    const named = rule?.label?.(code, context) ?? typedLabel ?? knownBlockCodeLabel(code);
    const step = rule ? (rule.remedy?.(code, context) ?? remedy('none')) : named === null ? remedy('none', UNKNOWN_DESCRIPTION) : remedy('none');
    byKey.set(key, {
      // Unnamed codes are read early; a code with a typed label but no rule goes last.
      rank: rule?.rank ?? (named === null ? UNKNOWN_RANK : 9),
      cause: {
        key,
        codes: [code],
        label: named ?? code,
        action: renderRemedy(step),
        remedy: step,
        known: named !== null,
      },
    });
  }
  const ordered = [...byKey.values()]
    .map((entry, index) => ({ ...entry, index }))
    .sort((a, b) => a.rank - b.rank || a.index - b.index)
    .map((entry) => entry.cause);
  const [root, ...rest] = ordered;
  return root ? { root, rest } : null;
}

/**
 * Three labelled facts about the unexplained balance difference, from the optional
 * `external_account_flow.unexplained` block. `null` when the backend did not send it.
 * A missing delta is "—", never zero; `blockedReasons` stay raw codes (the backend does not
 * yet send Korean text for them).
 */
export interface AccountFlowFacts {
  delta: string;
  currencies: string;
  acknowledgeable: boolean;
  blockedReasons: string[];
}

export function describeAccountFlowFacts(
  flow: AutomationExternalAccountFlowProjection | null | undefined,
  masked: boolean,
): AccountFlowFacts | null {
  const unexplained = flow?.unexplained;
  if (!unexplained) return null;
  return {
    delta: formatKrw(unexplained.delta_krw, { signed: true, masked }),
    currencies: unexplained.differing_currencies.length > 0 ? unexplained.differing_currencies.join(', ') : '—',
    acknowledgeable: unexplained.acknowledgeable,
    blockedReasons: unexplained.blocked_reasons,
  };
}
