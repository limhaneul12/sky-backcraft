import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type { AutomationFillView, AutomationOrderView, DecisionAnalysisDecisionRow } from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { labelOfDecisionAction, labelOfOrderSide } from '@/lib/liveops/labels';
import { liveOpsBundleQuery, sessionListQuery } from '@/lib/liveops/queries';
import { adaptResolvedConditions } from '@/lib/liveops/trace';
import { ErrorBanner, OfflineGuardBanner } from '@/components/ui/Primitives';
import { QueryState } from '@/components/ui/QueryState';
import { useWorkbench } from '@/state/workbench';
import { OrdersTab } from '../liveops/OrdersTab';
import { ReadinessGate } from '../liveops/ReadinessGate';
import { adaptGateModel } from '@/lib/liveops/readiness';
import { buyRefusals } from '@/lib/liveops/causes';
import { LiveDetailsDisclosure } from '../liveops/LiveDetailsDisclosure';
import { LiveStatusBandCard } from '../liveops/LiveStatusBandCard';
import { bandOfStatus, type BandPrimary } from '../liveops/liveStatusView';
import { decisionKey } from '../liveops/DecisionsTab';
import { buildDecisionEvidenceData, buildOwnedOrderEvidenceRecord, isLiveOpsBundle } from '../liveops/liveWorkspaceHelpers';
import { ActivityTimeline } from './ActivityTimeline';
import { executeCancelOwnedOrderAction, executeReadbackRecoveryAction } from './cancelOrder';
import { ReviewSection } from './ReviewSection';
import { SessionChartPanel } from './SessionChartPanel';
import { isEndedSession, SessionPicker } from './SessionPicker';

/** 활동: what the AI did on the LIVE account, and why. Reads only; the one write is cancelling an owned order. */
export function ActivityWorkspace() {
  const { client, realtimeStatus, focusedSessionId, setFocusedSessionId, inspectEvidence, pushToast, setWorkspace, balanceMasked, authExpired } = useWorkbench();
  const queryClient = useQueryClient();

  const [pickedId, setPickedId] = useState<string | null>(focusedSessionId);
  const [selectedIntentId, setSelectedIntentId] = useState<string | null>(null);
  const [groupCount, setGroupCount] = useState(1);
  const [kstDateOverride, setKstDateOverride] = useState<string | null>(null);
  const [reviewOpen, setReviewOpen] = useState(false);
  const [detailsOpen, setDetailsOpen] = useState(false);
  const [busy, setBusy] = useState(false);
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
    (sessions.find((session) => !isEndedSession(session)) ?? sessions[0])?.session_id ??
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

  if (!client) return <OfflineGuardBanner workspaceTitle="활동" />;

  const actionCtx = { client, queryClient, inspectEvidence, pushToast, setBusy, setErrorMsg, setUnknownRequestId };
  const capabilities = session?.account_risk?.capabilities ?? null;
  const listStatus = listQuery.isPending ? 'loading' : listQuery.isError && sessions.length === 0 ? 'error' : 'ready';
  // The server's one status answer. Steps the AI takes (resume) stay disabled here with the
  // server's reason; steps that need a person open the screen where they are done.
  const band = bundle
    ? bandOfStatus(bundle.live_status, { release: null, ackReady: false, resumeReady: false }, bundleQuery.isFetching)
    : null;
  const handleBandAction = (primary: BandPrimary) => {
    if (primary.id === 'RELEASE' || primary.id === 'ACK') setWorkspace('account');
    else if (primary.id === 'RESTART_ACCOUNT_FEED') setWorkspace('connection');
    else if (primary.id === 'REFRESH') void bundleQuery.refetch();
  };
  const loading = bundleQuery.isPending || (bundle === null && bundleQuery.isFetching);

  return (
    <section className="flex-1 min-h-0 min-w-0 overflow-y-auto scroll-thin text-body">
      <div className="max-w-[1100px] mx-auto p-4 space-y-3">
        <header>
          <h1 className="text-title font-semibold">활동</h1>
          <p className="text-caption text-[var(--muted-foreground)]">
            실투자 계좌에서 AI가 무엇을 했고 왜 그랬는지 보여 드립니다.
            {bundle?.active_strategy_name ? ` 전략: ${bundle.active_strategy_name}` : ''}
          </p>
        </header>

        <QueryState
          status={listStatus}
          subject="실투자 세션"
          error={listQuery.error}
          onRetry={() => void listQuery.refetch()}
          hasData={sessions.length > 0}
        >
          {sessions.length === 0 ? (
            <QueryState
              status="empty"
              subject="실투자 세션"
              empty={{ title: '실투자 세션 없음', description: 'AI가 세션을 시작하면 이곳에 활동이 쌓입니다.' }}
            />
          ) : (
            <SessionPicker sessions={sessions} selectedId={sessionId} onSelect={select} />
          )}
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
            {band ? (
              <div className="-mx-3">
                <LiveStatusBandCard band={band} busy={busy} onAction={handleBandAction} />
                <LiveDetailsDisclosure
                  open={detailsOpen}
                  onOpenChange={setDetailsOpen}
                  detailCodes={bundle?.live_status.detail_codes ?? []}
                >
                  {session ? (
                    <ReadinessGate
                      model={adaptGateModel(bundle?.gate_model, { balanceMasked, authExpired })}
                      orderControlAvailable={bundle?.live_order_control?.live_order_control_available ?? null}
                      accountFlow={session.account_risk?.external_account_flow}
                      balanceMasked={balanceMasked}
                      unresolvedOrderCount={session.unresolved_order_count}
                      recoveryReason={session.recovery_reason}
                      buyRefusals={buyRefusals(session)}
                    />
                  ) : null}
                </LiveDetailsDisclosure>
              </div>
            ) : null}
            <SessionChartPanel
              client={client}
              sessionId={sessionId}
              live={session !== null && !isEndedSession(session)}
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
            마지막 읽기 {formatClock(new Date(bundleQuery.dataUpdatedAt).toISOString())} KST
            {bundleQuery.isError ? ' · 새로 읽지 못해 이전 값입니다' : ''}
          </p>
        ) : null}
      </div>
    </section>
  );
}
