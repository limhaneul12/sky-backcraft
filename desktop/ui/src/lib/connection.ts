import type { RealtimeConnectionState, RealtimeStatus } from '@/lib/contracts';
import type { StatusGlyphKind } from '@/components/ui/StatusGlyph';
import type { BadgeTone } from '@/components/ui/StatusBadge';
import { isRealtimeChannelDisconnected, isRealtimeStatusDisconnected, type StreamHealth } from '@/state/workbench';

/**
 * One vocabulary for connectivity, used by the top rail, the footer and the health drawer.
 * "서버" is the app's own event stream from the local backend; "시세" and "계좌" are the two
 * Upbit WebSocket feeds the backend holds.
 */
export interface ConnectionView {
  glyph: StatusGlyphKind;
  label: string;
}

function isAccountAuthFailure(state: RealtimeConnectionState | undefined, code?: string | null) {
  return state === 'ERROR' && code === 'AUTHENTICATION';
}

/** Combined chip: the backend event stream first, then whether Upbit is reachable. */
export function realtimeChip(input: {
  hasClient: boolean;
  authExpired: boolean;
  streamHealth: StreamHealth;
  status: RealtimeStatus | null;
}): ConnectionView {
  if (input.authExpired) return { glyph: 'error', label: '서버 인증 만료' };
  if (!input.hasClient) return { glyph: 'off', label: '서버 미연결' };
  switch (input.streamHealth) {
    case 'OPEN':
      if (isAccountAuthFailure(input.status?.private.state, input.status?.private.failure_code)) {
        return { glyph: 'error', label: '업비트 계좌 인증 실패' };
      }
      return isRealtimeStatusDisconnected(input.status)
        ? { glyph: 'warn', label: '업비트 연결 이상' }
        : { glyph: 'ok', label: '실시간 수신 중' };
    case 'STALE_STREAM':
      return { glyph: 'warn', label: '실시간 지연' };
    case 'RECONNECTING':
      return { glyph: 'error', label: '서버 재연결 중' };
    case 'CONNECTING':
      return { glyph: 'progress', label: '서버 접속 중' };
    case 'AUTH_EXPIRED':
      return { glyph: 'error', label: '서버 인증 만료' };
    default:
      return { glyph: 'off', label: '실시간 대기' };
  }
}

/** The backend event stream alone (footer and drawer header). */
export function serverStreamView(health: StreamHealth): ConnectionView {
  switch (health) {
    case 'OPEN':
      return { glyph: 'ok', label: '서버 연결 정상' };
    case 'STALE_STREAM':
      return { glyph: 'stale', label: '서버 연결 지연' };
    case 'RECONNECTING':
      return { glyph: 'error', label: '서버 재연결 중' };
    case 'CONNECTING':
      return { glyph: 'progress', label: '서버 접속 중' };
    case 'AUTH_EXPIRED':
      return { glyph: 'error', label: '서버 인증 만료' };
    default:
      return { glyph: 'off', label: '서버 대기' };
  }
}

export type FeedKind = 'market' | 'account';

/**
 * Korean state name of one feed. `RECOVERING` means a market feed is refilling the candles it
 * missed; an account feed has no candles, so it is only "복구 중".
 */
export function feedStateLabel(
  state: RealtimeConnectionState | undefined,
  feed: FeedKind,
  failureCode?: string | null,
): string {
  switch (state) {
    case 'READY':
      return '정상';
    case 'IDLE':
      return '대기 (구독 없음)';
    case 'CONNECTING':
      return '접속 중';
    case 'RECOVERING':
      return feed === 'market' ? '단절 구간 시세 복구 중' : '연결 복구 중';
    case 'STALE':
      return '수신 지연';
    case 'ERROR':
      return feed === 'account' && isAccountAuthFailure(state, failureCode) ? '인증 실패' : '오류';
    default:
      return '미확인';
  }
}

export function feedStateGlyph(state: RealtimeConnectionState | undefined): StatusGlyphKind {
  switch (state) {
    case 'READY':
      return 'ok';
    case 'CONNECTING':
      return 'progress';
    case 'RECOVERING':
    case 'STALE':
      return 'warn';
    case 'ERROR':
      return 'error';
    case 'IDLE':
      return 'off';
    default:
      return 'unknown';
  }
}

export function feedStateTone(state: RealtimeConnectionState | undefined): BadgeTone {
  switch (state) {
    case 'READY':
      return 'ok';
    case 'CONNECTING':
    case 'RECOVERING':
    case 'STALE':
      return 'warn';
    case 'ERROR':
      return 'err';
    case 'IDLE':
      return 'muted';
    default:
      return 'unknown';
  }
}

/** Footer view of the account feed: what it means for orders, not only its state. */
export function accountFeedView(
  state: RealtimeConnectionState | undefined,
  failureCode?: string | null,
): ConnectionView & { hint?: string } {
  if (isAccountAuthFailure(state, failureCode)) {
    return {
      glyph: 'error',
      label: '계좌 인증 실패 · 주문 반영 지연 가능',
      hint: '업비트 계좌 실시간 연결 인증에 실패했습니다. 업비트 Open API의 Access Key와 Secret Key가 한 쌍인지, 허용 IP와 조회 권한이 맞는지 확인하세요.',
    };
  }
  if (state === 'READY') return { glyph: 'ok', label: '계좌 연결됨' };
  if (isRealtimeChannelDisconnected(state)) {
    return { glyph: 'warn', label: '계좌 연결 끊김 · 주문 반영 지연 가능' };
  }
  if (state === 'CONNECTING') return { glyph: 'progress', label: '계좌 접속 중' };
  // No realtime status at all is unknown, not an idle feed.
  if (state === undefined) return { glyph: 'unknown', label: '계좌 상태 미확인' };
  return { glyph: 'off', label: '계좌 대기' };
}
