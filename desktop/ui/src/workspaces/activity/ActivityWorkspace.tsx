import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type { AutomationFillView, AutomationOrderView, AutomationSessionView, DecisionAnalysisDecisionRow, LiveOpsBundleResponse } from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { SessionControlButtons, SessionControlDialog, type SessionCommandResult } from '@/components/SessionControls';
import { useControlSnapshot } from '@/components/GlobalAuthorityBanner';
import { useNow } from '@/components/ui/RelativeTime';
import { CONTROL_STALE_MS, classifyControl } from '@/lib/liveops/controlFreshness';
import { resolvePositionManagement } from '@/lib/liveops/positionManagement';
import { protectionView } from '@/lib/liveops/protection';
import { bundleSendReading, resolveSend, shellSendReading } from '@/lib/liveops/sendState';
import { labelOfDecisionAction, labelOfOrderSide } from '@/lib/liveops/labels';
import { invalidateControlReads, liveOpsBundleQuery, sessionListQuery } from '@/lib/liveops/queries';
import { liveSessionCommandView, type SessionAction, type SessionCommandView } from '@/lib/liveops/sessionCommands';
import { adaptResolvedConditions } from '@/lib/liveops/trace';
import { ErrorBanner, OfflineGuardBanner, StatusBadge } from '@/components/ui/Primitives';
import { QueryState } from '@/components/ui/QueryState';
import { useWorkbench } from '@/state/workbench';
import { OrdersTab } from '../liveops/OrdersTab';
import { ReadinessGate } from '../liveops/ReadinessGate';
import { adaptGateModel } from '@/lib/liveops/readiness';
import { LiveDetailsDisclosure } from '../liveops/LiveDetailsDisclosure';
import { LiveStatusBandCard } from '../liveops/LiveStatusBandCard';
import { bandOfStatus, overlayBand, type BandPrimary, type LiveStatusBand } from '../liveops/liveStatusView';
import { PositionProtectionCard } from '../liveops/PositionProtectionCard';
import { buildDecisionEvidenceData, buildOwnedOrderEvidenceRecord, decisionKey, isLiveOpsBundle } from '../liveops/liveWorkspaceHelpers';
import { ActivityTimeline } from './ActivityTimeline';
import { executeCancelOwnedOrderAction, executeReadbackRecoveryAction } from './cancelOrder';
import { ReviewSection } from './ReviewSection';
import { SessionChartPanel } from './SessionChartPanel';
import { isEndedSession, SessionPicker } from './SessionPicker';
import { sessionGroup } from '../now/mode';

const ACCOUNT_STEP_LABEL = {
  ACK: '계좌에서 확인하고 인정',
  RELEASE: '계좌에서 해제',
  REFRESH: '계좌에서 새로 불러온 뒤 인정',
} as const;
const ACCOUNT_STEP_NOTE = '이 단계는 계좌 화면에서 합니다. 이 버튼은 계좌로 이동할 뿐 인정이나 해제를 대신하지 않습니다.';

/**
 * The server's REFRESH for a stale acknowledgement (`AckOffer::Stale`, "새로 불러온 뒤 인정") and its
 * plain REFRESH share every field but the label; no flag tells them apart yet, so this one place
 * matches the server's Korean copy. Replace it with a server field when one exists.
 */
function isRefreshBeforeAck(next: { label_ko: string }): boolean {
  return next.label_ko.includes('인정');
}

/**
 * Acknowledging an outflow or deposit, and releasing a held record, are done on 계좌, not here.
 * The REFRESH step the server issues for a stale acknowledgement is the same step: refetching this
 * screen would only land on it again. Everything else keeps the band exactly as the server said.
 */
