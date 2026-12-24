import type {
  AutomationSessionState,
  PaperMarketWsStatusDto,
  PaperOverviewResponse,
  PaperSessionOverviewDto,
  PaperSessionView,
  PaperWsBannerDto,
} from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import type { BadgeTone } from '@/components/ui/Primitives';
import type { StatusGlyphKind } from '@/components/ui/StatusGlyph';
import { labelOfSessionState } from '@/lib/liveops/labels';
import { attentionReason, sessionGroup, type SessionGroup } from '../now/mode';

/** Tier T2: each destructive action names what it will do and to how many before it runs. */
export type PaperConfirm =
  | { kind: 'stop-all' }
  | { kind: 'prune-stopped' }
  | { kind: 'delete'; entry: PaperSessionOverviewDto }
  | { kind: 'stop-one'; entry: PaperSessionOverviewDto };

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

export function paperWsBannerPresentation(
  banner: PaperWsBannerDto,
): { glyph: StatusGlyphKind; tone: BadgeTone; headlineKo: string } {
  if (banner.is_recovering) {
    return {
      glyph: 'stale',
      tone: 'warn',
      headlineKo: '연결 단절 감지 → 끊긴 시간 구간 REST 캔들 보충 중',
    };
  }
  if (banner.state === 'READY') {
    return {
      glyph: 'ok',
      tone: 'ok',
      headlineKo: '실시간 Upbit WebSocket 수신 중',
    };
  }
  if (banner.state === 'CONNECTING') {
    return {
      glyph: 'off',
      tone: 'muted',
      headlineKo: 'Upbit WebSocket 실시간 시세 접속 중…',
    };
  }
  if (banner.state === 'STALE' || banner.state === 'ERROR') {
    return {
      glyph: 'error',
      tone: 'err',
      headlineKo: '실시간 시세 수신 지연 감지 · 재연결 후 끊긴 구간을 REST 확정봉으로 자동 보충합니다',
    };
  }
  return {
    glyph: 'off',
    tone: 'muted',
    headlineKo:
      '활성 실시간 구독 대기 중 · AI 에이전트가 모의투자를 시작하면 Upbit WebSocket 시세와 단절 시 REST 자동 보충이 즉시 가동됩니다',
  };
}

const PAPER_MARKET_WS_BADGE: Record<PaperMarketWsStatusDto, { label: string; tone: BadgeTone }> = {
  RECOVERING_REST: { label: 'REST 구간 보충 중', tone: 'warn' },
  CONFIRMING_REST: { label: 'REST 확정봉 교차검증 중', tone: 'warn' },
  SESSION_STOPPED: { label: '세션 종료', tone: 'muted' },
  SESSION_PAUSED: { label: '일시정지', tone: 'warn' },
  REALTIME_OK: { label: '실시간 WS 정상', tone: 'ok' },
  FEED_DELAYED: { label: '시세 지연 · 복구 대기', tone: 'warn' },
  CONNECTING: { label: 'WS 연결 대기', tone: 'muted' },
};

export function paperMarketWsBadge(
  status: PaperMarketWsStatusDto | string | null | undefined,
): { label: string; tone: BadgeTone } {
  if (status && Object.hasOwn(PAPER_MARKET_WS_BADGE, status)) {
    return PAPER_MARKET_WS_BADGE[status as PaperMarketWsStatusDto];
  }
  return { label: '—', tone: 'muted' };
}

export function formatKstHm(utcIso: string): string {
  const ms = Date.parse(utcIso);
  if (!Number.isFinite(ms)) return '—';
  const kst = new Date(ms + 9 * 3_600_000);
  const hh = String(kst.getUTCHours()).padStart(2, '0');
  const mm = String(kst.getUTCMinutes()).padStart(2, '0');
  return `${hh}:${mm}`;
}

export function formatDurationKo(durationMs: number): string {
  if (!Number.isFinite(durationMs) || durationMs < 0) return '—';
  if (durationMs < 1000) return `${Math.round(durationMs)}ms`;
  if (durationMs < 60_000) {
    const tenths = Math.floor((durationMs + 50) / 100);
    return `${Math.floor(tenths / 10)}.${tenths % 10}초`;
  }
  const secs = Math.floor((durationMs + 500) / 1000);
  return `${Math.floor(secs / 60)}분 ${secs % 60}초`;
}

export function formatAgeSecondsKo(iso: string | null | undefined): string {
  if (!iso) return '수신 대기';
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return formatClock(iso);
  const diffSec = Math.max(0, (Date.now() - ms) / 1000);
  // Round once and branch on what is printed, so 59.96 s is "1분 0초", never "60.0초".
  const tenths = Math.round(diffSec * 10) / 10;
  if (tenths < 60) return `${tenths.toFixed(1)}초 전`;
  const total = Math.round(diffSec);
  if (total < 3600) return `${Math.floor(total / 60)}분 ${total % 60}초 전`;
  return formatClock(iso);
}

/** Minimal fallback adapter used ONLY when unit-test mocks do not implement `/desktop/ui/paper-overview`. */
export function fallbackOverviewFromSessions(items: PaperSessionView[]): PaperOverviewResponse {
  const activeCount = items.filter((s) => s.state !== 'STOPPED').length;
  return {
    active_count: activeCount,
    stopped_count: items.length - activeCount,
    ws_banner: {
      state: 'IDLE',
      is_recovering: false,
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
      market_views: session.markets.map((m) => ({
        market: m.market,
        ws_status:
          session.state === 'STOPPED'
            ? 'SESSION_STOPPED'
            : session.state === 'PAUSED'
              ? 'SESSION_PAUSED'
              : m.freshness === 'LIVE'
                ? 'REALTIME_OK'
                : 'CONNECTING',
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
