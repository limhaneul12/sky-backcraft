import type {
  AutomationSessionState,
  PaperOverviewResponse,
  PaperSessionOverviewDto,
  PaperSessionView,
} from '@/lib/contracts';
import { McpToolError } from '@/lib/api';
import { formatClock } from '@/lib/decimal';
import type { BadgeTone } from '@/components/ui/Primitives';
import { labelOfSessionState } from '@/lib/liveops/labels';
import { attentionReason, sessionGroup, type SessionGroup } from '../now/mode';

export type PaperControl = {
  action: 'pause' | 'resume' | 'stop';
  request_id: string;
  session_id: string;
  expected_sequence: number;
};

/** Tier T2: each destructive action names what it will do and to how many before it runs. */
export type PaperConfirm =
  | { kind: 'stop-all' }
  | { kind: 'prune-stopped' }
  | { kind: 'delete'; entry: PaperSessionOverviewDto }
  | { kind: 'stop-one'; entry: PaperSessionOverviewDto };

/** Accessible name of the roster's overflow menu; focus returns to it once a session is stopped. */
export const ROSTER_MENU_LABEL = '세션 목록 정리';

/** Pre-commit server error codes where no durable paper receipt was written. */
const DEFINITIVE_RESUME_REFUSAL_CODES = new Set([
  'CONFLICT',
  'INVALID_CONFIG',
  'DATA_GAP',
  'BLOCKED_EVIDENCE',
  'RESOURCE_LIMIT',
  'STORAGE_PRESSURE',
  'CONTRACT_PARSE',
]);

const TRANSIENT_RESUME_PREFLIGHT_CODES = new Set([
  'NETWORK_UNAVAILABLE',
  'RATE_LIMITED',
  'TEMPORARILY_BLOCKED',
  'CAPACITY_EXCEEDED',
  'CANCELLED',
]);

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null;
}

/** The server's `error_code` on a failed paper write, when it named one. */
export function paperErrorCode(err: unknown): string | null {
  return err instanceof McpToolError && isRecord(err.payload) && typeof err.payload.error_code === 'string'
    ? err.payload.error_code
    : null;
}

/**
 * The operator message when the server definitively refused a resume (no durable receipt was
 * written, so the request is not ambiguous); null when the outcome is unknown.
 */
export function resumeRefusalMessage(errorCode: string | null): string | null {
  if (errorCode === null) return null;
  if (TRANSIENT_RESUME_PREFLIGHT_CODES.has(errorCode)) {
    return '누락 시세 확인에 실패해 재개가 적용되지 않았습니다. 최신 세션 상태를 확인한 뒤 다시 시도하십시오.';
  }
  if (DEFINITIVE_RESUME_REFUSAL_CODES.has(errorCode)) {
    return '서버가 재개 요청을 거절했습니다. 최신 세션 상태와 복구 사유를 확인하십시오.';
  }
  return null;
}

export function recoveryHint(session: PaperSessionView): string | null {
  if (session.state !== 'RECOVERY_REQUIRED') return null;
  if (session.recovery_cause === 'FEED_GAP') {
    return '시세 수신이 끊겼습니다. 서버가 최근 확정 봉을 확인해 누락 구간을 모두 채울 수 있을 때만 재개합니다. 지난 구간에 모의 주문을 만들지 않습니다.';
  }
  if (session.recovery_cause === 'PROVIDER_GAP') {
    return '거래소에서 제공하지 않은 구간이 있습니다. 서버가 해당 구간을 검증하기 전에는 직접 재개할 수 없습니다.';
  }
  return '복구 사유를 확인할 수 없어 직접 재개할 수 없습니다.';
}

/** An applied resume may still leave the session waiting for more candles. */
export function resumeState(response: unknown, request: PaperControl): PaperSessionView['state'] | null {
  if (!isRecord(response)) return null;
  const { receipt, session } = response;
  if (!isRecord(receipt) || !isRecord(session) ||
      receipt.action !== 'resume' || receipt.request_id !== request.request_id ||
      receipt.session_id !== request.session_id || session.session_id !== request.session_id ||
      receipt.expected_sequence !== request.expected_sequence ||
      (receipt.outcome !== 'APPLIED' && receipt.outcome !== 'REPLAYED') ||
      typeof receipt.sequence !== 'number' || !Number.isSafeInteger(receipt.sequence) ||
      receipt.sequence <= request.expected_sequence ||
      typeof session.sequence !== 'number' || !Number.isSafeInteger(session.sequence) ||
      session.sequence < receipt.sequence) return null;
  const state = session.state;
  return state === 'RUNNING' || state === 'RECOVERY_REQUIRED' || state === 'STOPPED' || state === 'PAUSED'
    ? state : null;
}

const PAPER_STATE: Record<string, { label: string; tone: BadgeTone }> = {
  RUNNING: { label: labelOfSessionState('RUNNING'), tone: 'ok' },
  PAUSED: { label: labelOfSessionState('PAUSED'), tone: 'muted' },
  STOPPED: { label: labelOfSessionState('STOPPED'), tone: 'muted' },
  RECOVERY_REQUIRED: { label: '복구 필요', tone: 'warn' },
};

/** Paper state in the same closed vocabulary as the live list; an unrecognised code is 상태 미상. */
export function paperStateBadge(state: string): { label: string; tone: BadgeTone; known: boolean } {
  const known = PAPER_STATE[state];
  return known ? { ...known, known: true } : { label: '상태 미상', tone: 'unknown', known: false };
}

