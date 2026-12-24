import type {
  AutomationAccountAssetDelta,
  AutomationExternalAccountFlowProjection,
  AutomationOrderView,
  AutomationSessionView,
  DecisionAnalysisDecisionDetail,
  DecisionAnalysisDecisionRow,
  HardStopRunsDto,
  LiveOpsBundleResponse,
  LiveRosterRowDto,
  PolicyRevision,
} from '@/lib/contracts';
import { formatClock, formatUtcDetail } from '@/lib/decimal';
import type { AckDirection, AckOffer } from '@/lib/liveops/accountFlowAck';
import { labelOfOrderSide, labelOfOrderState } from '@/lib/liveops/labels';
import type { ConditionRowModel } from '@/lib/liveops/trace';
import type { ControlAction } from '@/lib/liveops/tradingControl';
import type { EvidenceDecisionData, EvidenceRecord } from '@/state/workbench';
import type { TradingControlReview } from './TradingControlDialog';

/** Stable selection key; survives list refreshes, unlike a row index. */
export function decisionKey(row: DecisionAnalysisDecisionRow): string {
  return row.decision_id.family === 'automation' ? row.decision_id.intent_id : row.decision_id.signal_id;
}

export interface AckTarget {
  sessionId: string;
  /** The state of the session the acknowledgement goes through: a STOPPED one stays stopped. */
  sessionState: string;
  expectedSequence: number;
  flow: AutomationExternalAccountFlowProjection;
  delta: string;
  direction: AckDirection | null;
  assetDeltas: readonly AutomationAccountAssetDelta[];
}

/** The acknowledge dialog's snapshot, only from a `ready` offer on the session it was derived for. */
export function ackTargetOf(
  session: AutomationSessionView,
  flow: AutomationExternalAccountFlowProjection | null,
  offer: AckOffer,
): AckTarget | null {
  if (offer.kind !== 'ready' || !flow) return null;
  return {
    sessionId: session.session_id,
    sessionState: session.state,
    expectedSequence: session.sequence,
    flow,
    delta: offer.delta,
    direction: offer.direction,
    assetDeltas: offer.assetDeltas,
  };
}

export interface ControlTarget {
  action: ControlAction;
  reviewed: TradingControlReview;
}

export interface SessionSummaryRef {
  sessionId: string;
  market: string;
  state: AutomationSessionView['state'];
  recoveryReason: string | null;
  hardStopRuns?: HardStopRunsDto;
}

/** Read-only strategy time window. No bound means no field, and a missing side is not invented. */
export function activeWindowFields({
  active_from,
  active_until,
}: {
  active_from?: string;
  active_until?: string;
}) {
  if (!active_from && !active_until) return [];
  const text = (format: (iso: string) => string) =>
    [active_from && `${format(active_from)}부터`, active_until && `${format(active_until)}까지`]
      .filter(Boolean)
      .join(' ');
  return [{ label: '전략 시간', value: text(formatClock), title: text(formatUtcDetail), mono: true }];
}

export function isLiveOpsBundle(data: unknown): data is LiveOpsBundleResponse {
  return (
    Boolean(data) &&
    typeof data === 'object' &&
    Array.isArray((data as LiveOpsBundleResponse).roster) &&
    typeof (data as LiveOpsBundleResponse).server_kst_date === 'string'
  );
}

/** Sessions on this account that trade a coin the account differs in: where a shortfall is fixed. */
export function deriveShortfallSessions(
  roster: readonly LiveRosterRowDto[] | undefined,
  activeSession: AutomationSessionView | null,
  accountFlow: AutomationExternalAccountFlowProjection | null,
): SessionSummaryRef[] {
  if (!activeSession || !roster) return [];
  const differingCoins = new Set(
    (accountFlow?.unexplained?.asset_deltas ?? []).map((asset) => asset.currency),
  );
  return roster
    .filter(
      (row) =>
        row.session.account_identity === activeSession.account_identity &&
        row.session.mode === 'LIVE' &&
        differingCoins.has(row.session.market.split('-')[1] ?? ''),
    )
    .map((row) => ({
      sessionId: row.session.session_id,
      market: row.session.market,
      state: row.session.state,
      recoveryReason: row.session.recovery_reason ?? null,
      hardStopRuns: row.hard_stop_runs,
    }));
}

