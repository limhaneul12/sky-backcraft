import Decimal from 'decimal.js';
import type {
  AutomationAccountAssetDelta,
  AutomationAcknowledgedAssetFlow,
  AutomationAccountFlowAcknowledgementView,
  AutomationAccountFlowAffectedSession,
  AutomationExternalAccountFlowProjection,
} from '@/lib/contracts';
import { EMERGENCY_CLEAR_FACT, remedy, renderRemedy, type Remedy } from './remedy';

/**
 * Acknowledging an external deposit or withdrawal on a LIVE account (backend action
 * `acknowledge_account_flow`). Everything here is presentation of the projection and of the
 * server's own refusal: the server re-reads the venue and decides. No money is computed
 * beyond one exact decimal sum on strings the projection gave. Coin differences are sent back as
 * the exact strings the preview carried (`expected_asset_deltas`); they are validated here, never
 * parsed into the request.
 */

export const ACK_CONFIRMATION = 'ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW' as const;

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

/* ---------- the server's refusal ---------- */

export interface AckRefusal {
  /** Raw code, shown secondary and copyable; null when the server named none. */
  code: string | null;
  text: string;
  /** The typed step behind `text`; `remedies.test.ts` pins its kind per code. */
  remedy: Remedy;
  /** The endpoint's own message, shown only while the amounts are visible (it may echo a value). */
  detail?: string;
  /** Reading the account again and reopening can fix it. */
  refreshable: boolean;
  /**
   * `none_changed`: a pre-commit refusal this build recognises, so nothing was recorded.
   * `unconfirmed`: the server answered with an error this build cannot place; it may or may not
   * have been applied, so the screen must not claim either.
   * `not_sent`: this app stopped the request itself before sending, so the server never saw it.
   */
  certainty: 'none_changed' | 'unconfirmed' | 'not_sent';
}

const REFUSALS: ReadonlyArray<{ code: string; remedy: Remedy; refreshable: boolean; showsServerMessage?: boolean }> = [
  {
    code: 'ACCOUNT_FLOW_DELTA_MISMATCH',
    remedy: remedy(
      'refresh',
      '서버가 방금 계좌를 다시 읽었더니 입출금 차이가 화면의 금액과 다릅니다. 화면이 오래된 값입니다',
    ),
    refreshable: true,
  },
  {
    code: 'NO_KRW_DIFFERENCE',
    remedy: remedy('none', '서버가 다시 읽었더니 장부와 이미 일치합니다. 인정할 입출금이 없습니다'),
    refreshable: true,
  },
  {
    code: 'NON_KRW_CURRENCY_DIFFERS',
    remedy: remedy(
      'refresh',
      '원화 외 자산(코인)의 수량 차이가 요청에 담기지 않아 인정할 수 없습니다. 화면이 서버와 맞지 않으니 새로 불러온 뒤 다시 여십시오',
    ),
    refreshable: true,
  },
  {
    // The server's message names the sessions and the shortfall; it is shown as detail.
    code: 'NON_KRW_POSITION_SHORTFALL',
    remedy: remedy(
      'operator:release-position',
      '거래소에 있는 코인이 세션들이 장부에 가진 포지션보다 적어 인정할 수 없습니다',
    ),
    refreshable: true,
    showsServerMessage: true,
  },
  {
    code: 'ASSET_MARK_UNAVAILABLE',
    remedy: remedy(
      'refresh',
      '이 코인의 확정 시세가 아직 없어 원화로 평가할 수 없습니다. 다음 확정 봉이 들어온 뒤 다시 읽으면 인정할 수 있습니다',
    ),
    refreshable: true,
  },
  {
    code: 'OPEN_OR_RESERVED_ORDERS',
    remedy: remedy('wait-server', '미체결·예약된 주문이 있어 인정할 수 없습니다. 주문이 모두 끝난 뒤 다시 시도할 수 있습니다'),
    refreshable: true,
  },
  {
    code: 'EMERGENCY_LATCHED',
    remedy: remedy(
      'exchange-manual',
      `긴급 정지가 걸려 있어 인정할 수 없습니다. ${EMERGENCY_CLEAR_FACT}`,
    ),
    refreshable: false,
  },
  {
    // Every emitter of this code checks the process-level execution policy fixed when the server
    // started (`LiveExecutionPolicy`), not the runtime send switch, which has its own code.
    code: 'LIVE_TRADING_DISABLED',
    remedy: remedy(
      'operator:server-setting',
      '이 서버 프로세스에서는 실주문 실행이 허용되어 있지 않아 서버가 인정을 받지 않았습니다. 상단의 실주문 전송 스위치로는 바뀌지 않습니다',
    ),
    refreshable: false,
  },
  {
    // The reference is captured by a LIVE account read made while the server's policy allows live
    // execution, so it is not a dead end.
    code: 'LIVE_ACTIVATION_REFERENCE_MISSING',
    remedy: remedy(
      'wait-server',
      '조정할 활성화 기준 평가액이 아직 없습니다. 서버가 실주문 실행을 허용하는 상태에서 LIVE 계좌를 읽으면 기록됩니다',
    ),
    refreshable: false,
  },
  {
    code: 'LIVE_ACTIVATION_REFERENCE_MARKS_PENDING',
    remedy: remedy('wait-server', '활성화 기준 평가액이 아직 검증되지 않았습니다. 시세 평가가 끝난 뒤 다시 시도할 수 있습니다'),
    refreshable: true,
  },
];

