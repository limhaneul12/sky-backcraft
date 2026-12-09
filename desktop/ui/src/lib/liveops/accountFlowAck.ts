import Decimal from 'decimal.js';
import type {
  AutomationAccountFlowAcknowledgementView,
  AutomationAccountFlowAffectedSession,
  AutomationExternalAccountFlowProjection,
} from '@/lib/contracts';

/**
 * Acknowledging an external deposit or withdrawal on a LIVE account (backend action
 * `acknowledge_account_flow`). Everything here is presentation of the projection and of the
 * server's own refusal: the server re-reads the venue and decides. No money is computed
 * beyond one exact decimal sum on strings the projection gave.
 */

export const ACK_CONFIRMATION = 'ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW' as const;

/**
 * The projection is a poll (15 s). Offered only while the read that produced it is no older
 * than two polls; older than that the operator refreshes first.
 */
export const ACK_PROJECTION_MAX_AGE_MS = 30_000;

/** Why the projection says an acknowledgement is not possible, in operator Korean. */
const BLOCKED_REASON_KO: Record<string, string> = {
  NON_KRW_CURRENCY_DIFFERS: '원화 외 자산(코인 등)의 수량도 장부와 다릅니다. 원화 입출금만 인정할 수 있습니다',
  NO_KRW_DIFFERENCE: '원화 차이가 없습니다. 인정할 입출금이 없습니다',
  OPEN_OR_RESERVED_ORDERS: '미체결·예약된 주문이 있습니다. 주문이 모두 끝난 뒤 인정할 수 있습니다',
  EMERGENCY_LATCHED: '긴급 정지가 걸려 있습니다. 해제한 뒤 인정할 수 있습니다',
  ACTIVATION_REFERENCE_NOT_VERIFIED: '활성화 기준 평가액이 아직 검증되지 않았습니다',
};

export interface CodedReason {
  code: string;
  /** Plain Korean, or the unknown-code sentence. */
  text: string;
  known: boolean;
}

export function describeBlockedReasons(codes: readonly string[]): CodedReason[] {
  return codes.map((code) => {
    const text = BLOCKED_REASON_KO[code];
    return text
      ? { code, text, known: true }
      : { code, text: '이 앱이 알지 못하는 사유입니다 · 서버 로그를 확인하세요', known: false };
  });
}

export type AckDirection = 'deposit' | 'withdrawal';

export type AckOffer =
  /** No unexplained difference at all. */
  | { kind: 'none' }
  /** The projection says it cannot be acknowledged; show the reasons, no button. */
  | { kind: 'blocked'; reasons: CodedReason[] }
  /** Acknowledgeable on paper, but the read is old (or the refresh failed): refresh first. */
  | { kind: 'stale'; readAgeMs: number | null; direction: AckDirection | null }
  /** `acknowledgeable` with no usable amount: nothing can be confirmed against. */
  | { kind: 'no_amount' }
  | { kind: 'ready'; direction: AckDirection; delta: string; readAgeMs: number | null };

export interface AckOfferInput {
  flow: AutomationExternalAccountFlowProjection | null | undefined;
  /** When the screen last received this projection, epoch ms. */
  receivedAtMs: number | null;
  /** The latest read of the projection failed (what is shown is the last known one). */
  readFailed: boolean;
  nowMs: number;
  /** The session's own bound on how old a balance read may be, seconds. */
  maxBalanceAgeSeconds?: number | null;
}

function directionOf(delta: string): AckDirection | null {
  try {
    const value = new Decimal(delta);
    if (value.isZero() || !value.isFinite()) return null;
    return value.isNegative() ? 'withdrawal' : 'deposit';
  } catch {
    return null;
  }
}

