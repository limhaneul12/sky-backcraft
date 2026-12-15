import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { RefreshCw, ShieldCheck } from 'lucide-react';
import type {
  AutomationAccountAssetDelta,
  AutomationExternalAccountFlowProjection,
  AutomationOrderView,
  LiveOpsBundleResponse,
  UpbitOrderRecord,
} from '@/lib/contracts';
import { formatClock, formatUtcDetail, makeRequestId } from '@/lib/decimal';
import { classifyControl } from '@/lib/liveops/controlFreshness';
import { selectMatchingDebriefReceipt } from '@/lib/liveops/debriefReceipt';
import {
  labelOfDecisionAction,
  labelOfExecutionState,
  labelOfOrderSide,
  labelOfOrderState,
  labelOfSessionMode,
  labelOfSessionState,
} from '@/lib/liveops/labels';
import {
  LIVE_OPS_BUNDLE_QUERY_PREFIX,
  SESSION_LIST_QUERY_PREFIX,
  invalidateControlReads,
  liveOpsBundleQuery,
} from '@/lib/liveops/queries';
import {
  controlInputsFromBundle,
  derivePositionManagement,
} from '@/lib/liveops/positionManagement';
import { deriveReleaseOffer } from '@/lib/liveops/operatorCommands';
import { protectionView } from '@/lib/liveops/protection';
import { adaptGateModel } from '@/lib/liveops/readiness';
import { adaptRoster, withResolvedSend } from '@/lib/liveops/roster';
import { sendEvidence, sendValueOf, switchValueNote } from '@/lib/liveops/sendState';
import { adaptResolvedConditions } from '@/lib/liveops/trace';
import { useWorkbench, type EvidenceDecisionData } from '@/state/workbench';
import {
  ErrorBanner,
  OfflineGuardBanner,
  StatusBadge,
} from '@/components/ui/Primitives';
import { EvidenceLine } from '@/components/ui/EvidenceLine';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { useNow } from '@/components/ui/RelativeTime';
import { useControlSnapshot } from '@/components/GlobalAuthorityBanner';
import { MarketOrderbookAndTradesPanel } from '@/components/MarketOrderbookAndTradesPanel';
import {
  ACK_CONFIRMATION,
  AckNotSentError,
  ackNotSendableReason,
  deriveAckOffer,
  resumeAfterFreshRoster,
  type AckDirection,
  type AckLiveView,
} from '@/lib/liveops/accountFlowAck';
import {
  ControlNotSentError,
  controlAvailability,
  controlNotSendableReason,
  type ControlAction,
} from '@/lib/liveops/tradingControl';
import { AccountFlowAckDialog, AccountFlowAckEntry } from './liveops/AccountFlowAcknowledge';
import { TradingControlBlock, useTradingControlRead } from './liveops/TradingControlBlock';
import { TradingControlDialog, type TradingControlDialogProps, type TradingControlReview } from './liveops/TradingControlDialog';
import { useSendBadge } from './liveops/useSendBadge';
import { AccountReconcileTab } from './liveops/AccountReconcileTab';
import { BlotterTabs, type BlotterTabId } from './liveops/BlotterTabs';
import { DailyReviewTab } from './liveops/DailyReviewTab';
import { DecisionDetail, type DecisionFlow } from './liveops/DecisionDetail';
import { DecisionsTab, decisionKey } from './liveops/DecisionsTab';
import { OrdersTab } from './liveops/OrdersTab';
import { PositionManagementBanner } from './liveops/PositionManagementBanner';
import { PositionProtectionCard } from './liveops/PositionProtectionCard';
import { PositionReleaseEntry } from './liveops/PositionRelease';
import { ReadinessGate } from './liveops/ReadinessGate';
import { SessionHeader } from './liveops/SessionHeader';
import { SessionRoster } from './liveops/SessionRoster';

const LIFECYCLE_ACTION_KO: Record<'pause' | 'resume' | 'stop', string> = {
  pause: '일시정지',
  resume: '재개',
  stop: '종료',
};

/** Read-only strategy time window. No bound means no field, and a missing side is not invented. */
function activeWindowFields({ active_from, active_until }: { active_from?: string; active_until?: string }) {
  if (!active_from && !active_until) return [];
  const text = (format: (iso: string) => string) =>
    [active_from && `${format(active_from)}부터`, active_until && `${format(active_until)}까지`]
      .filter(Boolean)
      .join(' ');
  return [{ label: '전략 시간', value: text(formatClock), title: text(formatUtcDetail), mono: true }];
}

function isLiveOpsBundle(data: unknown): data is LiveOpsBundleResponse {
  return (
    Boolean(data) &&
    typeof data === 'object' &&
    Array.isArray((data as LiveOpsBundleResponse).roster) &&
    typeof (data as LiveOpsBundleResponse).server_kst_date === 'string'
  );
}

