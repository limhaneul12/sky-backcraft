import type { AutomationAccountFlowAffectedSession } from '@/lib/contracts';
import { readErrorCode } from './accountFlowAckRefusal';

/** What the acknowledgement does to each session on the account, and resuming an affected one. */

/** The backend's reason on a session held because the account flow was unexplained. */
const ACCOUNT_FLOW_RECONCILIATION_REASON = 'LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION';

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
function describeResumeFailure(error: unknown): string {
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