export function deriveAckOffer(input: AckOfferInput): AckOffer {
  const unexplained = input.flow?.unexplained;
  if (!unexplained) return { kind: 'none' };
  if (!unexplained.acknowledgeable) {
    return { kind: 'blocked', reasons: describeBlockedReasons(unexplained.blocked_reasons ?? []) };
  }
  const delta = unexplained.delta_krw ?? null;
  const direction = delta === null ? null : directionOf(delta);
  if (delta === null || direction === null) return { kind: 'no_amount' };
  const observedMs = Date.parse(unexplained.observed_at_utc);
  const readAgeMs = Number.isNaN(observedMs) ? null : Math.max(0, input.nowMs - observedMs);
  const projectionAgeMs = input.receivedAtMs === null ? null : Math.max(0, input.nowMs - input.receivedAtMs);
  const balanceBoundMs = input.maxBalanceAgeSeconds ? input.maxBalanceAgeSeconds * 1000 : null;
  const stale =
    input.readFailed ||
    projectionAgeMs === null ||
    projectionAgeMs > ACK_PROJECTION_MAX_AGE_MS ||
    readAgeMs === null ||
    (balanceBoundMs !== null && readAgeMs > balanceBoundMs);
  return stale ? { kind: 'stale', readAgeMs, direction } : { kind: 'ready', direction, delta, readAgeMs };
}

/** The server's `delta_krw` without its sign, as the exact string the operator must type. */
export function expectedAmountText(delta: string): string {
  return new Decimal(delta).abs().toFixed();
}

/** Keeps digits (and one decimal point, only when the amount has a fraction). */
export function sanitizeAmountInput(raw: string, expected: string): string {
  const allowPoint = expected.includes('.');
  let seenPoint = false;
  let out = '';
  for (const ch of raw) {
    if (ch >= '0' && ch <= '9') out += ch;
    else if (ch === '.' && allowPoint && !seenPoint) {
      seenPoint = true;
      out += ch;
    }
  }
  return out;
}

export function typedAmountMatches(typed: string, delta: string): boolean {
  return typed !== '' && typed === expectedAmountText(delta);
}

/**
 * The reference after the acknowledgement: the projection's adjusted reference plus the
 * signed difference, one exact decimal addition on strings. `null` when the projection gave
 * no reference (then it is not shown, never zero).
 */
export function referenceAfter(adjustedReference: string | null | undefined, delta: string): string | null {
  if (adjustedReference === null || adjustedReference === undefined) return null;
  try {
    return new Decimal(adjustedReference).plus(new Decimal(delta)).toFixed();
  } catch {
    return null;
  }
}

/* ---------- the server's refusal ---------- */

export interface AckRefusal {
  /** Raw code, shown secondary and copyable; null when the server named none. */
  code: string | null;
  text: string;
  /** Reading the account again and reopening can fix it. */
  refreshable: boolean;
}

const REFUSALS: ReadonlyArray<{ code: string; text: string; refreshable: boolean }> = [
  {
    code: 'ACCOUNT_FLOW_DELTA_MISMATCH',
    text: '서버가 방금 계좌를 다시 읽었더니 입출금 차이가 화면의 금액과 다릅니다. 화면이 오래된 값입니다. 새로 불러온 뒤 다시 여세요',
    refreshable: true,
  },
  {
    code: 'NO_KRW_DIFFERENCE',
    text: '서버가 다시 읽었더니 장부와 이미 일치합니다. 인정할 입출금이 없습니다',
    refreshable: true,
  },
  {
    code: 'NON_KRW_CURRENCY_DIFFERS',
    text: '원화 외 자산의 수량도 달라서 인정할 수 없습니다. 원화 입출금만 인정할 수 있습니다',
    refreshable: true,
  },
  {
    code: 'OPEN_OR_RESERVED_ORDERS',
    text: '미체결·예약된 주문이 있어 인정할 수 없습니다. 주문이 모두 끝난 뒤 다시 시도하세요',
    refreshable: true,
  },
  { code: 'EMERGENCY_LATCHED', text: '긴급 정지가 걸려 있어 인정할 수 없습니다. 해제한 뒤 다시 시도하세요', refreshable: false },
  {
    code: 'LIVE_TRADING_DISABLED',
    text: '실주문 전송이 꺼져 있어 서버가 인정을 받지 않았습니다. 전송을 켠 뒤 다시 시도하세요',
    refreshable: false,
  },
  {
    code: 'LIVE_ACTIVATION_REFERENCE_MISSING',
    text: '조정할 활성화 기준 평가액이 없습니다',
    refreshable: false,
  },
  {
    code: 'LIVE_ACTIVATION_REFERENCE_MARKS_PENDING',
    text: '활성화 기준 평가액이 아직 검증되지 않았습니다. 시세 평가가 끝난 뒤 다시 시도하세요',
    refreshable: true,
  },
];