/** The refusal codes this build recognises, for the structural table in `remedies.test.ts`. */
export const ACK_REFUSAL_REMEDIES: ReadonlyArray<{ code: string; remedy: Remedy }> = REFUSALS.map(
  ({ code, remedy: step }) => ({ code, remedy: step }),
);

export type AckFailure =
  | { kind: 'refused'; refusal: AckRefusal }
  /** The write may or may not have been applied: only a retry with the same request id settles it. */
  | { kind: 'unknown'; message: string; code: string | null };

function readErrorCode(payload: unknown): string | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const code = (payload as { error_code?: unknown }).error_code;
  return typeof code === 'string' && code !== '' ? code : null;
}

const UNKNOWN_TEXT = '요청 결과를 확인하지 못했습니다. 서버가 받았을 수 있습니다.';

/**
 * Sorts a failed call into what the screen may honestly say. Only a refusal this build
 * recognises (a documented pre-commit code) is reported as "nothing changed". The server's own
 * `OUTCOME_UNKNOWN` and every transport failure are an unknown outcome. Any other server error
 * is shown with its raw code and no claim either way. The backend's free-text fix hint is never
 * read or shown: it embeds the backend message, which can carry amounts.
 */
export function classifyAckFailure(error: unknown): AckFailure {
  const unknown = (message: string, code: string | null = null): AckFailure => ({ kind: 'unknown', message, code });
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
    return unknown('서버가 결과를 알 수 없다고 답했습니다. 인정이 반영되었을 수도, 아닐 수도 있습니다.', 'OUTCOME_UNKNOWN');
  }
  const refused = (refusal: Omit<AckRefusal, 'certainty' | 'text' | 'remedy'> & { step: Remedy }): AckFailure => {
    const { step, ...rest } = refusal;
    return {
      kind: 'refused',
      refusal: { ...rest, remedy: step, text: renderRemedy(step) ?? '', certainty: 'none_changed' },
    };
  };
  // JSON-RPC invalid params: refused by the endpoint before any tool ran, and a retry fails alike.
  if (String(rawCode) === '-32602') {
    return refused({
      code: '-32602',
      step: remedy('none', '서버가 요청 형식을 받아들이지 않았습니다. 이 앱과 서버 버전이 맞지 않을 수 있습니다'),
      detail: error.message,
      refreshable: false,
    });
  }
  for (const entry of REFUSALS) {
    if (errorCode === entry.code || haystack.includes(entry.code)) {
      return refused({
        code: entry.code,
        step: entry.remedy,
        refreshable: entry.refreshable,
        ...(entry.showsServerMessage ? { detail: error.message } : {}),
      });
    }
  }
  if (/sequence conflict/i.test(haystack)) {
    return refused({
      code: 'SEQUENCE_CONFLICT',
      step: remedy('refresh', '그 사이 세션이 바뀌었습니다'),
      refreshable: true,
    });
  }
  if (/cannot acknowledge an account flow from/i.test(haystack)) {
    return refused({
      code: 'SESSION_STATE_NOT_ELIGIBLE',
      step: remedy('none', '이 세션 상태에서는 입출금을 인정할 수 없습니다 (실행 중·일시정지·대조 필요 상태의 세션, 또는 이 계좌에 그런 세션이 없을 때의 종료된 세션만 가능합니다)'),
      refreshable: true,
    });
  }
  if (/previously rejected/i.test(haystack)) {
    return refused({
      code: 'REQUEST_PREVIOUSLY_REJECTED',
      step: remedy('none', '같은 요청 번호가 이미 거절되었습니다. 창을 닫고 새로 여십시오'),
      refreshable: true,
    });
  }
  if (rawCode === 'TOOL_ERROR') {
    const step = remedy('none', '이 앱이 알지 못하는 사유입니다. 세션 상태와 계좌를 직접 확인한 뒤 새로 여십시오');
    return {
      kind: 'refused',
      refusal: {
        code: errorCode,
        text: renderRemedy(step) ?? '',
        remedy: step,
        refreshable: true,
        certainty: 'unconfirmed',
      },
    };
  }
  return unknown(UNKNOWN_TEXT);
}

