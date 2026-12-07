import type {
  AutomationCapabilities,
  AutomationOrderState,
  AutomationSessionMode,
  RealtimeStatus,
} from '@/lib/contracts';

export interface CancelCellInput {
  mode: AutomationSessionMode;
  capabilities?: Pick<AutomationCapabilities, 'can_cancel_order'> | null;
  orderState?: AutomationOrderState | string | null;
  realtimeStatus?: RealtimeStatus | null;
}

export interface CancelCellViewModel {
  /** Strictly gated ONLY by capabilities.can_cancel_order === true. */
  showCancelButton: boolean;
  buttonLabel: string;
  primaryCopy: string | null;
  secondaryCopy: string | null;
}

/**
 * Product invariant:
 * - Cancel button visibility is strictly `capabilities.can_cancel_order === true` (no other conditions mixed in).
 * - LIVE mode non-cancellable copy branches strictly on `RealtimeStatus.private.state === 'READY'`.
 */
export function cancelCellView(input: CancelCellInput): CancelCellViewModel {
  const showCancelButton = input.capabilities?.can_cancel_order === true;

  if (showCancelButton) {
    return {
      showCancelButton: true,
      buttonLabel: '주문 취소',
      primaryCopy: null,
      secondaryCopy: null,
    };
  }

  if (input.mode === 'LIVE') {
    const privateReady = input.realtimeStatus?.private.state === 'READY';
    return {
      showCancelButton: false,
      buttonLabel: '주문 취소',
      primaryCopy: '앱에서 취소 불가',
      secondaryCopy: privateReady
        ? '업비트에서 취소하면 자동 반영'
        : '업비트 앱에서 확인 (연결 복구 시 자동 반영)',
    };
  }

  return {
    showCancelButton: false,
    buttonLabel: '주문 취소',
    primaryCopy: '취소 불가',
    secondaryCopy: null,
  };
}
