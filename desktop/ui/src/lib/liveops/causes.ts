import type { EntryBlockCategory, ExternalAccountFlowView } from '@/lib/contracts';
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

/** Lower rank is read first: what must be fixed, ahead of what merely follows from it. */
const RULES: readonly Rule[] = [
  {
    key: 'emergency',
    rank: 0,
    match: exact('EMERGENCY_STOP_LATCHED'),
    label: () => '긴급 정지가 걸려 있습니다',
    action: () => '긴급 정지가 풀리기 전에는 신규 진입이 막힙니다',
  },
  {
    key: 'account_flow',
    rank: 1,
    match: (code) => ACCOUNT_FLOW_CODES.has(code) || ACCOUNT_FLOW_CODES.has(recoveryHeadOf(code) ?? ''),
    label: () => '계좌 잔고가 장부와 다릅니다',
    action: () => '입금/출금을 인정하거나 잔고가 다시 맞으면 일시정지로 돌아옵니다',
  },
  {
    key: 'recovery',
    rank: 2,
    match: (code) => recoveryHeadOf(code) !== null,
    label: (code) => describeRecoveryReason(recoveryHeadOf(code) ?? code),
    action: (code) => recoveryRestore(recoveryHeadOf(code)),
  },
  {
    key: 'order_reconciliation',
    rank: 3,
    match: exact('RECONCILIATION_REQUIRED', 'UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED'),
    action: () => '미확정 주문의 대조가 끝나면 풀립니다 · 실계좌 조회·대조 탭에서 확인하세요',
  },
  {
    key: 'account_recovery',
    rank: 3,
    match: exact('PRIVATE_ACCOUNT_RECOVERY_REQUIRED'),
    action: () => '계좌 연결이 복구되면 풀립니다',
  },
  {
    key: 'data',
    rank: 4,
    match: (code) =>
      code.startsWith('FINALIZED_FEED_NOT_FRESH') || code === 'DATA_NOT_READY' || code === 'DATA_BLOCKED_OR_STALE',
    action: () => '시세 연결과 확정 봉이 갱신되면 풀립니다',
  },
  {
    key: 'balance_stale',
    rank: 4,
    match: (code) => code.startsWith('BALANCE_SNAPSHOT_NOT_FRESH'),
    action: () => '잔고 관측이 갱신되면 풀립니다',
  },
  {
    key: 'loss_basis',
    rank: 5,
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
  ].map((code): Rule => ({ key: code, rank: 5, match: exact(code) })),
  {
    key: 'send_off',
    rank: 6,
    match: exact('LIVE_TRADING_DISABLED', 'TRANSMISSION_BLOCKED'),
    label: () => '실주문 전송이 꺼져 있습니다',
    action: () => '상단 칩의 실주문 전송이 켜지기 전에는 주문이 나가지 않습니다',
  },
  {
    key: 'grant',
    rank: 6,
    match: exact('LIVE_GRANT_INACTIVE', 'EFFECT_AUTHORIZATION_BLOCKED'),
  },
  {
    key: 'not_running',
    rank: 7,
    match: exact('SESSION_NOT_RUNNING', 'EXECUTION_NOT_RUNNING'),
  },
  {
    key: 'paused',
    rank: 8,
    match: exact('TRADING_CONTROL_PAUSED', 'ORDER_ADMISSION_BLOCKED'),
  },
  {
    key: 'condition',
    rank: 9,
    match: exact('MARKET_CONDITION_UNMET', 'ENTRY_EVIDENCE_UNAVAILABLE', 'NO_RECORDED_ENTRY_REQUEST'),
  },
];

const UNKNOWN_RANK = 99;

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
    const key = rule?.key ?? `unknown:${code}`;
    const existing = byKey.get(key);
    if (existing) {
      if (!existing.cause.codes.includes(code)) existing.cause.codes.push(code);
      continue;
    }
    const named = rule?.label?.(code) ?? typedLabel ?? knownBlockCodeLabel(code);
    byKey.set(key, {
      rank: rule?.rank ?? UNKNOWN_RANK,
      cause: {
        key,
        codes: [code],
        label: named ?? code,
        action: rule?.action ? rule.action(code) : named === null ? '이 앱이 알지 못하는 사유 코드입니다' : null,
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
 * The optional projection field behind the account-flow cause. Absent or null means the
 * backend did not say, not that the balance matches (backend request B4).
 */
export function describeAccountFlowDelta(
  flow: ExternalAccountFlowView | null | undefined,
  masked: boolean,
): string | null {
  const unexplained = flow?.unexplained;
  if (!unexplained) return null;
  const parts: string[] = [];
  parts.push(`차이 ${formatKrw(unexplained.delta_krw, { signed: true, masked })}`);
  if (unexplained.differing_currencies.length > 0) {
    parts.push(`다른 통화 ${unexplained.differing_currencies.join(', ')}`);
  }
  parts.push(unexplained.acknowledgeable ? '입출금으로 인정 가능' : '입출금으로 인정할 수 없음');
  return parts.join(' · ');
}
