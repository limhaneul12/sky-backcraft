import { useCallback, useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type { AutomationOrderView, DecisionAnalysisDecisionDetail } from '@/lib/contracts';
import { deriveAckOffer, type AckLiveView } from '@/lib/liveops/accountFlowAck';
import { classifyControl } from '@/lib/liveops/controlFreshness';
import { labelOfDecisionAction, labelOfExecutionState } from '@/lib/liveops/labels';
import { invalidateControlReads, liveOpsBundleQuery } from '@/lib/liveops/queries';
import { adaptGateModel } from '@/lib/liveops/readiness';
import { adaptRoster, withResolvedSend } from '@/lib/liveops/roster';
import { sendEvidence, sendValueOf } from '@/lib/liveops/sendState';
import { adaptResolvedConditions } from '@/lib/liveops/trace';
import { controlAvailability, type ControlAction } from '@/lib/liveops/tradingControl';
import { useWorkbench, type EvidenceDecisionData, type EvidenceRecord } from '@/state/workbench';
import { OfflineGuardBanner } from '@/components/ui/Primitives';
import { deriveQueryStatus } from '@/components/ui/QueryState';
import { useNow } from '@/components/ui/RelativeTime';
import { useControlSnapshot } from '@/components/GlobalAuthorityBanner';
import type { BlotterTabId } from './liveops/BlotterTabs';
import { SessionRoster } from './liveops/SessionRoster';
import { useTradingControlRead } from './liveops/TradingControlBlock';
import { useSendBadge } from './liveops/useSendBadge';
import {
  buildDecisionEvidenceData,
  buildOwnedOrderEvidenceRecord,
  buildSessionEvidenceRecord,
  deriveLiveSessionSnapshot,
  executeCancelOwnedOrderAction,
  executeReadbackRecoveryAction,
  executeSessionLifecycleAction,
  isLiveOpsBundle,
  type AckTarget,
  type ControlTarget,
} from './liveops/liveWorkspaceHelpers';
import { LiveWorkspaceHeader } from './liveops/LiveWorkspaceHeader';
import { LiveEmptySessionView } from './liveops/LiveEmptySessionView';
import { LiveSessionSupervisionPane } from './liveops/LiveSessionSupervisionPane';
import { LiveOperatorModals } from './liveops/LiveOperatorModals';

function useWindowFocusRevalidating(): boolean {
  const [revalidating, setRevalidating] = useState(false);
  useEffect(() => {
    if (typeof window === 'undefined') return;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const onFocus = () => {
      setRevalidating(true);
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => setRevalidating(false), 1500);
    };
    window.addEventListener('focus', onFocus);
    return () => {
      window.removeEventListener('focus', onFocus);
      if (timer) clearTimeout(timer);
    };
  }, []);
  return revalidating;
}

