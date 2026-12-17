import type {
  AutomationOperationalDashboard,
  AutomationProtectionAvailability,
  AutomationProtectionBlocker,
  AutomationSessionView,
} from '@/lib/contracts';
import { decimalSign } from '@/lib/decimal';
import { CONTROL_STALE_MS } from './controlFreshness';
import type { PositionManagement } from './positionManagement';

const BLOCKER: Record<AutomationProtectionBlocker, string> = {
  POSITION_UNKNOWN: '전략 보유량 미확인',
  HARD_STOP_NOT_CONFIGURED: '손절 미설정',
  TRIGGER_UNAVAILABLE: '손절 발동가 미확인',
  SESSION_NOT_RUNNING: '세션이 실행 중이 아님',
  RECONCILIATION_REQUIRED: '계좌·주문 대조 필요',
  UNRESOLVED_ORDERS: '처리 결과가 불분명한 주문 있음',
  ACCOUNT_UNAVAILABLE: '계좌 조회 불가',
  BALANCE_NOT_FRESH: '잔고 정보가 최신이 아님',
  INSUFFICIENT_FREE_BALANCE: '매도 가능 수량 부족',
  FEED_NOT_FRESH: '시세 정보가 최신이 아님',
  MARKET_NOT_READY: '시세 수신 준비 안 됨',
  PRIVATE_NOT_READY: '계좌 실시간 수신 준비 안 됨',
  EMERGENCY_STOP: '긴급 정지 중',
  ADMISSION_BLOCKED: '거래 승인 차단',
  LIVE_SEND_DISABLED: '실주문 전송 꺼짐',
  ORDER_LIMIT: '주문 건수 한도 도달',
  ORDER_BOUNDS: '주문 금액 범위 초과 또는 미달',
  ORDER_RULES_UNKNOWN: '거래소 주문 기준 미확인',
  ADMISSION_UNKNOWN: '거래 승인 상태 미확인',
};

export interface ProtectionView {
  status: AutomationProtectionAvailability['status'];
  configured: boolean | null;
  quantity: string | null;
  observedAt: string | null;
  detail: string;
}

/** Use only the server's assessment for this exact session snapshot. Local observations
 * may invalidate an optimistic answer, but can never turn a missing answer into READY. */
export function protectionView(
  session: AutomationSessionView,
  management: PositionManagement,
  dashboard: AutomationOperationalDashboard | null,
  nowMs: number,
  stale: boolean,
): ProtectionView {
  const unknown: ProtectionView = {
    status: 'UNKNOWN',
    configured: null,
    quantity: null,
    observedAt: null,
    detail: '이 세션의 손절 전송 상태를 확인할 수 없습니다.',
  };
  const assessed = dashboard?.session;
  const availability = dashboard?.protection_availability;
  if (
    !dashboard || !assessed || !availability ||
    assessed.mode !== 'LIVE' || session.mode !== 'LIVE' ||
    assessed.session_id !== session.session_id || assessed.account_identity !== session.account_identity ||
    assessed.market !== session.market || assessed.sequence !== session.sequence
  ) return unknown;

  const { status, strategy_quantity: quantity, hard_stop_configured: configured, blockers } = availability;
  if (typeof configured !== 'boolean' || !Array.isArray(blockers)) return unknown;
  const time = Date.parse(dashboard.observed_at_utc);
  if (!Number.isFinite(time)) return unknown;
  const sign = typeof quantity === 'string' ? decimalSign(quantity) : 'unknown';
  const observation = {
    ...unknown,
    configured,
    quantity: sign === 'zero' || sign === 'positive' ? quantity : null,
    observedAt: dashboard.observed_at_utc,
  };
  const reasons = blockers.map((code) =>
    typeof code === 'string' && Object.hasOwn(BLOCKER, code) ? BLOCKER[code] : '확인할 수 없는 차단 사유',
  );
  const detail = [...new Set(reasons)].join(' · ');
  if (stale || !Number.isFinite(nowMs) || nowMs - time > CONTROL_STALE_MS || time - nowMs > 5_000) {
    return {
      ...observation,
      detail: '마지막 관측값입니다. 새로고침해 현재 상태를 확인하십시오.' + (detail ? ` 당시 사유 · ${detail}` : ''),
    };
  }
  if (status === 'NO_POSITION' && sign === 'zero' && blockers.length === 0) {
    return { ...observation, status, detail: '' };
  }
  if (status === 'BLOCKED' || status === 'UNKNOWN') {
    return { ...observation, status, detail: detail || '세부 사유 미확인' };
  }
  if (
    status === 'READY' && configured && sign === 'positive' && blockers.length === 0 &&
    management.status === 'managed' && management.stopLoss === 'armed' &&
    decimalSign(session.protection?.stop_loss_trigger_price) === 'positive'
  ) {
    return { ...observation, status, detail: '관측 시점의 전송 조건입니다. 실제 주문 전송과 체결은 보장되지 않습니다.' };
  }
  return { ...observation, detail: '관측 결과가 현재 세션 상태와 일치하지 않습니다.' };
}