/**
 * Reads the server's refusal. The desktop client keeps the structured hint, whose text carries
 * the backend's own reason code, so both the message and the payload are searched. Returns
 * `null` when this does not look like the server answering at all (a transport failure whose
 * outcome is unknown).
 */
export function describeAckRefusal(error: unknown): AckRefusal | null {
  if (!(error instanceof Error)) return null;
  const payload = (error as { payload?: unknown }).payload;
  const status = (error as { httpStatus?: number }).httpStatus;
  if (typeof status === 'number') return null;
  let haystack = error.message;
  if (payload !== undefined) {
    try {
      haystack += ` ${typeof payload === 'string' ? payload : JSON.stringify(payload)}`;
    } catch {
      /* unreadable payload: the message alone is searched */
    }
  }
  for (const entry of REFUSALS) {
    if (haystack.includes(entry.code)) return { code: entry.code, text: entry.text, refreshable: entry.refreshable };
  }
  if (/sequence conflict/i.test(haystack)) {
    return {
      code: 'SEQUENCE_CONFLICT',
      text: '그 사이 세션이 바뀌었습니다. 새로 불러온 뒤 다시 여세요',
      refreshable: true,
    };
  }
  if (/cannot acknowledge an account flow from/i.test(haystack)) {
    return {
      code: 'SESSION_STATE_NOT_ELIGIBLE',
      text: '이 세션 상태에서는 입출금을 인정할 수 없습니다 (실행 중·일시정지·대조 필요 상태만 가능)',
      refreshable: true,
    };
  }
  if (/previously rejected/i.test(haystack)) {
    return {
      code: 'REQUEST_PREVIOUSLY_REJECTED',
      text: '같은 요청 번호가 이미 거절되었습니다. 창을 닫고 새로 여세요',
      refreshable: true,
    };
  }
  // The server answered with an error this build has no sentence for: show it as such.
  const tool = (error as { code?: string }).code === 'TOOL_ERROR';
  if (tool) {
    return {
      code: null,
      text: '서버가 인정을 거절했습니다 · 이 앱이 알지 못하는 사유입니다. 서버 로그를 확인하세요',
      refreshable: false,
    };
  }
  return null;
}

/* ---------- the response ---------- */

export interface AckReceipt {
  outcome: 'APPLIED' | 'REPLAYED' | string;
  amountKrw: string;
  acknowledgedAtUtc: string;
  snapshotSequence: number;
  affected: AutomationAccountFlowAffectedSession[];
}

/** `null` when the response carries no acknowledgement receipt: that is an unknown outcome. */
export function parseAckResponse(raw: unknown): AckReceipt | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const ack = record.account_flow_acknowledgement as AutomationAccountFlowAcknowledgementView | undefined;
  if (!ack || typeof ack.amount_krw !== 'string') return null;
  const receipt = record.receipt as { outcome?: string } | undefined;
  return {
    outcome: receipt?.outcome ?? 'APPLIED',
    amountKrw: ack.amount_krw,
    acknowledgedAtUtc: ack.acknowledged_at_utc,
    snapshotSequence: ack.snapshot_sequence,
    affected: ack.affected_sessions ?? [],
  };
}