export function LiveOpsWorkspace() {
  const {
    client,
    realtimeStatus,
    authExpired,
    balanceMasked,
    inspectorOpen,
    focusedSessionId,
    setFocusedSessionId,
    inspectEvidence,
    pushToast,
  } = useWorkbench();
  const queryClient = useQueryClient();
  const nowMs = useNow();

  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(focusedSessionId);
  const [activeTab, setActiveTab] = useState<BlotterTabId>('decisions');
  const [selectedIntentId, setSelectedIntentId] = useState<string | null>(null);
  // Server-authoritative KST date by default; only populated when operator overrides the picker.
  const [kstDateOverride, setKstDateOverride] = useState<string | null>(null);

  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [unknownRequestId, setUnknownRequestId] = useState<string | null>(null);
  // The dialog is opened with a snapshot of the projection it was opened from and never re-reads it.
  const [releaseOpen, setReleaseOpen] = useState<{ sessionId: string; market: string; quantity: string } | null>(null);
  const [ackTarget, setAckTarget] = useState<{
    sessionId: string;
    expectedSequence: number;
    flow: AutomationExternalAccountFlowProjection;
    delta: string;
    direction: AckDirection | null;
    assetDeltas: readonly AutomationAccountAssetDelta[];
  } | null>(null);

  // The trading-control permit dialog is opened on the status read the operator was looking at; it
  // keeps that read's sequence and never takes another one.
  const [controlTarget, setControlTarget] = useState<{ action: ControlAction; reviewed: TradingControlReview } | null>(null);
  const controlRead = useTradingControlRead(nowMs);
  const controlLive = useRef(controlRead);
  controlLive.current = controlRead;

  // Read-only exchange reconcile state
  const [reconcileUuid, setReconcileUuid] = useState('');
  const [reconciling, setReconciling] = useState(false);
  const [reconcileNotice, setReconcileNotice] = useState<string | null>(null);

  // Track window-focus revalidation so classifyControl never promotes to 미갱신 during focus refetch
  const [windowFocusRevalidating, setWindowFocusRevalidating] = useState(false);
  useEffect(() => {
    if (typeof window === 'undefined') return;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const onFocus = () => {
      setWindowFocusRevalidating(true);
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => setWindowFocusRevalidating(false), 1500);
    };
    window.addEventListener('focus', onFocus);
    return () => {
      window.removeEventListener('focus', onFocus);
      if (timer) clearTimeout(timer);
    };
  }, []);

  useEffect(() => {
    if (focusedSessionId) {
      setSelectedSessionId(focusedSessionId);
      setFocusedSessionId(null);
    }
  }, [focusedSessionId, setFocusedSessionId]);

  // Single 1-trip LiveOps bundle query (replaces the previous 10-query client waterfall)
  const bundleQuery = useQuery({
    ...liveOpsBundleQuery(client, {
      selectedSessionId,
      kstDate: kstDateOverride,
      selectedIntentId,
    }),
    placeholderData: (previousData, previousQuery) =>
      previousQuery?.queryKey[1] === (client?.getBaseUrl() ?? null) &&
      previousQuery?.queryKey[2] === selectedSessionId
        ? previousData
        : undefined,
  });

  const bundle = isLiveOpsBundle(bundleQuery.data) ? bundleQuery.data : null;

  const controlFreshness = useMemo(() => {
    const hasData = bundle !== null;
    const observedAtMs = bundleQuery.dataUpdatedAt > 0 ? bundleQuery.dataUpdatedAt : null;
    return classifyControl({
      isLoading: bundleQuery.isLoading,
      isError: bundleQuery.isError,
      isFetching: bundleQuery.isFetching,
      hasData,
      observedAtMs,
      nowMs: observedAtMs !== null ? Math.max(nowMs, observedAtMs) : nowMs,
      isWindowFocusRevalidating: windowFocusRevalidating && bundleQuery.isFetching,
    });
  }, [
    bundle,
    bundleQuery.dataUpdatedAt,
    bundleQuery.isError,
    bundleQuery.isFetching,
    bundleQuery.isLoading,
    nowMs,
    windowFocusRevalidating,
  ]);

  const effectiveKstDate = kstDateOverride ?? bundle?.server_kst_date ?? '';
  // The bundle's one answer (`live_send_state`) is reconciled with the shell's own control read
  // (the top chip); when both have a value and differ the badge shows both. The plain
  // `live_send_enabled` is never read: it is false for both OFF and unknown.
  const shellControl = useControlSnapshot(nowMs);
  const sendBadge = useSendBadge({
    bundle,
    bundleFreshness: controlFreshness,
    bundleReceivedAtMs: bundleQuery.dataUpdatedAt > 0 ? bundleQuery.dataUpdatedAt : null,
    bundleFetching: bundleQuery.isFetching,
    bundleFailed: bundleQuery.isError,
    shell: shellControl,
    nowMs,
  });
  const liveSendEnabled = sendValueOf(sendBadge);
  const evidence = sendEvidence(bundle);

  // Every row and the header word the switch from the same resolved state as the badge, never
  // from the server's pre-worded label.
  const resolvedSend = sendBadge.send;
  const sendLatched = sendBadge.kind === 'latched';
  const rosterRows = useMemo(
    () => adaptRoster(bundle?.roster).map((row) => withResolvedSend(row, resolvedSend, sendLatched)),
    [bundle?.roster, resolvedSend, sendLatched],
  );
  const activeSession = bundle?.active_session ?? null;

  const activeRosterRow = useMemo(() => {
    if (activeSession) {
      const hit = rosterRows.find((r) => r.session.session_id === activeSession.session_id);
      if (hit) return hit;
    }
    return rosterRows[0] ?? null;
  }, [activeSession, rosterRows]);

  const activeStatusView = activeRosterRow?.statusView ?? null;

  const positionManagement = useMemo(
    () =>
      bundle && activeSession
        ? derivePositionManagement({
            session: activeSession,
            nowMs,
            ...controlInputsFromBundle(bundle, activeSession),
            // The reconciled switch value: unknown while the reads are missing or disagree.
            liveSendEnabled,
            emergencyLatched: bundle.emergency_latched || shellControl.emergencyLatched,
            viewStale: controlFreshness.isStale || controlFreshness.kind === 'FAILED',
          })
        : null,
    [activeSession, bundle, controlFreshness.isStale, controlFreshness.kind, liveSendEnabled, nowMs, shellControl.emergencyLatched],
  );

  // Reset decision selection when switching to a different active session
  const prevSessionIdRef = useRef<string | null>(null);
  useEffect(() => {
    const nextId = activeSession?.session_id ?? null;
    if (prevSessionIdRef.current !== nextId) {
      prevSessionIdRef.current = nextId;
      setSelectedIntentId(null);
    }
  }, [activeSession?.session_id]);

  // Lazy baseline read ONLY when '일일 복기' tab is active AND backend omitted baseline in the bundle
  const baselineQuery = useQuery({
    queryKey: [
      'automation-baseline',
      client?.getBaseUrl(),
      activeSession?.session_id,
      bundle?.server_utc_date ?? null,
    ],
    queryFn: ({ signal }) =>
      client!.automationSessionBaseline(
        activeSession!.session_id,
        bundle!.server_utc_date,
        signal,
      ),
    enabled:
      Boolean(client) &&
      Boolean(activeSession) &&
      Boolean(bundle) &&
      bundle?.baseline === null &&
      activeTab === 'review',
    retry: false,
  });

  // On-demand ONLY Upbit account read queries (no background polling, no automatic mount read)
  const balancesQuery = useQuery({
    queryKey: ['upbit-account-balances', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.upbitAccountBalances(signal),
    enabled: false,
    refetchOnWindowFocus: false,
    retry: false,
  });

  const openOrdersQuery = useQuery({
    queryKey: ['upbit-orders-open', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.upbitOrdersOpen({ limit: 50 }, signal),
    enabled: false,
    refetchOnWindowFocus: false,
    retry: false,
  });

  const closedOrdersQuery = useQuery({
    queryKey: ['upbit-orders-closed', client?.getBaseUrl()],
    queryFn: ({ signal }) => client!.upbitOrdersClosed({ limit: 50 }, signal),
    enabled: false,
    refetchOnWindowFocus: false,
    retry: false,
  });

  const dashboard = bundle?.dashboard ?? null;
  const protection = activeSession?.mode === 'LIVE' && positionManagement
    ? protectionView(
        activeSession,
        positionManagement,
        dashboard,
        nowMs,
        bundleQuery.isError || bundleQuery.isPlaceholderData || controlFreshness.isStale,
      )
    : null;
  const decisionRows = bundle?.decisions ?? [];
  const selectedDecisionBundle = bundle?.selected_decision ?? null;
  const decisionDetail = selectedDecisionBundle?.detail ?? null;
  const selectedDecisionPolicyRevision = selectedDecisionBundle?.policy_revision ?? null;
  const effectiveIntentId = selectedDecisionBundle
    ? decisionKey(selectedDecisionBundle.row)
    : selectedIntentId;

  const conditionRows = useMemo(
    () => adaptResolvedConditions(selectedDecisionBundle?.resolved_conditions),
    [selectedDecisionBundle?.resolved_conditions],
  );

  // Build structured 5-section EvidenceDecisionData for EvidenceInspector from backend-resolved rows
  const decisionEvidenceData = useMemo<EvidenceDecisionData | undefined>(() => {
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
  }, [
    activeSession?.policy_ref,
    activeSession?.session_id,
    conditionRows,
    decisionDetail,
    selectedDecisionPolicyRevision,
  ]);

  // Keep EvidenceInspector populated with the selected decision's 5 raw sections
  const lastPushedDecisionKeyRef = useRef<string | null>(null);
  useEffect(() => {
    if (!decisionDetail || !decisionEvidenceData) return;
    const syncKey = [
      decisionEvidenceData.identification.session_id ?? '',
      decisionEvidenceData.identification.intent_id,
      selectedDecisionPolicyRevision?.snapshot?.reference?.revision_id ?? 'no-policy',
    ].join('::');
    if (lastPushedDecisionKeyRef.current === syncKey) return;
    lastPushedDecisionKeyRef.current = syncKey;

    const actionLabel = labelOfDecisionAction(decisionDetail.explanation.constrained_action);
    const execLabel = labelOfExecutionState(decisionDetail.explanation.execution_state);
    inspectEvidence(
      {
        kind: '판단 근거',
        title: `${decisionDetail.row.market} · ${actionLabel} (${execLabel})`,
        decision: decisionEvidenceData,
        rawJson: decisionDetail,
      },
      false,
    );
  }, [decisionDetail, decisionEvidenceData, inspectEvidence, selectedDecisionPolicyRevision]);

  const handleSelectSession = useCallback((sessionId: string) => {
    lastPushedDecisionKeyRef.current = null;
    setSelectedSessionId(sessionId);
    setSelectedIntentId(null);
  }, []);

  const handleSelectDecision = useCallback((intentId: string) => {
    lastPushedDecisionKeyRef.current = null;
    setSelectedIntentId(intentId);
  }, []);

  const gateModel = useMemo(
    () =>
      adaptGateModel(bundle?.gate_model, {
        balanceMasked,
        authExpired,
        controlFreshness,
        send: sendBadge.send,
      }),
    [authExpired, balanceMasked, bundle?.gate_model, controlFreshness, sendBadge.send],
  );

  if (!client) {
    return <OfflineGuardBanner workspaceTitle="실투자 (Upbit 실계좌 LIVE)" />;
  }

  const ownedOrders: AutomationOrderView[] = bundle?.orders ?? [];
  const capabilities = activeSession?.account_risk?.capabilities ?? null;
  const debrief = dashboard?.daily_debrief ?? null;
  const alexReceipt = selectMatchingDebriefReceipt(debrief, dashboard?.latest_alexandria_receipt);
  const activeStrategyName =
    bundle?.active_strategy_name ??
    activeRosterRow?.strategyName ??
    selectedDecisionPolicyRevision?.snapshot?.definition?.name ??
    null;

  const allowedLifecycle = activeSession
    ? capabilities
      ? {
          pause: capabilities.can_pause,
          resume: capabilities.can_resume,
          stop: capabilities.can_stop,
        }
      : {
          pause: activeSession.state === 'RUNNING',
          resume: activeSession.state === 'PAUSED',
          stop: activeSession.state !== 'STOPPED',
        }
    : { pause: false, resume: false, stop: false };

  const recentFlow: DecisionFlow | null = bundle?.decision_totals
    ? {
        decisions: bundle.decision_totals.decisions,
        orders: bundle.decision_totals.orders,
        fills: bundle.decision_totals.fills,
      }
    : null;

  const effectiveBaseline = bundle?.baseline ?? baselineQuery.data ?? null;

  const accountFlow = activeSession?.account_risk?.external_account_flow ?? null;
  const ackOffer = deriveAckOffer({
    flow: accountFlow,
    receivedAtMs: bundleQuery.dataUpdatedAt > 0 ? bundleQuery.dataUpdatedAt : null,
    readFailed: bundleQuery.isError,
    nowMs,
    maxBalanceAgeSeconds: activeSession?.risk.max_balance_age_seconds ?? null,
    mode: activeSession?.mode ?? null,
  });
  // What the projection says right now, read at the moment of sending (not what the dialog opened with).
  const ackLive = useRef<AckLiveView>({ offer: ackOffer, sessionId: null, sequence: null });
  ackLive.current = {
    offer: ackOffer,
    sessionId: activeSession?.session_id ?? null,
    sequence: activeSession?.sequence ?? null,
  };
  // Sessions on this account that trade a coin the account differs in: where a shortfall is fixed.
  const differingCoins = new Set((accountFlow?.unexplained?.asset_deltas ?? []).map((asset) => asset.currency));
  const shortfallSessions = (bundle?.roster ?? [])
    .filter(
      (row) =>
        activeSession !== null &&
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
  const accountFlowAction = (
    <AccountFlowAckEntry
      offer={ackOffer}
      refreshing={bundleQuery.isFetching}
      shortfallSessions={shortfallSessions}
      onSelectSession={handleSelectSession}
      onRefresh={() => void bundleQuery.refetch()}
      onOpen={() => {
        if (ackOffer.kind !== 'ready' || !activeSession || !accountFlow) return;
        setAckTarget({
          sessionId: activeSession.session_id,
          expectedSequence: activeSession.sequence,
          flow: accountFlow,
          delta: ackOffer.delta,
          direction: ackOffer.direction,
          assetDeltas: ackOffer.assetDeltas,
        });
      }}
    />
  );
  const sessionsOnAccount = (bundle?.roster ?? [])
    .filter(
      (row) =>
        activeSession !== null &&
        row.session.account_identity === activeSession.account_identity &&
        row.session.mode === 'LIVE' &&
        // The states the server's acknowledgement records on (account_flow.rs); others are untouched.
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

  const offeredRelease = deriveReleaseOffer(activeSession);
  // Kept while its dialog is open: the release itself zeroes the quantity that offered it.
  const releaseOffer = releaseOpen ?? (offeredRelease && activeSession
    ? { sessionId: activeSession.session_id, market: activeSession.market, quantity: offeredRelease.quantity }
    : null);

  const handleLifecycle = async (action: 'pause' | 'resume' | 'stop') => {
    if (!activeSession) return;
    const actionKo = LIFECYCLE_ACTION_KO[action];
    const reqId = makeRequestId(`auto-${action}`);
    setBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.automationSessionWrite({
        action,
        request_id: reqId,
        session_id: activeSession.session_id,
        expected_sequence: activeSession.sequence,
      });
      setUnknownRequestId(null);
      await invalidateControlReads(queryClient);
      inspectEvidence({
        kind: `세션 ${actionKo}`,
        title: `${activeSession.market} 세션 ${actionKo}`,
        immutableIds: [
          { label: 'request_id', value: reqId },
          { label: 'session_id', value: activeSession.session_id },
        ],
        decision: decisionEvidenceData,
        rawJson: res,
      });
      pushToast(`${activeSession.market} 실투자 세션 ${actionKo} 요청이 반영되었습니다.`, 'ok');
    } catch (err) {
      setErrorMsg(
        `세션 ${actionKo} 요청 결과를 확인하지 못했습니다. 영수증을 재조회해 서버 반영 여부를 확인하세요.`,
      );
      setUnknownRequestId(reqId);
      // The outcome is unknown: the true state is what the operator needs next, so re-read it.
      void invalidateControlReads(queryClient);
      inspectEvidence({
        kind: `세션 ${actionKo} 실패`,
        title: `${activeSession.market} 세션 ${actionKo} 확인 필요`,
        immutableIds: [{ label: 'request_id', value: reqId }],
        rawJson: { message: err instanceof Error ? err.message : String(err) },
      });
    } finally {
      setBusy(false);
    }
  };

  const invalidateLiveState = () => invalidateControlReads(queryClient);

  // Acknowledging an external deposit/withdrawal. The request carries the sequence and amount of
  // the projection the dialog was opened with; nothing is applied locally, the next read shows it.
  const submitAccountFlowAck = async (request: {
    requestId: string;
    sessionId: string;
    expectedSequence: number;
    expectedDeltaKrw: string;
    expectedAssetDeltas: readonly AutomationAccountAssetDelta[];
  }) => {
    const blocked = ackNotSendableReason(request, ackLive.current);
    if (blocked) throw new AckNotSentError(blocked);
    let res;
    try {
      res = await client.automationSessionWrite({
        action: 'acknowledge_account_flow',
        request_id: request.requestId,
        session_id: request.sessionId,
        expected_sequence: request.expectedSequence,
        expected_delta_krw: request.expectedDeltaKrw,
        confirmation: ACK_CONFIRMATION,
        // The preview's strings, unchanged.
        expected_asset_deltas: request.expectedAssetDeltas.map(({ currency, delta }) => ({ currency, delta })),
      });
    } catch (error) {
      // A refusal or an unknown outcome: show what the server holds now, then let the dialog report.
      void invalidateLiveState();
      throw error;
    }
    await invalidateLiveState();
    return res;
  };

  // Start, resume or pause of account-wide admission. The desktop attestation is the approval on
  // this transport, so no token is sent (the same as the emergency stop). Just before sending, the
  // read as it is now must still offer this action on the state and sequence that were reviewed;
  // the explicit retry of an unknown outcome skips that check, because the first attempt may be
  // what moved the sequence, and the server's idempotency answers it with the stored receipt.
  const submitTradingControl: TradingControlDialogProps['onSubmit'] = async (request) => {
    if (!request.retry) {
      const live = controlLive.current;
      const blocked = controlNotSendableReason(
        { action: request.action, ...request.reviewed },
        {
          availability: controlAvailability(live.view)[request.action],
          state: live.status?.state ?? null,
          sequence: live.status?.sequence ?? null,
        },
      );
      if (blocked) throw new ControlNotSentError(blocked);
    }
    let res;
    try {
      res = await client.tradingControl({
        action: request.action,
        request_id: request.requestId,
        expected_sequence: request.expectedSequence,
        approval_token: null,
      });
    } catch (error) {
      // A refusal or an unknown outcome: the true state is what the operator needs next.
      void invalidateLiveState();
      throw error;
    }
    await invalidateLiveState();
    return res;
  };

  const openControlDialog = (action: ControlAction) => {
    const { status, receivedAtMs, view } = controlRead;
    if (!status || receivedAtMs === null || !controlAvailability(view)[action].available) return;
    setControlTarget({
      action,
      reviewed: {
        state: status.state,
        sequence: status.sequence,
        observedAtUtc: status.observed_at_utc,
        receivedAtMs,
      },
    });
  };

  // Resume of an affected session goes through the same write as the header's resume, with the
  // sequence of the session as the refreshed roster now reports it.
  const resumeAffectedSession = async (sessionId: string): Promise<string | null> => {
    // A failed refresh leaves the older roster in the cache; resumeAfterFreshRoster refuses to
    // use it, so a resume is never sent with a sequence that was not just read.
    const problem = await resumeAfterFreshRoster(
      {
        refreshRoster: () => bundleQuery.refetch(),
        sendResume: async (sequence) => {
          await client.automationSessionWrite({
            action: 'resume',
            request_id: makeRequestId('auto-resume'),
            session_id: sessionId,
            expected_sequence: sequence,
          });
          await invalidateLiveState();
        },
        stateLabel: labelOfSessionState,
      },
      sessionId,
    );
    if (problem === null) pushToast('실투자 세션 재개 요청이 반영되었습니다.', 'ok');
    return problem;
  };

  const handleCancelOwnedOrder = async (clientIdentifier: string) => {
    // Product invariant: order cancellation is strictly gated ONLY by capabilities.can_cancel_order
    if (!activeSession || capabilities?.can_cancel_order !== true) return;
    const reqId = makeRequestId('auto-cancel-ord');
    setBusy(true);
    setErrorMsg(null);
    try {
      const res = await client.automationSessionWrite({
        action: 'cancel_order',
        request_id: reqId,
        session_id: activeSession.session_id,
        expected_sequence: activeSession.sequence,
        client_identifier: clientIdentifier,
      });
      setUnknownRequestId(null);
      await queryClient.invalidateQueries({ queryKey: LIVE_OPS_BUNDLE_QUERY_PREFIX });
      inspectEvidence(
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
      pushToast('소유 미체결 주문 취소 요청이 반영되었습니다.', 'ok');
    } catch (err) {
      setErrorMsg('소유 주문 취소 요청 결과를 확인하지 못했습니다. 영수증을 재조회하세요.');
      setUnknownRequestId(reqId);
      inspectEvidence({
        kind: '주문 취소 실패',
        title: '소유 주문 취소 확인 필요',
        immutableIds: [
          { label: 'request_id', value: reqId },
          { label: 'client_identifier', value: clientIdentifier },
        ],
        rawJson: { message: err instanceof Error ? err.message : String(err) },
      });
    } finally {
      setBusy(false);
    }
  };

  const handleReadbackRecovery = async () => {
    if (!unknownRequestId) return;
    setBusy(true);
    try {
      const res = await client.automationSessionRequestReadback(unknownRequestId);
      inspectEvidence(
        {
          kind: '요청 영수증 재조회',
          title: '실투자 요청 영수증 확인',
          immutableIds: [{ label: 'request_id', value: unknownRequestId }],
          rawJson: res,
        },
        true,
      );
      setUnknownRequestId(null);
      setErrorMsg(null);
      await queryClient.invalidateQueries({ queryKey: LIVE_OPS_BUNDLE_QUERY_PREFIX });
      await queryClient.invalidateQueries({ queryKey: SESSION_LIST_QUERY_PREFIX });
      pushToast('서버에서 요청 영수증을 확인했습니다.', 'ok');
    } catch (err) {
      setErrorMsg('요청 영수증을 재조회하지 못했습니다. 잠시 후 다시 시도하세요.');
      inspectEvidence({
        kind: '영수증 재조회 실패',
        title: '요청 영수증 조회 오류',
        immutableIds: [{ label: 'request_id', value: unknownRequestId }],
        rawJson: { message: err instanceof Error ? err.message : String(err) },
      });
    } finally {
      setBusy(false);
    }
  };

  const handleQueryLiveAccount = async () => {
    setReconcileNotice(null);
    await Promise.all([
      balancesQuery.refetch(),
      openOrdersQuery.refetch(),
      closedOrdersQuery.refetch(),
    ]);
  };

  const handleReconcileOrder = async () => {
    const uuid = reconcileUuid.trim();
    if (!uuid) return;
    setReconciling(true);
    setReconcileNotice(null);
    setErrorMsg(null);
    try {
      const res = await client.upbitOrderReconcile({ uuid });
      setReconcileNotice('주문 대조를 완료했습니다. 원문 결과는 근거 패널에서 확인하세요.');
      inspectEvidence(
        {
          kind: '거래소 주문 대조',
          title: '업비트 주문 정산 대조 결과',
          immutableIds: [{ label: 'uuid', value: uuid }],
          rawJson: res,
        },
        true,
      );
    } catch (err) {
      setReconcileNotice('주문 대조에 실패했습니다. 주문 식별자와 연결 상태를 확인하세요.');
      inspectEvidence({
        kind: '주문 대조 실패',
        title: '업비트 주문 대조 오류',
        immutableIds: [{ label: 'uuid', value: uuid }],
        rawJson: { message: err instanceof Error ? err.message : String(err) },
      });
    } finally {
      setReconciling(false);
    }
  };

  const handleInspectSession = () => {
    if (!activeSession) return;
    inspectEvidence(
      {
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
      },
      true,
    );
  };

  const handleInspectOwnedOrder = (order: AutomationOrderView) => {
    inspectEvidence(
      {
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
      },
      true,
    );
  };

  const handleInspectUpbitOrder = (record: UpbitOrderRecord) => {
    inspectEvidence(
      {
        kind: '거래소 주문 조회',
        title: `${record.market} · ${labelOfOrderSide(record.side)} (${labelOfOrderState(record.state, record.executed_volume)})`,
        immutableIds: [
          { label: 'uuid', value: record.uuid },
          ...(record.identifier ? [{ label: 'identifier', value: record.identifier }] : []),
        ],
        rawJson: record,
      },
      true,
    );
  };

  const handleRefreshLiveState = () => {
    void bundleQuery.refetch();
    pushToast('실투자(LIVE) 세션 및 제어 상태를 새로고침했습니다.', 'info');
  };

  const liveAccountQuerying =
    balancesQuery.isFetching || openOrdersQuery.isFetching || closedOrdersQuery.isFetching;
  const liveAccountFailed =
    balancesQuery.isError || openOrdersQuery.isError || closedOrdersQuery.isError;

  // One read feeds the roster and the main pane, so one status feeds both: a failed read is
  // never shown as "no sessions" beside a roster that says it failed.
  const bundleStatus = deriveQueryStatus({
    isPending: bundleQuery.isPending,
    isError: bundleQuery.isError,
    hasData: bundle !== null,
    isEmpty: bundle !== null && bundle.active_session === null,
  });
  const retryBundle = () => void bundleQuery.refetch();

  const decisionLoading = bundleQuery.isLoading || (bundleQuery.isFetching && !decisionDetail);
  const decisionFailed = bundleQuery.isError;
  const policyUnavailable =
    Boolean(decisionDetail?.explanation.policy_ref ?? selectedDecisionBundle?.row.policy_ref) &&
    !selectedDecisionPolicyRevision;

  return (
    <section className="flex-1 flex min-h-0 min-w-0 overflow-hidden text-body">
      <SessionRoster
        rows={rosterRows}
        selectedSessionId={activeSession?.session_id ?? null}
        onSelect={handleSelectSession}
        collapsed={inspectorOpen}
        loading={bundleStatus === 'loading'}
        failed={bundleStatus === 'error'}
        onRetry={retryBundle}
        truncated={bundle ? (bundle.roster_truncated ?? null) : undefined}
      />

      <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden">
        {/* Workspace Identity Header: Strictly LIVE Real-Investment & Upbit Account */}
        <div className="shrink-0 h-11 px-3 bg-[var(--content)] border-b border-[var(--border)] flex items-center justify-between gap-2 text-caption">
          <div className="flex items-center gap-2 min-w-0">
            <ShieldCheck className="w-4 h-4 text-[var(--primary)] shrink-0" />
            <h1 className="text-section font-semibold truncate">실투자 (Upbit 실계좌 LIVE)</h1>
            <span data-testid="send-badge" data-kind={sendBadge.kind} className="inline-flex shrink-0 whitespace-nowrap">
            <StatusBadge
              tone={sendBadge.tone}
              glyph={sendBadge.kind === 'unknown' || sendBadge.kind === 'disagree' || sendBadge.kind === 'settling' ? 'unknown' : undefined}
              mono={false}
            >
              {sendBadge.kind === 'unknown' || sendBadge.kind === 'disagree' || sendBadge.kind === 'settling'
                ? `LIVE · ${sendBadge.label}`
                : sendBadge.label}
            </StatusBadge>
            </span>
            {sendBadge.detail ? (
              <span data-testid="send-badge-detail" className={`min-w-0 truncate text-caption ${
                  sendBadge.kind === 'disagree' ? 'shrink-0 whitespace-nowrap text-[var(--warn)] font-semibold' : 'text-[var(--muted-foreground)]'
                }`}
              >
                {sendBadge.detail}
              </span>
            ) : null}
            {evidence ? (
              <span
                data-testid="send-evidence"
                data-inferred={evidence.inferred ? 'true' : 'false'}
                className={`min-w-0 truncate text-caption ${evidence.inferred ? 'text-[var(--warn)]' : 'text-[var(--meta)]'}`}
              >
                {sendLatched ? `${switchValueNote(resolvedSend)} · ` : ''}
                {evidence.text}
              </span>
            ) : null}
          </div>
          <div className="flex items-center gap-1.5 shrink-0">
            {activeSession && activeTab !== 'account' ? (
              <button
                type="button"
                onClick={() => setActiveTab('account')}
                className="h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] text-caption"
              >
                Upbit 실계좌 조회
              </button>
            ) : null}
            <button
              type="button"
              onClick={handleRefreshLiveState}
              className="h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption"
              title="실투자 세션 새로고침"
            >
              <RefreshCw className="w-3 h-3" />
              <span>새로고침</span>
            </button>
          </div>
        </div>

        {unknownRequestId ? (
          <div className="shrink-0 px-3 py-1.5 border-b border-[var(--border)] badge-warn flex items-center justify-between gap-2 text-caption">
            <span>직전 요청의 서버 반영 여부를 아직 확인하지 못했습니다. 원문 식별자는 근거 패널에 기록되었습니다.</span>
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleReadbackRecovery()}
              className="h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--card)] text-[var(--foreground)] shrink-0"
            >
              영수증 재조회
            </button>
          </div>
        ) : null}

        {errorMsg ? (
          <div className="shrink-0 px-3 py-1.5 border-b border-[var(--border)]">
            <ErrorBanner message={errorMsg} />
          </div>
        ) : null}

        {!activeSession || !activeStatusView ? (
          <div className="flex-1 min-h-0 flex flex-col overflow-y-auto scroll-thin">
            <div className="shrink-0 p-3 border-b border-[var(--border)]">
              <QueryState
                status={bundleStatus === 'ready' ? 'empty' : bundleStatus}
                subject="실투자 세션"
                error={bundleQuery.error}
                onRetry={retryBundle}
                skeletonRows={3}
                empty={{
                  title: '활성 실투자(LIVE) 전략 세션이 없습니다',
                  description:
                    'AI 에이전트(MCP)에게 실투자 세션을 등록하도록 요청하면 이 화면에서 판단 근거·위험 한도·주문 상태를 관제하고, 일시정지·재개·종료와 상단의 실주문 전송 스위치·긴급 정지(E-STOP)를 사용할 수 있습니다. 계좌 전체의 주문 승인(거래 제어)은 세션이 없어도 아래 "거래 제어"에서 시작·재개·일시정지할 수 있습니다. LIVE 세션을 시작하기 전에 거래 제어가 정상 가동인지 확인하세요.',
                }}
              />
            </div>

            {/* Account-wide, so it does not depend on a session or on the bundle read: it has its own
                status read, and a first LIVE session needs trading control running. */}
            <TradingControlBlock read={controlRead} onOpen={openControlDialog} />

            {bundleStatus === 'empty' ? (
              <div className="shrink-0 px-3 py-2.5 border-b border-[var(--border)] bg-[var(--background)]">
                <MarketOrderbookAndTradesPanel />
              </div>
            ) : null}

            <section
              aria-label="Upbit 실계좌 잔고 및 주문 조회"
              className="flex-1 min-h-[280px] flex flex-col"
            >
              <div className="shrink-0 px-3 py-2 bg-[var(--content)] border-b border-[var(--border)] flex items-center justify-between gap-2">
                <h2 className="text-section font-semibold">Upbit 실계좌 조회·대조</h2>
                <span className="text-caption text-[var(--meta)]">
                  잔고·평균 매수가·미체결/종결 주문 (금액 숨김 설정 반영)
                </span>
              </div>
              <div className="flex-1 min-h-0 overflow-auto scroll-thin">
                <AccountReconcileTab
                  onQuery={() => void handleQueryLiveAccount()}
                  querying={liveAccountQuerying}
                  failed={liveAccountFailed}
                  balances={balancesQuery.data ?? null}
                  openOrders={openOrdersQuery.data ?? null}
                  closedOrders={closedOrdersQuery.data ?? null}
                  onInspectOrder={handleInspectUpbitOrder}
                  reconcileUuid={reconcileUuid}
                  onReconcileUuidChange={setReconcileUuid}
                  onReconcile={() => void handleReconcileOrder()}
                  reconciling={reconciling}
                  reconcileNotice={reconcileNotice}
                />
              </div>
            </section>
          </div>
        ) : (
          <div className="flex-1 min-h-0 overflow-y-auto scroll-thin flex flex-col">
            <SessionHeader
              market={activeSession.market}
              interval={activeSession.decision_interval}
              strategyName={activeStrategyName}
              status={activeStatusView}
              allowed={allowedLifecycle}
              busy={busy}
              onPause={() => void handleLifecycle('pause')}
              onResume={() => void handleLifecycle('resume')}
              onStop={() => void handleLifecycle('stop')}
              onInspect={handleInspectSession}
            />

            {/* The run model is not in the live session projection yet (backend request B5). */}
            <div className="shrink-0 px-3 py-1 border-b border-[var(--border)] bg-[var(--card)]">
              <EvidenceLine
                stale={controlFreshness.isStale || bundleQuery.isError}
                fields={[
                  { label: '세션', value: activeSession.session_id, mono: true },
                  {
                    label: '정책',
                    value: `${activeSession.policy_ref.policy_id}@${activeSession.policy_ref.revision_id}`,
                    mono: true,
                  },
                  ...activeWindowFields(activeSession),
                  { label: '마지막 확정 봉', at: activeSession.last_finalized_candle_at, age: true },
                  { label: '잔고 관측', at: activeSession.last_balance_observed_at },
                ]}
                observedAt={bundle?.live_order_control?.observed_at_utc ?? bundle?.trading_control?.observed_at_utc ?? null}
                receivedAt={bundleQuery.dataUpdatedAt > 0 ? new Date(bundleQuery.dataUpdatedAt).toISOString() : null}
              />
            </div>

            {bundleStatus === 'error' ? (
              <QueryState
                status="error"
                hasData
                subject="실투자 세션"
                error={bundleQuery.error}
                lastKnownAtMs={bundleQuery.dataUpdatedAt || null}
                onRetry={retryBundle}
              />
            ) : null}

            {positionManagement ? (
              <PositionManagementBanner management={positionManagement} availability={protection} />
            ) : null}

            {positionManagement && protection ? (
              <PositionProtectionCard
                session={activeSession}
                management={positionManagement}
                balanceMasked={balanceMasked}
                availability={protection}
              />
            ) : null}

            {releaseOffer ? (
              <PositionReleaseEntry
                client={client}
                sessionId={releaseOffer.sessionId}
                market={releaseOffer.market}
                quantity={releaseOffer.quantity}
                masked={balanceMasked}
                open={releaseOpen !== null}
                onOpenChange={(next) => setReleaseOpen(next ? releaseOffer : null)}
                onReleased={(release) => {
                  void invalidateLiveState();
                  inspectEvidence({
                    kind: '보유 기록 해제',
                    title: `${release.market} 보유 기록 해제 · 판매하지 않음`,
                    immutableIds: [
                      { label: 'request_id', value: release.request_id },
                      { label: 'session_id', value: release.session_id },
                    ],
                    rawJson: release,
                  });
                  pushToast(
                    release.replayed
                      ? '이미 해제된 요청입니다 (서버가 중복을 걸러냈습니다).'
                      : `${release.market} 보유 기록을 해제했습니다. 앱은 아무것도 팔지 않았습니다.`,
                    'ok',
                  );
                }}
              />
            ) : null}

            <ReadinessGate
              model={gateModel}
              orderControlAvailable={bundle?.live_order_control?.live_order_control_available ?? controlRead.view.orderControlAvailable}
              accountFlow={accountFlow}
              balanceMasked={balanceMasked}
              accountFlowAction={accountFlowAction}
            />

            <TradingControlBlock read={controlRead} onOpen={openControlDialog} />

            <div className="shrink-0 px-3 py-2.5 border-b border-[var(--border)] bg-[var(--background)]">
              <MarketOrderbookAndTradesPanel
                pinnedMarket={activeSession.market}
                estimateNotionalKrw={activeSession.risk.max_order_notional_krw}
                riskGuard={{
                  maxSpreadBps: activeSession.risk.max_spread_bps,
                  maxEstimatedSlippageBps: activeSession.risk.max_estimated_slippage_bps,
                  maxOrderbookAgeSeconds: activeSession.risk.max_orderbook_age_seconds,
                }}
                syncLabel="선택 세션 연동"
              />
            </div>

            {/* Sized to its content, capped so a long rule list scrolls inside it; the blotter below
                takes whatever height is left. */}
            <div className="shrink-0 min-h-0 overflow-hidden" style={{ maxHeight: 'clamp(150px, 30vh, 280px)' }}>
              <DecisionDetail
                detail={decisionDetail}
                rows={conditionRows}
                loading={decisionLoading}
                failed={decisionFailed}
                policyLoading={bundleQuery.isLoading}
                policyUnavailable={policyUnavailable}
                recentFlow={recentFlow}
              />
            </div>

            <div className="min-h-[320px] flex-1 flex flex-col">
            <BlotterTabs activeTab={activeTab} onTabChange={setActiveTab}>
              {activeTab === 'decisions' ? (
                <DecisionsTab
                  rows={decisionRows}
                  selectedIntentId={effectiveIntentId}
                  onSelect={handleSelectDecision}
                  recentFlow={recentFlow}
                  loading={bundleQuery.isLoading}
                  failed={bundleQuery.isError}
                  onRetry={retryBundle}
                />
              ) : null}

              {activeTab === 'orders' ? (
                <OrdersTab
                  mode={activeSession.mode}
                  orders={ownedOrders}
                  capabilities={capabilities}
                  realtimeStatus={realtimeStatus}
                  onCancel={(clientIdentifier) => void handleCancelOwnedOrder(clientIdentifier)}
                  onInspect={handleInspectOwnedOrder}
                  busy={busy}
                  loading={bundleQuery.isLoading}
                  failed={bundleQuery.isError}
                  onRetry={retryBundle}
                />
              ) : null}

              {activeTab === 'review' ? (
                <DailyReviewTab
                  mode={activeSession.mode}
                  kstDate={effectiveKstDate}
                  onKstDateChange={(next) => setKstDateOverride(next || null)}
                  baseline={effectiveBaseline}
                  baselineLoading={baselineQuery.isLoading}
                  baselineFailed={baselineQuery.isError}
                  baselineError={baselineQuery.error}
                  baselineUpdatedAtMs={baselineQuery.dataUpdatedAt || null}
                  onRetryBaseline={() => void baselineQuery.refetch()}
                  debrief={debrief}
                  receipt={alexReceipt}
                  regime={dashboard?.market_regime}
                  review={dashboard?.review}
                />
              ) : null}

              {activeTab === 'account' ? (
                <AccountReconcileTab
                  onQuery={() => void handleQueryLiveAccount()}
                  querying={liveAccountQuerying}
                  failed={liveAccountFailed}
                  balances={balancesQuery.data ?? null}
                  openOrders={openOrdersQuery.data ?? null}
                  closedOrders={closedOrdersQuery.data ?? null}
                  onInspectOrder={handleInspectUpbitOrder}
                  reconcileUuid={reconcileUuid}
                  onReconcileUuidChange={setReconcileUuid}
                  onReconcile={() => void handleReconcileOrder()}
                  reconciling={reconciling}
                  reconcileNotice={reconcileNotice}
                  reconciliation={
                    debrief
                      ? {
                          kstDate: effectiveKstDate,
                          balanceReconciled: debrief.balance_reconciled,
                          deltaKrw: debrief.balance_reconciliation_delta_krw,
                        }
                      : null
                  }
                  accountFlow={accountFlow}
                  accountFlowAction={accountFlowAction}
                />
              ) : null}
            </BlotterTabs>
            </div>
          </div>
        )}
      </div>
      {controlTarget ? (
        <TradingControlDialog
          action={controlTarget.action}
          reviewed={controlTarget.reviewed}
          sendSwitch={controlRead.sendSwitch}
          orderControlAvailable={controlRead.view.orderControlAvailable}
          roster={controlRead.roster}
          globallyMasked={balanceMasked}
          current={{
            state: controlRead.status?.state ?? null,
            sequence: controlRead.status?.sequence ?? null,
            receivedAtMs: controlRead.receivedAtMs,
            usable: controlRead.view.health === 'FRESH',
          }}
          onSubmit={submitTradingControl}
          onRefresh={controlRead.refetch}
          onClose={() => setControlTarget(null)}
        />
      ) : null}
      {ackTarget ? (
        <AccountFlowAckDialog
          sessionId={ackTarget.sessionId}
          expectedSequence={ackTarget.expectedSequence}
          flow={ackTarget.flow}
          delta={ackTarget.delta}
          direction={ackTarget.direction}
          assetDeltas={ackTarget.assetDeltas}
          sessionsOnAccount={sessionsOnAccount}
          globallyMasked={balanceMasked}
          onSubmit={submitAccountFlowAck}
          onResume={resumeAffectedSession}
          onRefresh={() => void bundleQuery.refetch()}
          onClose={() => setAckTarget(null)}
        />
      ) : null}
    </section>
  );
}
