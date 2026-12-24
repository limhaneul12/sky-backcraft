import { describe, expect, it } from 'vitest';
import type { RealtimeStatus } from '@/lib/contracts';
import { cancelCellView } from './cancelCopy';
import { labelOfOrderState } from './labels';

function makeRealtimeStatus(
  marketState: RealtimeStatus['market']['state'] = 'READY',
  privateState: RealtimeStatus['private']['state'] = 'READY',
): RealtimeStatus {
  const now = '2026-12-07T10:00:00Z';
  return {
    observed_at_utc: now,
    market: {
      state: marketState,
      connection_count: marketState === 'READY' ? 1 : 0,
      subscription_count: marketState === 'IDLE' ? 0 : 1,
      last_received_at_utc: now,
      last_reconciled_at_utc: now,
      reconnect_count: 0,
      dropped_messages: 0,
      ready_for_decisions: marketState === 'READY',
    },
    private: {
      state: privateState,
      connection_count: privateState === 'READY' ? 1 : 0,
      subscription_count: 1,
      last_received_at_utc: now,
      last_reconciled_at_utc: now,
      reconnect_count: 0,
      dropped_messages: 0,
      ready_for_decisions: privateState === 'READY',
    },
  };
}

describe('cancelCopy.ts & labels.ts — strict capabilities.can_cancel_order gate & 2-branch LIVE copy', () => {
  it('exposes cancel button ONLY when capabilities.can_cancel_order is true and branches LIVE copy on private.state === READY', () => {
    expect(
      cancelCellView({
        mode: 'MOCK',
        orderState: 'RESERVED',
        capabilities: { can_cancel_order: false },
      }).showCancelButton,
    ).toBe(false);

    expect(
      cancelCellView({
        mode: 'MOCK',
        orderState: 'OPEN',
        capabilities: { can_cancel_order: true },
      }),
    ).toMatchObject({ showCancelButton: true, buttonLabel: '주문 취소' });

    // Branch 1: LIVE + private READY
    expect(
      cancelCellView({
        mode: 'LIVE',
        orderState: 'OPEN',
        capabilities: { can_cancel_order: false },
        realtimeStatus: makeRealtimeStatus('READY', 'READY'),
      }),
    ).toEqual({
      showCancelButton: false,
      buttonLabel: '주문 취소',
      primaryCopy: '앱에서 취소 불가',
      secondaryCopy: '업비트에서 취소하면 자동 반영',
    });

    // Branch 2: LIVE + private NOT READY (e.g. RECOVERING / ERROR / null)
    expect(
      cancelCellView({
        mode: 'LIVE',
        orderState: 'OPEN',
        capabilities: { can_cancel_order: false },
        realtimeStatus: makeRealtimeStatus('READY', 'RECOVERING'),
      }),
    ).toEqual({
      showCancelButton: false,
      buttonLabel: '주문 취소',
      primaryCopy: '앱에서 취소 불가',
      secondaryCopy: '업비트 앱에서 확인 (연결 복구 시 자동 반영)',
    });

    // A filled market buy is reported as cancelled by the venue.
    expect(labelOfOrderState('CANCELLED', '0.00027015')).toBe('체결 · 잔량 취소');
    expect(labelOfOrderState('CANCELLED', '0.00000000')).toBe('취소됨');
  });
});
