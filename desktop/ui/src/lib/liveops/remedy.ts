/**
 * What the operator may be told to do about a block or recovery code.
 *
 * Every next-step sentence in the live-ops UI is a `Remedy`: a typed kind plus a description of
 * the condition. The sentence is rendered here from the two, so a reworded description cannot
 * quietly turn into a different step, and a kind that touches the market or the session can be
 * listed and checked in one table (`remedies.test.ts`).
 *
 * The description states conditions and facts. It never carries an imperative about the market;
 * the step, when there is one, lives in the kind.
 */
export type RemedyKind =
  /** No step is named; the text only describes. */
  | 'none'
  /** Reading the account or screen again is the step. */
  | 'refresh'
  /** The server clears it by itself when the described condition holds; nothing to do here. */
  | 'wait-server'
  /** The operator resumes the session. */
  | 'operator:resume-session'
  /** Trading control has to be started or resumed, in the "거래 제어" block of the live-ops screen. */
  | 'operator:resume-trading-control'
  /** The external deposit or withdrawal is acknowledged (KRW only), then the session resumed. */
  | 'operator:acknowledge-flow'
  /** The session is stopped, then its position claim is released, in that order. */
  | 'operator:release-position'
  /** The value is a server start-up setting. */
  | 'operator:server-setting'
  /** This session cannot be resumed; a new one does not take over its position. */
  | 'operator:new-session'
  /** Only the exchange can be used; this server sends nothing. */
  | 'exchange-manual';

export interface Remedy {
  kind: RemedyKind;
  /** The condition or fact, without an imperative about the market. `null` when there is none. */
  description: string | null;
}

/** What is true of the emergency latch, stated wherever a block says it is set. */
export const EMERGENCY_CLEAR_FACT =
  '긴급 정지는 "긴급 정지" 창에서 사유를 적어 해제할 수 있습니다. 해제해도 거래 제어는 일시정지, 실주문 전송은 꺼진 채로 남습니다';

/** Kinds that name a step affecting the session, trading control or the position. */
export const MARKET_AFFECTING_KINDS: ReadonlySet<RemedyKind> = new Set<RemedyKind>([
  'operator:resume-session',
  'operator:resume-trading-control',
  'operator:acknowledge-flow',
  'operator:release-position',
  'operator:server-setting',
  'operator:new-session',
  'exchange-manual',
]);

export function isMarketAffecting(kind: RemedyKind): boolean {
  return MARKET_AFFECTING_KINDS.has(kind);
}

/**
 * `LIVE_TRADING_DISABLED` is the shared send gate being off whenever a gate exists
 * (`live_order_control_available`), and the fixed start-up policy only when there is none.
 */
export const SEND_OFF_LABEL = '실주문 전송이 꺼져 있습니다';
export const SEND_OFF_STEP = '전송을 켜면 해제됩니다';

/** The fixed sentence a kind adds. Each states what is true, not what will happen afterwards. */
const KIND_SENTENCE: Record<RemedyKind, string | null> = {
  none: null,
  refresh: '새로 불러오면 최신 상태가 반영됩니다',
  'wait-server': '이 앱에서 할 일은 없습니다',
  'operator:resume-session': '세션은 직접 재개해야 합니다',
  'operator:resume-trading-control':
    '거래 제어가 실행 중이 아니면 실투자 화면의 "거래 제어" 블록에서 시작하거나 재개해야 합니다. 그 블록은 방금 읽은 상태가 허용할 때만 조작을 제공합니다',
  'operator:acknowledge-flow':
    '원화와 코인의 외부 변동은 인정할 수 있습니다. 풀린 뒤에도 세션은 직접 재개해야 합니다',
  'operator:release-position':
    '그 세션을 먼저 종료한 뒤, 그 세션의 보유 기록을 해제해야 합니다. 해제는 아무것도 팔지 않고, 되돌릴 수 없습니다',
  'operator:server-setting':
    '이 값은 서버 시작 설정(--live-order-control)이고 서버를 다시 시작해야 바뀝니다. 패키지 앱은 OAuth 인증이며 시스템 · 저장소의 "Trading MCP 노출"이 켜져 있을 때만 이 설정으로 서버를 시작합니다',
  'operator:new-session':
    '중지하십시오. 이 세션이 산 코인이 남아 있으면 먼저 업비트에서 팔거나 데스크톱에서 포지션 기록을 해제한 뒤 새 세션을 시작하십시오. 새 세션은 기존 포지션을 이어받지 않습니다. 시작은 그 계좌·마켓에 실행 중·일시정지·대조 필요 세션이 없고, 코인을 보유한 종료된 세션도 없을 때만 받아들여집니다',
  'exchange-manual': '보유 포지션은 업비트에서 직접 확인하고 처리해야 합니다',
};

/**
 * The step alone, in one short phrase, for a headline that already sits above the full text
 * (the held-position line). It is a function of the kind only, so it cannot drift from it.
 */
const KIND_SHORT: Record<RemedyKind, string | null> = {
  none: null,
  refresh: '새로 불러와야 합니다',
  'wait-server': '서버가 조건을 확인하면 풀립니다',
  'operator:resume-session': '세션을 직접 재개해야 합니다',
  'operator:resume-trading-control': '"거래 제어" 블록에서 거래 제어를 시작하거나 재개해야 합니다',
  'operator:acknowledge-flow': '원화와 코인의 외부 변동은 인정할 수 있습니다',
  'operator:release-position': '세션을 종료한 뒤 그 세션의 보유 기록을 해제해야 합니다',
  'operator:server-setting': '서버 시작 설정이 바뀌어야 합니다',
  'operator:new-session': '재개할 수 없어 중지한 뒤 새 세션이 필요합니다',
  'exchange-manual': '보유 포지션은 업비트에서 직접 처리해야 합니다',
};

export function renderRemedyShort(remedy: Remedy): string | null {
  return KIND_SHORT[remedy.kind];
}

export function renderRemedy(remedy: Remedy): string | null {
  const parts = [remedy.description, KIND_SENTENCE[remedy.kind]].filter(
    (part): part is string => typeof part === 'string' && part !== '',
  );
  return parts.length > 0 ? parts.join('. ') : null;
}

export const remedy = (kind: RemedyKind, description: string | null = null): Remedy => ({ kind, description });