/** Thrown by the sender when the live projection no longer matches what the dialog confirmed. */
export class AckNotSentError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'AckNotSentError';
  }
}

export interface AckLiveView {
  offer: AckOffer;
  sessionId: string | null;
  sequence: number | null;
}

/**
 * Compares what the operator confirmed with the projection as it is now, at the moment of
 * sending. Returns the reason the request must not leave, or `null` when it may.
 */
export function ackNotSendableReason(
  request: {
    sessionId: string;
    expectedSequence: number;
    expectedDeltaKrw: string;
    expectedAssetDeltas?: readonly AutomationAccountAssetDelta[];
  },
  current: AckLiveView,
): string | null {
  if (current.sessionId !== request.sessionId) return '그 사이 선택된 세션이 바뀌었습니다';
  if (current.offer.kind !== 'ready') {
    return '그 사이 화면의 계좌 정보가 최신이 아니거나 인정할 수 없는 상태가 되었습니다';
  }
  if (current.sequence !== request.expectedSequence) return '그 사이 세션이 바뀌었습니다';
  if (current.offer.delta !== request.expectedDeltaKrw) return '그 사이 계좌의 입출금 차이 금액이 바뀌었습니다';
  const now = current.offer.assetDeltas;
  const sent = request.expectedAssetDeltas ?? [];
  if (now.length !== sent.length || now.some((asset, i) => asset.currency !== sent[i]?.currency || asset.delta !== sent[i]?.delta)) {
    return '그 사이 계좌의 코인 수량 차이가 바뀌었습니다';
  }
  return null;
}

/** The refusal half of {@link classifyAckFailure}; `null` when the outcome is unknown. */
export function describeAckRefusal(error: unknown): AckRefusal | null {
  const failure = classifyAckFailure(error);
  return failure.kind === 'refused' ? failure.refusal : null;
}

/* ---------- what the acknowledgement does to each session on the account ---------- */

/** The backend's reason on a session held because the account flow was unexplained. */
export const ACCOUNT_FLOW_RECONCILIATION_REASON = 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION';

/**
 * Whether an acknowledgement through this session leaves it stopped: a STOPPED session stays
 * STOPPED and needs no resume. The server accepts a STOPPED session only when no RUNNING, PAUSED or
 * NEEDS_RECONCILIATION LIVE session exists on the account, so it decides; this only words the result.
 */
export const isStoppedAck = (item: Pick<AutomationAccountFlowAffectedSession, 'previous_state' | 'state'>): boolean =>
  item.previous_state === 'STOPPED' && item.state === 'STOPPED';

/**
 * What the server does to one LIVE session on the account (account_flow.rs): a running session is
 * paused, a session held for this account flow becomes paused, a session held for another reason
 * keeps that state and reason, and a paused session stays paused. Every one of them gets the new
 * baseline recorded. Sessions in any other state are not touched. The exact result is the
 * server's response, shown after the fact.
 */
