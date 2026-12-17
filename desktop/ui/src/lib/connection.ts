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

/** Only server-classified, current failures. The same signal may originate in REST or WebSocket. */
function accountAuthHint(state: RealtimeConnectionState | undefined, code?: string | null) {
  if (state !== 'ERROR') return undefined;
  switch (code) {
    case 'AUTHENTICATION_IP':
      return '업비트가 접속 IP를 허용하지 않았습니다. 업비트 Open API에서 이 Mac의 현재 공인 IP를 허용한 뒤 ‘계좌 연결 재시작’을 누르십시오.';
    case 'AUTHENTICATION_SCOPE':
      return '업비트 API 키의 권한이 부족합니다. 계좌와 주문 조회 권한을 확인한 뒤 ‘계좌 연결 재시작’을 누르십시오.';
    case 'AUTHENTICATION_KEY':
      return '업비트가 API 키 또는 서명을 확인하지 못했습니다. Access Key와 Secret Key가 한 쌍인지 확인하고, 교체가 필요하면 서버를 중지한 뒤 ‘서버 · 시스템’에서 변경하십시오.';
    case 'AUTHENTICATION_EXPIRED':
      return '업비트 API 키가 만료됐습니다. 새 키를 발급한 뒤 서버를 중지하고 ‘서버 · 시스템’에서 교체하십시오.';
    case 'AUTHENTICATION_TOKEN':
      return '업비트가 요청 인증을 거부했습니다. ‘계좌 연결 재시작’ 후에도 반복되면 API 키와 앱의 서명 처리를 확인하십시오.';
    case 'AUTHENTICATION':
      return '업비트 계좌 인증에 실패했습니다. Access Key와 Secret Key가 한 쌍인지, 허용 IP와 조회 권한이 맞는지 확인하십시오. 허용 IP를 변경했다면 ‘계좌 연결 재시작’을 누르십시오.';
    default:
      return undefined;
  }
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
      if (accountAuthHint(input.status?.private.state, input.status?.private.failure_code)) {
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
      return feed === 'account' && accountAuthHint(state, failureCode) ? '인증 실패' : '오류';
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
  const hint = accountAuthHint(state, failureCode);
  if (hint) {
    return {
      glyph: 'error',
      label: '계좌 인증 실패 · 주문 반영 지연 가능',
      hint: hint + ' ‘즉시 갱신’은 상태만 조회합니다.',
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
