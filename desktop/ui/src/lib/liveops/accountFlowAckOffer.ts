import Decimal from 'decimal.js';
import type { AutomationAccountAssetDelta, AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import { EMERGENCY_CLEAR_FACT, remedy, renderRemedy, type Remedy } from './remedy';

/** Whether and what the operator may acknowledge: the offer read from the projection, and the typed-amount rules. */

/**
 * The projection is a poll (15 s). Offered only while the read that produced it is no older
 * than two polls; older than that the operator refreshes first.
 */
export const ACK_PROJECTION_MAX_AGE_MS = 30_000;

/**
 * Why the projection says an acknowledgement is not possible, in operator Korean. Only a KRW
 * difference can be acknowledged; the step, when there is one, is a typed remedy.
 */
const BLOCKED_REASONS: Record<string, Remedy> = {
  NON_KRW_CURRENCY_DIFFERS: remedy(
    'refresh',
    '원화 외 자산(코인)의 수량 차이가 있는데 요청에 담기지 않았습니다. 이 앱과 서버 버전이 맞지 않을 수 있습니다',
  ),
  NON_KRW_POSITION_SHORTFALL: remedy(
    'operator:release-position',
    '거래소에 있는 코인이 세션들이 장부에 가진 포지션보다 적습니다 (앱 밖에서 일부를 팔았거나 옮긴 경우)',
  ),
  ASSET_MARK_UNAVAILABLE: remedy(
    'refresh',
    '이 코인의 확정 시세가 아직 없어 원화로 평가할 수 없습니다. 다음 확정 봉이 들어온 뒤 다시 읽으면 인정할 수 있습니다',
  ),
  NO_KRW_DIFFERENCE: remedy('none', '인정할 차이가 없습니다'),
  OPEN_OR_RESERVED_ORDERS: remedy('wait-server', '미체결·예약된 주문이 있습니다. 주문이 모두 끝난 뒤 인정할 수 있습니다'),
  EMERGENCY_LATCHED: remedy(
    'exchange-manual',
    `긴급 정지가 걸려 있어 인정할 수 없습니다. ${EMERGENCY_CLEAR_FACT}`,
  ),
  ACTIVATION_REFERENCE_NOT_VERIFIED: remedy(
    'wait-server',
    '활성화 기준 평가액이 아직 검증되지 않았습니다. 서버가 실주문 실행을 허용하는 상태에서 LIVE 계좌를 읽으면 기준이 기록되고, 시세 평가가 끝나면 검증됩니다',
  ),
};

export interface CodedReason {
  code: string;
  /** Plain Korean, or the unknown-code sentence. */
  text: string;
  /** The typed step behind `text`; `remedies.test.ts` pins its kind per code. */
  remedy: Remedy;
  known: boolean;
}

export function describeBlockedReasons(codes: readonly string[]): CodedReason[] {
  return codes.map((code) => {
    const known = BLOCKED_REASONS[code];
    if (known) return { code, text: renderRemedy(known) ?? '', remedy: known, known: true };
    const unknown = remedy('none', '이 앱이 알지 못하는 사유입니다 · 서버 로그를 확인하십시오');
    return { code, text: renderRemedy(unknown) ?? '', remedy: unknown, known: false };
  });
}

/** The reasons this build explains, for the structural table in `remedies.test.ts`. */
export const BLOCKED_REASON_CODES: readonly string[] = Object.keys(BLOCKED_REASONS);

export type AckDirection = 'deposit' | 'withdrawal';

export type AckOffer =
  /** No unexplained difference at all. */
  | { kind: 'none' }
  /** The projection says it cannot be acknowledged; show the reasons, no button. */
  | { kind: 'blocked'; reasons: CodedReason[] }
  /** Acknowledgeable on paper, but the read is old (or the refresh failed): refresh first. */
  | { kind: 'stale'; readAgeMs: number | null; direction: AckDirection | null; cause: StaleCause }
  /** `acknowledgeable` with no usable amount: nothing can be confirmed against. */
  | { kind: 'no_amount' }
  /** Freshness cannot be judged (no balance-age bound on the session): fail closed. */
  | { kind: 'unverifiable'; reason: string }
  | {
      kind: 'ready';
      /** The sign of the KRW difference; `null` when only coins differ. */
      direction: AckDirection | null;
      /** The KRW difference exactly as the preview gave it ("0" when only coins differ). */
      delta: string;
      /** Every differing coin, the server's strings, in the server's order. */
      assetDeltas: readonly AutomationAccountAssetDelta[];
      readAgeMs: number | null;
    };

/** Why an acknowledgeable offer is stale: the last projection read failed, it is old, or the stored account read is. */
export type StaleCause = 'read-failed' | 'projection-old' | 'account-read-old';

export interface AckOfferInput {
  flow: AutomationExternalAccountFlowProjection | null | undefined;
  /** When the screen last received this projection, epoch ms. */
  receivedAtMs: number | null;
  /** The latest read of the projection failed (what is shown is the last known one). */
  readFailed: boolean;
  nowMs: number;
  /** The session's own bound on how old a balance read may be, seconds. */
  maxBalanceAgeSeconds?: number | null;
  /** Only a LIVE session has an external account flow to acknowledge. */
  mode?: string | null;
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

function isUsableDecimal(text: string): boolean {
  try {
    return new Decimal(text).isFinite();
  } catch {
    return false;
  }
}

/** Cash out or any coin out: it lowers the loss reference, so a second statement is required. */
export function hasOutflow(direction: AckDirection | null, assetDeltas: readonly AutomationAccountAssetDelta[]): boolean {
  return direction === 'withdrawal' || assetDeltas.some((asset) => new Decimal(asset.delta).isNegative());
}

export function deriveAckOffer(input: AckOfferInput): AckOffer {
  if (input.mode !== undefined && input.mode !== 'LIVE') return { kind: 'none' };
  const unexplained = input.flow?.unexplained;
  if (!unexplained) return { kind: 'none' };
  // Anything but an explicit `true` is not acknowledgeable: a missing field is not a yes.
  if (unexplained.acknowledgeable !== true) {
    return { kind: 'blocked', reasons: describeBlockedReasons(unexplained.blocked_reasons ?? []) };
  }
  const assetDeltas = unexplained.asset_deltas ?? [];
  const krw = unexplained.delta_krw ?? null;
  const direction = krw === null ? null : directionOf(krw);
  // A preview without its KRW difference is incomplete: the UI does not supply one.
  const delta = krw;
  const usable =
    delta !== null &&
    isUsableDecimal(delta) &&
    assetDeltas.every((asset) => asset.currency !== '' && isUsableDecimal(asset.delta) && !new Decimal(asset.delta).isZero());
  if (!usable || delta === null || (direction === null && assetDeltas.length === 0)) return { kind: 'no_amount' };
  const observedMs = Date.parse(unexplained.observed_at_utc);
  const readAgeMs = Number.isNaN(observedMs) ? null : Math.max(0, input.nowMs - observedMs);
  const projectionAgeMs = input.receivedAtMs === null ? null : Math.max(0, input.nowMs - input.receivedAtMs);
  const bound = input.maxBalanceAgeSeconds;
  if (typeof bound !== 'number' || !Number.isFinite(bound) || bound <= 0) {
    return { kind: 'unverifiable', reason: '이 세션의 잔고 읽기 허용 시간을 확인하지 못해 읽은 값이 최신인지 판단할 수 없습니다' };
  }
  const balanceBoundMs = bound * 1000;
  const cause: StaleCause | null = input.readFailed
    ? 'read-failed'
    : projectionAgeMs === null || projectionAgeMs > ACK_PROJECTION_MAX_AGE_MS
      ? 'projection-old'
      : readAgeMs === null || readAgeMs > balanceBoundMs
        ? 'account-read-old'
        : null;
  return cause
    ? { kind: 'stale', readAgeMs, direction, cause }
    : { kind: 'ready', direction, delta, assetDeltas, readAgeMs };
}

/** The server's `delta_krw` without its sign, as the exact string the operator must type. */
export function expectedAmountText(delta: string): string {
  return new Decimal(delta).abs().toFixed();
}

/**
 * Whether typed text is acceptable: digits only (one decimal point, and only when the server
 * amount itself has a fraction). Anything else is rejected, never stripped, so "1824.00" cannot
 * quietly become a matching "182400".
 */
export function isAcceptableAmountInput(raw: string, expected: string): boolean {
  const pattern = expected.includes('.') ? /^\d*\.?\d*$/ : /^\d*$/;
  return pattern.test(raw);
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

/** After a successful account read the offer can still be stale; this names the reason that is left. */
export function describeStaleCause(cause: StaleCause): string {
  switch (cause) {
    case 'read-failed':
      return '이 화면의 마지막 조회가 실패해 이전 값을 보여 주고 있습니다 · 연결을 확인한 뒤 다시 시도하십시오';
    case 'projection-old':
      return `최근 ${ACK_PROJECTION_MAX_AGE_MS / 1000}초 안에 받은 서버 응답이 없습니다 · 응답을 새로 받아야 합니다`;
    case 'account-read-old':
      return '서버에 저장된 계좌 읽기가 이 세션이 허용하는 시간을 넘겼습니다 · 서버가 새 읽기를 반영하지 않았습니다';
  }
}