/** Markets of a running session whose feed is late or gone. */
const staleMarkets = (session: PaperSessionView) =>
  session.state === 'RUNNING' ? session.markets.filter((m) => m.freshness === 'STALE' || m.freshness === 'OFFLINE') : [];

/** Grouped as on 홈, plus a running session with a stale feed, which needs a look. */
export function paperSessionGroup(session: PaperSessionView): SessionGroup {
  const group = sessionGroup({ state: session.state as AutomationSessionState });
  return group === 'running' && staleMarkets(session).length > 0 ? 'attention' : group;
}

/** One line on why a paper session is in the attention group. */
export function paperAttentionReason(session: PaperSessionView): string {
  if (session.state === 'RECOVERY_REQUIRED') {
    if (session.recovery_cause === 'FEED_GAP') return '시세 수신이 끊겨 구간 복구가 필요합니다';
    if (session.recovery_cause === 'PROVIDER_GAP') return '거래소가 주지 않은 구간을 확인해야 합니다';
    return '복구가 필요하지만 사유를 받지 못했습니다';
  }
  const stale = staleMarkets(session);
  if (stale.length > 0) return `시세가 늦게 들어옵니다 · ${stale.map((m) => m.market).join(', ')}`;
  return attentionReason({ state: session.state as AutomationSessionState, unresolved_order_count: 0 });
}

/** The newest time the session reported anything, epoch ms; null when the read has none. */
export function paperUpdatedAtMs(session: PaperSessionView): number | null {
  const times = [session.last_evaluated_at, session.stopped_at, ...session.markets.map((m) => m.last_source_event_at)]
    .map((iso) => (iso ? Date.parse(iso) : NaN))
    .filter(Number.isFinite);
  return times.length > 0 ? Math.max(...times) : null;
}

/** "KRW-BTC" -> "BTC": the unit of the market's quantities. */
export const baseAsset = (market: string) => market.split('-')[1] ?? market;

export function toBadgeTone(tone: string): BadgeTone {
  if (tone === 'ok' || tone === 'warn' || tone === 'err' || tone === 'info') {
    return tone;
  }
  return 'muted';
}

export function formatAgeSecondsKo(iso: string | null | undefined): string {
  if (!iso) return '수신 대기';
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return formatClock(iso);
  const diffSec = Math.max(0, (Date.now() - ms) / 1000);
  if (diffSec < 60) return `${diffSec.toFixed(1)}초 전`;
  if (diffSec < 3600) {
    return `${Math.floor(diffSec / 60)}분 ${Math.round(diffSec % 60)}초 전`;
  }
  return formatClock(iso);
}

/** Minimal fallback adapter used ONLY when unit-test mocks do not implement `/desktop/ui/paper-overview`. */
export function fallbackOverviewFromSessions(items: PaperSessionView[]): PaperOverviewResponse {
  const activeCount = items.filter((s) => s.state !== 'STOPPED').length;
  return {
    active_count: activeCount,
    stopped_count: items.length - activeCount,
    ws_banner: {
      tone: 'muted',
      pulse: false,
      headline_ko:
        '활성 실시간 구독 대기 중 · AI 에이전트가 모의투자를 시작하면 Upbit WebSocket 시세와 단절 시 REST 자동 보충이 즉시 가동됩니다',
      events_last_60s: 0,
      last_received_at_utc: null,
      recovery_pages_scanned: null,
      recovery_page_limit: null,
    },
    recent_reconnects: [],
    sessions: items.map((session) => ({
      session,
      strategy_name: session.policy_ref.policy_id,
      rules_summary: '',
      interval_label_ko: session.decision_interval,
      state_label_ko: session.state,
      state_tone: 'muted',
      market_views: session.markets.map((m) => ({
        market: m.market,
        ws_status_label_ko: m.freshness,
        ws_status_tone: 'muted',
        return_ratio: null,
        last_ws_received_at_utc: m.last_source_event_at,
        recovery_progress: null,
      })),
    })),
  };
}

export function confirmCopyFor(
  confirm: PaperConfirm | null,
  counts: { activeCount: number; stoppedCount: number },
) {
  if (!confirm) return null;
  if (confirm.kind === 'stop-all') {
    return {
      title: '진행 중인 모의투자 세션을 모두 종료',
      description: '종료한 모의투자 세션은 다시 시작할 수 없습니다. 기록은 남습니다.',
      count: counts.activeCount,
      confirmLabel: `세션 ${counts.activeCount}건 종료`,
      irreversible: '종료한 세션은 재개할 수 없습니다.',
    };
  }
  if (confirm.kind === 'prune-stopped') {
    return {
      title: '종료된 모의투자 세션을 모두 삭제',
      description: '종료된 모의투자 세션과 그 기록을 이 기기에서 지웁니다. 실주문과 실계좌에는 영향이 없습니다.',
      count: counts.stoppedCount,
      confirmLabel: `세션 ${counts.stoppedCount}건 삭제`,
      irreversible: '삭제한 세션과 기록은 되돌릴 수 없습니다.',
    };
  }
  if (confirm.kind === 'stop-one') {
    return {
      title: '모의투자 세션 종료',
      description: `${confirm.entry.strategy_name} · ${confirm.entry.session.session_id}`,
      count: 1,
      confirmLabel: '세션 1건 종료',
      irreversible: '종료한 모의투자 세션은 다시 시작할 수 없습니다. 기록은 남습니다.',
    };
  }
  return {
    title: '모의투자 세션 삭제',
    description: `${confirm.entry.strategy_name} · ${confirm.entry.session.session_id}`,
    count: 1,
    confirmLabel: '세션 1건 삭제',
    irreversible: '삭제한 세션과 기록은 되돌릴 수 없습니다.',
  };
}
