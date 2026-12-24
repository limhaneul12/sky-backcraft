import type {
  LiveActionWho,
  LiveNextActionId,
  LiveStatusProjection,
  LiveStatusState,
} from '@/lib/contracts/live-status';
import { sinceRefresh } from '@/components/ui/RelativeTime';
import type { ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import type { LiveOpsGlyph } from '@/lib/liveops/labels';
import type { SendResolved } from '@/lib/liveops/sendState';
import { activeWindowFields } from './liveWorkspaceHelpers';

/**
 * The band is the server's `live_status` rendered. The only logic here is presentation (tone and
 * glyph per state, the who caption) and a small overlay for what the server cannot know: this
 * screen's own read is missing, failed or stale, the sign-in expired, the two live-send reads
 * disagree, or the shell already latched an emergency stop. The overlay never calls the server
 * and never decides anything about the market.
 */
export type BandTone = 'neutral' | 'warn' | 'err' | 'unknown';
export type BandActionId = Exclude<LiveNextActionId, 'NONE'>;

export interface BandPrimary {
  id: BandActionId;
  label: string;
  enabled: boolean;
  /** Plain reason shown beside a disabled button; never a raw code. */
  disabledReason: string | null;
  /** The session the step acts on, as the server named it. */
  targetSessionId: string | null;
}

export interface LiveStatusBand {
  /** The server state, or `overlay:<cause>`; a change is a new live region. */
  key: string;
  tone: BandTone;
  glyph: LiveOpsGlyph;
  title: string;
  cause: string;
  /** Read-only strategy window, e.g. "전략 시간 · 12-16 09:00:00부터 12-16 15:00:00까지". */
  windowLine: string | null;
  primary: BandPrimary | null;
  who: LiveActionWho;
  /** A held position that nothing is watching: announced as an alert. */
  alert: boolean;
}

export const WHO_CAPTION: Record<LiveActionWho, string> = {
  NONE: '지금 할 일 없음',
  AI: 'AI가 합니다',
  AI_OR_OWNER: 'AI 또는 직접',
  OWNER_DESKTOP: '직접 · 데스크톱에서만',
};

/** Tone is about how much attention the state asks for; an alert always asks for the most. */
const STATE_TONE: Record<LiveStatusState, BandTone> = {
  RUNNING: 'neutral',
  PAUSED: 'neutral',
  NEEDS_RECONCILIATION: 'warn',
  ACCOUNT_FEED_DOWN: 'warn',
  NO_SESSION: 'neutral',
  WINDOW_ENDED_GUARDING_STOP: 'neutral',
  OUTSIDE_WINDOW: 'neutral',
  STOPPED_HOLDING_RECORD: 'warn',
  STOPPED: 'neutral',
  FAULTED: 'err',
  NEEDS_ATTENTION: 'warn',
  ENTRY_BLOCKED: 'warn',
  EMERGENCY_STOPPED: 'err',
  UNKNOWN: 'unknown',
};

const CALM_OK: ReadonlySet<LiveStatusState> = new Set(['RUNNING', 'WINDOW_ENDED_GUARDING_STOP']);

function glyphOf(state: LiveStatusState | null, tone: BandTone): LiveOpsGlyph {
  if (state === 'EMERGENCY_STOPPED') return 'estop';
  if (tone === 'err') return 'error';
  if (tone === 'warn') return 'warn';
  if (tone === 'unknown') return 'unknown';
  return state && CALM_OK.has(state) ? 'ok' : 'off';
}

/** `resumeBlock`: why this screen would not send a resume, or `null`. ACK and RELEASE are relabelled by the caller as a way to 계좌. */
export function bandOfStatus(status: LiveStatusProjection, refreshing: boolean, resumeBlock: string | null = null): LiveStatusBand {
  const tone = status.alert ? 'err' : STATE_TONE[status.state];
  const action = status.next_action;
  let primary: BandPrimary | null = null;
  if (action.id !== 'NONE') {
    const localBlock = action.id === 'REFRESH' ? (refreshing ? '불러오는 중입니다' : null) : action.id === 'RESUME' ? resumeBlock : null;
    const enabled = action.enabled && localBlock === null;
    primary = {
      id: action.id,
      label: action.label_ko,
      enabled,
      disabledReason: enabled
        ? null
        : !action.enabled
          ? (action.disabled_reason_ko ?? '지금은 할 수 없습니다')
          : (localBlock ?? '지금은 할 수 없습니다'),
      targetSessionId: action.target_session_id,
    };
  }
  const window = status.strategy_window;
  const windowField = window ? activeWindowFields({ active_from: window.active_from ?? undefined, active_until: window.active_until ?? undefined })[0] : undefined;
  return {
    key: status.state,
    tone,
    glyph: glyphOf(status.state, tone),
    title: status.headline_ko,
    cause: status.cause_ko,
    windowLine: windowField ? `${windowField.label} · ${windowField.value}` : null,
    primary,
    who: action.who,
    alert: status.alert,
  };
}

export interface OverlayInput {
  status: LiveStatusProjection | null;
  /** The shell's own emergency latch (the bundle's is already inside the server status). */
  shellEmergencyLatched: boolean;
  authExpired: boolean;
  controlFreshness: ControlFreshnessView;
  bundleFailed: boolean;
  send: SendResolved;
  refreshing: boolean;
}

const HELD_UNKNOWN_TAIL = '보유한 코인이 있다면 업비트에서 직접 확인하십시오';

/** The last server status asked for the most attention: an overlay over it keeps the alert. */
function alarmOf(status: LiveStatusProjection | null): boolean {
  return status !== null && (status.alert || STATE_TONE[status.state] === 'err');
}

function refreshPrimary(refreshing: boolean): BandPrimary {
  return {
    id: 'REFRESH',
    label: '새로고침',
    enabled: !refreshing,
    disabledReason: refreshing ? '불러오는 중입니다' : null,
    targetSessionId: null,
  };
}

function unknownBand(key: string, cause: string, refreshing: boolean, last: LiveStatusProjection | null): LiveStatusBand {
  const alarm = alarmOf(last);
  return {
    key: `overlay:${key}`,
    tone: alarm ? 'err' : 'unknown',
    glyph: alarm && last ? glyphOf(last.state, 'err') : 'unknown',
    title: '상태를 확인하지 못했습니다',
    cause: `${cause}${alarm && last ? ` · 마지막으로 읽은 상태는 "${last.headline_ko}"였습니다` : ''} · ${HELD_UNKNOWN_TAIL}`,
    windowLine: null,
    primary: refreshPrimary(refreshing),
    who: 'OWNER_DESKTOP',
    alert: alarm,
  };
}

/**
 * A band for a state only this screen can see, or null to show the server's. Fail-closed order:
 * an emergency latch, then a read that is missing, failed, stale or unauthenticated, then a
 * live-send switch the two reads disagree about (which only withholds a calm RUNNING). None of
 * them is calmer than the last server status: an alert stays an alert.
 */
export function overlayBand(input: OverlayInput): LiveStatusBand | null {
  const { status, controlFreshness, refreshing } = input;
  const failed = input.bundleFailed || controlFreshness.kind === 'FAILED';
  const stale = controlFreshness.isStale || controlFreshness.kind === 'STALE';
  // A server EMERGENCY_STOPPED that could not be read again no longer says it; the shell's fresh latch does.
  if (input.shellEmergencyLatched && (status?.state !== 'EMERGENCY_STOPPED' || input.authExpired || failed || stale)) {
    return {
      key: 'overlay:emergency',
      tone: 'err',
      glyph: 'estop',
      title: '긴급 정지가 걸려 있습니다',
      cause: '새 주문은 물론 손절 주문도 나가지 않습니다. 상단 "긴급 정지" 창에서 사유를 적어 해제합니다',
      windowLine: null,
      primary: failed || stale ? refreshPrimary(refreshing) : null,
      who: 'OWNER_DESKTOP',
      alert: true,
    };
  }
  if (input.authExpired) return unknownBand('auth', '백엔드 인증이 만료되어 최신 상태를 읽을 수 없습니다', refreshing, status);
  if (failed) {
    // With no status there is no last value below to point at.
    const cause = status ? '마지막 읽기가 실패했습니다. 아래 값은 마지막으로 읽은 값입니다' : '실거래 세션 상태를 읽지 못했습니다';
    return unknownBand('failed', cause, refreshing, status);
  }
  if (stale) {
    return unknownBand('stale', `상태를 ${sinceRefresh(controlFreshness.ageMs)}. 새로 불러온 뒤에 판단하십시오`, refreshing, status);
  }
  // A server that sends no status reads as unknown, never as calm.
  if (!status) return unknownBand('missing', '실거래 세션 상태를 아직 읽지 못했습니다', refreshing, null);
  if (status.state === 'RUNNING' && (input.send === 'unknown' || input.send === 'disagree')) {
    return unknownBand('send', '실주문 전송 스위치의 상태를 확인하지 못했습니다. 상단 칩의 값과 이 화면의 값이 같아질 때까지 기다리십시오', refreshing, status);
  }
  return null;
}
