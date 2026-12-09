import type { EntryBlockCategory, AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import { formatKrw } from '@/lib/decimal';
import { knownBlockCodeLabel, labelOfBlockReason } from './labels';
import { describeRecoveryReason, recoveryRestore } from './positionManagement';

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
  /** One line on what restores entry; `null` when the projection gives no firm statement. */
  action: string | null;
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
  label?: (code: string) => string;
  action?: (code: string) => string | null;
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
  {
    key: 'emergency',
    rank: 0,
    match: exact('EMERGENCY_STOP_LATCHED'),
    label: () => '긴급 정지가 걸려 있습니다',
    action: () => '긴급 정지가 풀리기 전에는 신규 진입이 막힙니다',
  },
  {
    key: 'send_off',
    rank: 1,
    match: exact('TRANSMISSION_BLOCKED'),
    label: () => '실주문 전송이 꺼져 있습니다',
    action: () => '상단 칩의 실주문 전송이 켜지기 전에는 주문이 나가지 않습니다',
  },
  {
    // The process-level execution policy fixed when the server started; the runtime send switch
    // does not change it.
    key: 'live_policy_off',
    rank: 1,
    match: exact('LIVE_TRADING_DISABLED'),
    label: () => '이 서버에서는 실주문 실행이 허용되어 있지 않습니다',
    action: () => '서버를 시작하는 방식으로만 바뀝니다 · 상단의 실주문 전송 스위치로는 풀리지 않습니다',
  },
  {
    key: 'paused',
    rank: 1,
    match: exact('TRADING_CONTROL_PAUSED', 'ORDER_ADMISSION_BLOCKED'),
    action: () => '거래 제어를 재개해야 풀립니다 · 이 앱에는 재개 조작이 없고 MCP trading_control로만 가능합니다 (긴급 정지 중에는 재개할 수 없습니다)',
  },
  {
    key: 'grant',
    rank: 1,
    match: exact('LIVE_GRANT_INACTIVE'),
    action: () => '거래 제어가 실행 중이어야 풀립니다 (시작 또는 재개) · 이 앱에는 그 조작이 없고 MCP trading_control로만 가능합니다',
  },
  {
    // The risk guard refused the order effect right before sending (paused or emergency stop).
    // What clears the order is its identifier read-back, so no operator step is named.
    key: 'effect_authorization',
    rank: 1,
    match: exact('EFFECT_AUTHORIZATION_BLOCKED'),
  },
  {
    key: 'account_flow',
    rank: 2,
    match: (code) => ACCOUNT_FLOW_CODES.has(code) || ACCOUNT_FLOW_CODES.has(recoveryHeadOf(code) ?? ''),
    label: () => '계좌 잔고가 장부와 다릅니다',
    action: () => '입금/출금을 인정하거나 잔고가 다시 맞으면 일시정지로 돌아옵니다',
  },
  {
    key: 'recovery:readback',
    keyOf: (code) => `recovery:readback:${recoveryHeadOf(code)}`,
    rank: 3,
    match: (code) => READBACK_RECOVERY_HEADS.has(recoveryHeadOf(code) ?? ''),
    label: (code) => describeRecoveryReason(recoveryHeadOf(code) ?? code),
    action: (code) => recoveryRestore(recoveryHeadOf(code)),
  },
  {
    key: 'order_reconciliation',
    rank: 4,
    match: exact('RECONCILIATION_REQUIRED', 'UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED'),
    action: () => '미확정 주문의 대조가 끝나면 풀립니다 · 실계좌 조회·대조 탭에서 확인하세요',
  },
  {
    key: 'account_recovery',
    rank: 4,
    match: exact('PRIVATE_ACCOUNT_RECOVERY_REQUIRED'),
    action: () => '계좌 연결이 복구되면 풀립니다',
  },
  {
    key: 'balance_stale',
    rank: 4,
    match: (code) => code.startsWith('BALANCE_SNAPSHOT_NOT_FRESH'),
    action: () => '잔고 관측이 갱신되면 풀립니다',
  },
  {
    key: 'data',
    rank: 5,
    match: (code) =>
      code.startsWith('FINALIZED_FEED_NOT_FRESH') || code === 'DATA_NOT_READY' || code === 'DATA_BLOCKED_OR_STALE',
    action: () => '시세 연결과 확정 봉이 갱신되면 풀립니다',
  },
  {
    // Candle gaps and absence-proof failures: the feed's own problem, ranked with it.
    // One row per recovery reason: a gap that blocks resuming must not be folded into a row
    // that says "wait".
    key: 'recovery',
    keyOf: (code) => `recovery:${recoveryHeadOf(code)}`,
    rank: 5,
    match: (code) => recoveryHeadOf(code) !== null,
    label: (code) => describeRecoveryReason(recoveryHeadOf(code) ?? code),
    action: (code) => recoveryRestore(recoveryHeadOf(code)),
  },
  {
    key: 'loss_basis',
    rank: 6,
    match: exact('LOSS_REFERENCE_UNAVAILABLE'),
  },
  // Each limit is its own condition, so each keeps its own row.
  ...[
    'LOSS_LIMIT_REACHED',
    'DAILY_NOTIONAL_LIMIT_REACHED',
    'ASSET_EXPOSURE_LIMIT_REACHED',
    'ASSET_EXPOSURE_UNKNOWN',
    'OPEN_ORDER_LIMIT_REACHED',
    'INTERVAL_ORDER_LIMIT_REACHED',
  ].map((code): Rule => ({ key: code, rank: 6, match: exact(code) })),
  {
    key: 'not_running',
    rank: 7,
    match: exact('SESSION_NOT_RUNNING', 'EXECUTION_NOT_RUNNING'),
  },
  {
    key: 'condition',
    rank: 8,
    match: exact('MARKET_CONDITION_UNMET', 'ENTRY_EVIDENCE_UNAVAILABLE', 'NO_RECORDED_ENTRY_REQUEST'),
  },
];

/**
 * A code this build cannot name is read right after the emergency stop and the control and
 * sending causes (rank 1), because nothing is known about what it blocks.
 */
const UNKNOWN_RANK = 1.5;
const UNKNOWN_ACTION = '알 수 없는 차단 사유 · 서버 로그를 확인하세요';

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
 * Returns `null` when there are no raw codes to rank; the caller then keeps the headline the
 * backend wrote, because inventing a cause from nothing would be a guess.
 */
export function deriveCauseLadder(
  rawReasons: ReadonlyArray<EntryBlockCategory | string>,
): CauseLadder | null {
  const byKey = new Map<string, { cause: Cause; rank: number }>();
  for (const reason of rawReasons) {
    const { code, label: typedLabel } = normalize(reason);
    const rule = RULES.find((candidate) => candidate.match(code));
    const key = rule ? (rule.keyOf?.(code) ?? rule.key) : `unknown:${code}`;
    const existing = byKey.get(key);
    if (existing) {
      if (!existing.cause.codes.includes(code)) existing.cause.codes.push(code);
      continue;
    }
    const named = rule?.label?.(code) ?? typedLabel ?? knownBlockCodeLabel(code);
    byKey.set(key, {
      // Unnamed codes are read early; a code with a typed label but no rule goes last.
      rank: rule?.rank ?? (named === null ? UNKNOWN_RANK : 9),
      cause: {
        key,
        codes: [code],
        label: named ?? code,
        action: rule?.action ? rule.action(code) : named === null ? UNKNOWN_ACTION : null,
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