export function previewAckEffect(state: string, recoveryReason: string | null | undefined): string | null {
  switch (state) {
    case 'RUNNING':
      return '일시정지됩니다';
    case 'PAUSED':
      return '일시정지 그대로';
    case 'NEEDS_RECONCILIATION':
      return recoveryReason === ACCOUNT_FLOW_RECONCILIATION_REASON
        ? '일시정지로 바뀝니다 (계좌 흐름 때문에 대조 필요였음)'
        : '대조 필요 그대로 (다른 사유로 멈춘 세션은 풀리지 않습니다)';
    default:
      return null;
  }
}

/**
 * One sentence for a failed resume of an affected session: the server's refusal (with its raw
 * code) is told apart from a request whose outcome is unknown.
 */
export function describeResumeFailure(error: unknown): string {
  if (error instanceof Error && typeof (error as { httpStatus?: number }).httpStatus !== 'number') {
    const payload = (error as { payload?: unknown }).payload;
    const code = readErrorCode(payload);
    const haystack = `${error.message} ${typeof payload === 'string' ? payload : ''}`;
    const rawCode = (error as { code?: unknown }).code;
    if (code !== 'OUTCOME_UNKNOWN' && !haystack.includes('OUTCOME_UNKNOWN') && rawCode === 'TOOL_ERROR') {
      return `서버가 재개를 거절했습니다${code ? ` · ${code}` : ''}`;
    }
  }
  return '재개 결과를 확인하지 못했습니다. 반영되었을 수 있으니 세션 상태를 확인하십시오';
}

export interface ResumeDeps {
  /** Re-reads the roster. A failed read still returns the older cached data, so `isError` decides. */
  refreshRoster: () => Promise<{
    isError: boolean;
    data?: { roster: ReadonlyArray<{ session: { session_id: string; sequence: number; state: string } }> };
  }>;
  /** Sends the resume with the sequence read just now. Throws on refusal or transport failure. */
  sendResume: (sequence: number) => Promise<unknown>;
  stateLabel: (state: string) => string;
}

const ROSTER_UNREAD = '세션 목록을 새로 읽지 못해 재개하지 않았습니다. 다시 시도하십시오';

/**
 * Resumes one affected session. The sequence comes only from a roster read that has just
 * succeeded, and only a session that read shows PAUSED is resumed. Resolves to a sentence for the
 * operator, or `null` when the server accepted the resume.
 */
export async function resumeAfterFreshRoster(deps: ResumeDeps, sessionId: string): Promise<string | null> {
  let fresh: Awaited<ReturnType<ResumeDeps['refreshRoster']>>;
  try {
    fresh = await deps.refreshRoster();
  } catch {
    return ROSTER_UNREAD;
  }
  if (fresh.isError || !fresh.data) return ROSTER_UNREAD;
  const row = fresh.data.roster.find((item) => item.session.session_id === sessionId);
  if (!row) return '새로 읽은 세션 목록에 이 세션이 없습니다';
  if (row.session.state !== 'PAUSED') {
    return `새로 읽은 상태가 일시정지가 아니라 재개하지 않았습니다 (${deps.stateLabel(row.session.state)})`;
  }
  try {
    await deps.sendResume(row.session.sequence);
    return null;
  } catch (error) {
    return describeResumeFailure(error);
  }
}

/* ---------- the response ---------- */

export interface AckReceipt {
  outcome: 'APPLIED' | 'REPLAYED' | string;
  amountKrw: string;
  assetFlows: AutomationAcknowledgedAssetFlow[];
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
    assetFlows: ack.asset_flows ?? [],
    acknowledgedAtUtc: ack.acknowledged_at_utc,
    snapshotSequence: ack.snapshot_sequence,
    affected: ack.affected_sessions ?? [],
  };
}

/** After a successful account read the offer can still be stale; this names the reason that is left. */
export function describeStaleCause(cause: StaleCause): string {
  switch (cause) {
    case 'read-failed':
      return '이 화면의 마지막 조회가 실패해 이전 값을 보여 주고 있습니다 · 연결을 확인한 뒤 다시 시도하십시오';
    case 'projection-old':
      return '서버 응답을 받은 지 오래되어 값이 낡았습니다 · 응답을 새로 받아야 합니다';
    case 'account-read-old':
      return '서버에 저장된 계좌 읽기가 이 세션이 허용하는 시간보다 오래되었습니다 · 서버가 새 읽기를 반영하지 않았습니다';
  }
}
