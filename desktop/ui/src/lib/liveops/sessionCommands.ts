import type { AutomationSessionView, PaperSessionView } from '@/lib/contracts';
import { describeRecoveryReason } from './position/recovery';
import { labelOfSessionState } from './labels';
import type { CommandFailure } from './operatorCommands';

export type SessionAction = 'pause' | 'resume' | 'stop';

/** Per action: `null` when the server accepts it from the state as read, else why not. */
export type SessionOffers = Record<SessionAction, string | null>;

/** What the session's one-session write needs, from one read. */
export interface SessionCommandView {
  sessionId: string;
  state: string;
  sequence: number;
  offers: SessionOffers;
}

const refusedFrom = (state: string, verb: string) => `${labelOfSessionState(state)} 상태에서는 ${verb}할 수 없습니다`;

/**
 * A LIVE session: the server's own `capabilities`, plus the resume conditions its transition also
 * checks but `can_resume` does not carry (emergency latch, fresh balance and feed).
 */
export function liveSessionCommandView(
  session: AutomationSessionView,
  emergencyLatched: boolean,
  /** The server's reason beside its own disabled RESUME step, when it sent one. */
  serverResumeReason: string | null = null,
): SessionCommandView {
  const { state } = session;
  const risk = session.account_risk ?? null;
  const unread = '서버가 이 세션에서 받아들이는 조작을 알리지 않았습니다';
  const resume = (): string | null => {
    if (!risk) return unread;
    if (state !== 'PAUSED') return refusedFrom(state, '재개');
    if (emergencyLatched || risk.risk.emergency_latched) return '긴급 정지가 걸려 있어 재개할 수 없습니다';
    if (!risk.capabilities.can_resume) {
      if (serverResumeReason) return serverResumeReason;
      if (session.recovery_reason) return `복구 사유가 있어 재개할 수 없습니다 · ${describeRecoveryReason(session.recovery_reason)}`;
      if (session.unresolved_order_count > 0) return `미해결 주문 ${session.unresolved_order_count}건이 있어 재개할 수 없습니다`;
      return '서버가 지금은 재개할 수 있다고 알리지 않았습니다';
    }
    if (risk.balance.freshness !== 'FRESH' || risk.feed.freshness !== 'FRESH') return '서버의 잔고나 시세가 새로 갱신되어야 재개할 수 있습니다';
    return null;
  };
  return {
    sessionId: session.session_id,
    state,
    sequence: session.sequence,
    offers: {
      pause: !risk ? unread : risk.capabilities.can_pause ? null : refusedFrom(state, '일시정지'),
      resume: resume(),
      stop: !risk ? unread : risk.capabilities.can_stop ? null : refusedFrom(state, '종료'),
    },
  };
}

const PAPER_STATES = ['RUNNING', 'PAUSED', 'RECOVERY_REQUIRED', 'STOPPED'];

/** A paper session carries no capabilities: this is the store's transition table (`paper_store.rs`). */
export function paperSessionCommandView(session: PaperSessionView): SessionCommandView {
  const { state } = session;
  const known = PAPER_STATES.includes(state);
  const refuse = (verb: string) =>
    !known ? '이 앱이 알지 못하는 세션 상태입니다' : state === 'RECOVERY_REQUIRED' ? `복구가 필요한 상태에서는 ${verb}할 수 없습니다` : refusedFrom(state, verb);
  return {
    sessionId: session.session_id,
    state,
    sequence: session.sequence,
    offers: {
      pause: state === 'RUNNING' ? null : refuse('일시정지'),
      resume: state === 'PAUSED' || (state === 'RECOVERY_REQUIRED' && session.recovery_cause === 'FEED_GAP') ? null : refuse('재개'),
      stop: known && state !== 'STOPPED' ? null : refuse('종료'),
    },
  };
}

/** Refusals the server makes before it records anything. */
const REFUSALS: Readonly<Record<string, string>> = {
  CONFLICT: '서버가 세션의 현재 상태와 맞지 않는다며 거절했습니다. 새로 읽은 상태를 확인한 뒤 다시 시도하십시오',
  BLOCKED_EVIDENCE:
    '서버가 재개 조건이 갖춰지지 않았다며 거절했습니다. 거래 제어가 실행 중이고, 실주문 실행이 허용되고, 전략 채택 승인이 유효하고, 잔고와 시세가 최신이고, 손실 한도에 걸리지 않아야 합니다',
  INVALID_CONFIG: '서버가 이 세션에는 이 요청을 받아들이지 않는다며 거절했습니다. 세션 목록을 새로 불러오십시오',
};

/** A tool error naming a pre-commit refusal is a refusal; anything else may have applied. */
export function classifySessionFailure(error: unknown): CommandFailure {
  const payload = (error as { payload?: { error_code?: unknown } | null } | null)?.payload;
  const code = typeof payload?.error_code === 'string' ? payload.error_code : null;
  const text = code !== null && Object.hasOwn(REFUSALS, code) ? REFUSALS[code] : undefined;
  return code !== null && text !== undefined ? { kind: 'refused', code, text, known: true } : { kind: 'unknown', code };
}