function accountStepOf(
  band: LiveStatusBand,
  next: { label_ko: string; enabled: boolean },
): LiveStatusBand & { onAccount: boolean } {
  const primary = band.primary;
  const kind =
    primary?.id === 'ACK' || primary?.id === 'RELEASE'
      ? primary.id
      : primary?.id === 'REFRESH' && isRefreshBeforeAck(next)
        ? 'REFRESH'
        : null;
  if (!primary || !kind) return { ...band, onAccount: false };
  // The server's own flag decides whether the step is open; only this screen's missing guards are dropped.
  const open = { ...primary, label: ACCOUNT_STEP_LABEL[kind], enabled: next.enabled, disabledReason: ACCOUNT_STEP_NOTE };
  return { ...band, onAccount: true, primary: next.enabled ? open : { ...open, disabledReason: primary.disabledReason } };
}

/** What the server accepts for this session, from one bundle read; `null` without a LIVE session. */
function commandViewOf(bundle: LiveOpsBundleResponse | null, shellLatched: boolean): SessionCommandView | null {
  const session = bundle?.active_session;
  if (!bundle || session?.mode !== 'LIVE') return null;
  const next = bundle.live_status?.next_action;
  const reason = next?.id === 'RESUME' && next.target_session_id === session.session_id ? next.disabled_reason_ko : null;
  return liveSessionCommandView(session, shellLatched || bundle.emergency_latched, reason);
}

/** The selected session's bundle read, as the query reports it. */
interface BundleRead {
  isPending: boolean;
  isFetching: boolean;
  isError: boolean;
  /** Epoch ms of the last successful read; 0 when none. */
  dataUpdatedAt: number;
}

/**
 * The status band and, for a LIVE position that may be held, its stop readiness. The band is the
 * server's sentence unless this screen knows better (`overlayBand`: the shell latched an emergency
 * stop, sign-in expired, the read failed or went stale, no status, or the two send reads differ);
 * the overlay is never calmer than the server. It owns the clock, so the tick that ages the read
 * re-renders only these cards.
 */
