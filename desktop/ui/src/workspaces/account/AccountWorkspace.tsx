import { useCallback, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { OfflineGuardBanner } from '@/components/ui/Primitives';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { useNow } from '@/components/ui/RelativeTime';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import type {
  AutomationPositionRelease,
  AutomationRejectedAdoptionRequestItem,
  AutomationSessionView,
} from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { deriveAckOffer, type AckLiveView } from '@/lib/liveops/accountFlowAck';
import { deriveReleaseOffer } from '@/lib/liveops/operatorCommands';
import { invalidateControlReads, liveOpsBundleQuery } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import { intervalLabel } from '@/lib/liveops/labels';
import { AccountFlowAckEntry } from '../liveops/AccountFlowAcknowledge';
import { LiveOperatorModals } from '../liveops/LiveOperatorModals';
import { PositionReleaseDialog } from '../liveops/PositionRelease';
import { useTradingControlRead } from '../liveops/TradingControlBlock';
import { useAccountRead } from '../liveops/useAccountRead';
import {
  ackTargetOf,
  deriveSessionsOnAccount,
  deriveShortfallSessions,
  isLiveOpsBundle,
  type AckTarget,
} from '../liveops/liveWorkspaceHelpers';
import { CapitalPanel, CashPanel, DirectCashPanel, FlowTotals, HoldingsPanel, Money, Panel, Qty } from './AccountPanels';
import { AccountCapDialog } from './AccountCapDialog';
import { ApprovalConfirmDialog, PendingApprovalsPanel } from './ApprovalConfirmDialog';
import { readCapital, unexplainedKind } from './capitalView';

interface ReleaseClaim {
  sessionId: string;
  market: string;
  /** The server's own string, sent back unchanged. */
  quantity: string;
}

const BUTTON =
  'h-7 px-3 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] disabled:opacity-40 disabled:hover:border-[var(--border-strong)]';

/** 계좌: where the money is, what the limits are, and what only the owner can settle. */
export function AccountWorkspace() {
  const { client, balanceMasked, inspectEvidence, pushToast } = useWorkbench();
  const queryClient = useQueryClient();
  const nowMs = useNow();
  const [ackTarget, setAckTarget] = useState<AckTarget | null>(null);
  const [releasing, setReleasing] = useState<ReleaseClaim | null>(null);
  const [capDialogOpen, setCapDialogOpen] = useState(false);
  const [reviewingApproval, setReviewingApproval] =
    useState<AutomationRejectedAdoptionRequestItem | null>(null);

  const bundleQuery = useQuery(liveOpsBundleQuery(client, {}));
  const bundle = isLiveOpsBundle(bundleQuery.data) ? bundleQuery.data : null;
  const refetchBundle = useCallback(() => bundleQuery.refetch(), [bundleQuery]);

  // Only a LIVE session describes the LIVE account.
  const session: AutomationSessionView | null = bundle?.active_session?.mode === 'LIVE' ? bundle.active_session : null;
  const risk = session?.account_risk ?? null;
  const flow = risk?.external_account_flow ?? null;
  const capital = useMemo(() => readCapital(risk?.capital_allocation), [risk?.capital_allocation]);
  const liveAccountIdentity = session?.account_identity ?? bundle?.live_account_identity ?? null;
  const accountCapitalSummary = bundle?.account_capital_summary ?? null;
  const pendingApprovals = bundle?.rejected_adoption_requests?.items ?? [];

  const accountRead = useAccountRead(client, session?.session_id ?? null, refetchBundle);

  const claims = useMemo(() => {
    const sessions = new Map<string, AutomationSessionView>();
    for (const row of bundle?.roster ?? []) sessions.set(row.session.session_id, row.session);
    if (bundle?.active_session) sessions.set(bundle.active_session.session_id, bundle.active_session);
    const found: ReleaseClaim[] = [];
    for (const one of sessions.values()) {
      const offer = deriveReleaseOffer(one);
      if (offer) found.push({ sessionId: one.session_id, market: one.market, quantity: offer.quantity });
    }
    return found;
  }, [bundle?.roster, bundle?.active_session]);

  const ackOffer = deriveAckOffer({
    flow,
    receivedAtMs: bundleQuery.dataUpdatedAt > 0 ? bundleQuery.dataUpdatedAt : null,
    readFailed: bundleQuery.isError,
    nowMs,
    maxBalanceAgeSeconds: session?.risk.max_balance_age_seconds ?? null,
    mode: session?.mode ?? null,
  });
  const ackLiveRef = useRef<AckLiveView>({ offer: ackOffer, sessionId: null, sequence: null });
  ackLiveRef.current = { offer: ackOffer, sessionId: session?.session_id ?? null, sequence: session?.sequence ?? null };

  // The ack dialog's send path lives with the shared operator modals; the trading-control half of
  // them stays closed here (`controlTarget` is null) and is owned elsewhere.
  const controlRead = useTradingControlRead(nowMs);
  const controlLiveRef = useRef(controlRead);
  controlLiveRef.current = controlRead;

  if (!client) return <OfflineGuardBanner workspaceTitle="계좌" />;

  const status = deriveQueryStatus({
    isPending: bundleQuery.isPending,
    isError: bundleQuery.isError,
    hasData: bundle !== null,
    isEmpty: false,
  });
  const kind = unexplainedKind(flow?.unexplained);
  const unexplained = flow?.unexplained ?? null;

  const handleReleased = (release: AutomationPositionRelease) => {
    void invalidateControlReads(queryClient);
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

  const readState = accountRead.state;
  const reading = readState.phase === 'reading';

  return (
    <section aria-label="계좌" className="flex-1 min-h-0 overflow-y-auto scroll-thin">
      <div className="mx-auto max-w-5xl p-4 space-y-3 text-body">
        <header className="flex flex-wrap items-center gap-x-4 gap-y-1">
          <h1 className="text-title font-semibold">계좌</h1>
          <span className="text-caption text-[var(--muted-foreground)]">
            {session ? (
              <>
                실거래 계좌 · <span className="num select-all">{session.account_identity}</span> · {session.market}
              </>
            ) : liveAccountIdentity ? (
              <>
                실거래 계좌 · <span className="num select-all">{liveAccountIdentity}</span>
              </>
            ) : (
              '실거래 계좌'
            )}
          </span>
          <div className="ml-auto flex flex-wrap items-center gap-3">
            <span role="status" className="text-caption" data-testid="account-read-status">
              {readState.phase === 'reading' ? (
                <StatusGlyph kind="progress" label="계좌를 읽는 중" />
              ) : readState.phase === 'ok' ? (
                <StatusGlyph kind="ok" label={readState.text} />
              ) : readState.phase === 'failed' ? (
                <span role="alert"><StatusGlyph kind="warn" label={`동기화 실패 · ${readState.text}`} className="[&>span:last-child]:whitespace-normal" /></span>
              ) : (
                <span className="text-[var(--muted-foreground)]">
                  {risk?.balance.observed_at_utc
                    ? `저장된 마지막 읽기 ${formatClock(risk.balance.observed_at_utc, { zone: true })}`
                    : bundle?.direct_account_read?.observed_at_utc
                      ? `업비트 직접 읽기 ${formatClock(bundle.direct_account_read.observed_at_utc, { zone: true })}`
                      : '동기화하기 전에는 저장된 값만 보입니다'}
                </span>
              )}
            </span>
            <button
              type="button"
              className={BUTTON}
              disabled={reading || (!session && (!liveAccountIdentity || bundleQuery.isFetching))}
              title={
                session
                  ? '업비트 계좌를 지금 새로 읽습니다'
                  : liveAccountIdentity
                    ? '연결된 업비트 계좌 잔고를 지금 새로 읽습니다'
                    : '연결된 실거래 계좌가 없습니다'
              }
              onClick={() => {
                if (session) {
                  void accountRead.run();
                } else {
                  void refetchBundle();
                }
              }}
            >
              {reading || (!session && bundleQuery.isFetching) ? '동기화 중' : '동기화'}
            </button>
          </div>
        </header>

        {claims.length > 0 ? (
          <Panel title="사람이 풀어줘야 하는 것" note="데스크톱에서만 · 앱은 아무것도 팔지 않습니다">
            <ul className="space-y-2" data-testid="release-claims">
              {claims.map((claim) => (
                <li key={claim.sessionId} className="flex flex-wrap items-center gap-x-4 gap-y-1">
                  <span className="font-semibold num">{claim.market}</span>
                  <span className="text-[var(--muted-foreground)]">
                    중지된 세션이 보유 기록 <Qty value={claim.quantity} unit={claim.market.split('-')[1]} />을 아직 쥐고 있습니다
                  </span>
                  <span className="num text-caption text-[var(--meta)] select-all">{claim.sessionId}</span>
                  <button type="button" className={`${BUTTON} ml-auto`} onClick={() => setReleasing(claim)}>
                    보유 기록 해제…
                  </button>
                </li>
              ))}
            </ul>
          </Panel>
        ) : null}

        <PendingApprovalsPanel items={pendingApprovals} onReview={setReviewingApproval} />

        <QueryState
          status={status}
          subject="계좌"
          hasData={bundle !== null}
          error={bundleQuery.error}
          lastKnownAtMs={bundleQuery.dataUpdatedAt > 0 ? bundleQuery.dataUpdatedAt : null}
          onRetry={() => void bundleQuery.refetch()}
        >
          {session ? (
            <div className="space-y-3">
              <CashPanel balance={risk?.balance ?? null} />
              <CapitalPanel
                risk={risk}
                policy={session.risk}
                capital={capital}
                accountCapSummary={accountCapitalSummary}
                onConfigureCap={liveAccountIdentity ? () => setCapDialogOpen(true) : undefined}
                strategyName={bundle?.active_strategy_name ?? null}
                sessionId={session.session_id}
                sessionLabel={`${session.market} ${intervalLabel(session.decision_interval)}`}
              />
              <HoldingsPanel holdings={bundle?.live_status?.holdings ?? null} />
              <Panel title="외부 입출금" note="입금 인정은 AI가 하고, 출금 인정만 직접 합니다">
                <FlowTotals flow={flow} />
                {unexplained ? (
                  <div data-testid="unexplained-flow" className="mt-3 pt-2 border-t border-[var(--border)] space-y-1.5">
                    <p className="text-caption text-[var(--muted-foreground)]">
                      아직 인정하지 않은 차이 · 읽은 시각 <span className="num">{formatClock(unexplained.observed_at_utc, { zone: true })}</span>
                    </p>
                    <p className="num font-semibold">
                      <Money value={unexplained.delta_krw} signed />
                      {(unexplained.asset_deltas ?? []).map((asset) => (
                        <span key={asset.currency} className="ml-3">
                          {asset.currency} <Qty value={asset.delta} />
                        </span>
                      ))}
                    </p>
                    {kind === 'outflow' ? (
                      <AccountFlowAckEntry
                        offer={ackOffer}
                        onOpen={() => {
                          const target = ackTargetOf(session, flow, ackOffer);
                          if (target) setAckTarget(target);
                        }}
                        onRefresh={() => void accountRead.run()}
                        refreshing={bundleQuery.isFetching}
                        accountRead={readState}
                        shortfallSessions={deriveShortfallSessions(bundle?.roster, session, flow)}
                      />
                    ) : kind === 'inflow' ? (
                      <p className="text-caption">
                        <StatusGlyph kind="off" label="입금 쪽 차이입니다 · AI가 인정합니다. 이 화면에서는 확인만 합니다" />
                      </p>
                    ) : (
                      <p className="text-caption">
                        <StatusGlyph kind="unknown" label="차이의 방향을 확인하지 못했습니다 · 인정할 수 없습니다" />
                      </p>
                    )}
                  </div>
                ) : null}
              </Panel>
            </div>
          ) : (
            <div className="space-y-3">
              {bundle?.direct_account_read ? (
                <DirectCashPanel direct={bundle.direct_account_read} />
              ) : (
                <Panel title="실거래 계좌">
                  <StatusGlyph kind="unknown" label="읽을 LIVE 세션이 없어 계좌 값을 확인하지 못했습니다" />
                  <p className="mt-1 text-caption text-[var(--muted-foreground)]">
                    세션이 없는 동안은 잔고, 한도, 보유 수량이 비어 있는 것이 아니라 읽지 못한 상태입니다.
                  </p>
                </Panel>
              )}
              {liveAccountIdentity ? (
                <CapitalPanel
                  risk={null}
                  policy={null}
                  capital={null}
                  accountCapSummary={accountCapitalSummary}
                  onConfigureCap={() => setCapDialogOpen(true)}
                />
              ) : null}
            </div>
          )}
        </QueryState>
      </div>

      {releasing ? (
        <PositionReleaseDialog
          client={client}
          sessionId={releasing.sessionId}
          market={releasing.market}
          quantity={releasing.quantity}
          masked={balanceMasked}
          onReleased={handleReleased}
          onClose={() => setReleasing(null)}
        />
      ) : null}

      {capDialogOpen && liveAccountIdentity ? (
        <AccountCapDialog
          client={client}
          accountIdentity={liveAccountIdentity}
          summary={accountCapitalSummary}
          onSaved={() => {
            void invalidateControlReads(queryClient);
            void refetchBundle();
            pushToast('계좌 자본 상한을 저장했습니다.', 'ok');
          }}
          onClose={() => setCapDialogOpen(false)}
        />
      ) : null}

      {reviewingApproval ? (
        <ApprovalConfirmDialog
          client={client}
          item={reviewingApproval}
          accountCapitalSummary={accountCapitalSummary}
          onApproved={() => {
            void invalidateControlReads(queryClient);
            void refetchBundle();
            pushToast('전략 승인을 등록했습니다.', 'ok');
          }}
          onClose={() => setReviewingApproval(null)}
        />
      ) : null}

      <LiveOperatorModals
        client={client}
        queryClient={queryClient}
        balanceMasked={balanceMasked}
        controlRead={controlRead}
        controlLiveRef={controlLiveRef}
        controlTarget={null}
        onCloseControl={() => undefined}
        ackLiveRef={ackLiveRef}
        ackTarget={ackTarget}
        sessionsOnAccount={deriveSessionsOnAccount(bundle?.roster, session)}
        onCloseAck={() => setAckTarget(null)}
        onRefreshBundle={refetchBundle}
        pushToast={pushToast}
      />
    </section>
  );
}
