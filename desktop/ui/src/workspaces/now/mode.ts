import { sinceRefresh } from '@/components/ui/RelativeTime';
import type { AutomationSessionView, LiveNextAction, TradingControlState } from '@/lib/contracts';
import type { LiveStatusProjection, LiveStatusState } from '@/lib/contracts/live-status';
import type { ControlReadHealth } from '@/lib/liveops/tradingControl';
import { intervalLabel, labelOfTradingControlState } from '@/lib/liveops/labels';

export type ModeTone = 'ok' | 'idle' | 'warn' | 'fault' | 'unknown';

/** Which state the hero names. Each has its own headline, tone and drawn glyph. */
export type ModeTier = 'estop' | 'owner' | 'feed' | 'unknown' | 'attention' | 'running' | 'idle';

export interface ModeView {
  tier: ModeTier;
  tone: ModeTone;
  title: string;
  detail: string;
}

export interface ModeInput {
  authExpired: boolean;
  emergencyLatched: boolean;
  /** `null` until trading control has been read once. Never defaulted to a state. */
  tradingState: TradingControlState | null;
  /** Health of the trading-control read; a failed or old read is not a state. */
  controlHealth: ControlReadHealth;
  /** Age of that read's last answer, for the sentence only; `null` or absent when none. */
  controlAgeMs?: number | null;
  /** `null` while the roster is unknown. An unknown roster is not an empty one. */
  liveSessions: readonly AutomationSessionView[] | null;
  rosterFailed: boolean;
  /** The server's `live_status` for the session being watched. */
  status: Pick<LiveStatusProjection, 'state' | 'alert' | 'headline_ko' | 'cause_ko'> | null;
  statusFailed: boolean;
  /** The watched session's account balance or private feed is stale or unavailable. */
  accountFeedStale: boolean;
  /** Age of the stale source, for the sentence only. */
  accountAgeMs?: number | null;
  /** Which of the two is the stale one (the older, when both are). */
  staleSource?: '잔고' | '시세';
  /** What 내가 할 일 lists; the hero only points at it. */
  ownerItems: readonly Pick<OwnerItem, 'title'>[];
  paperRunning: number;
}

/** A session that still needs attention or is still doing work; used to pick the one to watch. */
export function isActiveSession(session: Pick<AutomationSessionView, 'state'>): boolean {
  return session.state === 'RUNNING' || session.state === 'PAUSED' || session.state === 'NEEDS_RECONCILIATION';
}

export type SessionGroup = 'attention' | 'running' | 'ended';

/**
 * Only a STOPPED session is history. A faulted, blocked, reconciling or unrecognised one is never
 * folded into "ended": the owner has to look at it, so it is listed first with its reason.
 */
export function sessionGroup(session: Pick<AutomationSessionView, 'state'>): SessionGroup {
  switch (session.state) {
    case 'RUNNING':
    case 'PAUSED':
      return 'running';
    case 'STOPPED':
      return 'ended';
    default:
      return 'attention';
  }
}

/** One short reason for a session in the attention group, in the register of the rest of the UI. */
export function attentionReason(session: Pick<AutomationSessionView, 'state' | 'unresolved_order_count'>): string {
  switch (session.state) {
    case 'FAULTED':
      return session.unresolved_order_count > 0 ? `장애로 멈췄고 미해결 주문이 ${session.unresolved_order_count}건 있습니다` : '장애로 멈췄습니다';
    case 'NEEDS_RECONCILIATION':
      return '계좌와 주문을 대조해야 합니다';
    case 'BLOCKED_APPROVAL':
      return '시작 승인 단계에서 막혀 시작되지 않았습니다';
    default:
      return '상태 코드를 해석하지 못했습니다';
  }
}

