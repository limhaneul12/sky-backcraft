import type { QueryClient } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type {
  AutomationAccountAssetDelta,
  AutomationCapabilities,
  AutomationExternalAccountFlowProjection,
  AutomationOperationalDashboard,
  AutomationOrderView,
  AutomationSessionView,
  DecisionAnalysisDecisionDetail,
  LiveOpsBundleResponse,
  LiveRosterRowDto,
  PolicyRevision,
  UpbitOrderRecord,
} from '@/lib/contracts';
import { formatClock, formatUtcDetail, makeRequestId } from '@/lib/decimal';
import type { AckDirection, AckOffer } from '@/lib/liveops/accountFlowAck';
import { labelOfOrderSide, labelOfOrderState, labelOfSessionMode } from '@/lib/liveops/labels';
import {
  LIVE_OPS_BUNDLE_QUERY_PREFIX,
  SESSION_LIST_QUERY_PREFIX,
  invalidateControlReads,
} from '@/lib/liveops/queries';
import type { ConditionRowModel } from '@/lib/liveops/trace';
import {
  controlInputsFromBundle,
  derivePositionManagement,
  type PositionManagement,
} from '@/lib/liveops/positionManagement';
import { protectionView, type ProtectionView } from '@/lib/liveops/protection';
import type { ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import type { RosterRowModel } from '@/lib/liveops/roster';
import type { DecisionFlow } from './DecisionDetail';
import type { ControlAction } from '@/lib/liveops/tradingControl';
import type { EvidenceDecisionData, EvidenceRecord } from '@/state/workbench';
import { decisionKey } from './DecisionsTab';
import type { TradingControlReview } from './TradingControlDialog';

export const LIFECYCLE_ACTION_KO: Record<'pause' | 'resume' | 'stop', string> = {
  pause: '일시정지',
  resume: '재개',
  stop: '종료',
};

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

/** What the band's acknowledge step does for the session the server named. */
export type AckBandStep =
  | { kind: 'open'; target: AckTarget }
  /** The named session is another LIVE session on the roster: select it first, then open. */
  | { kind: 'select'; sessionId: string };

/**
 * The server's ACK next action may name a STOPPED session, and a session other than the one on
 * screen. The modal is always built from the session it will be sent for, so another session is
 * selected first; nothing is sent for a session this screen has not read.
 */
export function ackBandStep(input: {
  targetId: string | null;
  activeSession: AutomationSessionView | null;
  roster: readonly LiveRosterRowDto[] | undefined;
  flow: AutomationExternalAccountFlowProjection | null;
  offer: AckOffer;
}): AckBandStep | null {
  const { targetId, activeSession, roster, flow, offer } = input;
  if (!activeSession) return null;
  if (targetId === null || targetId === activeSession.session_id) {
    const target = ackTargetOf(activeSession, flow, offer);
    return target ? { kind: 'open', target } : null;
  }
  const row = roster?.find((one) => one.session.session_id === targetId);
  return row && row.session.mode === 'LIVE' ? { kind: 'select', sessionId: targetId } : null;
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

export function deriveAllowedLifecycle(
  activeSession: AutomationSessionView | null,
  capabilities: AutomationCapabilities | null,
) {
  if (!activeSession) {
    return { pause: false, resume: false, stop: false };
  }
  if (capabilities) {
    return {
      pause: capabilities.can_pause,
      resume: capabilities.can_resume,
      stop: capabilities.can_stop,
    };
  }
  return {
    pause: activeSession.state === 'RUNNING',
    resume: activeSession.state === 'PAUSED',
    stop: activeSession.state !== 'STOPPED',
  };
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

export function buildSessionEvidenceRecord(
  activeSession: AutomationSessionView,
  liveSendEnabled: boolean | null,
  dashboard: AutomationOperationalDashboard | null,
  decisionEvidenceData: EvidenceDecisionData | undefined,
): EvidenceRecord {
  const debrief = dashboard?.daily_debrief ?? null;
  return {
    kind: '실투자 세션',
    title: `${activeSession.market} · ${labelOfSessionMode(activeSession.mode, liveSendEnabled)}`,
    immutableIds: [
      { label: 'session_id', value: activeSession.session_id },
      { label: 'policy_id', value: activeSession.policy_ref.policy_id },
      { label: 'revision_id', value: activeSession.policy_ref.revision_id },
    ],
    digests: [
      { label: 'definition_digest', value: activeSession.policy_ref.definition_digest },
      ...(debrief ? [{ label: 'debrief_digest', value: debrief.source_digest }] : []),
    ],
    decision: decisionEvidenceData,
    rawJson: { session: activeSession, dashboard },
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

export function buildUpbitOrderEvidenceRecord(record: UpbitOrderRecord): EvidenceRecord {
  return {
    kind: '거래소 주문 조회',
    title: `${record.market} · ${labelOfOrderSide(record.side)} (${labelOfOrderState(record.state, record.executed_volume)})`,
    immutableIds: [
      { label: 'uuid', value: record.uuid },
      ...(record.identifier ? [{ label: 'identifier', value: record.identifier }] : []),
    ],
    rawJson: record,
  };
}

export function deriveLiveSessionSnapshot(params: {
  bundle: LiveOpsBundleResponse | null;
  rosterRows: readonly RosterRowModel[];
  selectedIntentId: string | null;
  kstDateOverride: string | null;
  nowMs: number;
  liveSendEnabled: boolean | null;
  shellEmergencyLatched: boolean;
  controlFreshness: ControlFreshnessView;
  bundleIsError: boolean;
  bundleIsPlaceholder: boolean;
}) {
  const { bundle, rosterRows } = params;
  const activeSession = bundle?.active_session ?? null;
  const activeRosterRow = activeSession
    ? (rosterRows.find((r) => r.session.session_id === activeSession.session_id) ?? rosterRows[0] ?? null)
    : (rosterRows[0] ?? null);
  const positionManagement: PositionManagement | null =
    bundle && activeSession
      ? derivePositionManagement({
          session: activeSession,
          nowMs: params.nowMs,
          ...controlInputsFromBundle(bundle, activeSession),
          liveSendEnabled: params.liveSendEnabled,
          emergencyLatched: bundle.emergency_latched || params.shellEmergencyLatched,
          viewStale: params.controlFreshness.isStale || params.controlFreshness.kind === 'FAILED',
        })
      : null;
  const dashboard = bundle?.dashboard ?? null;
  const protection: ProtectionView | null =
    activeSession?.mode === 'LIVE' && positionManagement
      ? protectionView(
          activeSession,
          positionManagement,
          dashboard,
          params.nowMs,
          params.bundleIsError || params.bundleIsPlaceholder || params.controlFreshness.isStale,
        )
      : null;
  const selectedDecisionBundle = bundle?.selected_decision ?? null;
  const decisionDetail = selectedDecisionBundle?.detail ?? null;
  const selectedDecisionPolicyRevision = selectedDecisionBundle?.policy_revision ?? null;
  const capabilities = activeSession?.account_risk?.capabilities ?? null;
  const recentFlow: DecisionFlow | null = bundle?.decision_totals
    ? {
        decisions: bundle.decision_totals.decisions,
        orders: bundle.decision_totals.orders,
        fills: bundle.decision_totals.fills,
      }
    : null;
  return {
    activeSession,
    activeStatusView: activeRosterRow?.statusView ?? null,
    positionManagement,
    dashboard,
    protection,
    selectedDecisionBundle,
    decisionDetail,
    selectedDecisionPolicyRevision,
    effectiveIntentId: selectedDecisionBundle
      ? decisionKey(selectedDecisionBundle.row)
      : params.selectedIntentId,
    effectiveKstDate: params.kstDateOverride ?? bundle?.server_kst_date ?? '',
    accountFlow: activeSession?.account_risk?.external_account_flow ?? null,
    capabilities,
    activeStrategyName:
      bundle?.active_strategy_name ??
      activeRosterRow?.strategyName ??
      selectedDecisionPolicyRevision?.snapshot?.definition?.name ??
      null,
    allowedLifecycle: deriveAllowedLifecycle(activeSession, capabilities),
    recentFlow,
    sessionsOnAccount: deriveSessionsOnAccount(bundle?.roster, activeSession),
    policyUnavailable:
      Boolean(decisionDetail?.explanation.policy_ref ?? selectedDecisionBundle?.row.policy_ref) &&
      !selectedDecisionPolicyRevision,
  };
}

interface OperatorActionFeedback {
  client: McpDesktopClient;
  queryClient: QueryClient;
  inspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
  pushToast: (message: string, tone?: 'info' | 'ok' | 'warn' | 'err') => void;
  setBusy: (busy: boolean) => void;
  setErrorMsg: (message: string | null) => void;
  setUnknownRequestId: (requestId: string | null) => void;
}

export async function executeSessionLifecycleAction(
  ctx: OperatorActionFeedback,
  activeSession: AutomationSessionView,
  action: 'pause' | 'resume' | 'stop',
  decisionEvidenceData: EvidenceDecisionData | undefined,
): Promise<void> {
  const actionKo = LIFECYCLE_ACTION_KO[action];
  const reqId = makeRequestId(`auto-${action}`);
  ctx.setBusy(true);
  ctx.setErrorMsg(null);
  try {
    const res = await ctx.client.automationSessionWrite({
      action,
      request_id: reqId,
      session_id: activeSession.session_id,
      expected_sequence: activeSession.sequence,
    });
    ctx.setUnknownRequestId(null);
    await invalidateControlReads(ctx.queryClient);
    ctx.inspectEvidence({
      kind: `세션 ${actionKo}`,
      title: `${activeSession.market} 세션 ${actionKo}`,
      immutableIds: [
        { label: 'request_id', value: reqId },
        { label: 'session_id', value: activeSession.session_id },
      ],
      decision: decisionEvidenceData,
      rawJson: res,
    });
    ctx.pushToast(`${activeSession.market} 실투자 세션 ${actionKo} 요청이 반영되었습니다.`, 'ok');
  } catch (err) {
    ctx.setErrorMsg(
      `세션 ${actionKo} 요청 결과를 확인하지 못했습니다. 영수증을 재조회해 서버 반영 여부를 확인하십시오.`,
    );
    ctx.setUnknownRequestId(reqId);
    void invalidateControlReads(ctx.queryClient);
    ctx.inspectEvidence({
      kind: `세션 ${actionKo} 실패`,
      title: `${activeSession.market} 세션 ${actionKo} 확인 필요`,
      immutableIds: [{ label: 'request_id', value: reqId }],
      rawJson: { message: err instanceof Error ? err.message : String(err) },
    });
  } finally {
    ctx.setBusy(false);
  }
}

export async function executeCancelOwnedOrderAction(
  ctx: OperatorActionFeedback,
  activeSession: AutomationSessionView,
  clientIdentifier: string,
): Promise<void> {
  const reqId = makeRequestId('auto-cancel-ord');
  ctx.setBusy(true);
  ctx.setErrorMsg(null);
  try {
    const res = await ctx.client.automationSessionWrite({
      action: 'cancel_order',
      request_id: reqId,
      session_id: activeSession.session_id,
      expected_sequence: activeSession.sequence,
      client_identifier: clientIdentifier,
    });
    ctx.setUnknownRequestId(null);
    await ctx.queryClient.invalidateQueries({ queryKey: LIVE_OPS_BUNDLE_QUERY_PREFIX });
    ctx.inspectEvidence(
      {
        kind: '주문 취소',
        title: `${activeSession.market} 소유 주문 취소`,
        immutableIds: [
          { label: 'request_id', value: reqId },
          { label: 'client_identifier', value: clientIdentifier },
        ],
        rawJson: res,
      },
      true,
    );
    ctx.pushToast('소유 미체결 주문 취소 요청이 반영되었습니다.', 'ok');
  } catch (err) {
    ctx.setErrorMsg('소유 주문 취소 요청 결과를 확인하지 못했습니다. 영수증을 재조회하십시오.');
    ctx.setUnknownRequestId(reqId);
    ctx.inspectEvidence({
      kind: '주문 취소 실패',
      title: '소유 주문 취소 확인 필요',
      immutableIds: [
        { label: 'request_id', value: reqId },
        { label: 'client_identifier', value: clientIdentifier },
      ],
      rawJson: { message: err instanceof Error ? err.message : String(err) },
    });
  } finally {
    ctx.setBusy(false);
  }
}

export async function executeReadbackRecoveryAction(
  ctx: OperatorActionFeedback,
  unknownRequestId: string,
): Promise<void> {
  ctx.setBusy(true);
  try {
    const res = await ctx.client.automationSessionRequestReadback(unknownRequestId);
    ctx.inspectEvidence(
      {
        kind: '요청 영수증 재조회',
        title: '실투자 요청 영수증 확인',
        immutableIds: [{ label: 'request_id', value: unknownRequestId }],
        rawJson: res,
      },
      true,
    );
    ctx.setUnknownRequestId(null);
    ctx.setErrorMsg(null);
    await ctx.queryClient.invalidateQueries({ queryKey: LIVE_OPS_BUNDLE_QUERY_PREFIX });
    await ctx.queryClient.invalidateQueries({ queryKey: SESSION_LIST_QUERY_PREFIX });
    ctx.pushToast('서버에서 요청 영수증을 확인했습니다.', 'ok');
  } catch (err) {
    ctx.setErrorMsg('요청 영수증을 재조회하지 못했습니다. 잠시 후 다시 시도하십시오.');
    ctx.inspectEvidence({
      kind: '영수증 재조회 실패',
      title: '요청 영수증 조회 오류',
      immutableIds: [{ label: 'request_id', value: unknownRequestId }],
      rawJson: { message: err instanceof Error ? err.message : String(err) },
    });
  } finally {
    ctx.setBusy(false);
  }
}
