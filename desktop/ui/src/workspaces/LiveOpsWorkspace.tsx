import { useCallback, useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type { AutomationOrderView, AutomationPositionRelease, DecisionAnalysisDecisionDetail } from '@/lib/contracts';
import { deriveAckOffer, type AckLiveView } from '@/lib/liveops/accountFlowAck';
import { useAccountRead } from './liveops/useAccountRead';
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
  ackBandStep,
  ackTargetOf,
  type AckTarget,
  type ControlTarget,
} from './liveops/liveWorkspaceHelpers';
import { LiveWorkspaceHeader } from './liveops/LiveWorkspaceHeader';
import { LiveEmptySessionView } from './liveops/LiveEmptySessionView';
import { LiveSessionSupervisionPane } from './liveops/LiveSessionSupervisionPane';
import { LiveOperatorModals } from './liveops/LiveOperatorModals';
import { LiveStatusBandCard } from './liveops/LiveStatusBandCard';
import { AUTO_ACK_SOURCE_CODE, AutoAckCard } from './liveops/AutoAckCard';
import { LiveFactsRow, RecentActivity } from './liveops/LiveFactsAndActivity';
import { PositionReleaseDialog } from './liveops/PositionRelease';
import { SessionHeader } from './liveops/SessionHeader';
import { deriveLiveFacts, deriveRecentActivity } from './liveops/liveFacts';
import { bandOfStatus, overlayBand, releaseTargetOf, sessionsOfRoster, type BandPrimary, type LocalGuards } from './liveops/liveStatusView';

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

const NO_CODES: readonly string[] = [];