const KNOWN_STATUS: ReadonlySet<string> = new Set<LiveStatusState>([
  'RUNNING', 'PAUSED', 'NEEDS_RECONCILIATION', 'ACCOUNT_FEED_DOWN', 'NO_SESSION', 'WINDOW_ENDED_GUARDING_STOP', 'OUTSIDE_WINDOW',
  'STOPPED_HOLDING_RECORD', 'STOPPED', 'FAULTED', 'NEEDS_ATTENTION', 'ENTRY_BLOCKED', 'EMERGENCY_STOPPED',
]);
const ATTENTION_STATUS: ReadonlySet<string> = new Set(['NEEDS_RECONCILIATION', 'STOPPED_HOLDING_RECORD', 'FAULTED', 'NEEDS_ATTENTION', 'ENTRY_BLOCKED']);
const KNOWN_SESSION: ReadonlySet<string> = new Set(['RUNNING', 'PAUSED', 'STOPPED', 'NEEDS_RECONCILIATION', 'BLOCKED_APPROVAL', 'FAULTED']);

const sentence = (text: string) => (/[.!?]$/.test(text.trim()) ? text.trim() : `${text.trim()}.`);

/**
 * The hero of 홈, from the same facts 실거래 reads. Precedence, highest first: emergency stop, needs
 * the owner, account feed down or stale, state unknown, a session that needs a look, running, idle.
 * "AI가 운용 중입니다" is only said when none of the earlier ones holds.
 */