/** The LIVE sessions on this account that the server's acknowledgement records on (account_flow.rs). */
export function deriveSessionsOnAccount(
  roster: readonly LiveRosterRowDto[] | undefined,
  activeSession: AutomationSessionView | null,
): SessionSummaryRef[] {
  if (!activeSession || !roster) return [];
  return roster
    .filter(
      (row) =>
        row.session.account_identity === activeSession.account_identity &&
        row.session.mode === 'LIVE' &&
        (row.session.state === 'RUNNING' ||
          row.session.state === 'PAUSED' ||
          row.session.state === 'NEEDS_RECONCILIATION'),
    )
    .map((row) => ({
      sessionId: row.session.session_id,
      market: row.session.market,
      state: row.session.state,
      recoveryReason: row.session.recovery_reason ?? null,
      hardStopRuns: row.hard_stop_runs,
    }));
}

export function buildDecisionEvidenceData(
  decisionDetail: DecisionAnalysisDecisionDetail | null,
  conditionRows: readonly ConditionRowModel[],
  activeSession: AutomationSessionView | null,
  selectedDecisionPolicyRevision: PolicyRevision | null,
): EvidenceDecisionData | undefined {
  if (!decisionDetail) return undefined;
  const intentId = decisionKey(decisionDetail.row);
  const policyRef =
    decisionDetail.explanation.policy_ref ??
    decisionDetail.row.policy_ref ??
    activeSession?.policy_ref ??
    null;
  return {
    conditionMappings: conditionRows.map((row) => ({
      displayName: row.displayName,
      role: row.role,
      roleLabel: row.roleLabel,
      tier: row.tier,
      expression: row.expression,
      astPath: row.astPath,
      scope: row.rawTrace.scope,
    })),
    rawOutcomes: {
      strategy_action: decisionDetail.explanation.strategy_action,
      constrained_action: decisionDetail.explanation.constrained_action,
      execution_state: decisionDetail.explanation.execution_state,
      matched_rule_id: decisionDetail.explanation.matched_rule_id,
      condition_trace_capture: decisionDetail.explanation.condition_trace_capture,
      conditions: decisionDetail.explanation.condition_trace.map((trace) => ({
        astPath: trace.ast_path,
        outcome: trace.outcome,
        engineResult: trace.engine_result ?? null,
      })),
    },
    rawEvidences: {
      conditions: decisionDetail.explanation.condition_trace.map((trace) => ({
        astPath: trace.ast_path,
        evidence: trace.evidence ?? null,
      })),
      reasons: decisionDetail.explanation.reasons,
    },
    policyRevision: {
      reference: policyRef,
      revision: selectedDecisionPolicyRevision,
    },
    identification: {
      intent_id: intentId,
      snapshot_digest: null,
      saved_fact_digest: decisionDetail.row.saved_fact_digest,
      session_id: activeSession?.session_id ?? null,
      market: decisionDetail.row.market,
      decision_time: decisionDetail.explanation.decision_time,
    },
  };
}

export function buildOwnedOrderEvidenceRecord(order: AutomationOrderView): EvidenceRecord {
  return {
    kind: '세션 주문',
    title: `${order.market} · ${labelOfOrderSide(order.side)} (${labelOfOrderState(order.state, order.executed_volume)})`,
    immutableIds: [
      { label: 'client_identifier', value: order.client_identifier },
      { label: 'intent_id', value: order.intent_id },
      ...(order.venue_order_uuid
        ? [{ label: 'venue_order_uuid', value: order.venue_order_uuid }]
        : []),
    ],
    rawJson: order,
  };
}