export function LiveOpsWorkspace() {
  const {
    client,
    realtimeStatus,
    authExpired,
    balanceMasked,
    inspectorOpen,
    focusedSessionId,
    setFocusedSessionId,
    setWorkspace,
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
  // The band's acknowledge step named another session: it is selected first, then the modal opens.
  const [pendingAckId, setPendingAckId] = useState<string | null>(null);
  const [controlTarget, setControlTarget] = useState<ControlTarget | null>(null);
  // Everything dense is behind "자세히" and closed by default.
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [lifecyclePending, setLifecyclePending] = useState<'resume' | 'stop' | null>(null);
  // The release dialog is opened from the status band with a snapshot of what offered it, and is
  // held here so it outlives the offer (a release zeroes the quantity that offered it).
  const [releaseOpen, setReleaseOpen] = useState<{ sessionId: string; market: string; quantity: string } | null>(null);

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
      setLifecyclePending(null);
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
    setPendingAckId((pending) => (pending === sessionId ? pending : null));
  }, []);

  const handleSelectDecision = useCallback((intentId: string) => {
    lastPushedDecisionKeyRef.current = null;
    setSelectedIntentId(intentId);
  }, []);

  const handleClearError = useCallback(() => setErrorMsg(null), []);
  const handleOpenAccountTab = useCallback(() => {
    setActiveTab('account');
    setDetailsOpen(true);
  }, []);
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
  const accountRead = useAccountRead(client, snapshot.activeSession?.session_id ?? null, handleRefreshBundleAsync);

  const bundleStatus = deriveQueryStatus({
    isPending: bundleQuery.isPending,
    isError: bundleQuery.isError,
    hasData: bundle !== null,
    isEmpty: bundle !== null && bundle.active_session === null,
  });

  const { activeSession, activeStatusView } = snapshot;

  // The status is the server's: this screen renders it, opens the flow it names, and only
  // withholds a button it cannot open from what it has read.
  const status = bundle?.live_status ?? null;
  const targetId = status?.next_action.target_session_id ?? null;
  const onTarget = activeSession !== null && (targetId === null || targetId === activeSession.session_id);
  const ackStep = ackBandStep({
    targetId,
    activeSession,
    roster: bundle?.roster,
    flow: snapshot.accountFlow,
    offer: ackOffer,
  });
  const guards: LocalGuards = {
    release: releaseTargetOf([...sessionsOfRoster(bundle?.roster ?? []), activeSession], targetId),
    ackReady: ackStep !== null,
    resumeReady: onTarget,
  };
  const band =
    overlayBand({
      status,
      bundleStatus,
      shellEmergencyLatched: shellControl.emergencyLatched,
      authExpired,
      controlFreshness,
      bundleFailed: bundleQuery.isError,
      send: sendBadge.send,
      refreshing: bundleQuery.isFetching,
    }) ?? (status ? bandOfStatus(status, guards, bundleQuery.isFetching) : null);
  // Once the named session's own read has arrived, open the modal for it (or drop the intent when
  // that read offers nothing: the band then says why).
  useEffect(() => {
    if (pendingAckId === null || activeSession?.session_id !== pendingAckId) return;
    const target = ackTargetOf(activeSession, snapshot.accountFlow, ackOffer);
    setPendingAckId(null);
    if (target) setAckTarget(target);
  }, [ackOffer, activeSession, pendingAckId, snapshot.accountFlow]);
  const autoAck = snapshot.accountFlow?.last_auto_acknowledgement ?? null;
  const statusCodes = status?.detail_codes ?? NO_CODES;
  const detailCodes = useMemo(
    () => (autoAck ? [...statusCodes, `입금 자동 확인 · ${AUTO_ACK_SOURCE_CODE}`] : statusCodes),
    [autoAck, statusCodes],
  );
  const facts = useMemo(
    () => (bundle && activeSession ? deriveLiveFacts(bundle, gateModel) : null),
    [activeSession, bundle, gateModel],
  );
  const activity = useMemo(
    () => (bundle && activeSession ? deriveRecentActivity(bundle, balanceMasked) : []),
    [activeSession, balanceMasked, bundle],
  );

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

  const handleBandAction = (primary: BandPrimary) => {
    switch (primary.id) {
      case 'RELEASE':
        if (guards.release) setReleaseOpen(guards.release);
        break;
      case 'ACK':
        if (ackStep?.kind === 'open') setAckTarget(ackStep.target);
        else if (ackStep?.kind === 'select') {
          handleSelectSession(ackStep.sessionId);
          setPendingAckId(ackStep.sessionId);
        }
        break;
      case 'RESUME':
        setLifecyclePending('resume');
        break;
      case 'REFRESH':
        handleRetryBundle();
        break;
      // The restart itself (abort fence, no replay, cooldown) lives in the websocket workspace.
      case 'RESTART_ACCOUNT_FEED':
        setWorkspace('connection');
        break;
    }
  };

  const handleReleased = (release: AutomationPositionRelease) => {
    handleInvalidateLiveState();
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
  };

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

        <div className="flex-1 min-h-0 overflow-y-auto scroll-thin flex flex-col">
          {activeSession && activeStatusView && bundle ? (
            <SessionHeader
              market={activeSession.market}
              interval={activeSession.decision_interval}
              strategyName={snapshot.activeStrategyName}
              status={activeStatusView}
              allowed={snapshot.allowedLifecycle}
              busy={busy}
              onPause={() => void executeSessionLifecycleAction(actionCtx, activeSession, 'pause', decisionEvidenceData)}
              onResume={() => void executeSessionLifecycleAction(actionCtx, activeSession, 'resume', decisionEvidenceData)}
              onStop={() => void executeSessionLifecycleAction(actionCtx, activeSession, 'stop', decisionEvidenceData)}
              onInspect={() =>
                inspectEvidence(
                  buildSessionEvidenceRecord(activeSession, liveSendEnabled, snapshot.dashboard, decisionEvidenceData),
                  true,
                )
              }
              pending={lifecyclePending}
              onPendingChange={setLifecyclePending}
            />
          ) : null}

          {band ? <LiveStatusBandCard band={band} busy={busy} onAction={handleBandAction} /> : null}

          {activeSession && activeStatusView && bundle ? (
            <>
              {facts ? <LiveFactsRow facts={facts} masked={balanceMasked} /> : null}
              {autoAck ? <AutoAckCard ack={autoAck} /> : null}
              <RecentActivity rows={activity} />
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
                busy={busy}
                sendBadge={sendBadge}
                sendEvidence={evidence}
                detailsOpen={detailsOpen}
                onDetailsOpenChange={setDetailsOpen}
                detailCodes={detailCodes}
                controlFreshness={controlFreshness}
                positionManagement={snapshot.positionManagement}
                protection={snapshot.protection}
                balanceMasked={balanceMasked}
                gateModel={gateModel}
                controlRead={controlRead}
                onOpenControlDialog={openControlDialog}
                accountFlow={snapshot.accountFlow}
                ackOffer={ackOffer}
                accountRead={accountRead.state}
                onReadAccount={() => void accountRead.run()}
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
                onInspectEvidence={inspectEvidence}
                onClearWorkspaceError={handleClearError}
              />
            </>
          ) : (
            <LiveEmptySessionView
              client={client}
              bundleStatus={bundleStatus}
              bundleError={bundleQuery.error}
              onRetryBundle={handleRetryBundle}
              controlRead={controlRead}
              onOpenControlDialog={openControlDialog}
              onInspectEvidence={inspectEvidence}
              onClearWorkspaceError={handleClearError}
              sendBadge={sendBadge}
              sendEvidence={evidence}
              detailsOpen={detailsOpen}
              onDetailsOpenChange={setDetailsOpen}
              detailCodes={detailCodes}
            />
          )}
        </div>
      </div>

      {releaseOpen ? (
        <PositionReleaseDialog
          client={client}
          sessionId={releaseOpen.sessionId}
          market={releaseOpen.market}
          quantity={releaseOpen.quantity}
          masked={balanceMasked}
          onReleased={handleReleased}
          onClose={() => setReleaseOpen(null)}
        />
      ) : null}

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