function LiveSafetyCards({
  bundle,
  read,
  busy,
  balanceMasked,
  authExpired,
  onAction,
  onSessionAction,
  children,
}: {
  bundle: LiveOpsBundleResponse | null;
  read: BundleRead;
  busy: boolean;
  balanceMasked: boolean;
  authExpired: boolean;
  onAction: (primary: BandPrimary, onAccount: boolean) => void;
  onSessionAction: (action: SessionAction, view: SessionCommandView) => void;
  children: ReactNode;
}) {
  // CONTROL_STALE_MS is 20 s, so a 5 s tick is enough to age the read.
  const nowMs = useNow(5_000);
  const shell = useControlSnapshot(nowMs);
  // The first read of a session is still on its way: the loading states below say so.
  if (!bundle && !read.isError && read.isFetching) return null;

  const receivedAtMs = read.dataUpdatedAt > 0 ? read.dataUpdatedAt : null;
  // A read still in flight past the stale bound does not vouch for the last one (the transport
  // itself may hang), and refreshing is offered again: a refetch cancels it and starts anew.
  const fetching = read.isFetching && (receivedAtMs === null || nowMs - receivedAtMs <= CONTROL_STALE_MS);
  const freshness = classifyControl({
    isLoading: read.isPending && read.isFetching,
    isError: read.isError,
    isFetching: fetching,
    hasData: bundle !== null,
    observedAtMs: receivedAtMs,
    nowMs: receivedAtMs !== null ? Math.max(nowMs, receivedAtMs) : nowMs,
  });
  // No settling wait: a difference right after a switch change reads as unknown until both are read again.
  const send = resolveSend(bundleSendReading(bundle, freshness), shellSendReading(shell));
  const status = bundle?.live_status ?? null;
  const overlay = overlayBand({
    status,
    shellEmergencyLatched: shell.emergencyLatched,
    authExpired,
    controlFreshness: freshness,
    bundleFailed: read.isError,
    send,
    refreshing: fetching,
  });
  const command = commandViewOf(bundle, shell.emergencyLatched);
  const locked = authExpired ? '백엔드 인증이 만료되어 제어가 잠겨 있습니다' : null;
  // The server's one status answer. RESUME opens the same confirmation as the session controls
  // below and is closed by the same reason. Steps done elsewhere open the screen where they are done.
  const band = overlay
    ? { ...overlay, onAccount: false }
    : status
      ? accountStepOf(bandOfStatus(status, fetching, command ? command.offers.resume : '세션을 읽지 못했습니다'), status.next_action)
      : null;

  const session = bundle?.active_session ?? null;
  let card: ReactNode = null;
  if (bundle && session?.mode === 'LIVE') {
    const management = resolvePositionManagement(bundle.position_management, {
      emergencyLatched: shell.emergencyLatched,
      viewStale: freshness.isStale || freshness.kind === 'FAILED',
    });
    const availability = protectionView(
      session,
      management,
      bundle.dashboard ?? null,
      nowMs,
      // Picking a decision or a date keeps the same session's assessment, which depends on neither;
      // its own observed_at is still aged against the bound inside.
      read.isError || freshness.isStale,
    );
    // An unknown answer is shown unless the account is confirmed flat (a fresh zero balance); the
    // server's "strategy holds nothing" only while the account still holds the coin.
    const shown =
      availability.status === 'READY' ||
      availability.status === 'BLOCKED' ||
      (availability.status === 'UNKNOWN' ? management.position !== 'none' : management.position === 'held');
    if (shown) {
      card = <PositionProtectionCard session={session} management={management} balanceMasked={balanceMasked} availability={availability} />;
    }
  }
  if (!band && !card && !command) return null;
  return (
    <div className="-mx-3">
      {band ? <LiveStatusBandCard band={band} busy={busy} onAction={(primary) => (primary.id === 'RESUME' ? command && onSessionAction('resume', command) : onAction(primary, band.onAccount))} /> : null}
      {command && command.state !== 'STOPPED' ? (
        <div className="mx-3 mt-2">
          <SessionControlButtons view={command} blocked={locked} resumeElsewhere={band?.primary?.id === 'RESUME'} onOpen={(action) => onSessionAction(action, command)} />
        </div>
      ) : null}
      {card}
      {children}
    </div>
  );
}