export function deriveMode(input: ModeInput): ModeView {
  const { status, liveSessions: sessions, staleSource = '잔고' } = input;
  const paper = input.paperRunning > 0 ? ` 모의 세션 ${input.paperRunning}개가 실행 중입니다.` : '';

  if (input.emergencyLatched || input.tradingState === 'EMERGENCY_STOP_ACTIVE' || status?.state === 'EMERGENCY_STOPPED') {
    return {
      tier: 'estop',
      tone: 'fault',
      title: '긴급 정지가 걸려 있습니다',
      detail: '이 서버는 청산과 손절을 포함해 어떤 주문도 보내지 않습니다. 해제는 사람만 할 수 있습니다.',
    };
  }
  if (input.authExpired) {
    return {
      tier: 'owner',
      tone: 'fault',
      title: '인증이 만료되어 제어가 잠겼습니다',
      detail: '세션이 돌고 있는지 확인할 수 없습니다. 앱을 다시 연결해야 합니다.',
    };
  }
  if (status?.alert) {
    return {
      tier: 'owner',
      tone: 'fault',
      title: status.headline_ko,
      detail: `${sentence(status.cause_ko)} 실거래에서 확인해 주십시오.`,
    };
  }
  if (input.ownerItems.length > 0) {
    const [first] = input.ownerItems;
    return {
      tier: 'owner',
      tone: 'warn',
      title: '내가 확인할 일이 있습니다',
      detail: `${sentence(`${first?.title ?? ''}${input.ownerItems.length > 1 ? ` 외 ${input.ownerItems.length - 1}건` : ''}`)} 아래 "내가 할 일"에서 처리합니다.`,
    };
  }
  if (status?.state === 'ACCOUNT_FEED_DOWN' || input.accountFeedStale) {
    return {
      tier: 'feed',
      tone: 'warn',
      title: '계좌 시세 수신이 끊겼거나 늦어지고 있습니다',
      detail:
        status?.state === 'ACCOUNT_FEED_DOWN'
          ? `${sentence(status.cause_ko)} 지금의 잔고가 아닐 수 있으니 연결 화면에서 계좌 연결을 확인해 주십시오.`
          : `${staleSource === '잔고' ? '계좌 잔고' : '시세'}를 ${sinceRefresh(input.accountAgeMs ?? null)}. 지금의 ${staleSource}가 아닐 수 있으니 연결 화면에서 ${staleSource === '잔고' ? '계좌' : '시세'} 연결을 확인해 주십시오.`,
    };
  }
  const unrecognised =
    (status !== null && !KNOWN_STATUS.has(status.state)) ||
    (sessions ?? []).some((s) => !KNOWN_SESSION.has(s.state));
  const readFailed = input.rosterFailed || input.statusFailed || input.controlHealth === 'FAILED' || input.controlHealth === 'STALE';
  if (unrecognised) {
    return { tier: 'unknown', tone: 'unknown', title: '상태를 알 수 없습니다', detail: '서버가 알려 준 상태를 이 화면이 해석하지 못했습니다. 실거래에서 세션 상태를 직접 확인해 주십시오.' };
  }
  if (readFailed) {
    return {
      tier: 'unknown',
      tone: 'unknown',
      title: '상태를 읽지 못했습니다',
      detail: `${input.rosterFailed || input.statusFailed || input.controlHealth === 'FAILED' ? '마지막 읽기가 실패했습니다' : `거래 제어 상태를 ${sinceRefresh(input.controlAgeMs ?? null)}`}. 실거래에서 새로 불러오거나 서버 연결을 확인해 주십시오.`,
    };
  }
  if (input.tradingState === null || sessions === null) {
    return { tier: 'unknown', tone: 'unknown', title: '상태를 확인하는 중입니다', detail: '읽기가 끝나기 전에는 운용 여부를 단정하지 않습니다.' };
  }
  const faulted = sessions.filter((s) => s.state === 'FAULTED');
  const recon = sessions.filter((s) => s.state === 'NEEDS_RECONCILIATION');
  const attention = [...faulted, ...recon];
  if (attention.length > 0 || (status && ATTENTION_STATUS.has(status.state))) {
    if (attention.length === 0 && status) {
      return {
        tier: 'attention',
        tone: status.state === 'FAULTED' ? 'fault' : 'warn',
        title: status.headline_ko,
        detail: `${sentence(status.cause_ko)} 실거래에서 확인해 주십시오.`,
      };
    }
    const first = attention[0];
    const more = attention.length > 1 ? ` 외 ${attention.length - 1}개` : '';
    return {
      tier: 'attention',
      tone: faulted.length > 0 ? 'fault' : 'warn',
      title:
        recon.length === 0
          ? `장애가 난 세션 ${faulted.length}개`
          : faulted.length === 0
            ? `계좌와 주문 대조가 필요한 세션 ${recon.length}개`
            : `확인이 필요한 세션 ${attention.length}개`,
      detail: first ? `${first.market} ${intervalLabel(first.decision_interval)}${more}: ${sentence(attentionReason(first))} 실거래에서 원인을 확인해 주십시오.` : '',
    };
  }
  if (input.tradingState === 'PAUSED' || input.tradingState === 'STANDBY') {
    return {
      tier: 'idle',
      tone: 'idle',
      title: `거래 제어 ${labelOfTradingControlState(input.tradingState)}`,
      detail: `AI가 새 주문을 시작하지 못합니다. 열린 포지션은 그대로입니다. 시작과 재개는 아래 "실거래 승인"에서 사람이 합니다.${paper}`,
    };
  }
  if (input.tradingState === 'DISABLED_BY_CONFIG') {
    return { tier: 'idle', tone: 'idle', title: '서버 설정으로 실주문이 꺼져 있습니다', detail: `설정을 바꾸기 전에는 어떤 세션도 주문하지 않습니다.${paper}` };
  }
  const running = sessions.filter((s) => s.state === 'RUNNING');
  if (running.length > 0) {
    return {
      tier: 'running',
      tone: 'ok',
      title: 'AI가 운용 중입니다',
      detail: `${running.map((s) => `${s.market} ${intervalLabel(s.decision_interval)}`).join(' · ')} 세션 ${running.length}개가 실행 중입니다. 지금 소유자가 할 일은 없습니다.${paper}`,
    };
  }
  return { tier: 'idle', tone: 'idle', title: 'AI 대기 중입니다', detail: `실행 중인 실거래 세션이 없습니다. 지금 소유자가 할 일은 없습니다.${paper}` };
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
      actionLabel: next.target_session_id ? '실거래에서 보기' : null,
      action: next.target_session_id ? 'OPEN_SESSION' : null,
      sessionId: next.target_session_id ?? undefined,
    });
  }
  return items;
}

/** What 내가 할 일 says when it lists nothing. An unread state is never reported as "nothing to do". */
export function ownerListEmptyCopy(tier: ModeTier): { caption: string; text: string } {
  return tier === 'unknown'
    ? { caption: '확인 불가', text: '상태를 읽지 못했거나 아직 읽는 중이라 할 일이 있는지 확인하지 못했습니다. 실거래에서 확인해 주십시오.' }
    : { caption: '없음', text: '지금 소유자가 할 일은 없습니다. 판단과 주문은 AI가 하고, 막히는 순간에만 여기에 항목이 올라옵니다.' };
}
