import type {
  AutomationAccountAssetDelta,
  AutomationAcknowledgedAssetFlow,
  AutomationAccountFlowAcknowledgementView,
  AutomationAccountFlowAffectedSession,
} from '@/lib/contracts';
import type { AckOffer } from './accountFlowAckOffer';

export {
  ACK_PROJECTION_MAX_AGE_MS,
  BLOCKED_REASON_CODES,
  deriveAckOffer,
  describeBlockedReasons,
  describeStaleCause,
  expectedAmountText,
  hasOutflow,
  isAcceptableAmountInput,
  referenceAfter,
  typedAmountMatches,
  type AckDirection,
  type AckOffer,
} from './accountFlowAckOffer';
export { ACK_REFUSAL_REMEDIES, classifyAckFailure, type AckRefusal } from './accountFlowAckRefusal';
export { isStoppedAck, previewAckEffect, resumeAfterFreshRoster, type ResumeDeps } from './accountFlowAckSessions';

/**
 * Acknowledging an external deposit or withdrawal on a LIVE account (backend action
 * `acknowledge_account_flow`). Everything here is presentation of the projection and of the
 * server's own refusal: the server re-reads the venue and decides. No money is computed
 * beyond one exact decimal sum on strings the projection gave. Coin differences are sent back as
 * the exact strings the preview carried (`expected_asset_deltas`); they are validated here, never
 * parsed into the request.
 */

export const ACK_CONFIRMATION = 'ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW' as const;

/** Thrown by the sender when the live projection no longer matches what the dialog confirmed. */
export class AckNotSentError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'AckNotSentError';
  }
}

export interface AckLiveView {
  offer: AckOffer;
  sessionId: string | null;
  sequence: number | null;
}

/**
 * Compares what the operator confirmed with the projection as it is now, at the moment of
 * sending. Returns the reason the request must not leave, or `null` when it may.
 */
export function ackNotSendableReason(
  request: {
    sessionId: string;
    expectedSequence: number;
    expectedDeltaKrw: string;
    expectedAssetDeltas?: readonly AutomationAccountAssetDelta[];
  },
  current: AckLiveView,
): string | null {
  if (current.sessionId !== request.sessionId) return '그 사이 선택된 세션이 바뀌었습니다';
  if (current.offer.kind !== 'ready') {
    return '그 사이 화면의 계좌 정보가 최신이 아니거나 인정할 수 없는 상태가 되었습니다';
  }
  if (current.sequence !== request.expectedSequence) return '그 사이 세션이 바뀌었습니다';
  if (current.offer.delta !== request.expectedDeltaKrw) return '그 사이 계좌의 입출금 차이 금액이 바뀌었습니다';
  const now = current.offer.assetDeltas;
  const sent = request.expectedAssetDeltas ?? [];
  if (now.length !== sent.length || now.some((asset, i) => asset.currency !== sent[i]?.currency || asset.delta !== sent[i]?.delta)) {
    return '그 사이 계좌의 코인 수량 차이가 바뀌었습니다';
  }
  return null;
}

/* ---------- the response ---------- */

export interface AckReceipt {
  outcome: 'APPLIED' | 'REPLAYED' | string;
  amountKrw: string;
  assetFlows: AutomationAcknowledgedAssetFlow[];
  acknowledgedAtUtc: string;
  snapshotSequence: number;
  affected: AutomationAccountFlowAffectedSession[];
}

/** `null` when the response carries no acknowledgement receipt: that is an unknown outcome. */
export function parseAckResponse(raw: unknown): AckReceipt | null {
  if (!raw || typeof raw !== 'object') return null;
  const record = raw as Record<string, unknown>;
  const ack = record.account_flow_acknowledgement as AutomationAccountFlowAcknowledgementView | undefined;
  if (!ack || typeof ack.amount_krw !== 'string') return null;
  const receipt = record.receipt as { outcome?: string } | undefined;
  return {
    outcome: receipt?.outcome ?? 'APPLIED',
    amountKrw: ack.amount_krw,
    assetFlows: ack.asset_flows ?? [],
    acknowledgedAtUtc: ack.acknowledged_at_utc,
    snapshotSequence: ack.snapshot_sequence,
    affected: ack.affected_sessions ?? [],
  };
}