/** 실거래: what the AI did on the LIVE account, and why. It writes two things: cancelling an owned order, and pausing, resuming or stopping the selected session. */
export function ActivityWorkspace() {
  const { client, realtimeStatus, focusedSessionId, setFocusedSessionId, inspectEvidence, pushToast, setWorkspace, balanceMasked, authExpired } = useWorkbench();
  const queryClient = useQueryClient();
  const { emergencyLatched: shellLatched } = useControlSnapshot();

  const [pickedId, setPickedId] = useState<string | null>(focusedSessionId);
  const [selectedIntentId, setSelectedIntentId] = useState<string | null>(null);
  const [groupCount, setGroupCount] = useState(1);
  const [kstDateOverride, setKstDateOverride] = useState<string | null>(null);
  const [reviewOpen, setReviewOpen] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [sessionCommand, setSessionCommand] = useState<{ action: SessionAction; view: SessionCommandView; session: AutomationSessionView; name: string | null } | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [unknownRequestId, setUnknownRequestId] = useState<string | null>(null);
  const pushedKeyRef = useRef<string | null>(null);

  useEffect(() => {
    if (focusedSessionId) {
      setPickedId(focusedSessionId);
      setFocusedSessionId(null);
    }
  }, [focusedSessionId, setFocusedSessionId]);

  const listQuery = useQuery(sessionListQuery(client));
  const sessions = useMemo(
    () =>
      (listQuery.data?.items ?? [])
        .filter((session) => session.mode === 'LIVE')
        .sort((a, b) => b.created_at_utc.localeCompare(a.created_at_utc)),
    [listQuery.data],
  );
  // The running session unless the person picked another; the newest ended one when nothing runs.
  const sessionId =
    (pickedId && sessions.some((session) => session.session_id === pickedId) ? pickedId : null) ??
    // Default pick unchanged by the list regrouping: the newest session that is neither stopped nor never started.
    (sessions.find((session) => !isEndedSession(session) && session.state !== 'BLOCKED_APPROVAL') ?? sessions[0])?.session_id ??
    null;

  const bundleQuery = useQuery({
    ...liveOpsBundleQuery(client, { selectedSessionId: sessionId, kstDate: kstDateOverride, selectedIntentId }, { enabled: sessionId !== null }),
    // Picking a decision changes the key; keep the same session's last read meanwhile, never another's.
    placeholderData: (previousData, previousQuery) =>
      previousQuery?.queryKey[1] === (client?.getBaseUrl() ?? null) && previousQuery?.queryKey[2] === sessionId
        ? previousData
        : undefined,
  });
  // A read that belongs to the session the person left is not shown for the one they chose.
  const bundle =
    isLiveOpsBundle(bundleQuery.data) && bundleQuery.data.active_session?.session_id === sessionId
      ? bundleQuery.data
      : null;
  const session = bundle?.active_session ?? null;

  const select = useCallback((id: string) => {
    pushedKeyRef.current = null;
    setPickedId(id);
    setSelectedIntentId(null);
    setUnknownRequestId(null);
    setErrorMsg(null);
  }, []);

  const inspectDecision = (row: DecisionAnalysisDecisionRow, count: number) => {
    pushedKeyRef.current = null;
    setSelectedIntentId(decisionKey(row));
    setGroupCount(count);
    // Open at once with what the row already holds; the full trace replaces it when it arrives.
    inspectEvidence(
      {
        kind: '판단 근거',
        title: `${row.market} · ${labelOfDecisionAction(row.constrained_action)}`,
        subtitle: count > 1 ? `같은 판단 ${count}건 중 가장 최근` : undefined,
        immutableIds: [{ label: 'intent_id', value: decisionKey(row) }],
        rawJson: row,
      },
      true,
    );
  };

  const selected = bundle?.selected_decision ?? null;
  useEffect(() => {
    if (!selected || !session || selectedIntentId === null || decisionKey(selected.row) !== selectedIntentId) return;
    const key = [session.session_id, selectedIntentId, selected.policy_revision?.snapshot?.reference?.revision_id ?? 'no-policy'].join('::');
    if (pushedKeyRef.current === key) return;
    pushedKeyRef.current = key;
    inspectEvidence(
      {
        kind: '판단 근거',
        title: `${selected.row.market} · ${labelOfDecisionAction(selected.detail.explanation.constrained_action)}`,
        subtitle: groupCount > 1 ? `같은 판단 ${groupCount}건 중 가장 최근` : undefined,
        decision: buildDecisionEvidenceData(
          selected.detail,
          adaptResolvedConditions(selected.resolved_conditions),
          session,
          selected.policy_revision,
        ),
        rawJson: selected.detail,
      },
      false,
    );
  }, [groupCount, inspectEvidence, selected, selectedIntentId, session]);

  const inspectFill = (fill: AutomationFillView) =>
    inspectEvidence(
      {
        kind: '체결',
        title: `${fill.market} · ${labelOfOrderSide(fill.side)} 체결`,
        immutableIds: [
          { label: 'trade_uuid', value: fill.trade_uuid },
          { label: 'client_identifier', value: fill.client_identifier },
        ],
        rawJson: fill,
      },
      true,
    );
  const inspectOrder = (order: AutomationOrderView) => inspectEvidence(buildOwnedOrderEvidenceRecord(order), true);

  if (!client) return <OfflineGuardBanner workspaceTitle="실거래" />;

  const actionCtx = { client, queryClient, inspectEvidence, pushToast, setBusy, setErrorMsg, setUnknownRequestId };
  const capabilities = session?.account_risk?.capabilities ?? null;
  const listStatus = listQuery.isPending ? 'loading' : listQuery.isError && sessions.length === 0 ? 'error' : 'ready';
  const handleBandAction = (primary: BandPrimary, onAccount: boolean) => {
    if (onAccount) setWorkspace('account');
    else if (primary.id === 'RESTART_ACCOUNT_FEED') setWorkspace('connection');
    else if (primary.id === 'REFRESH') void bundleQuery.refetch();
  };
  // The roster rides on the selected session's read; a session it does not list shows no name.
  const strategyNames = new Map((bundle?.roster ?? []).map((row) => [row.session.session_id, row.strategy_name]));
  if (session && bundle?.active_strategy_name) strategyNames.set(session.session_id, bundle.active_strategy_name);
  const loading = bundleQuery.isPending || (bundle === null && bundleQuery.isFetching);

  return (
    <section aria-label="실거래" className="flex-1 min-h-0 min-w-0 flex flex-col overflow-hidden text-body">
      <div className="shrink-0 h-11 px-4 bg-[var(--card)] border-b border-[var(--border)] flex items-center gap-2.5 min-w-0">
        <h1 className="text-section font-semibold">실거래</h1>
        <StatusBadge tone="warn">LIVE · 실계좌 · 실주문</StatusBadge>
        <p className="text-caption text-[var(--muted-foreground)] truncate">
          AI가 실거래 계좌에서 무엇을 했고 왜 그랬는지 보여 드립니다.
          {bundle?.active_strategy_name ? ` 전략: ${bundle.active_strategy_name}` : ''}
        </p>
      </div>

      <div className="flex-1 flex min-h-0 overflow-hidden">
        {sessions.length > 0 ? (
          <SessionPicker sessions={sessions} selectedId={sessionId} strategyNames={strategyNames} onSelect={select} />
        ) : null}

        <div className="flex-1 min-w-0 overflow-y-auto scroll-thin p-4 space-y-3">
        <QueryState
          status={listStatus}
          subject="실거래 세션"
          error={listQuery.error}
          onRetry={() => void listQuery.refetch()}
          hasData={sessions.length > 0}
        >
          {sessions.length === 0 ? (
            <QueryState
              status="empty"
              subject="실거래 세션"
              empty={{ title: '실거래 세션 없음', description: 'AI가 세션을 시작하면 이곳에 활동이 쌓입니다.' }}
            />
          ) : null}
        </QueryState>

        {errorMsg ? <ErrorBanner message={errorMsg} /> : null}
        {unknownRequestId ? (
          <button
            type="button"
            disabled={busy}
            onClick={() => void executeReadbackRecoveryAction(actionCtx, unknownRequestId)}
            className="h-7 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] disabled:opacity-40"
          >
            요청 영수증 재조회
          </button>
        ) : null}

        {sessionId ? (
          <>
            <LiveSafetyCards
              bundle={bundle}
              read={bundleQuery}
              busy={busy}
              balanceMasked={balanceMasked}
              authExpired={authExpired}
              onAction={handleBandAction}
              onSessionAction={(action, view) => {
                if (!session) return;
                // Stay on this session: the default pick moves on once it is stopped.
                setPickedId(session.session_id);
                setSessionCommand({ action, view, session, name: bundle?.active_strategy_name ?? null });
              }}
            >
              {bundle ? (
                <LiveDetailsDisclosure
                  open={detailsOpen}
                  onOpenChange={setDetailsOpen}
                  detailCodes={bundle.live_status.detail_codes}
                >
                  {session ? (
                    <ReadinessGate
                      model={adaptGateModel(bundle.gate_model, { balanceMasked, authExpired })}
                      orderControlAvailable={bundle.live_order_control?.live_order_control_available ?? null}
                      accountFlow={session.account_risk?.external_account_flow}
                      balanceMasked={balanceMasked}
                      unresolvedOrderCount={session.unresolved_order_count}
                      recoveryReason={session.recovery_reason}
                      sessionState={session.state}
                      buyRefusals={bundle.gate_model?.buy_refusals ?? []}
                    />
                  ) : null}
                </LiveDetailsDisclosure>
              ) : null}
            </LiveSafetyCards>
            <SessionChartPanel
              client={client}
              sessionId={sessionId}
              live={session !== null && sessionGroup(session) === 'running'}
              paused={session?.state === 'PAUSED'}
            />
            <ActivityTimeline
              decisions={bundle?.decisions ?? []}
              orders={bundle?.orders ?? []}
              fills={bundle?.fills ?? []}
              selectedIntentId={selectedIntentId}
              loading={loading}
              failed={bundleQuery.isError}
              onRetry={() => void bundleQuery.refetch()}
              onInspectDecision={inspectDecision}
              onInspectOrder={inspectOrder}
              onInspectFill={inspectFill}
            />
            <section aria-label="주문" className="rounded-md border border-[var(--border)] bg-[var(--card)]">
              <header className="h-9 px-3 flex items-center border-b border-[var(--border)]">
                <h2 className="text-section font-semibold">주문</h2>
              </header>
              <OrdersTab
                mode="LIVE"
                orders={bundle?.orders ?? []}
                capabilities={capabilities}
                realtimeStatus={realtimeStatus}
                onCancel={(id) => {
                  if (session && capabilities?.can_cancel_order === true) {
                    void executeCancelOwnedOrderAction(actionCtx, session, id);
                  }
                }}
                onInspect={inspectOrder}
                busy={busy}
                loading={loading}
                failed={bundleQuery.isError}
                onRetry={() => void bundleQuery.refetch()}
              />
            </section>
            <details
              className="rounded-md border border-[var(--border)] bg-[var(--card)]"
              onToggle={(event) => setReviewOpen(event.currentTarget.open)}
            >
              <summary className="h-9 px-3 flex items-center cursor-pointer select-none font-semibold text-section">
                일일 복기 · 거래 결과
                <span className="ml-2 text-caption font-normal text-[var(--meta)]">
                  {bundle ? `기준일 ${kstDateOverride ?? bundle.server_kst_date}` : ''}
                </span>
              </summary>
              {reviewOpen && bundle && session ? (
                <ReviewSection
                  client={client}
                  bundle={bundle}
                  session={session}
                  kstDate={kstDateOverride ?? bundle.server_kst_date}
                  onKstDateChange={setKstDateOverride}
                />
              ) : null}
            </details>
          </>
        ) : null}
        {bundle && bundleQuery.dataUpdatedAt > 0 ? (
          <p className="num text-caption text-[var(--meta)]">
            갱신 {formatClock(new Date(bundleQuery.dataUpdatedAt).toISOString())} KST
            {bundleQuery.isError ? ' · 새로 읽지 못했습니다' : ''}
          </p>
        ) : null}
        </div>
      </div>
      {sessionCommand ? (
        <SessionControlDialog
          desk="LIVE"
          action={sessionCommand.action}
          view={sessionCommand.view}
          name={sessionCommand.name}
          market={sessionCommand.session.market}
          note={
            sessionCommand.session.unresolved_order_count > 0
              ? `미해결 주문 ${sessionCommand.session.unresolved_order_count}건이 있습니다. 이 조작은 업비트의 주문을 취소하지 않습니다.`
              : null
          }
          reread={async () => {
            const read = await bundleQuery.refetch();
            return read.isError || !isLiveOpsBundle(read.data) ? null : commandViewOf(read.data, shellLatched);
          }}
          send={async (command) => {
            try {
              return await client.automationSessionWrite(command) as unknown as SessionCommandResult;
            } finally {
              void invalidateControlReads(queryClient);
            }
          }}
          onDone={pushToast}
          onClose={() => setSessionCommand(null)}
        />
      ) : null}
    </section>
  );
}
