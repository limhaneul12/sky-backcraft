import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type { AutomationFillView, AutomationOrderView, DecisionAnalysisDecisionRow } from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { labelOfDecisionAction, labelOfOrderSide } from '@/lib/liveops/labels';
import { liveOpsBundleQuery, sessionListQuery } from '@/lib/liveops/queries';
import { adaptResolvedConditions } from '@/lib/liveops/trace';
import { ErrorBanner, OfflineGuardBanner, StatusBadge } from '@/components/ui/Primitives';
import { QueryState } from '@/components/ui/QueryState';
import { useWorkbench } from '@/state/workbench';
import { OrdersTab } from '../liveops/OrdersTab';
import { ReadinessGate } from '../liveops/ReadinessGate';
import { adaptGateModel } from '@/lib/liveops/readiness';
import { buyRefusals } from '@/lib/liveops/causes';
import { LiveDetailsDisclosure } from '../liveops/LiveDetailsDisclosure';
import { LiveStatusBandCard } from '../liveops/LiveStatusBandCard';
import { bandOfStatus, type BandPrimary, type LiveStatusBand } from '../liveops/liveStatusView';
import { decisionKey } from '../liveops/DecisionsTab';
import { buildDecisionEvidenceData, buildOwnedOrderEvidenceRecord, isLiveOpsBundle } from '../liveops/liveWorkspaceHelpers';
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
 * Acknowledging an outflow or deposit, and releasing a held record, are done on 계좌, not here.
 * The REFRESH step the server issues for a stale acknowledgement is the same step: refetching this
 * screen would only land on it again. Everything else keeps the band exactly as the server said.
 */
/**
 * The server's REFRESH for a stale acknowledgement (`AckOffer::Stale`, "새로 불러온 뒤 인정") and its
 * plain REFRESH share every field but the label; no flag tells them apart yet, so this one place
 * matches the server's Korean copy. Replace it with a server field when one exists.
 */
function isRefreshBeforeAck(next: { label_ko: string }): boolean {
  return next.label_ko.includes('인정');
}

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

/** 실거래: what the AI did on the LIVE account, and why. Reads only; the one write is cancelling an owned order. */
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
  // The server's one status answer. Steps the AI takes (resume) stay disabled here with the
  // server's reason; steps that need a person open the screen where they are done.
  const band = bundle
    ? accountStepOf(
        bandOfStatus(bundle.live_status, { release: null, ackReady: false, resumeReady: false }, bundleQuery.isFetching),
        bundle.live_status.next_action,
      )
    : null;
  const handleBandAction = (primary: BandPrimary) => {
    if (band?.onAccount) setWorkspace('account');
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
            마지막 읽기 {formatClock(new Date(bundleQuery.dataUpdatedAt).toISOString())} KST
            {bundleQuery.isError ? ' · 새로 읽지 못해 이전 값입니다' : ''}
          </p>
        ) : null}
        </div>
      </div>
    </section>
  );
}
