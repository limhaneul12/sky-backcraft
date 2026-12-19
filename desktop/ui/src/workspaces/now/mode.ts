import type { AutomationSessionView, LiveNextAction, TradingControlState } from '@/lib/contracts';
import { labelOfTradingControlState } from '@/lib/liveops/labels';

export type ModeTone = 'ok' | 'idle' | 'warn' | 'fault' | 'unknown';

export interface ModeView {
  tone: ModeTone;
  title: string;
  detail: string;
}

export interface ModeInput {
  connected: boolean;
  authExpired: boolean;
  emergencyLatched: boolean;
  /** `null` until trading control has been read once. Never defaulted to a state. */
  tradingState: TradingControlState | null;
  /** `null` while the roster is unknown. An unknown roster is not an empty one. */
  liveSessions: readonly AutomationSessionView[] | null;
  /** The server's one-line cause for the session being watched, when there is one. */
  causeKo: string | null;
}

/** A session that still needs attention or is still doing work; everything else is history. */
export function isActiveSession(session: Pick<AutomationSessionView, 'state'>): boolean {
  return session.state === 'RUNNING' || session.state === 'PAUSED' || session.state === 'NEEDS_RECONCILIATION';
}

/**
 * The one sentence at the top of 지금. Order matters: a fault outranks everything, an unknown read
 * outranks a calm statement, and "paused" is said before "running" so a stale session count never
 * reads as AI activity.
 */
export function deriveMode(input: ModeInput): ModeView {
  if (!input.connected) {
    return { tone: 'unknown', title: '서버에 연결되어 있지 않습니다', detail: '연결되면 상태를 읽어 보여 드립니다.' };
  }
  if (input.authExpired) {
    return {
      tone: 'fault',
      title: '인증이 만료되어 제어가 잠겼습니다',
      detail: '세션이 돌고 있는지 확인할 수 없습니다. 앱을 다시 연결해야 합니다.',
    };
  }
  if (input.emergencyLatched) {
    return {
      tone: 'fault',
      title: '긴급 정지가 걸려 있습니다',
      detail: '이 서버는 청산과 손절을 포함해 어떤 주문도 보내지 않습니다. 해제는 사람만 할 수 있습니다.',
    };
  }
  if (input.tradingState === null) {
    return { tone: 'unknown', title: '거래 제어 상태를 확인하는 중입니다', detail: '읽기가 끝나기 전에는 상태를 단정하지 않습니다.' };
  }
  const sessions = input.liveSessions;
  if (sessions === null) {
    return { tone: 'unknown', title: '세션 목록을 확인하는 중입니다', detail: '목록을 읽기 전에는 운용 여부를 단정하지 않습니다.' };
  }
  const needsRecon = sessions.filter((s) => s.state === 'NEEDS_RECONCILIATION').length;
  if (needsRecon > 0) {
    return {
      tone: 'warn',
      title: `계좌와 주문 대조가 필요한 세션 ${needsRecon}개`,
      detail: '대조가 끝나기 전에는 이 세션이 새 주문을 내지 않습니다.',
    };
  }
  if (input.tradingState === 'PAUSED' || input.tradingState === 'STANDBY') {
    return {
      tone: 'idle',
      title: `거래 제어 ${labelOfTradingControlState(input.tradingState)}`,
      detail: 'AI가 새 주문을 시작하지 못합니다. 열린 포지션은 그대로입니다.',
    };
  }
  if (input.tradingState === 'DISABLED_BY_CONFIG') {
    return { tone: 'idle', title: '서버 설정으로 실주문이 꺼져 있습니다', detail: '설정을 바꾸기 전에는 어떤 세션도 주문하지 않습니다.' };
  }
  const running = sessions.filter((s) => s.state === 'RUNNING');
  if (running.length > 0) {
    return {
      tone: 'ok',
      title: 'AI가 운용 중입니다',
      detail: input.causeKo ?? `${running.map((s) => `${s.market} ${s.decision_interval}`).join(' · ')} 세션 ${running.length}개가 실행 중입니다.`,
    };
  }
  return { tone: 'idle', title: 'AI 대기 중입니다', detail: '실행 중인 실거래 세션이 없습니다.' };
}

export interface OwnerItem {
  id: string;
  title: string;
  detail: string;
  /** What the button does. `null` means the owner has nothing to press, only to know. */
  actionLabel: string | null;
  action: 'CLEAR_ESTOP' | 'OPEN_SEND_SWITCH' | 'OPEN_SESSION' | null;
  sessionId?: string;
}

export interface OwnerItemsInput {
  emergencyLatched: boolean;
  /** `null` until read; an unread switch is never reported as off. */
  liveSendEnabled: boolean | null;
  tradingState: TradingControlState | null;
  runningSessionCount: number;
  nextAction: Pick<LiveNextAction, 'who' | 'id' | 'label_ko' | 'disabled_reason_ko' | 'target_session_id'> | null;
}

/** Only what the server or the control reads say a human must do. Nothing is invented here. */
export function deriveOwnerItems(input: OwnerItemsInput): OwnerItem[] {
  const items: OwnerItem[] = [];
  if (input.emergencyLatched) {
    items.push({
      id: 'estop',
      title: '긴급 정지를 해제해야 합니다',
      detail: '해제하면 거래 제어는 일시정지, 실주문 전송은 꺼짐으로 시작합니다. 세션은 움직이지 않습니다.',
      actionLabel: '긴급 정지 해제',
      action: 'CLEAR_ESTOP',
    });
  }
  if (
    !input.emergencyLatched &&
    input.liveSendEnabled === false &&
    input.tradingState === 'RUNNING' &&
    input.runningSessionCount > 0
  ) {
    items.push({
      id: 'send-off',
      title: '실주문 전송이 꺼져 있습니다',
      detail: '세션은 돌고 있지만 주문이 나가지 않습니다. 켜면 전략이 실제 주문을 낼 수 있습니다.',
      actionLabel: '전송 스위치 열기',
      action: 'OPEN_SEND_SWITCH',
    });
  }
  const next = input.nextAction;
  if (next && next.who === 'OWNER_DESKTOP' && next.id !== 'NONE') {
    items.push({
      id: `next-${next.id}`,
      title: next.label_ko,
      detail: next.disabled_reason_ko ?? '데스크톱에서 사람이 확인해야 하는 단계입니다.',
      actionLabel: next.target_session_id ? '활동에서 보기' : null,
      action: next.target_session_id ? 'OPEN_SESSION' : null,
      sessionId: next.target_session_id ?? undefined,
    });
  }
  return items;
}
