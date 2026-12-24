import type { LiveNextAction, LiveStatusProjection } from '@/lib/contracts/live-status';

/** A calm RUNNING status as the server sends it; tests override only what they are about. */
export function liveStatus(over: Partial<LiveStatusProjection> = {}): LiveStatusProjection {
  return {
    as_of_utc: '2026-12-08T00:01:00Z',
    session_id: 'sess-1',
    market: 'KRW-BTC',
    state: 'RUNNING',
    headline_ko: '정상 운용 중입니다',
    cause_ko: '새 주문을 낼 준비가 모두 되어 있습니다',
    alert: false,
    strategy_window: null,
    next_action: nextAction(),
    holdings: { symbol: 'BTC', account_total_quantity: '0.01', strategy_bought_quantity: '0.004', unavailable_reason: null },
    detail_codes: [],
    ...over,
  };
}

export function nextAction(over: Partial<LiveNextAction> = {}): LiveNextAction {
  return {
    id: 'NONE',
    label_ko: '',
    enabled: false,
    disabled_reason_ko: null,
    who: 'NONE',
    tool_hint: null,
    target_session_id: null,
    ...over,
  };
}