function useSyncDecisionEvidence(params: {
  decisionDetail: DecisionAnalysisDecisionDetail | null;
  decisionEvidenceData: EvidenceDecisionData | undefined;
  policyRevisionId: string | undefined;
  lastPushedKeyRef: RefObject<string | null>;
  inspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
}) {
  const {
    decisionDetail,
    decisionEvidenceData,
    policyRevisionId,
    lastPushedKeyRef,
    inspectEvidence,
  } = params;
  useEffect(() => {
    if (!decisionDetail || !decisionEvidenceData) return;
    const syncKey = [
      decisionEvidenceData.identification.session_id ?? '',
      decisionEvidenceData.identification.intent_id,
      policyRevisionId ?? 'no-policy',
    ].join('::');
    if (lastPushedKeyRef.current === syncKey) return;
    lastPushedKeyRef.current = syncKey;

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
  }, [decisionDetail, decisionEvidenceData, inspectEvidence, lastPushedKeyRef, policyRevisionId]);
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
  const windowFocusRevalidating = useWindowFocusRevalidating();

  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(focusedSessionId);
  const [activeTab, setActiveTab] = useState<BlotterTabId>('decisions');
  const [selectedIntentId, setSelectedIntentId] = useState<string | null>(null);
  // Server-authoritative KST date by default; only populated when operator overrides the picker.
  const [kstDateOverride, setKstDateOverride] = useState<string | null>(null);

  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [unknownRequestId, setUnknownRequestId] = useState<string | null>(null);
  const [ackTarget, setAckTarget] = useState<AckTarget | null>(null);
  const [controlTarget, setControlTarget] = useState<ControlTarget | null>(null);

  const controlRead = useTradingControlRead(nowMs);
  const controlLiveRef = useRef(controlRead);
  controlLiveRef.current = controlRead;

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
    const observedAtMs = bundleQuery.dataUpdatedAt > 0 ? bundleQuery.dataUpdatedAt : null;
    return classifyControl({
      isLoading: bundleQuery.isLoading,
      isError: bundleQuery.isError,
      isFetching: bundleQuery.isFetching,
      hasData: bundle !== null,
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

  // Every row and header words the switch from the same resolved state as the badge.
  const resolvedSend = sendBadge.send;
  const sendLatched = sendBadge.kind === 'latched';
  const rosterRows = useMemo(
    () => adaptRoster(bundle?.roster).map((row) => withResolvedSend(row, resolvedSend, sendLatched)),
    [bundle?.roster, resolvedSend, sendLatched],
  );

  const snapshot = useMemo(
    () =>
      deriveLiveSessionSnapshot({
        bundle,
        rosterRows,
        selectedIntentId,
        kstDateOverride,
        nowMs,
        liveSendEnabled,
        shellEmergencyLatched: shellControl.emergencyLatched,
        controlFreshness,
        bundleIsError: bundleQuery.isError,
        bundleIsPlaceholder: bundleQuery.isPlaceholderData,
      }),
    [
      bundle,
      bundleQuery.isError,
      bundleQuery.isPlaceholderData,
      controlFreshness,
      kstDateOverride,
      liveSendEnabled,
      nowMs,
      rosterRows,
      selectedIntentId,
      shellControl.emergencyLatched,
    ],
  );

  const prevSessionIdRef = useRef<string | null>(null);
  useEffect(() => {
    const nextId = snapshot.activeSession?.session_id ?? null;
    if (prevSessionIdRef.current !== nextId) {
      prevSessionIdRef.current = nextId;
      setSelectedIntentId(null);
    }
  }, [snapshot.activeSession?.session_id]);

  const conditionRows = useMemo(
    () => adaptResolvedConditions(snapshot.selectedDecisionBundle?.resolved_conditions),
    [snapshot.selectedDecisionBundle?.resolved_conditions],
  );

  const decisionEvidenceData = useMemo(
    () =>
      buildDecisionEvidenceData(
        snapshot.decisionDetail,
        conditionRows,
        snapshot.activeSession,
        snapshot.selectedDecisionPolicyRevision,
      ),
    [
      conditionRows,
      snapshot.activeSession,
      snapshot.decisionDetail,
      snapshot.selectedDecisionPolicyRevision,
    ],
  );

  const lastPushedDecisionKeyRef = useRef<string | null>(null);
  useSyncDecisionEvidence({
    decisionDetail: snapshot.decisionDetail,
    decisionEvidenceData,
    policyRevisionId: snapshot.selectedDecisionPolicyRevision?.snapshot?.reference?.revision_id,
    lastPushedKeyRef: lastPushedDecisionKeyRef,
    inspectEvidence,
  });

  const ackOffer = deriveAckOffer({
    flow: snapshot.accountFlow,
    receivedAtMs: bundleQuery.dataUpdatedAt > 0 ? bundleQuery.dataUpdatedAt : null,
    readFailed: bundleQuery.isError,
    nowMs,
    maxBalanceAgeSeconds: snapshot.activeSession?.risk.max_balance_age_seconds ?? null,
    mode: snapshot.activeSession?.mode ?? null,
  });
  const ackLiveRef = useRef<AckLiveView>({ offer: ackOffer, sessionId: null, sequence: null });
  ackLiveRef.current = {
    offer: ackOffer,
    sessionId: snapshot.activeSession?.session_id ?? null,
    sequence: snapshot.activeSession?.sequence ?? null,
  };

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

  const handleSelectSession = useCallback((sessionId: string) => {
    lastPushedDecisionKeyRef.current = null;
    setSelectedSessionId(sessionId);
    setSelectedIntentId(null);
  }, []);

  const handleSelectDecision = useCallback((intentId: string) => {
    lastPushedDecisionKeyRef.current = null;
    setSelectedIntentId(intentId);
  }, []);

  const handleClearError = useCallback(() => setErrorMsg(null), []);
  const handleOpenAccountTab = useCallback(() => setActiveTab('account'), []);
  const handleInvalidateLiveState = useCallback(() => {
    void invalidateControlReads(queryClient);
  }, [queryClient]);
  const handleRetryBundle = useCallback(() => {
    void bundleQuery.refetch();
  }, [bundleQuery]);
  const handleRefreshLiveState = useCallback(() => {
    void bundleQuery.refetch();
    pushToast('실투자(LIVE) 세션 및 제어 상태를 새로고침했습니다.', 'info');
  }, [bundleQuery, pushToast]);
  const handleRefreshBundleAsync = useCallback(() => bundleQuery.refetch(), [bundleQuery]);

  if (!client) {
    return <OfflineGuardBanner workspaceTitle="실투자 (Upbit 실계좌 LIVE)" />;
  }

  const actionCtx = {
    client,
    queryClient,
    inspectEvidence,
    pushToast,
    setBusy,
    setErrorMsg,
    setUnknownRequestId,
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

  const bundleStatus = deriveQueryStatus({
    isPending: bundleQuery.isPending,
    isError: bundleQuery.isError,
    hasData: bundle !== null,
    isEmpty: bundle !== null && bundle.active_session === null,
  });

  const { activeSession, activeStatusView } = snapshot;

  return (
    <section className="flex-1 flex min-h-0 min-w-0 overflow-hidden text-body">
      <SessionRoster
        rows={rosterRows}
        selectedSessionId={activeSession?.session_id ?? null}
        onSelect={handleSelectSession}
        collapsed={inspectorOpen}
        loading={bundleStatus === 'loading'}
        failed={bundleStatus === 'error'}
        onRetry={handleRetryBundle}
        truncated={bundle ? (bundle.roster_truncated ?? null) : undefined}
      />

      <div className="flex-1 min-w-0 min-h-0 flex flex-col overflow-hidden">
        <LiveWorkspaceHeader
          sendBadge={sendBadge}
          evidence={evidence}
          showAccountShortcut={Boolean(activeSession) && activeTab !== 'account'}
          onOpenAccountTab={handleOpenAccountTab}
          onRefresh={handleRefreshLiveState}
          unknownRequestId={unknownRequestId}
          busy={busy}
          onReadbackRecovery={() => {
            if (unknownRequestId) void executeReadbackRecoveryAction(actionCtx, unknownRequestId);
          }}
          errorMsg={errorMsg}
        />

        {!activeSession || !activeStatusView || !bundle ? (
          <LiveEmptySessionView
            client={client}
            bundleStatus={bundleStatus}
            bundleError={bundleQuery.error}
            onRetryBundle={handleRetryBundle}
            controlRead={controlRead}
            onOpenControlDialog={openControlDialog}
            onInspectEvidence={inspectEvidence}
            onClearWorkspaceError={handleClearError}
          />
        ) : (
          <LiveSessionSupervisionPane
            client={client}
            bundle={bundle}
            bundleStatus={bundleStatus}
            bundleLoading={bundleQuery.isLoading}
            bundleFetching={bundleQuery.isFetching}
            bundleError={bundleQuery.isError}
            bundleErrorObj={bundleQuery.error}
            bundleDataUpdatedAt={bundleQuery.dataUpdatedAt}
            onRetryBundle={handleRetryBundle}
            activeSession={activeSession}
            activeStrategyName={snapshot.activeStrategyName}
            activeStatusView={activeStatusView}
            allowedLifecycle={snapshot.allowedLifecycle}
            busy={busy}
            onLifecycle={(action) =>
              void executeSessionLifecycleAction(actionCtx, activeSession, action, decisionEvidenceData)
            }
            onInspectSession={() =>
              inspectEvidence(
                buildSessionEvidenceRecord(
                  activeSession,
                  liveSendEnabled,
                  snapshot.dashboard,
                  decisionEvidenceData,
                ),
                true,
              )
            }
            controlFreshness={controlFreshness}
            positionManagement={snapshot.positionManagement}
            protection={snapshot.protection}
            balanceMasked={balanceMasked}
            gateModel={gateModel}
            controlRead={controlRead}
            onOpenControlDialog={openControlDialog}
            accountFlow={snapshot.accountFlow}
            ackOffer={ackOffer}
            onOpenAckDialog={setAckTarget}
            onSelectSession={handleSelectSession}
            decisionDetail={snapshot.decisionDetail}
            conditionRows={conditionRows}
            policyUnavailable={snapshot.policyUnavailable}
            recentFlow={snapshot.recentFlow}
            activeTab={activeTab}
            onTabChange={setActiveTab}
            effectiveIntentId={snapshot.effectiveIntentId}
            onSelectDecision={handleSelectDecision}
            effectiveKstDate={snapshot.effectiveKstDate}
            onKstDateChange={setKstDateOverride}
            capabilities={snapshot.capabilities}
            realtimeStatus={realtimeStatus}
            onCancelOwnedOrder={(id) => {
              if (snapshot.capabilities?.can_cancel_order === true) {
                void executeCancelOwnedOrderAction(actionCtx, activeSession, id);
              }
            }}
            onInspectOwnedOrder={(order: AutomationOrderView) =>
              inspectEvidence(buildOwnedOrderEvidenceRecord(order), true)
            }
            onInvalidateLiveState={handleInvalidateLiveState}
            onInspectEvidence={inspectEvidence}
            onClearWorkspaceError={handleClearError}
            pushToast={pushToast}
          />
        )}
      </div>

      <LiveOperatorModals
        client={client}
        queryClient={queryClient}
        balanceMasked={balanceMasked}
        controlRead={controlRead}
        controlLiveRef={controlLiveRef}
        controlTarget={controlTarget}
        onCloseControl={() => setControlTarget(null)}
        ackLiveRef={ackLiveRef}
        ackTarget={ackTarget}
        sessionsOnAccount={snapshot.sessionsOnAccount}
        onCloseAck={() => setAckTarget(null)}
        onRefreshBundle={handleRefreshBundleAsync}
        pushToast={pushToast}
      />
    </section>
  );
}
