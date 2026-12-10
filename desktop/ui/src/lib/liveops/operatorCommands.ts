import Decimal from 'decimal.js';
import type { AutomationReviewPositionRelease, AutomationSessionView, AutomationOperationalDashboard } from '@/lib/contracts';

/**
 * The two desktop-only operator commands (clear a latched emergency stop, release a stopped
 * session's position). The server decides; this module only turns its answer into a sentence for
 * the operator and decides whether an action is offered at all.
 */

export type CommandFailure =
  /** The server answered with a refusal: it names a cause and nothing was changed. */
  | { kind: 'refused'; code: string; text: string; known: boolean }
  /** No answer came back, or the answer was not one this app can place: the command may have applied. */
  | { kind: 'unknown'; code: string | null };

function readErrorBody(payload: unknown): { reason_code?: string; category?: string } | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const error = (payload as { error?: unknown }).error;
  return typeof error === 'object' && error !== null ? (error as { reason_code?: string; category?: string }) : null;
}

/**
 * A refusal is an HTTP answer. One with a `reason_code` is placed through `texts`; a code this
 * build does not know is shown as the code itself. An HTTP error without a code (a payload the
 * route rejected, or a server fault) is not a recognised refusal and is reported as unconfirmed.
 * A failed transport has no answer at all.
 */
export function classifyCommandFailure(error: unknown, texts: Readonly<Record<string, string>>): CommandFailure {
  if (!(error instanceof Error)) return { kind: 'unknown', code: null };
  const status = (error as { httpStatus?: number }).httpStatus;
  if (typeof status !== 'number') return { kind: 'unknown', code: null };
  const body = readErrorBody((error as { payload?: unknown }).payload);
  const code = body?.reason_code;
  if (typeof code === 'string' && code !== '') {
    const text = texts[code];
    return text
      ? { kind: 'refused', code, text, known: true }
      : { kind: 'refused', code, text: '이 앱이 알지 못하는 거절 사유입니다. 아무것도 바뀌지 않았다고 확인되지 않았으니 상태를 새로 불러와 확인하세요', known: false };
  }
  if (status === 403 && body?.category === 'OPERATOR_APPROVAL_REQUIRED') {
    return { kind: 'refused', code: 'OPERATOR_APPROVAL_REQUIRED', text: '이 명령은 데스크톱 앱에서만 받아들여집니다. 연결을 확인하세요', known: true };
  }
  return { kind: 'unknown', code: body?.category ?? String(status) };
}

export const EMERGENCY_CLEAR_REFUSALS: Readonly<Record<string, string>> = {
  EMERGENCY_NOT_LATCHED: '긴급 정지가 이미 걸려 있지 않습니다. 상태를 새로 읽었습니다',
  TRADING_CONTROL_SEQUENCE_CONFLICT: '그 사이 거래 제어 상태가 바뀌었습니다. 상태를 새로 읽은 뒤 창을 다시 열어 확인하세요',
  OPEN_OR_RESERVED_ORDERS:
    '미체결·예약된 주문이 있어 해제할 수 없습니다. 업비트에서 주문이 모두 끝난 것을 확인한 뒤 다시 시도하세요',
};

export const POSITION_RELEASE_REFUSALS: Readonly<Record<string, string>> = {
  UNKNOWN_SESSION: '서버가 이 세션을 찾지 못했습니다. 세션 목록을 새로 불러오세요',
  NOT_LIVE_SESSION: 'LIVE 세션만 보유 기록을 해제할 수 있습니다',
  SESSION_NOT_STOPPED: '세션이 중지 상태가 아닙니다. 먼저 세션을 종료한 뒤 다시 시도하세요',
  EMERGENCY_LATCHED: '긴급 정지가 걸려 있어 해제할 수 없습니다. 먼저 긴급 정지를 해제하세요',
  OPEN_OR_RESERVED_ORDERS:
    '미체결·예약된 주문이 있어 해제할 수 없습니다. 업비트에서 주문이 모두 끝난 것을 확인한 뒤 다시 시도하세요',
  RELEASE_EXCEEDS_ACCOUNT_POSITION:
    '이 계좌에는 세션들의 기록이 가진 수량만큼의 코인이 남아 있지 않습니다 (같은 마켓의 다른 세션이 이미 팔았습니다). 남은 수량을 넘어서는 해제는 할 수 없습니다',
  NO_POSITION_TO_RELEASE: '이 세션에 해제할 보유 기록이 없습니다. 이미 해제되었을 수 있으니 화면을 새로 불러오세요',
  POSITION_RELEASE_QUANTITY_MISMATCH:
    '서버가 센 이 세션의 보유 수량이 화면의 수량과 다릅니다. 화면을 새로 불러온 뒤 수량을 다시 확인하세요',
};

/* ---------- when the actions are offered ---------- */

/** Offered only while the latest control read says the stop is latched. */
export function clearOffered(status: { emergency_latched?: boolean } | null | undefined): boolean {
  return status?.emergency_latched === true;
}

function positive(value: string | null | undefined): boolean {
  if (typeof value !== 'string') return false;
  try {
    const parsed = new Decimal(value);
    return parsed.isFinite() && parsed.greaterThan(0);
  } catch {
    return false;
  }
}

export type ReleaseOffer = { kind: 'offered'; quantity: string };

/**
 * A STOPPED LIVE session whose own remaining quantity (the review's `strategy_quantity`, the
 * session's net fills, not the account balance) is positive. A review the server says was cut short
 * has no trustworthy quantity, so nothing is offered then. The server re-checks the quantity.
 */
export function deriveReleaseOffer(
  session: Pick<AutomationSessionView, 'mode' | 'state'> | null | undefined,
  dashboard: Pick<AutomationOperationalDashboard, 'review' | 'review_limit_reached'> | null | undefined,
): ReleaseOffer | null {
  if (!session || session.mode !== 'LIVE' || session.state !== 'STOPPED') return null;
  if (!dashboard || dashboard.review_limit_reached !== false) return null;
  const quantity = dashboard.review?.strategy_quantity;
  return positive(quantity) ? { kind: 'offered', quantity: quantity as string } : null;
}

/* ---------- review: total PnL when a position was released ---------- */

export const POSITION_RELEASED_UNPRICED = 'POSITION_RELEASED_UNPRICED';

export function releasesOf(
  review: { position_releases?: AutomationReviewPositionRelease[] } | null | undefined,
): AutomationReviewPositionRelease[] {
  return review?.position_releases ?? [];
}
